//! What a run's points give the fields of its analyses.
//!
//! A row of Corners & sweeps that sets a variable moves every analysis whose
//! fields read it, directly or through another variable, so those analyses
//! run with other settings from point to point. [`PointValues`] says which
//! points those are and what each of them gives; it is `None` for a run no
//! row of which moves a field, whose points all run the test's own settings.

use std::collections::{HashMap, HashSet};

use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;
use rspice_simulation_contract::field_expressions::names_read_by;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_simulation_contract::run_set::{
    RunSetDimension, RunSetDimensionKind, RunSetPoint, RunSetState, RunSetValue,
};
use rspice_vocabulary::product::AnalysisInstanceId;

use crate::test_values::TestValues;

/// The names the temperature of a point gives an expression.
const TEMPERATURE_NAMES: [&str; 3] = ["TEMP", "TEMPER", "VT"];

/// How many rows that move one analysis [`PointValues::ends`] crosses: eight
/// points at the most.
const CROSSED_ROWS: usize = 3;

/// The points of a run set whose values move a field of an analysis.
pub struct PointValues<'a> {
    plan: &'a SimulationPlan,
    variables: &'a EffectiveDesignVariables,
    cards: &'a [String],
    /// The test's own temperature.
    celsius: f64,
    /// The names each enabled analysis reads, in capitals, with those they
    /// are worked out from.
    reached: HashMap<AnalysisInstanceId, Vec<String>>,
}

/// What a point gives the fields of the analyses: the variables it sets, and
/// its temperature where a field reads that.
#[derive(Debug, Clone, PartialEq)]
pub struct Given {
    variables: Vec<(String, f64)>,
    celsius: f64,
}

impl Given {
    /// What tells these values from another point's, exactly.
    #[must_use]
    pub fn key(&self) -> Vec<(String, u64)> {
        let mut key = self
            .variables
            .iter()
            .map(|(name, value)| (name.to_ascii_uppercase(), value.to_bits()))
            .collect::<Vec<_>>();
        key.sort_unstable();
        key.push((String::new(), self.celsius.to_bits()));
        key
    }
}

impl<'a> PointValues<'a> {
    /// What the points of `run_set` give the analyses of `plan`, a test of
    /// `variables` whose drawing's notes carry the `.param` `cards` and that
    /// runs at `celsius` by itself.
    #[must_use]
    pub fn of(
        plan: &'a SimulationPlan,
        run_set: &RunSetState,
        variables: &'a EffectiveDesignVariables,
        cards: &'a [String],
        celsius: f64,
    ) -> Option<Self> {
        if !run_set.spans_points() {
            return None;
        }
        let defined_by_notes = cards
            .iter()
            .flat_map(|card| crate::netlist_gen::defined_parameters(card))
            .map(|name| name.to_ascii_uppercase())
            .collect::<HashSet<_>>();
        let mut reached = HashMap::new();
        for instance in plan.instances().iter().filter(|held| held.enabled()) {
            let names = names_read_by(instance.draft());
            if names.is_empty() {
                continue;
            }
            let mut names = variables.reached_from(&names);
            // What a note's parameter is worked out from is the deck's to
            // read, so it may be any of the test's variables.
            if names.iter().any(|name| defined_by_notes.contains(name)) {
                names.extend(
                    variables
                        .iter()
                        .map(|variable| variable.name.to_ascii_uppercase())
                        .chain(TEMPERATURE_NAMES.map(str::to_owned)),
                );
            }
            reached.insert(instance.id(), names);
        }
        let values = Self {
            plan,
            variables,
            cards,
            celsius,
            reached,
        };
        let moves = run_set
            .dimensions
            .iter()
            .any(|row| row.enabled && values.moves_a_field(row))
            || run_set.enabled_corners().any(|corner| {
                run_set
                    .dimensions
                    .iter()
                    .any(|row| corner.value_for(&row.id).is_some() && values.moves_a_field(row))
            });
        moves.then_some(values)
    }

