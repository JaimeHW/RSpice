//! Where a row of the point table opens in Results: the analysis of the run
//! shown that was solved at the point, or the row of the sweep or corner table
//! one of its analyses holds.

use rspice_results::family_metadata::AnalysisResultFamilyMetadata;
use rspice_results::family_projection::FamilyManifest;
use rspice_results::provenance::{AnalysisResultPvtPoint, AnalysisResultSweptAxis};
use rspice_results::sweep_table::has_sweep_table;
use rspice_simulation_contract::options::parse_si_value;
use rspice_simulation_contract::run_set::{self, RunSetDimensionKind, RunSetPoint, RunSetState};
use rspice_vocabulary::product::ModelSections;

use crate::state::{AnalysisResult, SimulationRun};
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::ShowFamilyValue;
use crate::workbench::surfaces::open_in_results::Target;

/// What the point `key` of the open test opens in Results, or why it cannot be
/// opened.
pub(crate) fn point_target(model: &Model, key: &str) -> Result<Target, &'static str> {
    let Some(run) = super::super::output_evidence::selected_plan_dataset(model) else {
        return Err(if model.simulation.active_run().is_some() {
            "The run shown is not a run of this test."
        } else {
            "The test has not been run."
        });
    };
    let run_set = &model.sim_setup.run_set;
    let point = run_set::compose(run_set)
        .and_then(|points| points.into_iter().find(|point| point.point_key() == key))
        .ok_or("The test no longer has this point.")?;
    let shown = model.simulation.view.active_analysis_idx;
    own_analysis(run, run_set, &point, shown)
        .map(Target::whole)
        .or_else(|| family_row(run, &point, shown))
        .ok_or("The run shown did not solve this point.")
}

/// The analysis of `run` solved at `point`: the one of the kind the reader is
/// on where there is one, else the first that succeeded, else the first.
fn own_analysis(
    run: &SimulationRun,
    run_set: &RunSetState,
    point: &RunSetPoint<'_>,
    shown: Option<usize>,
) -> Option<usize> {
    let conditions = Conditions::of(run_set, point)?;
    let authored = |index: usize| {
        let provenance = run.analyses.get(index)?.provenance()?;
        Some(provenance.authored_source_instance_id())
    };
    let solved: Vec<usize> = (0..run.analyses.len())
        .filter(|index| {
            run.analyses[*index]
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .is_some_and(|solved| conditions.are_of(solved))
        })
        .collect();
    let on = shown.and_then(authored);
    solved
        .iter()
        .find(|index| on.is_some() && authored(**index) == on)
        .or_else(|| solved.iter().find(|index| run.analyses[**index].success))
        .or_else(|| solved.first())
        .copied()
}

/// The conditions a point of the run set is solved at, as a run records them.
struct Conditions {
    /// The point's name, where a corner or a Monte Carlo trial makes it.
    corner: Option<String>,
    /// The trial the point draws, by its number and the seed.
    trial: Option<(u64, u64)>,
    sections: ModelSections,
    supply_voltage: Option<f64>,
    /// `None` where the point is at the temperature the test sets.
    temperature_celsius: Option<f64>,
    swept: Vec<(AnalysisResultSweptAxis, String, f64)>,
}

