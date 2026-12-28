//! The Simulation page's results folder over a whole application.

use std::time::{Duration, Instant};

use crate::feature_tests::settings::preferences_dialogs;
use crate::workbench::app_state::AppState;
use egui::accesskit::{Node, NodeId, Role};
use rspice_app_settings::workbench::app::dialogs::preferences::preference_pages::simulation;
use rspice_ui_kit::raster::HeadlessContext as _;

fn frame(
    ctx: &egui::Context,
    state: &mut AppState,
    events: Vec<egui::Event>,
) -> Vec<(NodeId, Node)> {
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1_000.0, 900.0),
            )),
            events,
            ..egui::RawInput::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                simulation::page(ui, &mut preferences_dialogs(state));
            });
        },
    );
    output
        .platform_output
        .accesskit_update
        .map(|update| update.nodes)
        .unwrap_or_default()
}

/// Type `folder` into the row's field in place of what it holds, and leave it.
fn name_folder(ctx: &egui::Context, state: &mut AppState, folder: &str) {
    let nodes = frame(ctx, state, Vec::new());
    let field = nodes
        .iter()
        .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some("Results folder"))
        .and_then(|(_, node)| node.bounds())
        .expect("the page has the results folder's field");
    let at = egui::pos2(
        (field.x0 + 10.0) as f32,
        ((field.y0 + field.y1) * 0.5) as f32,
    );
    for pressed in [true, false] {
        frame(
            ctx,
            state,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    let key = |key, modifiers| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    // A keyboard types no empty text: what was selected is deleted.
    let typed = if folder.is_empty() {
        key(egui::Key::Delete, egui::Modifiers::NONE)
    } else {
        egui::Event::Text(folder.to_owned())
    };
    frame(
        ctx,
        state,
        vec![key(egui::Key::A, egui::Modifiers::COMMAND)],
    );
    frame(ctx, state, vec![typed]);
    frame(
        ctx,
        state,
        vec![key(egui::Key::Enter, egui::Modifiers::NONE)],
    );
}

/// Draw the page until `done` says so of what it shows.
fn until(
    ctx: &egui::Context,
    state: &mut AppState,
    mut done: impl FnMut(&AppState, &[String]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let shown: Vec<String> = frame(ctx, state, Vec::new())
            .iter()
            .filter_map(|(_, node)| node.label().or_else(|| node.value()).map(str::to_owned))
            .collect();
        if done(state, &shown) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the page never said so: {shown:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A folder typed into the row is kept once a file could be written there. One
/// that takes none is refused with the reason and the folder that was stays;
/// emptied, the results go to the user's cache folder again.
#[test]
fn a_results_folder_is_kept_once_it_takes_a_file_and_refused_with_the_reason_otherwise() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut state = AppState::default();
    let root = std::env::temp_dir().join(format!("rspice-folder-row-{}", uuid::Uuid::new_v4()));
    let good = root.join("results");
    std::fs::create_dir_all(&root).expect("a scratch folder");

    name_folder(&ctx, &mut state, &good.display().to_string());
    until(&ctx, &mut state, |state, _| {
        state.model.preferences.results_folder() == Some(good.as_path())
    });

    // A file stands where the folder would be.
    let taken = root.join("taken");
    std::fs::write(&taken, b"").expect("a file");
    name_folder(&ctx, &mut state, &taken.display().to_string());
    until(&ctx, &mut state, |_, shown| {
        shown
            .iter()
            .any(|text| text.starts_with("Results cannot be written there: "))
    });
    assert_eq!(
        state.model.preferences.results_folder(),
        Some(good.as_path())
    );

    name_folder(&ctx, &mut state, "results");
    until(&ctx, &mut state, |_, shown| {
        shown
            .iter()
            .any(|text| text == "Name the results folder by its full path.")
    });
    assert_eq!(
        state.model.preferences.results_folder(),
        Some(good.as_path())
    );

    name_folder(&ctx, &mut state, "");
    until(&ctx, &mut state, |state, _| {
        state.model.preferences.results_folder().is_none()
    });
    std::fs::remove_dir_all(&root).expect("the scratch folder goes");
}
