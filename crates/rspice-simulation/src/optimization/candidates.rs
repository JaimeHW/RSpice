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
//! crossing are noisy. Global spends the first quarter of the steps on points
//! spread over the whole box, one in each slice of every variable's range, so
//! that none is left out by chance. It anneals for the second quarter from the
//! best of them, from a temperature that point's cost sets and with moves as
//! wide as the box that narrow as it cools, then walks downhill by pattern
//! search from the best point the annealing found. Its seed says which points
//! it tries: the same seed tries the same ones, another seed others.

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
    /// Over the whole box, at the points `seed` draws, then downhill from the
    /// best point found.
    Global { seed: u64 },
}

/// A variable the search tunes, in its own unit.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateVariable {
    pub name: String,
    pub start: Value,
    pub min: Value,
    pub max: Value,
}

impl CandidateVariable {
    /// Whether the range is searched by its logarithm, so that a step is a
    /// ratio rather than a sum: a range two decades wide or more is.
    fn is_logarithmic(&self) -> bool {
        self.min > 0.0 && self.max >= 100.0 * self.min
    }

    /// The value `fraction` of the way from Min to Max.
    fn at(&self, fraction: f64) -> Value {
        let value = if self.is_logarithmic() {
            self.min * (self.max / self.min).powf(fraction)
        } else {
            self.min + fraction * (self.max - self.min)
        };
        value.clamp(self.min, self.max)
    }
}

/// A candidate simulated, and its cost or why it has none.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredCandidate {
    /// One value per variable, in the search's order.
    pub values: Vec<Value>,
    pub cost: Result<Value, String>,
}

impl ScoredCandidate {
    /// Whether this candidate's cost is the lower one; one without a cost is
    /// never better.
    fn better_than(&self, other: &Self) -> bool {
        match (&self.cost, &other.cost) {
            (Ok(cost), Ok(other)) => cost < other,
            (Ok(_), Err(_)) => true,
            (Err(_), _) => false,
        }
    }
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
        search.config(
            OptimizationAlgorithmMode::PatternSearch,
            search.start(),
            steps,
        )?;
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
        let (algorithm, from, iterations) = match self.method {
            CandidateMethod::Local => (
                OptimizationAlgorithmMode::PatternSearch,
                None,
                self.rounds_to_settle(),
            ),
            CandidateMethod::Global { seed } => {
                let mut best = scored.first();
                for point in self.spread(seed) {
                    let Some(held) = scored.iter().find(|held| same_point(&held.values, &point))
                    else {
                        return NextCandidate::Simulate(point);
                    };
                    if best.is_none_or(|best| held.better_than(best)) {
                        best = Some(held);
                    }
                }
                (
                    OptimizationAlgorithmMode::SimulatedAnnealing,
                    best.map(|best| best.values.clone()),
                    self.quarter(),
                )
            }
        };
        let first = match self.replay(algorithm, from, iterations, scored) {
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

    /// The steps a Global search spreads over the box, and those it anneals.
    fn quarter(&self) -> usize {
        (self.steps / 4).max(1)
    }

    /// The points a Global search tries after the start. Each variable's
    /// range is cut into as many slices as there are points, and each slice
    /// holds one of them, in an order `seed` draws: a valley wider than two
    /// slices is always tried, wherever it lies.
    fn spread(&self, seed: u64) -> Vec<Vec<Value>> {
        let count = self.quarter();
        let stream = rspice_core::numerics::split_mix64_at(seed, 1);
        let mut drawn = 0;
        let mut draw = || {
            let bits = rspice_core::numerics::split_mix64_at(stream, drawn);
            drawn += 1;
            (bits >> 11) as f64 / (1_u64 << 53) as f64
        };
        let mut points = vec![Vec::with_capacity(self.variables.len()); count];
        for variable in &self.variables {
            let mut slices: Vec<usize> = (0..count).collect();
            for last in (1..count).rev() {
                slices.swap(last, (draw() * (last + 1) as f64) as usize);
            }
            for (point, slice) in points.iter_mut().zip(slices) {
                point.push(variable.at((slice as f64 + draw()) / count as f64));
            }
        }
        points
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
        let from = from.unwrap_or_else(|| self.start());
        // A worse point is taken with odds set by how much worse it is
        // against a temperature of the cost the annealing starts from,
        // cooling a thousandfold over the annealing.
        let first_cost = scored
            .iter()
            .find(|held| same_point(&held.values, &from))
            .and_then(|held| held.cost.as_ref().ok());
        let mut config = match self.config(algorithm, from, iterations) {
            Ok(config) => config,
            Err(reason) => return Replay::Refused(reason),
        };
        if algorithm == OptimizationAlgorithmMode::SimulatedAnnealing {
            config.search.sa_initial_temp = first_cost
                .map(|cost| cost.abs())
                .filter(|cost| cost.is_finite() && *cost > 0.0)
                .unwrap_or(1.0);
            config.search.sa_cooling_rate = 1e-3_f64.powf(1.0 / iterations as f64);
            if let CandidateMethod::Global { seed } = self.method {
                // Mixed, so that the walks of two small seeds have nothing in
                // common.
                config.search.random_seed = rspice_core::numerics::split_mix64_at(seed, 0);
            }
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
        from: Vec<Value>,
        iterations: usize,
    ) -> Result<OptimizationRunConfig, String> {
        let mut domains = BTreeMap::new();
        let variables = self
            .variables
            .iter()
            .zip(from)
            .map(|(variable, initial)| {
                if variable.is_logarithmic() {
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
        for method in [CandidateMethod::Local, CandidateMethod::Global { seed: 1 }] {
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
        for method in [CandidateMethod::Local, CandidateMethod::Global { seed: 1 }] {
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

    /// A variable that starts in a shallow valley near one end of its range,
    /// the best point near the other: with the steps a new test has, Global
    /// finds it from every seed, each on a walk of its own that it repeats.
    #[test]
    fn global_searches_the_whole_range_and_repeats_itself_by_its_seed() {
        let cost = |values: &[f64]| {
            let near = (values[0] - 8.0).powi(2) / 100.0 + 1.0;
            let far = (values[0] - 90.0).powi(2) / 100.0;
            near.min(far)
        };
        let run = |seed| {
            let variable = CandidateVariable {
                name: "W".into(),
                start: 5.0,
                min: 0.0,
                max: 100.0,
            };
            let method = CandidateMethod::Global { seed };
            drive(
                &CandidateSearch::new(vec![variable], method, 50).unwrap(),
                cost,
            )
        };
        for seed in [0, 1, 2, 3, 12345] {
            let scored = run(seed);
            let found = best(&scored).values[0];
            assert!((found - 90.0).abs() < 2.0, "seed {seed}: {found}");
            assert_eq!(run(seed), scored, "seed {seed} tries the same points");
        }
        assert_ne!(run(1)[1].values, run(2)[1].values);
    }

    /// Every candidate the search asks for is a point it has not been given
    /// a score for, so no simulation is run twice.
    #[test]
    fn no_candidate_is_simulated_twice() {
        let search =
            CandidateSearch::new(divider(), CandidateMethod::Global { seed: 1 }, 120).unwrap();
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
