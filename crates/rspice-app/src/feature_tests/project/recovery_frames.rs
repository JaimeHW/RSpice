//! Recovery and the launcher through whole application
//! frames: an idle frame reads no project file, lists no checkpoint
//! directory, stats no file and rebuilds no list, and checkpoint work runs
//! while the page goes on painting.

#![cfg(not(target_arch = "wasm32"))]

use rspice_ui_kit::raster::HeadlessContext as _;
use std::time::{Duration, Instant};

use egui::{Context, Modifiers, Pos2, Rect, Vec2, pos2, vec2};

use crate::workbench::RSpiceApp;
use rspice_app_project::workbench::project::open_project_launcher;
use rspice_app_project::workbench::project::workspace_state::ProjectLauncherPage;
use rspice_app_project::workbench::tools::project_launcher::PROJECT_LIST_BUILDS;
use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
use rspice_app_services::workbench::lifecycle::recovery::{DiskReads, take_disk_reads};
use rspice_app_services::workbench::lifecycle::recovery::{
    RecoveryCandidate, RecoveryCatalog, unique_temp_dir,
};
use rspice_app_services::workbench::lifecycle::recovery_checkpoint::{
    AutosaveRestoreCandidate, CheckpointBinding, CheckpointIdentity, CheckpointOwnership,
    orphan_test_checkpoint, write_checkpoint,
};
use rspice_app_state::state::{ComponentType, Point, SchematicState};

pub(super) const IDLE_FRAMES: usize = 30;
const SIZE: Vec2 = vec2(1600.0, 900.0);

/// One whole application frame, as the shell paints it, with `events`.
pub(super) fn app_frame(
    ctx: &Context,
    app: &mut RSpiceApp,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    frame_with(
        ctx,
        app,
        egui::RawInput {
            events,
            ..Default::default()
        },
    )
}

fn frame_with(ctx: &Context, app: &mut RSpiceApp, input: egui::RawInput) -> egui::FullOutput {
    ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
            ..input
        },
        |ui| {
            let ctx = ui.ctx().clone();
            app.prepare_frame(&ctx);
            app.render_frame_chrome(ui);
            app.render_frame_dialogs(&ctx);
        },
    )
}

/// A frame in which the window is asked to close, by its title bar or by the
/// exit. Returns whether it closes.
pub(super) fn close_window(ctx: &Context, app: &mut RSpiceApp) -> bool {
    let mut input = egui::RawInput::default();
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    !frame_with(ctx, app, input).viewport_output[&egui::ViewportId::ROOT]
        .commands
        .contains(&egui::ViewportCommand::CancelClose)
}

/// The frame a window that just opened is first seen on: egui lays a new
/// window out without painting it on its first frame and paints it on the
/// next.
fn first_seen(ctx: &Context, app: &mut RSpiceApp) -> egui::FullOutput {
    app_frame(ctx, app, Vec::new());
    app_frame(ctx, app, Vec::new())
}

pub(super) fn offscreen() -> Context {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    ctx
}

/// Every string a frame painted, one per line.
pub(super) fn painted(output: &egui::FullOutput) -> String {
    fn collect(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Text(shape) => {
                text.push_str(shape.galley.text());
                text.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, text);
                }
            }
            _ => {}
        }
    }
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

/// A press and release in the middle of the control `output` announced as
/// `label`: the topmost, when several are, as a reader takes the first row
/// of a list.
pub(super) fn click_on(output: &egui::FullOutput, label: &str) -> Vec<egui::Event> {
    click_where(
        output,
        |announced| announced == label,
        egui::PointerButton::Primary,
    )
}

/// A press and release of `button` in the middle of the topmost control
/// `output` announces with a label `named` picks.
pub(super) fn click_where(
    output: &egui::FullOutput,
    named: impl Fn(&str) -> bool,
    button: egui::PointerButton,
) -> Vec<egui::Event> {
    let bounds = output
        .platform_output
        .accesskit_update
        .as_ref()
        .expect("the frame publishes its tree")
        .nodes
        .iter()
        .filter_map(|(_, node)| named(node.label()?).then_some(node.bounds()?))
        .min_by(|a, b| a.y0.total_cmp(&b.y0))
        .expect("the frame announces the control");
    let at = pos2(
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    );
    vec![
        egui::Event::PointerMoved(at),
        egui::Event::PointerButton {
            pos: at,
            button,
            pressed: true,
            modifiers: Modifiers::default(),
        },
        egui::Event::PointerButton {
            pos: at,
            button,
            pressed: false,
            modifiers: Modifiers::default(),
        },
    ]
}