    /// The analyses a row of the run set moves, with every analysis they are
    /// bound to: those that read one of them or that one of them reads.
    #[must_use]
    pub fn analyses(&self, run_set: &RunSetState) -> HashSet<AnalysisInstanceId> {
        let moving = run_set
            .dimensions
            .iter()
            .filter_map(Self::name_set_by)
            .collect::<Vec<_>>();
        let mut moved = self
            .reached
            .iter()
            .filter(|(_, reached)| {
                moving
                    .iter()
                    .any(|names| names.iter().any(|name| reached.contains(name)))
            })
            .map(|(analysis, _)| *analysis)
            .collect::<HashSet<_>>();
        loop {
            let before = moved.len();
            for instance in self.plan.instances().iter().filter(|held| held.enabled()) {
                let transient = instance
                    .draft()
                    .small_signal_at()
                    .and_then(|at| at.transient_times())
                    .and_then(|(transient, _)| transient);
                let bound = instance
                    .dependencies()
                    .iter()
                    .map(|dependency| dependency.target())
                    .chain(transient)
                    .collect::<Vec<_>>();
                if moved.contains(&instance.id()) {
                    moved.extend(bound);
                } else if bound.iter().any(|other| moved.contains(other)) {
                    moved.insert(instance.id());
                }
            }
            if moved.len() == before {
                return moved;
            }
        }
    }

    /// What `point` gives the analyses' fields.
    #[must_use]
    pub fn given(&self, point: &RunSetPoint<'_>) -> Given {
        self.given_by(point.coordinates.iter().copied())
    }

