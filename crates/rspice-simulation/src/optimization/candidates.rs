//! The next candidate an optimization run simulates.
//!
//! A run that optimizes a test simulates each candidate as a run of the test
//! at the candidate's values, one at a time, and scores it from its outputs.
//! The search asks for candidates from inside its own loop, so it is replayed
//! over the candidates already simulated: every point it asks for that has a
//! score is answered from them, and the first point that has none is the
//! next one to simulate. The search is deterministic (its random walk is
//! seeded), so a replay over the same scores asks for the same points.
//!
//! Local walks downhill from the start by pattern search (Hooke and Jeeves),
//! which needs no derivatives: a test's outputs are measurements of whole
//! analyses and have none exactly, and finite differences of a measured
//! crossing are noisy. Global anneals over the whole box for the first half
//! of the steps, from a temperature the start's cost sets, then walks
//! downhill by pattern search from the best point the annealing found.

use std::cell::RefCell;
use std::collections::BTreeMap;

use rspice_core::Value;
use rspice_simulation_contract::optimization_search::OptimizationVariableDomain;

use super::{
    OptimizationAlgorithmMode, OptimizationEvaluation, OptimizationRunConfig, OptimizationVariable,
    run_optimization_with_cost_evaluator,
};
use crate::error::ServiceRunError;

/// How the search moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateMethod {
    /// Downhill from the start.
    Local,
    /// Over the whole box, then downhill from the best point found.
    Global,
}

/// A variable the search tunes, in its own unit.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateVariable {
    pub name: String,
    pub start: Value,
    pub min: Value,
    pub max: Value,
}

/// A candidate simulated, and its cost or why it has none.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredCandidate {
    /// One value per variable, in the search's order.
    pub values: Vec<Value>,
    pub cost: Result<Value, String>,
}

/// What the search does next.
#[derive(Debug, Clone, PartialEq)]
pub enum NextCandidate {
    /// Simulate these values, one per variable, in the search's order.
    Simulate(Vec<Value>),
    /// The search has settled.
    Settled,
    /// Every step was taken, and the search would have gone on.
    OutOfSteps,
    /// The search cannot go on, in words that say why.
    Refused(String),
}

/// The search over a test's tunable variables.
#[derive(Debug, Clone)]
pub struct CandidateSearch {
    variables: Vec<CandidateVariable>,
    method: CandidateMethod,
    /// The most candidates the run simulates.
    steps: usize,
}

impl CandidateSearch {
    /// A search over `variables` by `method` that simulates at most `steps`
    /// candidates; refused with the reason where a variable's bounds do not
    /// make a box with its start inside.
    pub fn new(
        variables: Vec<CandidateVariable>,
        method: CandidateMethod,
        steps: usize,
    ) -> Result<Self, String> {
        if variables.is_empty() {
            return Err("Tick at least one variable Tunable on the Variables page.".to_owned());
        }
        if steps == 0 {
            return Err("Steps must be at least 1.".to_owned());
        }
        let search = Self {
            variables,
            method,
            steps,
        };
        search.config(OptimizationAlgorithmMode::PatternSearch, None, steps)?;
        Ok(search)
    }

    /// The start: the first candidate a run simulates.
    #[must_use]
    pub fn start(&self) -> Vec<Value> {
        self.variables
            .iter()
            .map(|variable| variable.start)
            .collect()
    }

    /// The variables, in the search's order.
    #[must_use]
    pub fn variables(&self) -> &[CandidateVariable] {
        &self.variables
    }

    /// The next candidate to simulate, given every candidate simulated so
    /// far, in the order they were.
    #[must_use]
    pub fn next(&self, scored: &[ScoredCandidate]) -> NextCandidate {
        if scored.is_empty() {
            return NextCandidate::Simulate(self.start());
        }
        match self.ask(scored) {
            NextCandidate::Simulate(_) if scored.len() >= self.steps => NextCandidate::OutOfSteps,
            next => next,
        }
    }

