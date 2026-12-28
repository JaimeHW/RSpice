//! The status bar: its segment geometry, the expiring prompt, the
//! checks count and marks, the result, zoom, page and coordinate segments,
//! the engine's lifecycle mark, and what gives way on a narrow bar.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::chrome::status_bar::design::{
    design_engineering_context, schematic_cursor_summary, selection_summary,
};
use rspice_app_results::workbench::chrome::status_bar::results::{
    format_plot_zoom, results_view_summary,
};
use rspice_app_runs::simulation::status::EngineAvailability;
use rspice_app_runs::simulation::status::{
    preflight_status, simulation_engine_status, simulation_progress_percent,
};
use rspice_app_sheets::workbench::chrome::status_bar::sheets::sheet_position_summary;
use rspice_app_state::workbench::app_state::diagnostic_store::listing::DiagnosticCounts;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::widgets::Problem;
use rspice_app_workbench::workbench::chrome::status_bar::*;
use rspice_app_workbench::workbench::framework::host::StatusMark;
use rspice_app_workbench::workbench::layout::LayoutSpec;
use rspice_ui_kit::raster::HeadlessContext as _;

/// The counts the bar states, read as the page reads them.
fn counts(app: &RSpiceApp) -> DiagnosticCounts {
    rspice_app_state::workbench::app_state::diagnostic_store::listing::listing(&app.state).counts()
}

/// A prompt is the bar's answer to the gesture just made: drawn, and
/// announced politely, until it expires, and then gone from the bar and
/// from the state that held it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_bar_draws_the_prompt_and_drops_it_once_it_expires() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    app.state.prompt("The schematic is read-only.");

    let size = egui::vec2(1440.0, 900.0);
    for expired in [false, true] {
        if expired {
            app.state
                .workbench
                .prompt
                .as_mut()
                .expect("the prompt is still held")
                .issued = rspice_app_state::time_compat::Instant::now()
                .checked_sub(rspice_app_workbench::workbench::state::workbench_session::StatusPrompt::LIFETIME)
                .expect("the session clock reaches back one prompt lifetime");
        }
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            },
            |ui| {
                let layout = LayoutSpec::resolve(size.x, size.y, &app.state.workbench);
                show(ui, &mut app, layout);
            },
        );
        let announced: Vec<_> = output
            .platform_output
            .accesskit_update
            .expect("status bar accessibility tree")
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::accesskit::Role::Status)
            .map(|(_, node)| (node.label().map(str::to_owned), node.live()))
            .collect();
        if expired {
            assert!(announced.is_empty(), "{announced:?}");
            assert!(app.state.workbench.prompt.is_none());
        } else {
            assert_eq!(
                announced,
                vec![(
                    Some("The schematic is read-only.".to_owned()),
                    Some(egui::accesskit::Live::Polite)
                )]
            );
        }
    }
}

/// What the bar's live region says on one frame of `ctx` that carries
/// `events`, drawn at 1440 by 900.
fn prompt_spoken(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    events: Vec<egui::Event>,
) -> Vec<String> {
    let size = egui::vec2(1440.0, 900.0);
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ui| {
            let layout = LayoutSpec::resolve(size.x, size.y, &app.state.workbench);
            show(ui, app, layout);
        },
    );
    output
        .platform_output
        .accesskit_update
        .expect("status bar accessibility tree")
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::Status)
        .filter_map(|(_, node)| node.label().map(str::to_owned))
        .collect()
}

/// A refusal is never the bar's to say: it is raised as a warning notice,
/// under its first sentence, and the bar stays quiet.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_refusal_is_a_notice_and_not_on_the_bar() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Netlist);
    let refusal = "Run cancelled. Check the deck and its include paths before running again.";
    app.state.workbench.prompt_warning(refusal);
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();

    assert!(prompt_spoken(&ctx, &mut app, Vec::new()).is_empty());
    app.state.drain_notices(&ctx);
    assert!(prompt_spoken(&ctx, &mut app, Vec::new()).is_empty());

    let raised = app.state.workbench.toasts.queued();
    let raised: Vec<_> = raised
        .iter()
        .map(|toast| (toast.kind(), toast.title()))
        .collect();
    assert_eq!(
        raised,
        [(rspice_app_workbench::ui::widgets::ToastKind::Warn, refusal)]
    );
}

