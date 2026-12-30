//! The Window menu's window forms.

use crate::workbench::RSpiceApp;
use egui::Context;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::dialogs::window_session::*;
use rspice_app_workbench::workbench::lifecycle::window_session::Screens;
use rspice_app_workbench::workbench::state::workbench_session::{
    PlotPlacement, WorkspaceLayoutState,
};
use rspice_ui_kit::raster::HeadlessContext as _;

/// Detach and New window are command forms: each fact and choice on the
/// label grid, the choices kit selects, Cancel and Esc close. They had a
/// Monitor dropdown whose one entry did nothing, labels to the right of
/// their dropdowns, and the document in a bordered box over a sentence that
/// was true of every detach.
#[test]
fn the_window_workflows_are_command_forms_without_a_monitor_row() {
    for (workflow, rows) in [
        (WindowWorkflow::DetachDocument, ["Document", "Destination"]),
        (WindowWorkflow::NewApplicationWindow, ["Content", "Layout"]),
    ] {
        let ctx = Context::default();
        ctx.enable_accesskit();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut app = RSpiceApp::test_instance();
        open_window_workflow(&mut app, workflow);
        let input = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let mut nodes = std::collections::HashMap::new();
        for _ in 0..3 {
            let output = ctx.run_headless(input(Vec::new()), |ctx| {
                render_window_session_dialog(&mut app, ctx);
            });
            if let Some(update) = output.platform_output.accesskit_update {
                nodes.extend(update.nodes);
            }
        }
        let says = |text: &str| {
            nodes.values().any(|node| {
                node.label().is_some_and(|label| label == text)
                    || node.value().is_some_and(|value| value == text)
            })
        };
        for row in rows {
            assert!(says(row), "{workflow:?} has no {row} row");
        }
        assert!(says("Cancel"), "{workflow:?} has no Cancel");
        assert!(
            !says("Monitor"),
            "{workflow:?} offers a Monitor that does nothing"
        );
        assert!(!says("Working state remains owned by this project."));

        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = ctx.run_headless(input(vec![escape]), |ctx| {
            render_window_session_dialog(&mut app, ctx);
        });
        assert!(
            !app.state.workbench.window_session_dialog.open,
            "Esc closes {workflow:?}"
        );
    }
}

/// Window ▸ Move document to ▸ New window… gives the document a window of
/// its own while another window is open. Its form's Destination started on
/// that other window, so the document moved into it and no window opened.
#[test]
fn move_document_to_new_window_opens_one_beside_another_window() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let other = app.state.workbench.window_session.create_window(
        "Review bench",
        Workspace::Project,
        WorkspaceLayoutState::default(),
        false,
    );
    open_window_workflow(&mut app, WindowWorkflow::DetachDocument);
    let frame = |app: &mut RSpiceApp, events: Vec<egui::Event>| {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ctx| render_window_session_dialog(app, ctx),
        );
        output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default()
    };
    let mut detach = None;
    for _ in 0..3 {
        for (_, node) in frame(&mut app, Vec::new()) {
            if node.label() == Some("Detach document")
                && let Some(bounds) = node.bounds()
            {
                detach = Some(egui::pos2(
                    ((bounds.x0 + bounds.x1) / 2.0) as f32,
                    ((bounds.y0 + bounds.y1) / 2.0) as f32,
                ));
            }
        }
    }
    let at = detach.expect("the form's Detach document");
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&mut app, vec![egui::Event::PointerMoved(at)]);
    frame(&mut app, vec![button(true)]);
    frame(&mut app, vec![button(false)]);

    let session = &app.state.workbench.window_session;
    assert!(!app.state.workbench.window_session_dialog.open);
    assert_eq!(session.windows().count(), 3, "the document has its own");
    assert!(
        session
            .state(other)
            .expect("the other window")
            .documents
            .is_empty(),
        "and nothing moved into the other window"
    );
}

/// Two detached windows and the plot's own, the second detached one where no
/// monitor is, with `workflow` open.
fn app_with_detached_windows(workflow: WindowWorkflow) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.plot_window.placement = PlotPlacement::Window;
    app.state.workbench.plot_put_away = false;
    let session = &mut app.state.workbench.window_session;
    session.set_screens(Screens {
        monitors: vec![egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1_920.0, 1_080.0),
        )],
        main: None,
    });
    for title in ["Review bench", "Plots"] {
        let id = session.create_window(
            title,
            Workspace::Design,
            WorkspaceLayoutState::default(),
            false,
        );
        if title == "Plots" {
            session
                .state_mut(id)
                .expect("the window just created")
                .bounds
                .position = Some([2_300.0, 140.0]);
        }
    }
    open_window_workflow(&mut app, workflow);
    app
}