/// Paint until `done` holds for what was painted, as the reader's screen
/// would while background work finishes.
pub(super) fn paint_until(
    ctx: &Context,
    app: &mut RSpiceApp,
    done: impl Fn(&str) -> bool,
) -> egui::FullOutput {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let output = app_frame(ctx, app, Vec::new());
        if done(&painted(&output)) {
            return output;
        }
        assert!(
            Instant::now() < deadline,
            "the page never showed what it waited for:\n{}",
            painted(&output)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A saved, clean project in its own folder, so its checkpoints are kept
/// there and nowhere else on the machine.
pub(super) fn saved_project(label: &str) -> (RSpiceApp, std::path::PathBuf) {
    let root = unique_temp_dir(label);
    let mut app = RSpiceApp::test_instance();
    assert!(
        app.state
            .save_project_to_path(&root.join("idle.rspiceproj"))
    );
    (app, root)
}

/// The launcher's Recovery page, with a recoverable checkpoint selected over
/// a saved, clean project, says whether the comparison may open. Working
/// that out reads the saved project: once when the page first shows, once
/// more when the selection changes, and never on a frame that only paints.
#[test]
fn the_launcher_recovery_page_reads_the_saved_project_once_per_selection() {
    let (mut app, root) = saved_project("launcher-recovery-frames");
    open_project_launcher(
        &mut app.state.project,
        &mut app.state.workbench,
        &mut app.state.platform,
    );
    app.state.project.project_launcher_page = ProjectLauncherPage::Recovery;
    let second = root.join("bias.rsp.autosave");
    *app.state.platform.recovery_catalog = RecoveryCatalog::fixture(vec![
        RecoveryCandidate::fixture(root.join("amp.rsp"), root.join("amp.rsp.autosave"), "amp"),
        RecoveryCandidate::fixture(root.join("bias.rsp"), second.clone(), "bias"),
    ]);
    let ctx = offscreen();

    take_disk_reads();
    let first = first_seen(&ctx, &mut app);
    assert!(
        painted(&first).contains("Open recovery comparison"),
        "{}",
        painted(&first)
    );
    assert_eq!(take_disk_reads().project_files, 1);
    for _ in 0..IDLE_FRAMES {
        app_frame(&ctx, &mut app, Vec::new());
    }
    assert_eq!(take_disk_reads(), DiskReads::default());

    app.state.platform.recovery_catalog.select(second);
    for _ in 0..IDLE_FRAMES {
        app_frame(&ctx, &mut app, Vec::new());
    }
    assert_eq!(
        take_disk_reads(),
        DiskReads {
            project_files: 1,
            ..DiskReads::default()
        }
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The launcher looks for the recent drawings' autosaves on a background
/// thread: stating and reading them can block on a slow drive. The frame
/// that asks reads nothing and says it is looking, and the autosave is
/// listed on a later frame.
#[test]
fn the_launcher_looks_for_autosaves_off_the_frame() {
    let root = unique_temp_dir("launcher-discovery");
    let schematic_path = root.join("amp.rsch");
    let mut drawing = SchematicState::default();
    rspice_app_services::io::save_schematic(&drawing, &schematic_path, false)
        .expect("the drawing is saved");
    drawing.with_undo("Place", |schematic| {
        schematic.add_component(ComponentType::Resistor, Point::new(40, 40));
    });
    let checkpoint = write_checkpoint(&schematic_path, &drawing).expect("the autosave is written");
    orphan_test_checkpoint(&checkpoint).expect("the autosave is left as a crash leaves it");

    let mut app = RSpiceApp::test_instance();
    app.state.platform.recent_files = vec![RecentFile {
        kind: RecentKind::Schematic,
        path: schematic_path,
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
        project_name: String::new(),
    }];
    open_project_launcher(
        &mut app.state.project,
        &mut app.state.workbench,
        &mut app.state.platform,
    );
    app.state.project.project_launcher_page = ProjectLauncherPage::Recovery;
    let ctx = offscreen();

    take_disk_reads();
    let asked = first_seen(&ctx, &mut app);
    let reads = take_disk_reads();
    assert_eq!((reads.checkpoint_directories, reads.file_stats), (0, 0));
    let text = painted(&asked);
    assert!(
        text.contains("Looking for autosaves\u{2026}") || text.contains("1 component"),
        "{text}"
    );
    assert!(!text.contains("No interrupted work found"), "{text}");
    paint_until(&ctx, &mut app, |text| text.contains("1 component"));
    let _ = std::fs::remove_dir_all(root);
}

/// The launcher's project list is built when what it is filtered and sorted
/// by changes; it was built twice on every frame.
#[test]
fn the_launcher_builds_its_project_list_once_per_change() {
    let mut app = RSpiceApp::test_instance();
    let recent = |path: &str| RecentFile {
        kind: RecentKind::Project,
        path: std::path::PathBuf::from(path),
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
        project_name: String::new(),
    };
    app.state.platform.recent_files = vec![
        recent("C:/work/amplifier.rspiceproj"),
        recent("C:/work/bandgap.rspiceproj"),
        recent("C:/work/filter.rspiceproj"),
    ];
    open_project_launcher(
        &mut app.state.project,
        &mut app.state.workbench,
        &mut app.state.platform,
    );
    let ctx = offscreen();
    let builds = || PROJECT_LIST_BUILDS.with(|builds| builds.replace(0));

    builds();
    let first = first_seen(&ctx, &mut app);
    assert!(painted(&first).contains("bandgap"), "{}", painted(&first));
    for _ in 0..IDLE_FRAMES {
        app_frame(&ctx, &mut app, Vec::new());
    }
    assert_eq!(builds(), 1);

    app.state.project.project_launcher_query = "band".to_owned();
    let filtered = app_frame(&ctx, &mut app, Vec::new());
    for _ in 0..IDLE_FRAMES {
        app_frame(&ctx, &mut app, Vec::new());
    }
    assert_eq!(builds(), 1);
    let text = painted(&filtered);
    assert!(
        text.contains("bandgap") && !text.contains("amplifier"),
        "{text}"
    );
}

/// "Restore autosave?" states the autosave's time and age from when it was
/// found, not from the file on every frame: the file is gone here, and the
/// dialog still says how old the autosave is.
#[test]
fn the_restore_autosave_dialog_states_the_age_it_was_offered_with() {
    let root = unique_temp_dir("autosave-age");
    let mut app = RSpiceApp::test_instance();
    let now = rspice_app_state::time_compat::checked_unix_time_ms().expect("clock");
    app.state.platform.pending_autosave_restore = Some(AutosaveRestoreCandidate {
        source: root.join("amp.rsp"),
        checkpoint: root.join("amp.rsp.autosave"),
        binding: CheckpointBinding {
            identity: CheckpointIdentity {
                content_digest: rspice_app_state::product::ContentDigest::from_bytes([0x5a; 32]),
                byte_len: 1,
                modified_unix_ms: now - 7 * 60_000,
            },
            ownership: CheckpointOwnership::NoManifest,
            source_snapshot: None,
        },
    });
    let ctx = offscreen();

    take_disk_reads();
    let mut text = String::new();
    for _ in 0..=IDLE_FRAMES {
        text = painted(&app_frame(&ctx, &mut app, Vec::new()));
    }
    assert!(
        text.contains("Restore the autosaved drawing from "),
        "{text}"
    );
    assert!(text.contains("(7 min ago)"), "{text}");
    assert_eq!(take_disk_reads(), DiskReads::default());
    let _ = std::fs::remove_dir_all(root);
}

/// With nothing to recover, the launcher's Recovery page offers the one
/// action that applies, Safe mode, and none that acts on a selection there
/// cannot be.
#[test]
fn the_empty_launcher_recovery_page_offers_only_safe_mode() {
    let mut app = RSpiceApp::test_instance();
    open_project_launcher(
        &mut app.state.project,
        &mut app.state.workbench,
        &mut app.state.platform,
    );
    app.state.project.project_launcher_page = ProjectLauncherPage::Recovery;
    *app.state.platform.recovery_catalog = RecoveryCatalog::fixture(Vec::new());
    let ctx = offscreen();
    let shown = paint_until(&ctx, &mut app, |text| {
        text.contains("No interrupted work found")
    });
    let text = painted(&shown);
    assert!(text.contains("Safe mode\u{2026}"), "{text}");
    for dead in [
        "Discard selected autosave",
        "Open recovery comparison",
        "Save as new project",
    ] {
        assert!(
            !text.contains(dead),
            "{dead:?} offered over nothing:\n{text}"
        );
    }
}