/// The segment states the same count wherever the reader is standing.
///
/// It used to swap between the netlist summary and the schematic result
/// depending on the open workspace, so the bar reported a different
/// number of problems on the Netlist page than on the Design page in a
/// session that had both.
#[test]
fn the_checks_segment_counts_every_producer_from_one_list() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Netlist);
    let diagnostics = vec![
        rspice_app_state::state::netlist_diagnostics::Diagnostic::error("bad card"),
        rspice_app_state::state::netlist_diagnostics::Diagnostic::current(
            "rspice.test",
            "TEST-WARNING",
            rspice_app_code::workbench::documents::netlist_document::DiagnosticSeverity::Warning,
            "implicit option",
        ),
    ];
    app.state.code.netlist.diagnostics = std::sync::Arc::new(
        rspice_app_state::state::netlist_diagnostics::NetlistDiagnosticCollection::try_new(
            diagnostics,
            "",
        )
        .unwrap(),
    );

    assert_eq!(
        check_summary(counts(&app)).as_deref(),
        Some("Problems · 1 error · 1 warning")
    );
    assert_eq!(check_problem(counts(&app)), Some(Problem::Failure));

    app.state.workbench.activate(Workspace::Design);
    assert_eq!(
        check_summary(counts(&app)).as_deref(),
        Some("Problems · 1 error · 1 warning"),
        "the count cannot depend on which workspace is open"
    );
}

/// The checks segment is a problem count. A closed project, checks that
/// have never run, or findings an edit has made out of date put nothing on
/// the bar; warnings earn a warning, errors a failure.
#[test]
fn the_checks_segment_marks_only_a_problem_and_is_absent_until_checks_run() {
    use rspice_design::drc::{DrcLocation, DrcResult, DrcViolation, DrcViolationType};

    let violation = |kind| {
        DrcViolation::new(
            1,
            kind,
            "fixture",
            DrcLocation::NetLabel {
                name: "OUT".to_owned(),
            },
        )
    };
    let publish = |app: &mut RSpiceApp, result: DrcResult| {
        app.state
            .publish_active_design_check_result(result)
            .expect("the fixture publishes a current receipt");
    };
    let completed = |violation: Option<DrcViolation>| {
        let mut result = DrcResult::new();
        if let Some(violation) = violation {
            result.add_violation(violation);
        }
        result.completed = true;
        result
    };

    let mut app = RSpiceApp::test_instance();
    app.state.close_project_session();
    assert_eq!(check_summary(counts(&app)), None);
    assert_eq!(check_problem(counts(&app)), None);

    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    assert_eq!(
        check_summary(counts(&app)),
        None,
        "checks that never ran say nothing"
    );
    assert_eq!(check_problem(counts(&app)), None);

    publish(&mut app, completed(None));
    assert_eq!(
        check_summary(counts(&app)),
        None,
        "zero and zero puts nothing on the bar"
    );
    assert_eq!(check_problem(counts(&app)), None);

    publish(
        &mut app,
        completed(Some(violation(DrcViolationType::UnconnectedPin))),
    );
    assert_eq!(check_problem(counts(&app)), Some(Problem::Warning));

    publish(
        &mut app,
        completed(Some(violation(DrcViolationType::ShortedOutputs))),
    );
    assert_eq!(check_problem(counts(&app)), Some(Problem::Failure));
    assert_eq!(
        check_summary(counts(&app)).as_deref(),
        Some("Problems · 1 error · 0 warnings")
    );

    // An edit under the evidence leaves the finding faint on the Problems
    // page: it is neither an error nor an advisory about the design in
    // front of the reader, so the bar counts nothing.
    app.state
        .model
        .workspace
        .content
        .design_rules
        .set_severity(
            rspice_design::drc::DrcViolationType::SymbolPinOffGrid,
            rspice_design::drc::DrcSeverity::Warning,
        )
        .expect("a severity the rule allows");
    assert_eq!(counts(&app).stale, 1, "the finding is out of date");
    assert_eq!(check_summary(counts(&app)), None);
    assert_eq!(check_problem(counts(&app)), None);
}

