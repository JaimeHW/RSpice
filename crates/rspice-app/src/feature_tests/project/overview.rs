//! The project Overview through the whole application: what each fact of
//! the band states, what the outputs table holds, and what each linked
//! value and row raises, run as the dispatcher runs them.

use rspice_design::drc::{DrcLocation, DrcResult, DrcSeverity, DrcViolation, DrcViolationType};

use super::surface::populated_project_app;
use crate::workbench::examples::hierarchy_reference;
use crate::workbench::{RSpiceApp, features};
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_project::workbench::surfaces::project::overview::{
    Action, Outputs, OverviewIntent, OverviewSnapshot, SummaryFact, Tone,
};
use rspice_app_simulate::workbench::surfaces::verify::raster::{
    seed_corner, seed_monte_carlo, seed_run_set,
};
use rspice_app_state::state::CellViewRef;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::{CommandAvailability, ids};
use rspice_app_workbench::workbench::state::workbench_session::ConsolePage;

/// The Overview, as the page takes it in the context the shell lends it,
/// with the dispatcher's answers for the commands it offers.
fn snapshot_of(app: &mut RSpiceApp) -> OverviewSnapshot {
    OverviewSnapshot::capture(
        &egui::Context::default(),
        &features::cx_with_foreign_answers(app, |_| true),
    )
}

/// `action` taken as its linked value, row or button takes it: raised in
/// the project feature's context and carried out as the shell does once
/// the page returns.
fn take(app: &mut RSpiceApp, action: &Action) {
    assert!(action.enabled, "{action:?}");
    action.intent.clone().raise(&mut features::cx(app));
    app.after_contribution();
}

/// The band's fact under `label`.
fn fact(snapshot: &OverviewSnapshot, label: &str) -> SummaryFact {
    snapshot
        .fact(label)
        .unwrap_or_else(|| {
            let facts = snapshot.facts().collect::<Vec<_>>();
            panic!("the band states {label}: {facts:?}")
        })
        .clone()
}

/// A project whose top schematic is the cell view on screen.
fn schematic_project() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let project = &app.state.model.workspace.content.project;
    let root = CellViewRef::new(
        &project.root_library,
        &project.top_cell,
        rspice_app_state::state::workspace::DEFAULT_SCHEMATIC_VIEW,
    );
    app.state.model.workspace.content.active_view = root;
    app
}

/// `app` with its root checked, finding one of each `severities`.
fn checked(mut app: RSpiceApp, severities: &[(DrcSeverity, DrcViolationType)]) -> RSpiceApp {
    let mut result = DrcResult::new();
    for (index, (severity, kind)) in severities.iter().enumerate() {
        result.add_violation(DrcViolation {
            severity: *severity,
            ..DrcViolation::new(index + 1, *kind, "a finding", DrcLocation::Global)
        });
    }
    result.completed = true;
    app.state
        .publish_active_design_check_result(result)
        .expect("publish project-root design-check receipt");
    app
}

/// A deck-driven project's band states its deck, and the deck's value
/// opens it in Netlist.
#[test]
fn a_deck_driven_project_opens_its_deck() {
    let mut app = RSpiceApp::test_instance();
    assert!(
        app.state
            .open_test_deck("V1 out 0 1\n.op\n.end\n".to_owned(), None, "front_end.sp")
    );
    app.state.workbench.workspace = Workspace::Project;
    let deck = fact(&snapshot_of(&mut app), "Source deck");
    let link = deck.link.expect("the deck's value opens it");
    assert_eq!(link.label, "Open deck");

    take(&mut app, &link);

    assert_eq!(app.state.workbench.workspace, Workspace::Netlist);
}

/// The design's parts are counted through every instance of its
/// hierarchy, in the Hierarchy fact after its levels and cells.
#[test]
fn the_band_counts_the_parts_every_instance_places() {
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    let snapshot = snapshot_of(&mut app);
    // The top's source drives two amplifiers and two filters, a user's and
    // a vendor's, each a resistor and a capacitor.
    assert_eq!(
        fact(&snapshot, "Hierarchy").value,
        "2 levels \u{b7} 4 cells \u{b7} 9 parts"
    );
    assert_eq!(snapshot.fact("Devices"), None);
}