    /// What the search would do next if it had a step left.
    fn ask(&self, scored: &[ScoredCandidate]) -> NextCandidate {
        let (algorithm, iterations) = match self.method {
            CandidateMethod::Local => (
                OptimizationAlgorithmMode::PatternSearch,
                self.rounds_to_settle(),
            ),
            CandidateMethod::Global => (OptimizationAlgorithmMode::SimulatedAnnealing, {
                (self.steps / 2).max(1)
            }),
        };
        let first = match self.replay(algorithm, None, iterations, scored) {
            Replay::Ask(values) => return NextCandidate::Simulate(values),
            Replay::Refused(reason) => return NextCandidate::Refused(reason),
            Replay::Settled(best) => best,
        };
        if self.method == CandidateMethod::Local {
            return NextCandidate::Settled;
        }
        match self.replay(
            OptimizationAlgorithmMode::PatternSearch,
            Some(first),
            self.rounds_to_settle(),
            scored,
        ) {
            Replay::Ask(values) => NextCandidate::Simulate(values),
            Replay::Settled(_) => NextCandidate::Settled,
            Replay::Refused(reason) => NextCandidate::Refused(reason),
        }
    }

    /// More rounds than a pattern search can take over the scores of a run:
    /// each round moves to a better point it has scored, or halves the step
    /// on its way to the least one. It ends by settling, never by its rounds.
    fn rounds_to_settle(&self) -> usize {
        let steps = OptimizationRunConfig::default();
        let halvings = (steps.initial_step / steps.min_step).log2().ceil() as usize + 1;
        self.steps.saturating_add(halvings)
    }

    /// Run the search by `algorithm` from `from` (the start where `None`),
    /// answering every point it asks for from `scored`.
    fn replay(
        &self,
        algorithm: OptimizationAlgorithmMode,
        from: Option<Vec<Value>>,
        iterations: usize,
        scored: &[ScoredCandidate],
    ) -> Replay {
        let mut config = match self.config(algorithm, from, iterations) {
            Ok(config) => config,
            Err(reason) => return Replay::Refused(reason),
        };
        if algorithm == OptimizationAlgorithmMode::SimulatedAnnealing {
            // A worse point is taken with odds set by how much worse it is
            // against a temperature of the start's own cost, cooling a
            // thousandfold over the annealing.
            let start = scored
                .first()
                .and_then(|candidate| candidate.cost.as_ref().ok())
                .map(|cost| cost.abs())
                .filter(|cost| cost.is_finite() && *cost > 0.0)
                .unwrap_or(1.0);
            config.search.sa_initial_temp = start;
            config.search.sa_cooling_rate = 1e-3_f64.powf(1.0 / iterations as f64);
        }
        let asked = RefCell::new(None);
        let names: Vec<&str> = self.variables.iter().map(|v| v.name.as_str()).collect();
        let mut limits = rspice_core::ResourceLimits::default();
        // The run's steps bound what is simulated; a replay re-reads the
        // scores it has as often as the search asks for them.
        limits.max_batch_runs = usize::MAX;
        limits.max_result_values = usize::MAX;
        let outcome = run_optimization_with_cost_evaluator(
            &config,
            limits,
            &rspice_core::NoAbort,
            None,
            |point| {
                let values: Vec<Value> = names.iter().map(|name| point[*name]).collect();
                match scored.iter().find(|held| same_point(&held.values, &values)) {
                    Some(held) => held
                        .cost
                        .clone()
                        .map(|cost| OptimizationEvaluation {
                            cost,
                            objectives: Vec::new(),
                            constraints: Vec::new(),
                            gradient: Vec::new(),
                        })
                        .map_err(ServiceRunError::Failure),
                    None => {
                        asked.borrow_mut().get_or_insert(values);
                        Err(ServiceRunError::Aborted)
                    }
                }
            },
        );
        if let Some(values) = asked.into_inner() {
            return Replay::Ask(values);
        }
        match outcome {
            Ok(data) => Replay::Settled(
                names
                    .iter()
                    .map(|name| data.best_variables[*name])
                    .collect(),
            ),
            Err(error) => Replay::Refused(error.to_string()),
        }
    }