    fn given_by<'v>(
        &self,
        coordinates: impl IntoIterator<Item = (&'v RunSetDimension, &'v RunSetValue)>,
    ) -> Given {
        let mut given = Given {
            variables: Vec::new(),
            celsius: self.celsius,
        };
        for (row, value) in coordinates {
            let Some(value) = value.canonical.filter(|_| self.moves_a_field(row)) else {
                continue;
            };
            match (row.kind(), row.target.variable()) {
                (RunSetDimensionKind::Temperature, _) => given.celsius = value,
                (RunSetDimensionKind::Parameter, Some(name)) => {
                    given.variables.push((name.to_owned(), value));
                }
                _ => {}
            }
        }
        given
    }

    /// The row of `run_set` that moves a field, where only one does.
    #[must_use]
    pub fn only_row<'s>(&self, run_set: &'s RunSetState) -> Option<&'s RunSetDimension> {
        let mut rows = run_set
            .dimensions
            .iter()
            .filter(|row| row.enabled && self.moves_a_field(row));
        rows.next().filter(|_| rows.next().is_none())
    }

    /// What `point` gives the fields of the analyses, in words: `n = 0` for a
    /// variable, `125 °C` for its temperature.
    #[must_use]
    pub fn words(&self, point: &RunSetPoint<'_>) -> String {
        let given = point
            .coordinates
            .iter()
            .filter(|(row, _)| self.moves_a_field(row))
            .map(|(row, value)| match (row.target.variable(), row.unit()) {
                (Some(name), _) => format!("{name} = {}", value.lexical),
                (None, Some(unit)) if !value.lexical.ends_with(unit) => {
                    format!("{} {unit}", value.lexical)
                }
                (None, _) => value.lexical.clone(),
            })
            .collect::<Vec<_>>();
        if given.is_empty() {
            point.label()
        } else {
            given.join(", ")
        }
    }

    /// The test's plan with its analyses' fields worked out for `given`.
    #[must_use]
    pub fn plan_at(&self, given: &Given) -> crate::test_values::WorkedOutPlan {
        TestValues::of(&self.variables.with_values(&given.variables))
            .with_cards(self.cards)
            .work_out_plan(self.plan, given.celsius)
            .unwrap_or_else(|| crate::test_values::WorkedOutPlan {
                plan: self.plan.clone(),
                unreadable: Vec::new(),
            })
    }

    /// What a few points at the ends of the moving rows give, and the test's
    /// own values last, each once: among them is the one where an analysis
    /// has the most to compute, wherever its fields rise or fall with each
    /// variable they read.
    ///
    /// The rows are taken analysis by analysis, each with the rows it reads
    /// and every other at the test's own value. Up to [`CROSSED_ROWS`] rows
    /// are crossed, the least of one with the most of another. Of more rows,
    /// each goes to its ends alone, and all of them to their least and to
    /// their most together, so that the number of points rises with the
    /// number of rows and not with its power. An analysis that computes most
    /// where several of so many rows are at their least and others at their
    /// most may then compute more at a point of the run than at any of these.
    #[must_use]
    pub fn ends(&self, run_set: &RunSetState) -> Vec<Given> {
        let rows = run_set
            .dimensions
            .iter()
            .filter(|row| self.moves_a_field(row))
            .filter_map(|row| Some((row, Self::ends_of(row, run_set)?)))
            .collect::<Vec<_>>();
        let end = |at: usize, most: bool| {
            let (row, ends) = &rows[at];
            (*row, if most { ends.1 } else { ends.0 })
        };
        let own = Given {
            variables: Vec::new(),
            celsius: self.celsius,
        };
        let mut told = HashSet::from([own.key()]);
        let mut ends = Vec::new();
        let mut take = |given: Given| {
            if told.insert(given.key()) {
                ends.push(given);
            }
        };
        for read in self.rows_read_together(&rows) {
            if read.len() <= CROSSED_ROWS {
                for sides in 0..1_u32 << read.len() {
                    let corner = read.iter().enumerate();
                    take(self.given_by(corner.map(|(bit, at)| end(*at, sides >> bit & 1 == 1))));
                }
            } else {
                for most in [false, true] {
                    take(self.given_by(read.iter().map(|at| end(*at, most))));
                    for at in &read {
                        take(self.given_by([end(*at, most)]));
                    }
                }
            }
        }
        ends.push(own);
        ends
    }

    /// The least and the most `row` gives at a point of `run_set`.
    fn ends_of<'s>(
        row: &'s RunSetDimension,
        run_set: &'s RunSetState,
    ) -> Option<(&'s RunSetValue, &'s RunSetValue)> {
        let number = |value: &&RunSetValue| value.canonical.unwrap_or_default();
        let values = || {
            row.values()
                .iter()
                .filter(|_| row.enabled)
                .chain(
                    run_set
                        .enabled_corners()
                        .filter_map(|corner| corner.value_for(&row.id)),
                )
                .filter(|value| value.canonical.is_some())
        };
        Some((
            values().min_by(|a, b| number(a).total_cmp(&number(b)))?,
            values().max_by(|a, b| number(a).total_cmp(&number(b)))?,
        ))
    }

    /// The places in `rows` of those each analysis reads, once for each such
    /// set. A set within another that is crossed whole adds nothing to it.
    fn rows_read_together<T>(&self, rows: &[(&RunSetDimension, T)]) -> Vec<Vec<usize>> {
        let mut together = self
            .reached
            .values()
            .map(|reached| {
                rows.iter()
                    .enumerate()
                    .filter(|(_, (row, _))| {
                        Self::name_set_by(row)
                            .is_some_and(|names| names.iter().any(|name| reached.contains(name)))
                    })
                    .map(|(at, _)| at)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        together.sort_unstable();
        together.dedup();
        let crossed = together
            .iter()
            .filter(|read| read.len() <= CROSSED_ROWS)
            .cloned()
            .collect::<Vec<_>>();
        together.retain(|read| {
            !read.is_empty()
                && !crossed.iter().any(|other| {
                    other.len() > read.len() && read.iter().all(|at| other.contains(at))
                })
        });
        together
    }

    /// Whether what `row` sets is read by a field of an enabled analysis.
    fn moves_a_field(&self, row: &RunSetDimension) -> bool {
        Self::name_set_by(row).is_some_and(|names| {
            self.reached
                .values()
                .any(|reached| names.iter().any(|name| reached.contains(name)))
        })
    }

    /// The names, in capitals, whose values `row` sets, where it sets any an
    /// analysis's field can read.
    fn name_set_by(row: &RunSetDimension) -> Option<Vec<String>> {
        match row.kind() {
            RunSetDimensionKind::Temperature => Some(TEMPERATURE_NAMES.map(str::to_owned).into()),
            RunSetDimensionKind::Parameter => row
                .target
                .variable()
                .map(|name| vec![name.to_ascii_uppercase()]),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