/// The outputs table's head counts the verdicts: how many
/// specifications, then how many fail and how many are near their limit.
#[test]
fn the_outputs_head_counts_the_verdicts() {
    let mut app = RSpiceApp::test_instance();
    seed_corner(&mut app.state.model);
    let tally = snapshot_of(&mut app)
        .outputs
        .tally()
        .expect("the corner run is judged");
    assert_eq!(tally, "4 \u{b7} 1 fail \u{b7} 2 near");

    app.state.project.project_page = ProjectPage::Overview;
    let text = super::surface::painted_project_page(egui::vec2(1600.0, 900.0), |ui| {
        super::surface::show(ui, &mut app);
    });
    assert!(
        text.lines()
            .any(|line| line.starts_with("Output") && line.ends_with(&tally)),
        "the head counts {tally:?}:\n{text}"
    );
}

/// The latest run's value opens Results on it.
#[test]
fn the_latest_run_opens_the_newest_run() {
    let mut app = populated_project_app();
    let latest = fact(&snapshot_of(&mut app), "Latest run");
    let link = latest.link.expect("a run with results links them");
    assert_eq!(link.label, "Open in Results");

    take(&mut app, &link);

    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert_eq!(app.state.model.simulation.active_run_index(), Some(0));
}

/// A run that kept no results has none to open: its value is plain text.
#[test]
fn a_run_that_kept_no_results_offers_none_to_open() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.simulation.start_run();
    let latest = fact(&snapshot_of(&mut app), "Latest run");
    assert_eq!(latest.link, None, "{latest:?}");
}

/// The analyses the newest run ran are stated in one fact, in the order
/// the run ran them, joined as every fact of the band joins its parts.
#[test]
fn the_band_states_the_analyses_the_newest_run_ran() {
    let mut app = populated_project_app();
    let analyses = fact(&snapshot_of(&mut app), "Analyses").value;
    let tran = analyses.find("Transient").expect("the transient is stated");
    let ac = analyses
        .find("AC analysis")
        .expect("the AC sweep is stated");
    assert!(tran < ac, "{analyses}");
    assert!(analyses[..ac].ends_with(" \u{b7} "), "{analyses}");
    assert!(!analyses.contains(';'), "{analyses}");
}

/// Before any run the band states what a Run of the test would analyse:
/// for a plan nobody has edited, what Run picks from the design's sources,
/// which is what the Generated netlist writes, not the plan's untouched
/// default.
#[test]
fn before_any_run_the_band_states_what_run_would_analyse() {
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    let analyses = fact(&snapshot_of(&mut app), "Analyses").value;
    assert_eq!(analyses, "Operating point");
}

/// A project with several decks names them all, in the Netlists list's
/// order, and its value opens the Netlist page that lists them.
#[test]
fn several_decks_are_named_together() {
    let folder =
        rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir("overview-decks");
    std::fs::create_dir_all(&folder).expect("the folder");
    let deck = "V1 out 0 1\nR1 out 0 1k\n.op\n.end\n";
    for name in ["first.cir", "second.cir"] {
        std::fs::write(folder.join(name), deck).expect("the deck");
    }
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    assert!(app.state.open_deck_at(&folder.join("first.cir"), false));
    assert!(app.state.open_deck_at(&folder.join("second.cir"), false));
    let snapshot = snapshot_of(&mut app);
    assert_eq!(snapshot.fact("Source deck"), None);
    let decks = fact(&snapshot, "Source decks");
    assert_eq!(decks.value, "first.cir \u{b7} second.cir");
    let link = decks.link.expect("the value opens the decks");
    assert_eq!(link.label, "Open in Netlist");
    let _ = std::fs::remove_dir_all(&folder);
}

