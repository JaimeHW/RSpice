//! The Verify surface over the whole application: each view named by its
//! label, and a stored session reopening on its view.

use crate::workbench::RSpiceApp;
use rspice_app_state::state::VerificationPage;

/// One name per view: the inspector's title and the view's toolbar title are
/// both the view's label, the name its menu row, navigator row and palette
/// entry carry too.
#[test]
fn the_inspector_and_the_toolbar_name_each_view_by_its_label() {
    use rspice_app_simulate::workbench::surfaces::verify::raster::{
        VerifyStage, page_input, page_pass,
    };
    use rspice_app_workbench::workbench::docks::inspector::header;

    for page in VerificationPage::NAVIGATION {
        let mut app = RSpiceApp::test_instance();
        app.open(page);
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut headings = Vec::new();
        for _ in 0..2 {
            let (output, _) = page_pass(&ctx, page_input(Vec::new()), |ui| {
                header(ui, &mut app, crate::feature_tests::dock_header_height());
                app.draw(ui);
            });
            headings = output
                .platform_output
                .accesskit_update
                .expect("AccessKit tree update")
                .nodes
                .iter()
                .filter(|(_, node)| node.role() == egui::accesskit::Role::Heading)
                // The toolbar's heading carries its title as its value.
                .map(|(_, node)| {
                    (
                        node.level(),
                        node.label().or(node.value()).map(str::to_owned),
                    )
                })
                .collect::<Vec<_>>();
        }
        let label = Some(page.label().to_owned());
        assert!(
            headings.contains(&(Some(2), label.clone())),
            "{page:?}: the inspector's title among {headings:?}"
        );
        assert!(
            headings.contains(&(None, label)),
            "{page:?}: the toolbar's title among {headings:?}"
        );
    }
}

/// A wide run keeps in view what each row of Corners is judged by:
/// transposed, a specification a row, in a 1440 x 900 window with both docks
/// open, a twelve-point sweep scrolled to its last point still shows
/// Specification and Limit, both inside the table.
#[test]
fn corners_keeps_its_specification_and_limit_in_view_on_a_wide_run() {
    use rspice_app_simulate::workbench::surfaces::verify::raster::{
        PageGeometry, page_pass, seed_run_set,
    };
    use rspice_app_state::workbench::workspace::Workspace;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    seed_run_set(
        &mut app.state.model,
        &["TT", "SS", "FF"],
        &[1.62, 1.98],
        &[-40.0, 125.0],
    );
    app.state.workbench.activate(Workspace::Verify);
    app.state.simulate.verification_page = VerificationPage::Corners;
    app.state.simulate.verification.corners_by_point = false;
    let points = app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the sweep is judged")
        .points
        .len();
    assert_eq!(points, 12);
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut frame = eframe::Frame::_new_kittest();
    let mut window = |app: &mut RSpiceApp| -> PageGeometry {
        let mut geometry = PageGeometry::default();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                ..Default::default()
            };
            geometry = page_pass(&ctx, input, |ui| eframe::App::ui(app, ui, &mut frame)).1;
        }
        geometry
    };
    let last = 2 + points - 1;
    let opened = window(&mut app);
    assert!(
        opened.one(&format!("table.head.{last}")).is_none(),
        "the run is wider than the page"
    );
    app.state.simulate.verification.corners_table.scroll_x = 1.0e5;
    let scrolled = window(&mut app);
    let table = scrolled.one("table.head").expect("the table's head");
    for (column, head) in [(0, "Specification"), (1, "Limit"), (last, "the last point")] {
        let cell = scrolled
            .one(&format!("table.head.{column}"))
            .unwrap_or_else(|| panic!("{head} scrolled out of view"));
        assert!(
            cell.left() >= table.left() - 0.5 && cell.right() <= table.right() + 0.5,
            "{head} at {cell:?} is outside the table at {table:?}"
        );
    }
}