/// Findings whose inputs cannot be read are said to be that: nothing is
/// known to have moved under them.
#[test]
fn findings_that_cannot_be_evaluated_are_said_to_be_unavailable() {
    let counts = DiagnosticCounts {
        unavailable: 2,
        ..DiagnosticCounts::default()
    };
    assert_eq!(
        check_summary(counts).as_deref(),
        Some("Problems · 0 errors · 0 warnings · 2 unavailable")
    );
    assert_eq!(check_problem(counts), Some(Problem::Warning));
}

/// A note or a hint is counted as a note, not a warning, and raises no
/// warning mark; it used to, because every advisory did.
#[test]
fn only_a_warning_raises_the_warning_mark() {
    let notes = DiagnosticCounts {
        advisories: 2,
        ..DiagnosticCounts::default()
    };
    assert_eq!(
        check_summary(notes).as_deref(),
        Some("Problems · 0 errors · 0 warnings · 2 info")
    );
    assert_eq!(check_problem(notes), None);

    let warned = DiagnosticCounts {
        warnings: 1,
        ..notes
    };
    assert_eq!(
        check_summary(warned).as_deref(),
        Some("Problems · 0 errors · 1 warning · 1 info")
    );
    assert_eq!(check_problem(warned), Some(Problem::Warning));
}

/// The coordinate and selection segments sit side by side. They answer
/// different questions, so neither may borrow the other's sentence — with
/// no dataset open the bar used to print "No result dataset selected"
/// twice in a row. In Results the selection segment has nothing of its own
/// to say: the run segment at the bar's right states the run.
#[test]
fn adjacent_result_segments_never_print_the_same_sentence() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Results);
    app.state.open_project_session();

    let coordinates = results_view_summary(None);
    let selection = selection_summary(
        &app.state.model,
        &app.state.workbench,
        &app.state.platform,
        &app.state.design.symbol,
    );
    assert_ne!(
        coordinates, selection,
        "two segments cannot report the same fact in the same words"
    );
    assert_eq!(coordinates, "No plotted interval");
    assert_eq!(selection, "");
}

/// In a symbol view the bar reads the symbol editor: what it has selected,
/// never the schematic's, and where the pointer is in millimetres, as the
/// symbol's inspector states positions.
#[test]
fn a_symbol_view_reads_its_own_selection_and_position() {
    use rspice_app_state::state::SymbolAttributeKind;
    let mut app = crate::feature_tests::design::symbol_actions_drawn::open_symbol();
    let read = |app: &RSpiceApp| {
        selection_summary(
            &app.state.model,
            &app.state.workbench,
            &app.state.platform,
            &app.state.design.symbol,
        )
    };
    assert_eq!(read(&app), "No object selected");
    app.state.design.symbol.editor.select_pin("IN");
    assert_eq!(read(&app), "IN");
    app.state.design.symbol.editor.select_shape(0);
    assert_eq!(read(&app), "Circle");
    app.state
        .design
        .symbol
        .editor
        .select_attribute(SymbolAttributeKind::Value);
    assert_eq!(read(&app), "Value");
    app.state
        .design
        .symbol
        .editor
        .selection
        .shapes
        .extend([0, 1]);
    assert_eq!(read(&app), "3 items selected");

    let context = |hover| design_engineering_context(hover, &app.state.model);
    assert_eq!(context(None), "x — · y — mm");
    assert_eq!(context(Some((12.0, -5.0))), "x 3 · y -1.25 mm");
}

#[test]
fn the_zoom_chip_drops_the_decimal_only_once_magnification_is_deep() {
    assert_eq!(format_plot_zoom(1.0), "1×");
    assert_eq!(format_plot_zoom(2.5), "2.5×");
    assert_eq!(format_plot_zoom(9.94), "9.9×");
    assert_eq!(format_plot_zoom(10.0), "10×");
    assert_eq!(format_plot_zoom(137.4), "137×");
}