/// Before any run the table offers the plan's Run, as the dispatcher
/// answers it for Simulate's.
#[test]
fn the_run_offered_before_any_run_is_the_plans_run() {
    let mut app = schematic_project();
    let Outputs::NoRun(_, run) = snapshot_of(&mut app).outputs else {
        panic!("no run yet: the table offers one");
    };
    assert_eq!(run.intent, OverviewIntent::Command(ids::RUN_SIMULATION));
    assert_eq!(
        run.enabled,
        app.command_availability(ids::RUN_SIMULATION) == CommandAvailability::Available
    );
}

/// A corner run judged against the plan's limits states each
/// specification's spread across the corners, the corner its worst value
/// was at, its limit, margin and verdict, as Verify's sheet states them; its
/// row opens Verify on that specification.
#[test]
fn a_failing_specification_states_its_spread_limit_margin_and_verdict() {
    let mut app = RSpiceApp::test_instance();
    seed_corner(&mut app.state.model);
    let outputs = snapshot_of(&mut app).outputs;
    let Outputs::Judged { spread, rows } = &outputs else {
        panic!("the corner run is judged: {outputs:?}");
    };
    assert_eq!(*spread, Some("Worst corner"));
    let gain = rows
        .iter()
        .find(|row| row.output == "gain")
        .unwrap_or_else(|| panic!("gain is a specification: {rows:?}"));
    // The corners gave gain from 39.4 dB to 44.2 dB; the worst corner is
    // the one Verify's sheet names.
    assert_eq!(gain.min.as_deref(), Some("39.4 dB"));
    assert_eq!(gain.max.as_deref(), Some("44.2 dB"));
    let sheet = app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the corner run is judged");
    let worst = sheet
        .rows
        .iter()
        .find(|row| row.name == "gain")
        .and_then(|row| row.worst.as_ref())
        .expect("gain has a worst value");
    assert_eq!(gain.worst_at, sheet.worst_at(worst));
    assert!(gain.worst_at.is_some(), "{gain:?}");
    assert!(
        gain.limit
            .as_deref()
            .is_some_and(|limit| limit.contains("40"))
    );
    assert!(
        gain.margin
            .as_deref()
            .is_some_and(|margin| margin.contains("0.6"))
    );
    assert_eq!(gain.verdict, Some(("Fail", Tone::Error)));

    take(&mut app, &gain.action);

    assert_eq!(app.state.workbench.workspace, Workspace::Verify);
    assert_eq!(
        app.state.simulate.selected_specification.as_deref(),
        Some("gain")
    );
}

/// A run of one point is read by its one value: there is no spread.
#[test]
fn a_run_of_one_point_states_its_one_value() {
    let mut app = RSpiceApp::test_instance();
    seed_run_set(&mut app.state.model, &["TT"], &[1.8], &[27.0]);
    let outputs = snapshot_of(&mut app).outputs;
    let Outputs::Judged { spread, rows } = &outputs else {
        panic!("the run is judged: {outputs:?}");
    };
    assert_eq!(*spread, None);
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| row.value.is_some()), "{rows:?}");
}

/// A Monte Carlo run is read by its spread across its trials, and the
/// trial its worst value came from.
#[test]
fn a_monte_carlo_run_states_its_spread_across_trials() {
    let mut app = RSpiceApp::test_instance();
    seed_monte_carlo(&mut app.state.model);
    let outputs = snapshot_of(&mut app).outputs;
    let Outputs::Judged { spread, rows } = &outputs else {
        panic!("the trials are judged: {outputs:?}");
    };
    assert_eq!(*spread, Some("Worst trial"));
    assert!(
        rows.iter()
            .all(|row| row.min.is_some() && row.max.is_some()),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row
            .worst_at
            .as_deref()
            .is_some_and(|at| at.starts_with("trial "))),
        "{rows:?}"
    );
}

/// A run's measurements fill the table when the plan sets no limit, value
/// only, as the console spells them.
#[test]
fn measurements_without_limits_state_their_values_only() {
    let mut app = populated_project_app();
    let outputs = snapshot_of(&mut app).outputs;
    let Outputs::Measured(rows) = &outputs else {
        panic!("the plan sets no limit: {outputs:?}");
    };
    let names = rows
        .iter()
        .map(|row| row.output.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["gain_db", "nf_db"]);
    assert!(rows.iter().all(|row| !row.value.is_empty()), "{rows:?}");
}