    fn config(
        &self,
        algorithm: OptimizationAlgorithmMode,
        from: Option<Vec<Value>>,
        iterations: usize,
    ) -> Result<OptimizationRunConfig, String> {
        let starts = from.unwrap_or_else(|| self.start());
        let mut domains = BTreeMap::new();
        let variables = self
            .variables
            .iter()
            .zip(starts)
            .map(|(variable, initial)| {
                // A range two decades wide or more is searched by its
                // logarithm, so a step is a ratio rather than a sum.
                if variable.min > 0.0 && variable.max >= 100.0 * variable.min {
                    domains.insert(
                        variable.name.clone(),
                        OptimizationVariableDomain::Logarithmic,
                    );
                }
                OptimizationVariable {
                    name: variable.name.clone(),
                    min: variable.min,
                    max: variable.max,
                    initial,
                }
            })
            .collect();
        let mut config = OptimizationRunConfig {
            variables,
            algorithm,
            max_iterations: iterations,
            ..OptimizationRunConfig::default()
        };
        config.search.variable_domains = domains;
        config.validate().map_err(|reason| {
            // The configuration's own words name its fields; a bound the
            // user typed is said as the Variables page names it.
            match self.variables.iter().find(|variable| {
                !(variable.min < variable.max
                    && (variable.min..=variable.max).contains(&variable.start))
            }) {
                Some(variable) if variable.min >= variable.max => format!(
                    "{}: Min must be below Max on the Variables page.",
                    variable.name
                ),
                Some(variable) => format!(
                    "{}: its value must lie between its Min and Max on the Variables page.",
                    variable.name
                ),
                None => reason,
            }
        })?;
        Ok(config)
    }
}

/// What one replay of the search came to.
enum Replay {
    /// It asked for a point that has no score yet.
    Ask(Vec<Value>),
    /// It settled; its best point.
    Settled(Vec<Value>),
    Refused(String),
}