#[test]
fn fractional_engine_progress_is_rendered_as_a_percentage() {
    assert_eq!(simulation_progress_percent(-1.0), 0);
    assert_eq!(simulation_progress_percent(0.375), 38);
    assert_eq!(simulation_progress_percent(1.5), 100);
}

#[test]
fn engine_status_follows_execution_lifecycle_not_worker_activity() {
    let mut simulation = rspice_app_state::state::SimulationState::default();
    let identity = simulation
        .start_run()
        .execution_identity()
        .expect("current run has execution identity");
    simulation.execution.active_execution = Some(identity);
    simulation.execution.progress = 0.375;
    simulation.execution.reported_progress = Some(0.375);
    simulation.execution.is_running = false;

    assert_eq!(
        simulation_engine_status(&simulation, &EngineAvailability::Ready).as_deref(),
        Some("Engine preparing · 38%")
    );

    simulation.request_abort_active_run().unwrap();
    assert_eq!(
        simulation_engine_status(&simulation, &EngineAvailability::Ready).as_deref(),
        Some("Engine stopping · 38%")
    );
}

/// A run of several tasks states which task of how many runs, the analysis
/// and point it solves, and how long the rest will take at the pace it has
/// measured: nothing until there is one.
#[test]
fn a_run_of_several_tasks_states_its_place_and_its_measured_time_left() {
    use rspice_app_state::product::AnalysisInstanceId;
    use rspice_app_state::state::{RunningTask, TaskProgress};
    use std::time::Duration;

    let tran = AnalysisInstanceId::new();
    let starting = RunningTask {
        analysis: tran,
        elapsed: Duration::ZERO,
        done: None,
    };

    let mut simulation = rspice_app_state::state::SimulationState::default();
    let run = simulation.start_run();
    run.mark_running().expect("a prepared run starts");
    let identity = run.execution_identity().expect("the run has an identity");
    simulation.execution.active_execution = Some(identity);
    simulation.execution.phase = Some("Transient t = 1 ns of 2 ns · 50%".to_owned());
    simulation.execution.task_progress = Some(TaskProgress {
        task: 1,
        tasks: 90,
        analysis: "tran1".to_owned(),
        point: Some("SS, 0.9 V, 125 °C".to_owned()),
        left: TaskProgress::estimated_left(&[], Some(starting), [tran; 89]),
    });
    assert_eq!(
        simulation_engine_status(&simulation, &EngineAvailability::Ready).as_deref(),
        Some("1/90 · tran1 · SS, 0.9 V, 125 °C"),
        "no task has finished, so nothing is measured"
    );

    // Sixteen tasks took 2 s each: 2 s for the one starting and 73 waiting.
    let finished = [(tran, Duration::from_secs(2)); 16];
    simulation.execution.task_progress = Some(TaskProgress {
        task: 17,
        tasks: 90,
        analysis: "tran1".to_owned(),
        point: Some("SS, 0.9 V, 125 °C".to_owned()),
        left: TaskProgress::estimated_left(&finished, Some(starting), [tran; 73]),
    });
    assert_eq!(
        simulation_engine_status(&simulation, &EngineAvailability::Ready).as_deref(),
        Some("17/90 · tran1 · SS, 0.9 V, 125 °C · 3 min left")
    );
    for (seconds, words) in [
        (0, "1 s left"),
        (59, "59 s left"),
        (61, "2 min left"),
        (3725, "1 h 2 min left"),
    ] {
        let progress = TaskProgress {
            task: 2,
            tasks: 3,
            analysis: "ac1".to_owned(),
            point: None,
            left: Some(Duration::from_secs(seconds)),
        };
        assert_eq!(progress.time_left().as_deref(), Some(words));
        assert_eq!(progress.line(), "2/3 · ac1");
    }
}

