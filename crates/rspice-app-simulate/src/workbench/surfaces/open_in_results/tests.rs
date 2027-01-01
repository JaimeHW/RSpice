//! What opens for a value of a run, over runs seeded through the real store.

use super::*;
use crate::state::{AnalysisResult, AnalysisType};
use crate::workbench::framework::feature::Execute;
use crate::workbench::simulate::test_host::SimulateTestHost;
use crate::workbench::surfaces::verify::raster::{seed_corner, seed_run_set};
use rspice_results::family_metadata::AnalysisResultFamilyMetadata as Family;

fn value(output: &str, row: usize) -> Option<ShowFamilyValue> {
    Some(ShowFamilyValue {
        output: Some(output.to_owned()),
        row: Some(row),
    })
}

/// A corner table's value opens on the table's row of its corner. A value the
/// table does not list, and a corner that has no row, are refused with why.
#[test]
fn a_corner_tables_value_opens_on_its_row() {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    let run = harness.model.simulation.active_run().expect("run");
    let at = |sample| Evidence {
        analysis: 0,
        sample: Some(sample),
    };
    assert_eq!(
        target(run, at(5), "GAIN"),
        Ok(Target {
            analysis: 0,
            value: value("gain", 5),
        }),
        "the value goes by the name the table gives it"
    );
    assert_eq!(
        target(run, at(5), "slew"),
        Err("The run did not keep this value for every point.")
    );
    assert_eq!(
        target(run, at(40), "gain"),
        Err("The run did not keep the point this value was read at.")
    );
    assert_eq!(
        target(
            run,
            Evidence {
                analysis: 0,
                sample: None
            },
            "gain"
        ),
        Ok(Target::whole(0)),
        "a value of the whole analysis opens the analysis"
    );
}

/// A table whose points no sheet can tell apart refuses, rather than opening
/// on all of them.
#[test]
fn points_no_sheet_draws_are_refused() {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    let run = harness.model.simulation.active_run().expect("run");
    let mut analysis = AnalysisResult::clone(&run.analyses[0]);
    if let Some(Family::Corner {
        x_values,
        temperatures_c,
        corner_labels,
        ..
    }) = &mut analysis.family_metadata
    {
        x_values.fill(0.0);
        temperatures_c.fill(27.0);
        corner_labels.fill("TT".to_owned());
    }
    assert_eq!(analysis.analysis_type, AnalysisType::Corner);
    let mut alike = SimulationRun::new(1);
    alike.add_analysis(analysis);
    assert_eq!(
        target(
            &alike,
            Evidence {
                analysis: 0,
                sample: Some(1)
            },
            "gain"
        ),
        Err("Results has no plot of the points of this analysis.")
    );
}

/// Opening selects the analysis, brings its run in front of any document in
/// Results and leaves the value for Results to draw once it has, or, for a
/// point that is an analysis of its own, asks for its curves alone. An
/// analysis that has gone leaves the reader where they are.
#[test]
fn opening_brings_the_run_forward_and_then_asks_for_the_value() {
    let mut harness = SimulateTestHost::harness();
    seed_run_set(&mut harness.model, &["TT"], &[1.8], &[27.0, 125.0]);
    harness.wb.activate(Workspace::Verify);
    assert_eq!(open(&mut harness.cx(), Target::whole(9)), Err(GONE));
    assert_eq!(harness.wb.workspace, Workspace::Verify);
    assert!(harness.wb.outbox.take::<Execute>().is_none());
    assert!(harness.wb.outbox.take::<ShowPointAlone>().is_none());

    assert_eq!(open(&mut harness.cx(), Target::whole(1)), Ok(()));
    assert!(harness.wb.outbox.take::<Execute>().is_some());
    assert_eq!(
        harness.wb.outbox.take::<ShowPointAlone>(),
        Some(ShowPointAlone)
    );
    harness.wb.activate(Workspace::Verify);

    let asked = Target {
        analysis: 1,
        value: value("gain", 1),
    };
    assert_eq!(open(&mut harness.cx(), asked), Ok(()));
    assert_eq!(harness.model.simulation.view.active_analysis_idx, Some(1));
    assert_eq!(harness.wb.workspace, Workspace::Results);
    assert_eq!(
        harness.wb.outbox.take::<Execute>().map(|execute| execute.0),
        Some(ids::OPEN_RUN_IN_RESULTS)
    );
    assert_eq!(
        harness.wb.outbox.take::<ShowFamilyValue>(),
        value("gain", 1)
    );
    assert!(harness.wb.outbox.take::<ShowPointAlone>().is_none());
}