/// An SOA rule's limit line in Results opens Verify's Checks view with that
/// rule's check selected, as a specification's limit line selects its
/// specification, showing every check again when the violations filter hid
/// it. A check the run does not hold is said, and selects nothing.
#[test]
fn an_soa_limit_line_selects_its_check_in_verify() {
    use super::verify_fixtures::soa_app;
    use rspice_app_simulate::workbench::surfaces::verify::raster::VerifyStage as _;
    use rspice_app_simulate::workbench::surfaces::verify::raster::{page_input, page_pass};
    use rspice_app_state::state::SoaParameterEvidence;
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::requests::{OpenInVerify, SoaCheckRef};

    let mut app = soa_app();
    app.state.workbench.activate(Workspace::Results);
    app.state.simulate.verification.checks_violations_only = true;
    let analysis = app
        .state
        .model
        .simulation
        .active_run()
        .expect("the SOA run")
        .analyses
        .iter()
        .position(|analysis| !analysis.checks.soa.is_empty())
        .expect("a transient with SOA verdicts");
    let follow = |app: &mut RSpiceApp, device: &str| {
        app.state.workbench.outbox.push(OpenInVerify {
            page: VerificationPage::Checks,
            specification: None,
            check: Some(SoaCheckRef {
                analysis,
                device: device.to_owned(),
                parameter: SoaParameterEvidence::DrainCurrent,
            }),
        });
        app.after_contribution();
        assert_eq!(app.state.workbench.workspace, Workspace::Verify);
        assert_eq!(
            app.state.simulate.verification_page,
            VerificationPage::Checks
        );
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut selected = Vec::new();
        for _ in 0..2 {
            let (output, _) = page_pass(&ctx, page_input(Vec::new()), |ui| app.draw(ui));
            selected = output
                .platform_output
                .accesskit_update
                .expect("AccessKit tree update")
                .nodes
                .iter()
                // A selected row is announced toggled on.
                .filter(|(_, node)| node.toggled() == Some(egui::accesskit::Toggled::True))
                .filter_map(|(_, node)| node.label().map(str::to_owned))
                .collect::<Vec<_>>();
        }
        selected
    };

    // M4's drain current passes, so the violations filter hid its row.
    let selected = follow(&mut app, "M4");
    assert!(!app.state.simulate.verification.checks_violations_only);
    assert!(
        matches!(selected.as_slice(), [row] if row.contains("M4") && row.contains("ID max")),
        "{selected:?}"
    );

    let selected = follow(&mut app, "M9");
    assert!(
        app.state
            .prompt_text()
            .is_some_and(|text| text.contains("M9")),
        "a check the run does not hold is said"
    );
    assert!(
        matches!(selected.as_slice(), [row] if row.contains("M4")),
        "and the selection stays: {selected:?}"
    );
}

/// The divider's 1.8 V supply drives the gate of a transistor the plan's SOA
/// limits allow 1 V, under one transient per window, run once.
fn gate_limited_transients(
    windows: &[(&str, &str)],
) -> rspice_app_runs::simulation::controller::test_host::RunTestHost {
    use rspice_app_runs::simulation::controller::test_execution::{pvt, run_generated_batches};
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_app_state::state::{ComponentType, DesignNote, DesignNoteKind, Point};
    use rspice_simulation_contract::drafts::TranSetup;
    use rspice_simulation_contract::soa_draft::SoaDialogState;

    let mut state = pvt::divider();
    let id = state
        .model
        .schematic
        .add_component(ComponentType::Nmos, Point::new(1100, 100));
    let component = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the placed transistor");
    component.name = "M1".into();
    component.value = "nsoa".into();
    let terminals = rspice_design::schematic::component_edit::legacy_terminal_points(component);
    for (terminal, node) in terminals.into_iter().zip(["out", "vdd", "0", "0"]) {
        let end = Point::new(
            terminal.x,
            terminal.y + if terminal.y < 100 { -20 } else { 20 },
        );
        state
            .model
            .schematic
            .add_wire(vec![terminal, end])
            .expect("a wire");
        state.model.schematic.add_net_label(end, node.into());
    }
    state
        .model
        .schematic
        .document_mut_for_test()
        .design_notes
        .push(
            DesignNote::new(
                9_101,
                Point::new(100, 400),
                DesignNoteKind::SpiceDirective,
                ".model nsoa NMOS LEVEL=1 VTO=0.5 KP=1m",
            )
            .expect("a model card the netlist takes"),
        );
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    for &(stop, step) in windows {
        let (transient, _) = plan.insert(AnalysisKind::Transient).expect("a transient");
        plan.edit(transient, |draft| {
            *draft = AnalysisDraft::Transient(TranSetup {
                stop: stop.into(),
                step: step.into(),
                ..Default::default()
            });
        })
        .expect("its window");
    }
    let mut limits = SoaDialogState::default();
    limits.ensure_initialized();
    limits.max_vgs = "1".into();
    state.model.sim_setup.soa_checks = Some(limits);

    let mut host = run_generated_batches(state, 1);
    let model = &mut host.model;
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
    host
}