/// An idle engine that is ready is nothing to report, so the bar shows no
/// engine segment at all; every other idle state still names itself.
#[test]
fn idle_engine_status_says_nothing_while_the_engine_is_ready() {
    let simulation = rspice_app_state::state::SimulationState::default();
    for (availability, expected) in [
        (EngineAvailability::Ready, None),
        (EngineAvailability::Starting, Some("Engine starting")),
        (EngineAvailability::Restartable, Some("Engine stopped")),
        (
            EngineAvailability::Unavailable("worker module missing".into()),
            Some("Engine unavailable"),
        ),
    ] {
        assert_eq!(
            simulation_engine_status(&simulation, &availability).as_deref(),
            expected
        );
    }
}

/// The engine segment's one dot means a run is live. Unavailability is a
/// failure mark, and no other state carries a mark at all.
#[test]
fn the_engine_mark_is_a_live_dot_only_while_a_run_is_in_progress() {
    let unavailable = EngineAvailability::Unavailable("worker module missing".into());
    assert_eq!(
        engine_status_mark(&unavailable, false),
        StatusMark::Problem(Problem::Failure)
    );
    assert_eq!(
        engine_status_mark(&unavailable, true),
        StatusMark::Problem(Problem::Failure)
    );
    assert_eq!(
        engine_status_mark(&EngineAvailability::Ready, true),
        StatusMark::Live
    );
    for availability in [
        EngineAvailability::Ready,
        EngineAvailability::Starting,
        EngineAvailability::Restartable,
    ] {
        assert_eq!(engine_status_mark(&availability, false), StatusMark::None);
    }
}

#[test]
fn backend_startup_and_failure_do_not_advertise_running_progress() {
    let mut simulation = rspice_app_state::state::SimulationState::default();
    let identity = simulation.start_run().execution_identity().unwrap();
    simulation.execution.active_execution = Some(identity);
    simulation.execution.progress = 0.375;
    assert_eq!(
        simulation_engine_status(&simulation, &EngineAvailability::Starting).as_deref(),
        Some("Engine starting")
    );
    assert_eq!(
        simulation_engine_status(
            &simulation,
            &EngineAvailability::Unavailable("worker initialization failed".into())
        )
        .as_deref(),
        Some("Engine unavailable")
    );
}

/// The page segment is the reader's position in a multi-sheet drawing. It
/// follows activation because it projects the catalog rather than holding
/// a copy, and it is absent below two sheets because `p1/1` is not a
/// position.
#[test]
fn the_page_segment_appears_only_above_one_sheet_and_follows_activation() {
    use rspice_app_state::state::SheetDefinition;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let key = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let first = app
        .state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Input stage", [10])
        .expect("the fixture cell view takes a sheet catalog");
    assert_eq!(sheet_position_summary(&app.state.model), None);

    let catalog = app
        .state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("the catalog was just bootstrapped");
    for name in ["Output stage", "Supplies", "Test points"] {
        catalog
            .create_sheet(
                SheetDefinition {
                    name: name.to_owned(),
                },
                None,
            )
            .expect("a further sheet");
    }
    catalog
        .set_active(first)
        .expect("the first sheet is active");
    let second = catalog.sheets()[1].id();
    assert_eq!(
        sheet_position_summary(&app.state.model).map(|(segment, _)| segment),
        Some("p1/4".to_owned())
    );

    rspice_app_sheets::workbench::app::actions::sheets::activate_sheet(
        &mut app.state.model,
        &mut app.state.workbench,
        &mut *app.state.design,
        second,
    )
    .expect("the second sheet activates");
    assert_eq!(
        sheet_position_summary(&app.state.model),
        Some((
            "p2/4".to_owned(),
            "Sheet 2 of 4 \u{00b7} Output stage".to_owned()
        ))
    );
}

#[test]
fn schematic_coordinates_use_the_permanent_sheet_origin_and_status_context() {
    let mut state = crate::workbench::app_state::AppState::default();
    state.model.schematic.document_mut_for_test().grid_size = 10;
    assert_eq!(
        schematic_cursor_summary(&state.model, -14.0, -4.0),
        "x 0 · y 0 mm"
    );
    assert_eq!(
        schematic_cursor_summary(&state.model, -15.0, -4.0),
        "x -2.5 · y 0 mm · off sheet"
    );
}