/// Whether two points are the same point, bit for bit: a replay asks for
/// exactly the numbers it asked for before.
fn same_point(held: &[Value], asked: &[Value]) -> bool {
    held.len() == asked.len()
        && held
            .iter()
            .zip(asked)
            .all(|(held, asked)| held.to_bits() == asked.to_bits())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulate candidates against `cost` until the search settles or
    /// refuses; every candidate scored, in order.
    fn drive(search: &CandidateSearch, cost: impl Fn(&[f64]) -> f64) -> Vec<ScoredCandidate> {
        let mut scored = Vec::new();
        loop {
            match search.next(&scored) {
                NextCandidate::Simulate(values) => {
                    let value = cost(&values);
                    scored.push(ScoredCandidate {
                        values,
                        cost: Ok(value),
                    });
                }
                NextCandidate::Settled | NextCandidate::OutOfSteps => return scored,
                NextCandidate::Refused(reason) => panic!("refused: {reason}"),
            }
        }
    }

    fn best(scored: &[ScoredCandidate]) -> &ScoredCandidate {
        scored
            .iter()
            .min_by(|a, b| a.cost.as_ref().unwrap().total_cmp(b.cost.as_ref().unwrap()))
            .unwrap()
    }

    fn divider() -> Vec<CandidateVariable> {
        vec![
            CandidateVariable {
                name: "R1".into(),
                start: 1e3,
                min: 100.0,
                max: 100e3,
            },
            CandidateVariable {
                name: "R2".into(),
                start: 1e3,
                min: 100.0,
                max: 100e3,
            },
        ]
    }

    /// A divider from 1 V sized so its output reads 0.25 V and it draws
    /// 100 uA: R1 = 7.5 k, R2 = 2.5 k. Both searches find it.
    #[test]
    fn local_and_global_find_the_divider_that_meets_both_goals() {
        let cost = |values: &[f64]| {
            let (r1, r2) = (values[0], values[1]);
            let out = r2 / (r1 + r2);
            let current = 1.0 / (r1 + r2);
            ((out - 0.25) / 0.25).powi(2) + ((current - 100e-6) / 100e-6).powi(2)
        };
        for method in [CandidateMethod::Local, CandidateMethod::Global] {
            let search = CandidateSearch::new(divider(), method, 400).unwrap();
            let scored = drive(&search, cost);
            assert!(
                scored.len() <= 400,
                "{method:?}: {} candidates",
                scored.len()
            );
            let best = best(&scored);
            let (r1, r2) = (best.values[0], best.values[1]);
            assert!((r1 - 7.5e3).abs() / 7.5e3 < 0.01, "{method:?}: R1 = {r1}");
            assert!((r2 - 2.5e3).abs() / 2.5e3 < 0.01, "{method:?}: R2 = {r2}");
        }
    }

    /// A search cut off by its steps says so, and one that has enough of them
    /// says that it settled, at the last step too.
    #[test]
    fn a_search_that_runs_out_of_steps_has_not_settled() {
        let cost = |values: &[f64]| (values[0] - 5e3).abs() + values[1];
        for method in [CandidateMethod::Local, CandidateMethod::Global] {
            let search = |steps| CandidateSearch::new(divider(), method, steps).unwrap();
            let short = search(5);
            let scored = drive(&short, cost);
            assert_eq!(scored.len(), 5, "{method:?}");
            assert_eq!(short.next(&scored), NextCandidate::OutOfSteps, "{method:?}");

            let long = search(2_000);
            let scored = drive(&long, cost);
            assert!(scored.len() < 2_000, "{method:?}: {}", scored.len());
            assert_eq!(long.next(&scored), NextCandidate::Settled, "{method:?}");
        }
        // Exactly the steps a local search needs are enough for it.
        let whole = CandidateSearch::new(divider(), CandidateMethod::Local, 2_000).unwrap();
        let taken = drive(&whole, cost);
        let exact = CandidateSearch::new(divider(), CandidateMethod::Local, taken.len()).unwrap();
        assert_eq!(exact.next(&taken), NextCandidate::Settled);
        let one_short =
            CandidateSearch::new(divider(), CandidateMethod::Local, taken.len() - 1).unwrap();
        assert_eq!(
            one_short.next(&taken[..taken.len() - 1]),
            NextCandidate::OutOfSteps
        );
    }

    /// Every candidate the search asks for is a point it has not been given
    /// a score for, so no simulation is run twice.
    #[test]
    fn no_candidate_is_simulated_twice() {
        let search = CandidateSearch::new(divider(), CandidateMethod::Global, 120).unwrap();
        let scored = drive(&search, |values| (values[0] - 5e3).abs() + values[1]);
        for (index, candidate) in scored.iter().enumerate() {
            assert!(
                !scored[..index]
                    .iter()
                    .any(|earlier| same_point(&earlier.values, &candidate.values)),
                "candidate {index} repeats an earlier one"
            );
        }
        assert!(scored.len() <= 120);
    }

    /// A candidate whose simulation failed counts against nothing: the search
    /// walks on from the points that have a cost.
    #[test]
    fn a_failed_candidate_is_walked_around() {
        let search = CandidateSearch::new(divider(), CandidateMethod::Local, 60).unwrap();
        let mut scored = Vec::new();
        while let NextCandidate::Simulate(values) = search.next(&scored) {
            let cost = if values[0] > 1.5e3 {
                Err("did not converge".to_owned())
            } else {
                Ok((values[0] - 1.2e3).abs())
            };
            scored.push(ScoredCandidate { values, cost });
        }
        let best = scored
            .iter()
            .filter_map(|candidate| Some((candidate.cost.clone().ok()?, &candidate.values)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        assert!((best.1[0] - 1.2e3).abs() < 30.0, "R1 = {}", best.1[0]);
    }

    #[test]
    fn bounds_that_make_no_box_are_refused_in_the_variables_words() {
        let mut variables = divider();
        variables[0].min = 5e3;
        variables[0].max = 2e3;
        let refused = CandidateSearch::new(variables, CandidateMethod::Local, 10).unwrap_err();
        assert_eq!(refused, "R1: Min must be below Max on the Variables page.");
        let mut variables = divider();
        variables[1].start = 1.0;
        let refused = CandidateSearch::new(variables, CandidateMethod::Local, 10).unwrap_err();
        assert!(
            refused.starts_with("R2: its value must lie between"),
            "{refused}"
        );
    }
}