/// An SOA limit a transient exceeds is a failed check in Verify: the plan's
/// limits ride on its transient, and the check's verdict is a row of the
/// Checks view.
#[test]
fn an_soa_limit_a_transient_exceeds_is_a_failed_check_in_verify() {
    use rspice_results::verification::{Check, CheckStatus};

    let host = gate_limited_transients(&[("100n", "1n")]);
    let checks = host.model.simulation.verification_checks();
    let gate = checks
        .rows
        .iter()
        .find(|row| {
            matches!(&row.check, Check::Soa(check)
                if check.device.eq_ignore_ascii_case("M1") && check.limit == 1.0)
        })
        .unwrap_or_else(|| panic!("the transient's SOA check states the gate: {checks:?}"));
    assert_eq!(gate.status, CheckStatus::Fail, "{gate:?}");
    let Check::Soa(check) = &gate.check else {
        unreachable!("the row found is an SOA check")
    };
    assert!(check.observed > 1.0, "{check:?}");
}

/// The SOA limits are judged on each transient's own solve: a plan with
/// limits and two transients runs two transients, no third or fourth solve,
/// and each transient's verdict is a failed Checks row of its own.
#[test]
fn soa_limits_on_two_transients_solve_each_once_and_judge_each() {
    use rspice_results::analysis_type::AnalysisType;
    use rspice_results::verification::{Check, CheckStatus};

    let host = gate_limited_transients(&[("100n", "1n"), ("50n", "1n")]);
    let run = host
        .model
        .simulation
        .active_run()
        .expect("the run is selected");
    let kinds = run
        .analyses
        .iter()
        .map(|analysis| analysis.analysis_type)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [AnalysisType::Transient, AnalysisType::Transient],
        "two transients solve twice, and nothing else solves"
    );
    let checks = host.model.simulation.verification_checks();
    let failed = |analysis: usize| {
        checks.rows.iter().any(|row| {
            row.analysis == analysis
                && row.status == CheckStatus::Fail
                && matches!(&row.check, Check::Soa(check)
                    if check.device.eq_ignore_ascii_case("M1") && check.limit == 1.0)
        })
    };
    assert!(
        failed(0) && failed(1),
        "each transient fails its own gate check: {checks:?}"
    );
}