/// A preflight pass names its stage, and counts once it knows what it
/// works through: the run's points while preparing, its decks while the
/// engine builds them. Checking the design is not counted, nor is a run of
/// one point.
#[test]
fn a_preflight_pass_states_its_stage_and_how_far_it_has_got() {
    use rspice_app_runs::simulation::controller::PreflightStage;
    use rspice_simulation::execution::{DeckBuildProgress, PreparationProgress};

    let preparing = |prepared, total| {
        preflight_status(PreflightStage::Preparing(PreparationProgress {
            prepared,
            total,
        }))
    };
    let checking = |built, total| {
        preflight_status(PreflightStage::EngineChecking(DeckBuildProgress {
            built,
            total,
        }))
    };
    assert_eq!(
        preflight_status(PreflightStage::Checking),
        "Checking the design"
    );
    assert_eq!(preparing(0, 0), "Preparing");
    assert_eq!(preparing(1, 1), "Preparing");
    assert_eq!(preparing(3, 9), "Preparing · 3 of 9 points");
    assert_eq!(checking(0, 0), "Engine checking");
    assert_eq!(checking(0, 1), "Engine checking · 0 of 1 deck");
    assert_eq!(checking(2, 3), "Engine checking · 2 of 3 decks");
}

/// What the bar draws at each width for cells that ask for `cells`: whole
/// cells give way, in order, rather than every cell shrinking.
fn fitted(cells: &[(f32, Gives)], bar: f32) -> Vec<f32> {
    let mut widths: Vec<f32> = cells.iter().map(|(width, _)| *width).collect();
    let gives: Vec<Gives> = cells.iter().map(|(_, gives)| *gives).collect();
    fit_status_cells(&mut widths, &gives, bar);
    widths
}

/// A bar short of room gives up the engine's detail first, then shortens
/// information into the room left, which goes only when not even an ellipsis
/// of it fits, then the engine's place, the problem count never.
#[test]
fn a_narrow_bar_gives_up_room_in_order() {
    let problems = (200.0, Gives::Nothing);
    let message = (300.0, Gives::Information { least: 30.0 });
    let engine = (220.0, Gives::Detail { short: 90.0 });
    let cells = [problems, message, engine];
    assert_eq!(fitted(&cells, 800.0), [200.0, 300.0, 220.0], "all fit");
    assert_eq!(
        fitted(&cells, 650.0),
        [200.0, 300.0, 90.0],
        "the detail goes"
    );
    assert_eq!(
        fitted(&cells, 550.0),
        [200.0, 260.0, 90.0],
        "the message is cut short"
    );
    assert_eq!(
        fitted(&cells, 310.0),
        [200.0, 0.0, 90.0],
        "the message goes"
    );
    assert_eq!(
        fitted(&cells, 280.0),
        [200.0, 80.0, 0.0],
        "the engine goes, and the message has its room"
    );
    assert_eq!(fitted(&cells, 220.0), [200.0, 0.0, 0.0], "both go");
}

/// A refusal outlasts the engine's place: it keeps its width until the
/// engine has gone, then shrinks into what is left, and goes only when not
/// even its mark and an ellipsis fit.
#[test]
fn a_refusal_gives_way_last() {
    let problems = (200.0, Gives::Nothing);
    let refusal = (300.0, Gives::Problem { least: 40.0 });
    let engine = (220.0, Gives::Detail { short: 90.0 });
    let cells = [problems, refusal, engine];
    assert_eq!(fitted(&cells, 600.0), [200.0, 300.0, 90.0]);
    assert_eq!(fitted(&cells, 500.0), [200.0, 300.0, 0.0]);
    assert_eq!(fitted(&cells, 450.0), [200.0, 250.0, 0.0]);
    assert_eq!(fitted(&cells, 230.0), [200.0, 0.0, 0.0]);
}

/// The application on the Netlist page with `deck` open at 1440 by 900,
/// drawn until its check has run.
fn netlist_page(deck: &str) -> (egui::Context, RSpiceApp) {
    use crate::workbench::app::veriloga_design_tests::{
        DESKTOP, frame, open_project_app, themed_context,
    };
    let mut app = open_project_app();
    app.state.seed_test_deck(deck);
    app.state.workbench.activate(Workspace::Netlist);
    app.state.workbench.console_visible = false;
    let ctx = themed_context();
    for _ in 0..4 {
        frame(&ctx, &mut app, DESKTOP);
    }
    (ctx, app)
}