/// Where Results has an earlier run selected the page says whose the values
/// are, also of a run that measured nothing. What several points measured is
/// one row for each output, with its least and greatest value.
#[test]
fn measurements_say_which_run_they_are_from_and_each_output_once() {
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, SimulationRunLifecycle, SimulationRunProvenance,
    };

    let mut app = RSpiceApp::test_instance();
    let run_with = |app: &mut RSpiceApp, points: &[f64]| {
        let run = app.state.model.simulation.start_run();
        run.lifecycle = SimulationRunLifecycle::Completed;
        run.success = true;
        for (index, value) in points.iter().enumerate() {
            let gain = rspice_core::MeasureResult::success("gain", *value);
            run.analyses.push(
                AnalysisResult::new(index as u64 + 1, AnalysisType::DcOp, "op")
                    .with_measurements(vec![gain]),
            );
        }
        run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
            .expect("seal run");
        run.id
    };
    let unmeasured = run_with(&mut app, &[]);
    let swept = run_with(&mut app, &[4.0, 2.0, 3.0]);
    let latest = run_with(&mut app, &[5.0]);

    let shown = snapshot_of(&mut app);
    assert_eq!(shown.note, None);
    let Outputs::Measured(rows) = &shown.outputs else {
        panic!("Run {latest} measured: {:?}", shown.outputs);
    };
    assert_eq!((rows[0].value.as_str(), &rows[0].max), ("5", &None));

    assert!(app.state.model.simulation.select_run(1));
    let shown = snapshot_of(&mut app);
    assert_eq!(
        shown.note,
        Some(format!(
            "Measured by Run {swept}, the run selected in Results"
        ))
    );
    let Outputs::Measured(rows) = &shown.outputs else {
        panic!("Run {swept} measured: {:?}", shown.outputs);
    };
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0].value.as_str(), rows[0].max.as_deref()),
        ("2", Some("4"))
    );

    assert!(app.state.model.simulation.select_run(2));
    let shown = snapshot_of(&mut app);
    let Outputs::Unmeasured(said, _) = &shown.outputs else {
        panic!("Run {unmeasured} measured nothing: {:?}", shown.outputs);
    };
    assert!(
        said.starts_with(&format!(
            "Run {unmeasured}, the run selected in Results, measured nothing."
        )),
        "{said}"
    );
}

/// A test whose outputs have no limit lists what each read, in its unit and
/// once however many points read it, after the measurements of the run; an
/// output that is a waveform reads no one number and has no row.
#[test]
fn a_tests_outputs_without_limits_state_what_they_read() {
    use rspice_app_state::product::{
        AnalysisInstanceId, ContentDigest, ObjectRevision, SavedOutputId,
    };
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, ComplexExpressionPolicy, SavedOutputDisplayIntent,
        SavedOutputKind, SavedOutputMaterializationStatus as Status, SavedOutputReceipt,
        SimulationRunLifecycle, SimulationRunProvenance,
    };
    use rspice_core::analysis::MeasurementUnit;
    use rspice_results::saved_output::ScalarOutputValue;

    let (vmax, wave) = (SavedOutputId::new(), SavedOutputId::new());
    let receipt = |output_id, name: &str, status| SavedOutputReceipt {
        scalar_unit: Some(MeasurementUnit::Known("V".into())),
        source_bindings: None,
        output_id,
        output_revision: ObjectRevision::INITIAL,
        analysis_id: AnalysisInstanceId::new(),
        contract_digest: ContentDigest::from_bytes([0x7a; 32]),
        name: name.to_owned(),
        source_expression: format!("read({name})"),
        complex_policy: ComplexExpressionPolicy::Magnitude,
        output_kind: SavedOutputKind::DerivedExpression,
        save: true,
        display_intent: SavedOutputDisplayIntent::Plot,
        status,
    };
    let mut app = RSpiceApp::test_instance();
    let run = app.state.model.simulation.start_run();
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.success = true;
    for (index, value) in [2.5, 1.25].into_iter().enumerate() {
        let gain = rspice_core::MeasureResult::success("gain", 4.0);
        let value = ScalarOutputValue::new(value).expect("a finite value");
        let mut analysis = AnalysisResult::new(index as u64 + 1, AnalysisType::Transient, "TRAN")
            .with_measurements(vec![gain]);
        analysis.saved_output_receipts = vec![
            receipt(vmax, "vmax", Status::Evaluated { value }),
            receipt(wave, "out", Status::Deferred),
        ];
        run.analyses.push(analysis);
    }
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .expect("seal run");

    let outputs = snapshot_of(&mut app).outputs;
    let Outputs::Measured(rows) = &outputs else {
        panic!("the run measured: {outputs:?}");
    };
    let read = rows
        .iter()
        .map(|row| (row.output.as_str(), row.value.as_str(), row.max.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        read,
        [("gain", "4", Some("4")), ("vmax", "1.25 V", Some("2.5 V"))]
    );
}