/// The console's Measurements tab spells a corner run's numbers as Verify
/// does, each in its specification's unit, and names the point the sheet
/// solved each row at, so the gain of one corner reads apart from the next.
#[test]
fn the_console_spells_a_corner_run_as_verify_and_names_each_point() {
    use rspice_app_simulate::workbench::surfaces::verify::raster::seed_run_set;
    use rspice_app_workbench::workbench::docks::console::active_measurement_rows;
    use rspice_results::verification::{difference_text, format_value, limit_text};

    let mut app = RSpiceApp::test_instance();
    seed_run_set(
        &mut app.state.model,
        &["TT", "SS"],
        &[1.62, 1.8],
        &[27.0, 125.0],
    );
    let sheet = app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    let rows = active_measurement_rows(&app);
    assert_eq!(
        rows.len(),
        2 * sheet.points.len(),
        "gain and idd at each point"
    );
    let mut named = Vec::new();
    for row in &rows {
        let specification = sheet
            .rows
            .iter()
            .find(|specification| specification.measurement.eq_ignore_ascii_case(&row.name))
            .expect("each measurement has a specification");
        let point = sheet
            .points
            .iter()
            .position(|point| point.label == row.at)
            .unwrap_or_else(|| panic!("{:?} names a point of the sheet", row.at));
        let cell = &specification.cells[point];
        let value = cell.value.expect("the point measured it");
        let unit = specification.unit.as_str();
        assert_eq!(row.value, format_value(value, unit), "{row:?}");
        assert_eq!(
            Some(row.specification.as_str()),
            limit_text(&specification.comparison, unit).as_deref(),
            "{row:?}"
        );
        assert_eq!(
            row.margin,
            difference_text(cell.signed_margin.expect("judged"), value, unit),
            "{row:?}"
        );
        named.push((row.name.clone(), row.at.clone()));
    }
    named.sort();
    named.dedup();
    assert_eq!(named.len(), rows.len(), "no two rows read alike");

    let failing = rows
        .iter()
        .find(|row| row.failed)
        .expect("gain fails at the slow corner");
    assert_eq!(
        (
            failing.name.as_str(),
            failing.value.as_str(),
            failing.specification.as_str(),
            failing.margin.as_str(),
            failing.at.as_str(),
        ),
        (
            "gain",
            "39.4 dB",
            "\u{2265} 40 dB",
            "\u{2212}0.6 dB",
            "SS 1.62 V 125 \u{b0}C"
        ),
        "the row reads as Verify's Specifications states it"
    );
}

/// A run whose limit was edited after it ran: the console's Measurements
/// table states what Verify's sheet says against the plan as it stands, and the
/// run keeps the verdict it was sealed with. The two differ, which is the
/// point: one is the live judgement, the other a record.
#[test]
fn the_console_reads_the_sheet_and_the_run_keeps_its_verdict() {
    use rspice_app_state::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    use rspice_app_state::state::{
        AnalysisResult, AnalysisResultProvenance, AnalysisResultSourceDomain, AnalysisType,
        PreparedRunReceipt, PreparedRunReceiptInput, PreparedRunTaskReceipt,
        PreparedSourceCheckReceipt, SimulationRun, SpecEntry, SpecPointScope,
    };
    use rspice_app_workbench::workbench::docks::console::active_measurement_rows;
    use rspice_results::specification::{PreparedSpecification, PreparedSpecificationPolicy};
    use rspice_results::specification_verdict::{SpecificationVerdict, SpecificationVerdictStatus};
    use rspice_results::verification::{CellStatus, LimitsSinceRun};

    let gain_at_least = |minimum: f64| SpecEntry {
        measurement: "gain".to_owned(),
        expression: String::new(),
        min: Some(minimum),
        max: None,
        unit: "dB".to_owned(),
        scope: SpecPointScope::AllPoints,
    };
    let mut app = RSpiceApp::test_instance();
    let model = &mut app.state.model;
    let plan_id = model
        .sim_setup
        .stable_analysis_plan()
        .expect("the project has a plan")
        .id();
    // Sealed against gain >= 40 dB, which the measured 39.4 dB fails.
    let source = AnalysisInstanceId::new();
    let receipt = PreparedRunReceipt::new(PreparedRunReceiptInput {
        source_domain: AnalysisResultSourceDomain::SimulationPlan,
        simulation_plan_id: Some(plan_id),
        project_revision: ObjectRevision::INITIAL,
        prepared_snapshot_digest: ContentDigest::from_bytes([0x5a; 32]),
        source_content_digest: ContentDigest::from_bytes([0x41; 32]),
        source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(ContentDigest::from_bytes(
            [0x42; 32],
        )),
        project_model_sources: Vec::new(),
        specifications: vec![PreparedSpecification::new(gain_at_least(40.0)).expect("a limit")],
        specification_policy: PreparedSpecificationPolicy::default(),
        tasks: vec![
            PreparedRunTaskReceipt::new(
                source,
                ObjectRevision::INITIAL,
                Vec::new(),
                2,
                ContentDigest::from_bytes([2; 32]),
            )
            .expect("a task receipt"),
        ],
    })
    .expect("a run receipt");
    let mut run = SimulationRun::new_prepared(1, receipt);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "AC")
            .with_measurements(vec![rspice_core::MeasureResult::success("gain", 39.4)])
            .with_provenance(
                AnalysisResultProvenance::new(
                    source,
                    ObjectRevision::INITIAL,
                    ContentDigest::from_bytes([0x5a; 32]),
                    Vec::new(),
                )
                .expect("analysis provenance"),
            ),
    );
    model.simulation.retained.runs = vec![run].into();
    assert!(model.simulation.select_run(0));
    // The plan's limit, lowered after the run to gain >= 35 dB.
    model
        .workspace
        .content
        .replace_active_specs(plan_id, vec![gain_at_least(35.0)]);
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);

    let sheet = model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    assert_eq!(sheet.summary.limits, LimitsSinceRun::Edited);
    let point = sheet.point_of_analysis(0).expect("the analysis is a point");
    assert_eq!(sheet.rows[0].cells[point].status, CellStatus::Pass);
    let run = model.simulation.active_run().expect("the run is selected");
    let sealed = SpecificationVerdict::evaluate(
        run.prepared_receipt().expect("sealed").specifications(),
        run.analyses.iter().map(|analysis| &analysis.data),
    );
    assert_eq!(sealed[0].status(), SpecificationVerdictStatus::BoundFailure);

    let console = active_measurement_rows(&app);
    let [row] = console.as_slice() else {
        panic!("one measurement: {console:?}");
    };
    assert_eq!(
        (row.status, row.failed, row.specification.as_str()),
        ("PASS", false, "≥ 35 dB"),
        "the console states the sheet's verdict against the plan's limit"
    );
}