/// The status bar's cells as a frame labelled them, left to right, with
/// where each was drawn.
fn bar_cells(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
    use crate::workbench::app::veriloga_design_tests::DESKTOP;
    let mut cells: Vec<_> = output
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .filter_map(|(_, node)| {
            let bounds = node.bounds()?;
            let rect = egui::Rect::from_min_max(
                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
            );
            // A label's words are its value; a button's, its label.
            let words = node.label().or_else(|| node.value())?;
            (rect.min.y >= DESKTOP.y - 30.0 && rect.height() < 30.0)
                .then(|| (words.to_owned(), rect))
        })
        .collect();
    cells.sort_by(|a, b| a.1.min.x.total_cmp(&b.1.min.x));
    cells
}

/// On the Netlist page the context cell says where the caret stands, and
/// how much is selected, in place of the workspace's name.
#[test]
fn the_netlist_page_reports_where_the_caret_stands() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame};
    use rspice_app_workbench::workbench::framework::requests::{
        SourceEditorRequest, StandardCommand,
    };
    use rspice_app_workbench::workbench::text_editor::text_editor_commands::{
        queue_caret_position, queue_source_editor_request,
    };
    const DECK: &str = "caret fixture\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n";
    let (ctx, mut app) = netlist_page(DECK);
    let labels = |output: &egui::FullOutput| {
        bar_cells(output)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };
    let shown = labels(&frame(&ctx, &mut app, DESKTOP));
    assert!(
        shown.iter().any(|label| label == "Ln 1, Col 1"),
        "{shown:?}"
    );
    assert!(!shown.iter().any(|label| label == "Netlist"), "{shown:?}");

    let editor = app
        .state
        .workbench
        .active_source_editor
        .expect("the deck's editor is on screen")
        .id;
    queue_caret_position(&ctx, editor, 3, 4);
    frame(&ctx, &mut app, DESKTOP);
    let shown = labels(&frame(&ctx, &mut app, DESKTOP));
    assert!(
        shown.iter().any(|label| label == "Ln 3, Col 4"),
        "{shown:?}"
    );

    queue_source_editor_request(
        &ctx,
        editor,
        SourceEditorRequest::Standard(StandardCommand::SelectAll),
    );
    frame(&ctx, &mut app, DESKTOP);
    let shown = labels(&frame(&ctx, &mut app, DESKTOP));
    let all = format!(
        "Ln {}, Col 1 ({} selected)",
        DECK.lines().count() + 1,
        DECK.chars().count()
    );
    assert!(shown.contains(&all), "{all}: {shown:?}");
}

/// With every tab of the Netlist page closed nothing is open to stand a
/// caret in or to read: the bar names neither where a caret stands nor a
/// dialect.
#[test]
fn with_every_tab_closed_the_bar_names_no_caret_and_no_dialect() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame};
    use rspice_app_workbench::workbench::chrome::document_bar::close_document;
    let (ctx, mut app) = netlist_page("closing fixture\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n");
    let labels = |output: &egui::FullOutput| {
        bar_cells(output)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };
    let shown = labels(&frame(&ctx, &mut app, DESKTOP));
    assert!(
        shown.iter().any(|label| label == "Ln 1, Col 1"),
        "{shown:?}"
    );
    assert!(shown.iter().any(|label| label == "RSpice"), "{shown:?}");

    loop {
        let documents =
            rspice_app_code::workbench::chrome::document_bar::code::netlist_workspace_documents(
                app.state
                    .code
                    .netlist_tabs(&app.state.model, app.state.workbench.messages()),
            );
        let Some(tab) = documents.first().map(|document| document.id.clone()) else {
            break;
        };
        assert!(close_document(&mut app.state, &tab, &documents), "{tab:?}");
        frame(&ctx, &mut app, DESKTOP);
    }
    assert!(app.state.code.netlist.shows_nothing());
    let shown = labels(&frame(&ctx, &mut app, DESKTOP));
    assert!(
        !shown.iter().any(|label| label.starts_with("Ln ")),
        "{shown:?}"
    );
    assert!(!shown.iter().any(|label| label == "RSpice"), "{shown:?}");
}

