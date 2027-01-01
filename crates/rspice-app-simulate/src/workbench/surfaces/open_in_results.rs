//! Opening Results on one value a run holds, from the pages that list a run's
//! values by point: what there is to open, or why nothing can be, and the way
//! there.
//!
//! A point that is an analysis of its own opens whole, its curves alone on the
//! plot it shares with the run's other points. A point of a sweep or a corner
//! table that one analysis holds opens on the sheet that draws it, with the
//! point marked, and a Monte Carlo trial on its distribution, selected.

use rspice_results::family_metadata::AnalysisResultFamilyMetadata;
use rspice_results::sweep_table::{member_row, sweep_table};
use rspice_results::verification::Evidence;

use crate::state::SimulationRun;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{ShowFamilyValue, ShowPointAlone};
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::Workspace;

/// Why an analysis a page names cannot be opened.
const GONE: &str = "The analysis is no longer in this run.";

/// What Results opens on: an analysis of the run shown, and the value of its
/// family to draw, where it holds one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) analysis: usize,
    pub(crate) value: Option<ShowFamilyValue>,
}

impl Target {
    /// The analysis whole.
    pub(crate) const fn whole(analysis: usize) -> Self {
        Self {
            analysis,
            value: None,
        }
    }
}

/// What opens for `measurement` at the point `evidence` names, or why nothing
/// of it can be shown.
pub(crate) fn target(
    run: &SimulationRun,
    evidence: Evidence,
    measurement: &str,
) -> Result<Target, &'static str> {
    let analysis = run.analyses.get(evidence.analysis).ok_or(GONE)?;
    let whole = Target::whole(evidence.analysis);
    let Some((position, metadata)) = evidence.sample.zip(analysis.family_metadata.as_ref()) else {
        return Ok(whole);
    };
    // One member is the analysis: there is nothing to tell it from.
    if metadata.member_measurements().len() < 2 {
        return Ok(whole);
    }
    let (output, row) = match metadata {
        AnalysisResultFamilyMetadata::MonteCarlo { .. } => (measurement.to_owned(), position),
        AnalysisResultFamilyMetadata::Parametric { .. }
        | AnalysisResultFamilyMetadata::Corner { .. } => {
            let table = sweep_table(&run.analyses, evidence.analysis)
                .ok_or("Results has no plot of the points of this analysis.")?;
            let output = table
                .output(measurement)
                .ok_or("The run did not keep this value for every point.")?;
            let row = member_row(metadata, position)
                .ok_or("The run did not keep the point this value was read at.")?;
            (output.name.clone(), row)
        }
        _ => return Ok(whole),
    };
    Ok(Target {
        value: Some(ShowFamilyValue {
            output: Some(output),
            row: Some(row),
        }),
        ..whole
    })
}

/// Open Results on `target`: the run in front, whatever document was, on the
/// analysis, and once Results has the run, its value drawn, or its own curves
/// alone where the plot draws it among the run's other points.
pub(crate) fn open(cx: &mut Cx<'_, SimulateFeature>, target: Target) -> Result<(), &'static str> {
    if !cx.model.simulation.select_analysis(target.analysis) {
        return Err(GONE);
    }
    cx.wb.activate(Workspace::Results);
    cx.execute(ids::OPEN_RUN_IN_RESULTS);
    match target.value {
        Some(value) => cx.wb.outbox.push(value),
        None => cx.wb.outbox.push(ShowPointAlone),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