/// Every label and value the window session dialog exposes after three
/// frames at the desktop size.
fn window_dialog_texts(ctx: &Context, app: &mut RSpiceApp) -> Vec<String> {
    let mut nodes = std::collections::HashMap::new();
    for _ in 0..3 {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                ..egui::RawInput::default()
            },
            |ctx| render_window_session_dialog(app, ctx),
        );
        if let Some(update) = output.platform_output.accesskit_update {
            nodes.extend(update.nodes);
        }
    }
    nodes
        .values()
        .flat_map(|node| [node.label(), node.value()])
        .flatten()
        .map(str::to_owned)
        .collect()
}

/// Consolidate and monitor recovery are command forms over the detached
/// windows. Each opened on a paragraph that said the same thing every
/// time, over a striped table with a constant "remove detached window"
/// column, and a refusal printed under the table in red.
#[test]
fn consolidate_and_recovery_are_command_forms_without_explainers() {
    for (workflow, rows) in [
        (
            WindowWorkflow::ConsolidateWindows,
            vec!["Windows", "Review bench, Plots", "Documents"],
        ),
        (
            WindowWorkflow::MonitorRecovery,
            vec![
                "Review bench",
                "Plots \u{00b7} off screen",
                "Plot",
                "Keep restored windows on screen",
            ],
        ),
    ] {
        let ctx = Context::default();
        ctx.enable_accesskit();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut app = app_with_detached_windows(workflow);
        let texts = window_dialog_texts(&ctx, &mut app);
        for row in rows {
            assert!(
                texts.iter().any(|text| text == row),
                "{workflow:?} has no {row}: {texts:?}"
            );
        }
        assert!(texts.iter().any(|text| text == "Cancel"));
        for explainer in [
            "All detached documents return",
            "Recovery changes window geometry only",
            "remove detached window",
        ] {
            assert!(
                !texts.iter().any(|text| text.contains(explainer)),
                "{workflow:?} explains itself: {explainer}"
            );
        }

        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                events: vec![escape],
                ..egui::RawInput::default()
            },
            |ctx| render_window_session_dialog(&mut app, ctx),
        );
        assert!(
            !app.state.workbench.window_session_dialog.open,
            "Esc closes {workflow:?}"
        );
    }
}

/// Recovering puts back the windows on no monitor, the plot's own among
/// them, and leaves the others where the reader has them.
#[test]
fn recovery_starts_on_the_windows_no_monitor_shows() {
    use rspice_app_workbench::workbench::app::dialogs::window_session::RecoverableWindow;

    let selected = |app: &RSpiceApp| {
        app.state
            .workbench
            .window_session_dialog
            .recovery_selected
            .iter()
            .copied()
            .collect::<Vec<_>>()
    };
    let mut app = app_with_detached_windows(WindowWorkflow::MonitorRecovery);
    let plots = app
        .state
        .workbench
        .window_session
        .windows()
        .find(|(_, window)| window.title == "Plots")
        .map(|(id, _)| RecoverableWindow::Application(id))
        .expect("the window on no monitor");
    assert_eq!(selected(&app), [plots]);

    app.state.workbench.plot_window.bounds.position = Some([2_600.0, 200.0]);
    open_window_workflow(&mut app, WindowWorkflow::MonitorRecovery);
    assert_eq!(selected(&app), [plots, RecoverableWindow::Plot]);
}

/// With nothing detached there is nothing to consolidate, and the footer
/// says so before the primary runs into an error.
#[test]
fn consolidate_with_nothing_detached_refuses_before_running() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    open_window_workflow(&mut app, WindowWorkflow::ConsolidateWindows);
    let texts = window_dialog_texts(&ctx, &mut app);
    assert!(
        texts.iter().any(|text| text == "No window is detached."),
        "no refusal over the footer: {texts:?}"
    );
    // The body states the fact the refusal is about rather than standing empty.
    assert!(texts.iter().any(|text| text == "None"), "{texts:?}");
}
