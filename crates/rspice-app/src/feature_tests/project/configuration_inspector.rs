//! The Configuration inspector: what it states with and without a row, and
//! that typing into it never re-resolves the design.

use crate::workbench::RSpiceApp;
use crate::workbench::examples::hierarchy_reference;
use rspice_app_project::workbench::docks::inspector::project::configuration::project_configuration;
use rspice_app_project::workbench::project::configuration_state::ConfigurationRow;
use rspice_app_state::state::{ConfigurationPlatform, ConfigurationSetOverride};
use rspice_ui_kit::raster::HeadlessContext as _;

fn reference_app() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    app
}

/// Resolve what the stage would show, as the page does every frame.
fn resolve(app: &mut RSpiceApp) {
    let state = &mut app.state;
    state.project.configuration.resolution(
        &state.model.workspace,
        &state.model.library_manager,
        &state.model.workspace.content.active_view,
        &state.model.schematic,
    );
}

/// One frame of the inspector with `events`, and every string it painted.
fn frame(ctx: &egui::Context, app: &mut RSpiceApp, events: Vec<egui::Event>) -> Vec<String> {
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 1200.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                project_configuration(ui, &mut app.state.project.configuration, &app.state.model)
            });
        },
    );
    fn collect(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Text(text) => out.push(text.galley.job.text.clone()),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, out);
                }
            }
            _ => {}
        }
    }
    let mut painted = Vec::new();
    for shape in &output.shapes {
        collect(&shape.shape, &mut painted);
    }
    painted
}

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx
}

/// With nothing selected the inspector states the configuration: whether
/// runs use it, its top cell, its DUT, what a cell without a view does, and
/// its views with the ones it stops at.
#[test]
fn with_nothing_selected_it_states_the_configuration() {
    let mut app = reference_app();
    resolve(&mut app);
    let painted = frame(&context(), &mut app, Vec::new());
    for fact in [
        "Used for runs",
        "Yes",
        "Top cell",
        "DUT",
        "Cell without a view",
        "Views, first match wins",
        "Stop",
        "schematic",
        "+ Add view",
    ] {
        assert!(
            painted.iter().any(|text| text == fact),
            "{fact:?} not in {painted:#?}"
        );
    }
}

/// On Default the inspector states the built-in facts in the same rows, the
/// instance's own view first in the list, and offers nothing to change.
#[test]
fn on_default_it_states_the_built_in_facts() {
    let mut app = RSpiceApp::test_instance();
    let project = &app.state.model.workspace.content.project;
    let top = format!("{}/{}/schematic", project.root_library, project.top_cell);
    resolve(&mut app);
    let painted = frame(&context(), &mut app, Vec::new());
    for fact in [
        "Used for runs",
        "Yes",
        top.as_str(),
        "Not set",
        "Stop netlisting",
        "instance's own view",
        "extracted",
        "spice",
        "The netlister goes no deeper at an instance's own view when that is a view of type \
         spice, verilog, veriloga, verilogams, systemverilog or extracted.",
    ] {
        assert!(
            painted.iter().any(|text| text == fact),
            "{fact:?} not in {painted:#?}"
        );
    }
    assert!(!painted.iter().any(|text| text == "+ Add view"));
}

/// A pattern is typed into a buffer; only Enter commits it, so the design is
/// resolved again once, not once per keystroke.
#[test]
fn typing_a_pattern_resolves_the_design_only_when_it_commits() {
    let mut app = reference_app();
    let catalog = app.state.model.workspace.content.configuration_sets.clone();
    let id = catalog.active_configuration_id().unwrap();
    assert!(
        app.state
            .project
            .configuration
            .edit(&catalog, id, |definition| {
                definition.overrides.push(ConfigurationSetOverride {
                    instance_path: "/*".to_owned(),
                    executable_views: vec!["schematic".to_owned()],
                    stop_view: None,
                    eligible_platforms: ConfigurationPlatform::ALL.to_vec(),
                    target: None,
                });
            })
    );
    let patterns = |app: &RSpiceApp| {
        app.state
            .project
            .configuration
            .definition(&catalog, id)
            .unwrap()
            .overrides
            .iter()
            .map(|binding| binding.instance_path.clone())
            .collect::<Vec<_>>()
    };
    app.state.project.configuration.row = Some(ConfigurationRow::Pattern("/*".to_owned()));
    resolve(&mut app);
    let builds = app.state.project.configuration.resolution_builds();
    let ctx = context();
    frame(&ctx, &mut app, Vec::new());
    let field = egui::Id::new(("configuration-field", "pattern-/*"));
    ctx.memory_mut(|memory| memory.request_focus(field));
    for keystroke in ["/", "X", "1"] {
        frame(
            &ctx,
            &mut app,
            vec![egui::Event::Text(keystroke.to_owned())],
        );
        resolve(&mut app);
    }
    assert_eq!(
        app.state
            .project
            .configuration
            .field_edit
            .as_ref()
            .map(|edit| edit.text.as_str()),
        Some("/*/X1")
    );
    assert!(patterns(&app).contains(&"/*".to_owned()));
    assert_eq!(app.state.project.configuration.resolution_builds(), builds);

    frame(
        &ctx,
        &mut app,
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    resolve(&mut app);
    assert!(
        patterns(&app).contains(&"/*/X1".to_owned()),
        "{:?}",
        patterns(&app)
    );
    assert_eq!(
        app.state.project.configuration.resolution_builds(),
        builds + 1
    );
}