/// A measurement reads in its own unit, spelled as Verify spells a value:
/// four significant digits behind an engineering prefix.
#[test]
fn a_measurement_reads_in_its_own_unit() {
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, SimulationRunLifecycle, SimulationRunProvenance,
    };
    use rspice_core::analysis::{MeasurementUnit, MeasurementUnits};

    let mut app = RSpiceApp::test_instance();
    let mut idd = rspice_core::MeasureResult::success("idd", 1.86e-3);
    idd.units = Some(MeasurementUnits {
        value: MeasurementUnit::Known("A".into()),
        raw_value: MeasurementUnit::Known("A".into()),
        axis: MeasurementUnit::Known("s".into()),
    });
    {
        let run = app.state.model.simulation.start_run();
        run.lifecycle = SimulationRunLifecycle::Completed;
        run.success = true;
        run.analyses
            .push(AnalysisResult::new(1, AnalysisType::DcOp, "op").with_measurements(vec![idd]));
        run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
            .expect("seal run");
    }
    let outputs = snapshot_of(&mut app).outputs;
    let Outputs::Measured(rows) = &outputs else {
        panic!("the plan sets no limit: {outputs:?}");
    };
    assert_eq!(rows[0].value, "1.86 mA");
}

/// A root that checks clean reads Passed, unmarked, and leads nowhere:
/// there is nothing to show.
#[test]
fn a_clean_project_root_reads_passed_unmarked() {
    let mut app = checked(schematic_project(), &[]);
    let checks = fact(&snapshot_of(&mut app), "Checks");
    assert_eq!(
        (checks.value.as_str(), checks.tone, checks.link),
        ("Passed", Tone::Neutral, None)
    );
}

/// The Checks fact counts what stops a run apart from what only advises,
/// is the failure only for what stops a run, and opens Problems on them.
#[test]
fn the_checks_fact_counts_what_stops_a_run_apart_from_advice() {
    let mut app = checked(
        schematic_project(),
        &[
            (DrcSeverity::Info, DrcViolationType::EmptyName),
            (DrcSeverity::Error, DrcViolationType::UnconnectedPin),
            (DrcSeverity::Warning, DrcViolationType::DanglingWire),
            (DrcSeverity::Critical, DrcViolationType::MissingGround),
        ],
    );
    let checks = fact(&snapshot_of(&mut app), "Checks");
    assert_eq!(checks.value, "2 errors \u{b7} 1 warning \u{b7} 1 info");
    assert_eq!(checks.tone, Tone::Error);
    let link = checks.link.expect("findings are shown in Problems");
    assert_eq!(link.label, "Show in Problems");

    app.state.workbench.console_visible = false;
    take(&mut app, &link);

    assert!(app.state.workbench.console_visible);
    assert_eq!(app.state.workbench.console_page, ConsolePage::Problems);
}