impl Conditions {
    fn of(run_set: &RunSetState, point: &RunSetPoint<'_>) -> Option<Self> {
        let parts = run_set::part_sweeps(run_set);
        let mut conditions = Self {
            corner: (point.corner.is_some() || point.trial.is_some()).then(|| point.label()),
            trial: point.trial.map(|trial| (trial, run_set.monte_carlo.seed)),
            sections: ModelSections::chosen(),
            supply_voltage: None,
            temperature_celsius: None,
            swept: Vec::new(),
        };
        for (dimension, value) in &point.coordinates {
            let target = &dimension.target;
            let (axis, name) = match dimension.kind() {
                // The run records nothing of a file it reads as the test
                // chooses.
                RunSetDimensionKind::ModelSection if value.follows_test() => continue,
                RunSetDimensionKind::ModelSection => {
                    conditions.sections = conditions
                        .sections
                        .with(target.model_file()?, &value.sections);
                    continue;
                }
                RunSetDimensionKind::Supply => {
                    conditions.supply_voltage = Some(value.canonical?);
                    continue;
                }
                RunSetDimensionKind::Temperature => {
                    conditions.temperature_celsius = Some(value.canonical?);
                    continue;
                }
                RunSetDimensionKind::Parameter => (
                    AnalysisResultSweptAxis::Parameter,
                    target.variable()?.to_owned(),
                ),
                RunSetDimensionKind::Source => {
                    (AnalysisResultSweptAxis::Source, target.source()?.to_owned())
                }
                RunSetDimensionKind::InstanceParameter => (
                    AnalysisResultSweptAxis::Parameter,
                    parts
                        .iter()
                        .find(|part| part.dimension_id == dimension.id)?
                        .shown(),
                ),
            };
            conditions.swept.push((axis, name, value.canonical?));
        }
        Some(conditions)
    }

    /// Whether `solved` is a point at these conditions.
    fn are_of(&self, solved: &AnalysisResultPvtPoint) -> bool {
        let by_file = solved.sections_by_file();
        let sections = if by_file.is_chosen() {
            solved.sections() == self.sections.words()
        } else {
            *by_file == self.sections
        };
        sections
            && solved.corner() == self.corner.as_deref()
            && solved.trial().map(|trial| (trial.number, trial.seed)) == self.trial
            && solved.supply_voltage() == self.supply_voltage
            && self
                .temperature_celsius
                .is_none_or(|celsius| solved.temperature_celsius() == celsius)
            && solved.swept_values().len() == self.swept.len()
            && self.swept.iter().all(|(axis, name, value)| {
                solved.swept_values().iter().any(|solved| {
                    solved.axis == *axis
                        && solved.name.eq_ignore_ascii_case(name)
                        && reads_as(&solved.value, *value)
                })
            })
    }
}

/// Whether the text a run was given for a swept value is `value`. A value
/// typed with a unit reaches the run in SI form, to its printed digits.
fn reads_as(text: &str, value: f64) -> bool {
    parse_si_value(text).is_ok_and(|read| (read - value).abs() <= value.abs() * 1e-9)
}

/// The row of `point` in the sweep or the corner table one analysis of `run`
/// holds, the analysis the reader is on first. Every coordinate of the point
/// has to be one the family states, and one row alone be at all of them.
fn family_row(
    run: &SimulationRun,
    point: &RunSetPoint<'_>,
    shown: Option<usize>,
) -> Option<Target> {
    let others = (0..run.analyses.len()).filter(|index| Some(*index) != shown);
    shown.into_iter().chain(others).find_map(|index| {
        let row = row_at(run.analyses.get(index)?, point)?;
        has_sweep_table(&run.analyses, index).then_some(Target {
            analysis: index,
            value: Some(ShowFamilyValue {
                output: None,
                row: Some(row),
            }),
        })
    })
}

fn row_at(analysis: &AnalysisResult, point: &RunSetPoint<'_>) -> Option<usize> {
    let metadata = analysis.family_metadata.as_ref().filter(|metadata| {
        matches!(
            metadata,
            AnalysisResultFamilyMetadata::Parametric { .. }
                | AnalysisResultFamilyMetadata::Corner { .. }
        )
    })?;
    let manifest = FamilyManifest::from_metadata(analysis.analysis_type, Some(metadata)).ok()??;
    let clauses = point
        .coordinates
        .iter()
        .map(|(dimension, value)| {
            let stated = manifest
                .dimension(&dimension.id)
                .or_else(|| manifest.dimension(&dimension.name))?;
            Some(format!("{} = {}", stated.id, value.lexical))
        })
        .collect::<Option<Vec<_>>>()?;
    if clauses.is_empty() {
        return None;
    }
    match manifest
        .matching_source_indices(&clauses.join(" \u{b7} "))
        .ok()?[..]
    {
        [row] => Some(row),
        _ => None,
    }
}