/// A stored session reopens on the Verify view it was left on, stored and
/// read back the way the application does it.
#[test]
fn a_stored_session_reopens_on_its_verify_view() {
    #[derive(Default)]
    struct MemoryStorage(std::collections::HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }

        fn flush(&mut self) {}
    }

    for page in VerificationPage::NAVIGATION {
        let mut app = RSpiceApp::test_instance();
        app.state.simulate.verification_page = page;
        let mut storage = MemoryStorage::default();
        app.state.store_session(&mut storage);
        let restored = crate::workbench::app_state::AppState::restore_eframe_session(&storage)
            .expect("RSpice restores a session it just stored");
        assert_eq!(restored.simulate.verification_page, page);
    }
}

/// Reference draws the selected waveform over its reference on the dock's
/// Plot page, under the header and with the legend every plot has; another
/// view of Verify offers no such page.
#[test]
fn the_reference_view_plots_in_the_dock() {
    use rspice_app_simulate::workbench::surfaces::verify::raster::{page_pass, seed_reference};
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::docks::console::plot_offered;
    use rspice_app_workbench::workbench::state::workbench_session::ConsolePage;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    seed_reference(&mut app.state.model);
    app.state.workbench.activate(Workspace::Verify);
    app.state.simulate.verification_page = VerificationPage::Reference;
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut frame = eframe::Frame::_new_kittest();
    let mut labels = |app: &mut RSpiceApp| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        let (output, _) = page_pass(&ctx, input, |ui| eframe::App::ui(app, ui, &mut frame));
        output
            .platform_output
            .accesskit_update
            .expect("AccessKit tree update")
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let drawn = |labels: &[String]| {
        labels
            .iter()
            .any(|label| label.starts_with("Waveform V(out): reference"))
    };
    // The waveforms are compared, and their picture made, off the frame.
    let from = std::time::Instant::now();
    let mut seen = labels(&mut app);
    while !drawn(&seen) && from.elapsed() < std::time::Duration::from_secs(60) {
        std::thread::sleep(std::time::Duration::from_millis(5));
        seen = labels(&mut app);
    }
    assert!(drawn(&seen), "{seen:?}");
    assert!(app.state.workbench.dock_shows(ConsolePage::Plot));
    for entry in ["V(out) \u{b7} Run 4", "V(out) \u{b7} Run 3 (reference)"] {
        assert!(
            seen.iter().any(|label| label.contains(entry)),
            "{entry} in {seen:?}"
        );
    }

    app.state.simulate.verification_page = VerificationPage::Corners;
    let _ = labels(&mut app);
    assert!(!plot_offered(&app), "Corners has no plot of its own");
}