/// On a deck the dialect cell opens the dialects a deck can declare, and
/// the one picked is declared in the deck.
#[test]
fn the_dialect_cell_declares_the_dialect_picked() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, frame_with};
    let (ctx, mut app) = netlist_page("dialect fixture\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n");
    let click = |ctx: &egui::Context, app: &mut RSpiceApp, at: egui::Pos2| {
        frame_with(ctx, app, DESKTOP, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            frame_with(
                ctx,
                app,
                DESKTOP,
                vec![egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        frame(ctx, app, DESKTOP)
    };
    let cells = bar_cells(&frame(&ctx, &mut app, DESKTOP));
    let (_, dialect) = cells
        .iter()
        .find(|(label, _)| label == "RSpice")
        .unwrap_or_else(|| panic!("the bar names the deck's dialect: {cells:?}"));
    let opened = click(&ctx, &mut app, dialect.center());
    for expected in [
        "RSpice",
        "ngspice",
        "Xyce",
        "LTspice (partial)",
        "QSPICE (partial)",
    ] {
        assert!(
            opened
                .platform_output
                .accesskit_update
                .iter()
                .flat_map(|update| update.nodes.iter())
                .any(|(_, node)| node.label() == Some(expected)),
            "missing {expected}"
        );
    }
    let ltspice = opened
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .find(|(_, node)| node.label() == Some("LTspice (partial)"))
        .and_then(|(_, node)| node.bounds())
        .expect("the menu lists LTspice");
    let at = egui::pos2(
        ((ltspice.x0 + ltspice.x1) / 2.0) as f32,
        ((ltspice.y0 + ltspice.y1) / 2.0) as f32,
    );
    click(&ctx, &mut app, at);
    for _ in 0..3 {
        frame(&ctx, &mut app, DESKTOP);
    }
    let deck = app
        .state
        .model
        .simulation
        .source
        .netlist_content
        .to_string();
    assert!(deck.contains("rspice_dialect=ltspice"), "{deck}");
}

/// A ninth bit puts D7 of a converter on the next wire, which is of another
/// net. The converter steps aside, and the status bar says that it did.
#[test]
fn the_status_bar_says_that_a_part_was_moved_to_keep_its_nets() {
    use rspice_app_state::state::{Component, ComponentType, NetLabel, Point, Wire};
    use rspice_design::schematic::converter_catalog::{
        conform_converter, converter_library_binding, converter_part,
    };
    let with_bits = |bits: u32| {
        let descriptor = converter_part("rspice.converter.adc").expect("it ships");
        let mut part = Component::new(1, ComponentType::CellInstance, Point::new(420, 320))
            .with_library_cell(converter_library_binding(descriptor))
            .with_name_value("A1", "adc");
        part.params = format!("bits={bits}");
        conform_converter(&mut part).expect("bits it takes");
        part
    };
    let (stood, now) = (with_bits(8), with_bits(9));
    let pins = stood.terminal_positions_resolved(None);
    let (_, d7) = *pins.iter().find(|(name, _)| name == "D7").expect("the pin");
    let mut app = RSpiceApp::test_instance();
    let document = app.state.model.schematic.document_mut_for_test();
    document.components = vec![stood.clone()];
    for (id, name, down) in [(2, "B", 0), (4, "A", 10)] {
        let from = Point::new(d7.x, d7.y + down);
        let to = Point::new(from.x + 60, from.y);
        document.wires.push(Wire::segment(id, from, to));
        document.net_labels.push(NetLabel::new(id + 1, to, name));
    }
    let changed = (app.state.model).replace_components(vec![(stood, now)], "edit properties");
    assert_eq!(changed, Ok(1));
    app.state.drain_notices(&egui::Context::default());
    assert_eq!(
        crate::workbench::app_state::prompt_text(&app.state.workbench),
        Some("A1 was moved to keep its nets as they were.")
    );
}
