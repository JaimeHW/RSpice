//! The loop gain around a harmonic-balance steady state on the Analyses page:
//! the catalogue adds it with the harmonic balance it is measured around, its
//! band is typed and left as every field's is, and text that does not read is
//! refused before anything runs.

use egui::{Key, Modifiers};
use rspice_app_simulate::workbench::surfaces::simulate::lifecycle::insert_analysis_instance;
use rspice_app_state::product::AnalysisInstanceId;
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};

use super::commit_rule::{analyses_page, anything_ran, field_and_focus, type_into};
use crate::feature_tests::replay::Replay;
use crate::workbench::RSpiceApp;

/// The fixture's Analyses page with the loop gain added the way the
/// catalogue adds it, its form open.
fn loop_gain_page() -> (Replay, AnalysisInstanceId) {
    let mut replay = analyses_page();
    let app = &mut replay.app;
    let id = insert_analysis_instance(
        &mut crate::workbench::features::cx(app),
        AnalysisKind::Hbstb,
    )
    .expect("the catalogue adds the loop gain");
    app.after_contribution();
    replay.frames(Vec::new());
    (replay, id)
}

/// The loop gain's stop frequency as the plan holds it.
fn planned_stop(app: &RSpiceApp, id: AnalysisInstanceId) -> String {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves");
    match plan.instance(id).map(|instance| instance.draft()) {
        Some(AnalysisDraft::Hbstb(setup)) => setup.stop_freq.clone(),
        other => panic!("the plan holds the loop gain: {other:?}"),
    }
}

/// The catalogue adds the loop gain bound to a harmonic balance of its own,
/// added before it, and opens its form.
#[test]
fn the_catalogue_adds_the_loop_gain_with_the_harmonic_balance_it_reads() {
    let (replay, id) = loop_gain_page();
    let plan = replay
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves");
    let instance = plan.instance(id).expect("the plan holds the loop gain");
    assert_eq!(instance.kind(), AnalysisKind::Hbstb);
    let [dependency] = instance.dependencies() else {
        panic!("one prerequisite: {:?}", instance.dependencies());
    };
    assert_eq!(dependency.prerequisite(), AnalysisKind::HarmonicBalance);
    let position = |id| {
        plan.instances()
            .iter()
            .position(|instance| instance.id() == id)
    };
    assert_eq!(
        plan.instance(dependency.target())
            .map(|carrier| carrier.kind()),
        Some(AnalysisKind::HarmonicBalance),
        "the loop gain reads a harmonic balance"
    );
    assert!(
        position(dependency.target()) < position(id),
        "the harmonic balance runs first"
    );
    assert!(
        plan.validation_issues().is_empty(),
        "{:?}",
        plan.validation_issues()
    );
    assert_eq!(replay.app.state.simulate.active_analysis_instance, Some(id));
}

/// The band's stop holds what is typed while it has the keyboard, and the
/// plan takes it when the field lets go.
#[test]
fn the_loop_gains_stop_commits_when_the_field_lets_go() {
    let (mut replay, id) = loop_gain_page();
    let before = planned_stop(&replay.app, id);
    assert_ne!(before, "10Meg", "the test types a new value");

    type_into(&mut replay, "Stop", "10Meg");
    assert_eq!(
        planned_stop(&replay.app, id),
        before,
        "typing commits nothing"
    );

    replay.key(Key::Tab, Modifiers::NONE);
    assert_eq!(planned_stop(&replay.app, id), "10Meg");
}

/// A frequency typed with its unit is the frequency of the plan, to its last
/// digit. `100M` is refused at its field with both ways to write it, and the
/// next field is not committed over it.
#[test]
fn a_typed_frequency_is_the_planned_one_and_a_bare_mega_is_refused() {
    let (mut replay, id) = loop_gain_page();
    type_into(&mut replay, "Stop", "1575.42 MHz");
    replay.key(Key::Tab, Modifiers::NONE);
    replay.frames(Vec::new());
    assert_eq!(planned_stop(&replay.app, id), "1.57542G");

    type_into(&mut replay, "Stop", "100M");
    replay.key(Key::Tab, Modifiers::NONE);
    replay.frames(Vec::new());
    assert_eq!(planned_stop(&replay.app, id), "1.57542G");
    let (field, _) = field_and_focus(&mut replay, "Stop");
    assert_eq!(field.value, "100M");
    assert!(
        field.description.contains("write 100 MHz or 0.1 Hz"),
        "{:?}",
        field.description
    );

    type_into(&mut replay, "Stop", "100Meg");
    replay.key(Key::Tab, Modifiers::NONE);
    replay.frames(Vec::new());
    assert_eq!(planned_stop(&replay.app, id), "100Meg");
}

/// `10q` names no suffix, so Run commits nothing and starts nothing: the
/// field keeps the text, states why it does not read and has the keyboard
/// back.
#[test]
fn run_with_a_stop_that_does_not_read_starts_nothing_and_keeps_the_text() {
    let (mut replay, id) = loop_gain_page();
    let before = planned_stop(&replay.app, id);
    type_into(&mut replay, "Stop", "10q");

    replay.key(Key::F5, Modifiers::NONE);

    assert!(!anything_ran(&replay.app), "nothing starts");
    assert_eq!(planned_stop(&replay.app, id), before, "nothing commits");
    let (field, focus) = field_and_focus(&mut replay, "Stop");
    assert_eq!(field.value, "10q", "the field keeps the text");
    assert!(
        field.description.starts_with("Stop:") && field.description.contains('q'),
        "the field states why: {:?}",
        field.description
    );
    assert_eq!(focus.as_deref(), Some("Stop"), "the field has the keyboard");
}