/// The shell's filter field narrows the open view's rows, so it names them:
/// specifications on the views listed by specification, checks on the rest.
#[test]
fn the_filter_field_names_the_rows_of_the_open_view() {
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::host::Host;

    let mut app = RSpiceApp::test_instance();
    for (page, placeholder) in [
        (
            VerificationPage::Specifications,
            "Filter specifications\u{2026}",
        ),
        (VerificationPage::Corners, "Filter specifications\u{2026}"),
        (
            VerificationPage::MonteCarlo,
            "Filter specifications\u{2026}",
        ),
        (VerificationPage::Checks, "Filter checks\u{2026}"),
        (VerificationPage::Reference, "Filter checks\u{2026}"),
    ] {
        app.state.simulate.verification_page = page;
        assert_eq!(
            app.navigator_section(Workspace::Verify).placeholder,
            placeholder,
            "{page:?}"
        );
    }
    // Simulate's rail is short enough to read whole: no filter, no words.
    let simulate = app.navigator_section(Workspace::Simulate);
    assert!(!simulate.container_draws_search);
    assert_eq!(simulate.placeholder, "");
}

/// A netlist test keeps its `.MEAS` lines: the deck's measurement is taken
/// through the real run and kept on the run, as Results reads it. The deck
/// divides 1 V across two equal resistors, so `vout` is 0.5 V. A netlist run
/// belongs to no plan, so the plan's limits say so rather than judge it.
#[test]
fn a_netlist_tests_measurement_is_kept_on_its_run() {
    use rspice_results::specification::{SpecEntry, SpecPointScope};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let run = rspice_app_runs::simulation::controller::test_execution::run_manual_deck_in(
        &mut app.state,
        "* divider\n\
         vin in 0 dc 1\n\
         r1 in out 1k\n\
         r2 out 0 1k\n\
         .tran 1n 10n\n\
         .meas tran vout max v(out)\n\
         .end\n",
    );
    assert!(
        matches!(
            run.lifecycle,
            rspice_results::run::SimulationRunLifecycle::Completed
        ),
        "the deck runs: {:?}",
        run.lifecycle
    );
    let vout = run
        .analyses
        .iter()
        .flat_map(|analysis| analysis.scalar_evidence("vout"))
        .find_map(|evidence| evidence.value)
        .expect("the deck measured vout");
    assert!((vout - 0.5).abs() < 1e-9, "vout is half of 1 V: {vout}");

    let model = &mut app.state.model;
    let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
    model.workspace.content.replace_active_specs(
        plan,
        vec![SpecEntry {
            measurement: "vout".to_owned(),
            expression: String::new(),
            min: Some(0.4),
            max: None,
            unit: "V".to_owned(),
            scope: SpecPointScope::AllPoints,
        }],
    );
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
    let sheet = model
        .simulation
        .verification_sheet()
        .expect("the run is read");
    assert_eq!(
        sheet.summary.evidence.refusal(),
        Some("active dataset is a manual deck, owned by no test")
    );
}

/// Verify's Monte Carlo view of a run without trials offers Set up Monte
/// Carlo, which opens Simulate's Monte Carlo page.
#[test]
fn set_up_monte_carlo_opens_the_monte_carlo_page() {
    use crate::workbench::app::veriloga_flow_tests::User;
    use rspice_app_state::state::SimulationPage;
    use rspice_app_state::workbench::workspace::Workspace;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Verify);
    app.state.simulate.verification_page = VerificationPage::MonteCarlo;
    let simulation = &mut app.state.model.simulation;
    simulation.retained.runs = vec![rspice_app_state::state::SimulationRun::new(1)].into();
    assert!(simulation.select_run(0));
    let mut user = User::new(app);
    user.click("Set up Monte Carlo");

    assert_eq!(user.app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        user.app.state.simulate.simulation_page,
        SimulationPage::MonteCarlo
    );
}
