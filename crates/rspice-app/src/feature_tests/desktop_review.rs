//! Optional approval images. Use a dedicated test invocation with RSPICE_REVIEW_DIR set.
use crate::workbench::RSpiceApp;
use rspice_ui_kit::raster::HeadlessContext as _;

pub(crate) fn capture(app: &mut RSpiceApp, name: &str) {
    let Some(directory) = std::env::var_os("RSPICE_REVIEW_DIR") else {
        return;
    };
    let directory = std::path::PathBuf::from(directory);
    std::fs::create_dir_all(&directory).unwrap();
    let size = egui::vec2(1400., 900.);
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    // Popups belong to their window. Replay the press in this fresh context
    // once the controls have settled at the review viewport's size.
    let popup = match name {
        "mc-output-picker" => Some("Measured output"),
        "mc-edit-dropdown" => Some("Distribution"),
        _ => None,
    };
    if popup.is_some() {
        ctx.enable_accesskit();
    }
    if name == "compact" {
        ctx.data_mut(|d| {
            for title in ["Title block", "Document"] {
                d.insert_persisted(egui::Id::new(("design.sheet.section", title)), false);
            }
        });
    }
    // Advance the application clock past popup fades and carry all the
    // textures into the settled frame, as a native renderer does.
    let mut rendered = egui::FullOutput::default();
    let mut at = egui::Pos2::ZERO;
    let frames = if popup.is_some() { 10 } else { 5 };
    for frame in 0..frames {
        let events = match frame {
            5 | 6 => vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: frame == 5,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            7 => vec![egui::Event::PointerGone],
            _ => Vec::new(),
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(f64::from(frame) * 0.2),
            events,
            ..Default::default()
        };
        let output = ctx.run_headless(input, |ui| {
            app.prepare_frame(&ctx);
            app.render_frame_chrome(ui);
            app.render_frame_dialogs(&ctx);
        });
        if frame == 4
            && let Some(label) = popup
        {
            let tree = output.platform_output.accesskit_update.as_ref().unwrap();
            at = super::replay::controls(tree)
                .iter()
                .rev()
                .find(|c| c.role == egui::accesskit::Role::ComboBox && c.label.starts_with(label))
                .unwrap_or_else(|| panic!("No {label} dropdown in {name}"))
                .center;
        }
        rendered.append(output);
    }
    let canvas = rspice_ui_kit::raster::rasterize(&ctx, size, &rendered);
    let write = |stem: &str, x: std::ops::Range<usize>, y: std::ops::Range<usize>| {
        let file = std::fs::File::create(directory.join(format!("{stem}.png"))).unwrap();
        let mut encoder = png::Encoder::new(file, x.len() as u32, y.len() as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut pixels = Vec::with_capacity(3 * x.len() * y.len());
        for row in y {
            for col in x.clone() {
                let pixel = canvas.pixel(col, row).unwrap();
                pixels.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
            }
        }
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    };
    write(name, 0..canvas.width(), 0..canvas.height());
    // Native-size details for reviewing the header baseline and field alignment.
    match name {
        "mc-tabs-judged" | "mc-tabs-recorded" | "mc-draws" => {
            write(&format!("{name}-detail"), 302..1093, 80..162)
        }
        "monte-carlo-expanded" | "mc-filter" => {
            write(&format!("{name}-detail"), 302..912, 421..556)
        }
        "mc-bulk" | "mc-edit-dropdown" | "mc-editor" => {
            write(&format!("{name}-detail"), 450..950, 334..566)
        }
        _ => {}
    }
}

#[test]
fn review_first_screen() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.workspace = rspice_app_state::workbench::workspace::Workspace::Design;
    capture(&mut app, "design");
    capture(&mut app, "compact");
    app.state.project.examples_selection = Some(0);
    capture(&mut app, "examples");
}
