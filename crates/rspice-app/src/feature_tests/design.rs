//! The design feature observed through a whole application: each dialog it
//! draws, opened as its command opens it and drawn by the real frame through
//! the feature's own context.

mod armed_array_requests;
mod armed_move_requests;
mod armed_stretch_requests;
mod bulk_edit;
mod bus_tap_placement_drawn;
mod canvas;
mod canvas_input;
mod canvas_keyboard;
mod canvas_shortcuts;
mod cell_deletion_transactions;
mod context_menu;
mod create_array;
mod create_model_bound_symbol;
mod create_model_bound_symbol_drawn;
mod create_symbol_drawn;
mod cross_probe;
mod current_finding_marks;
mod design_checks;
mod design_note_placement_drawn;
mod design_review_comments;
mod design_surface_drawn;
mod documentation_shapes_drawn;
mod drag_work;
mod engineering_table_drawn;
mod find_replace;
mod gestures;
mod gestures_drawn;
mod hierarchy_create;
mod hierarchy_descend;
mod hierarchy_descend_drawn;
mod hierarchy_net_highlight;
mod import_workflow;
mod inline_instance;
mod inline_instance_drawn;
mod inspector;
mod inspector_drawn;
mod inspector_form_drawn;
mod inspector_selection;
mod inspector_veriloga_modules;
mod inspector_veriloga_modules_drawn;
mod instance_text_drawn;
mod layout_editor_drawn;
mod library_transactions;
mod mobile_controls;
mod mobile_controls_drawn;
mod model_bound_symbol_editor;
mod navigator;
mod navigator_drawn;
mod navigator_rails;
mod navigator_shelf;
mod navigator_shelf_search;
mod net_highlight;
mod net_label_placement_drawn;
mod object_properties_drawn;
mod physical_layout_transactions;
mod pin_port_placement_drawn;
mod probe_setup_step;
mod property_dialog_drawn;
mod property_display_drawn;
mod property_edit;
mod raster_review;
mod rename;
mod rename_transactions;
mod renumber;
mod replace_instance_drawn;
mod rule_setup_drawn;
mod scene;
mod schematic_pick;
mod selection_after_undo;
mod selection_drag;
mod selection_move;
mod selection_rename_drawn;
mod selection_stretch;
mod sheet_membership;
mod shelf;
mod show_in_netlist;
mod stimulus_browser;
mod stimulus_browser_drawn;
mod stimulus_link_drawn;
mod stimulus_placement;
mod stimulus_surface;
mod stimulus_surface_drawn;
mod symbol_actions;
pub(super) mod symbol_actions_drawn;
mod symbol_canvas_drafts;
mod symbol_definition;
mod symbol_drawing_drawn;
mod symbol_from_schematic;
mod symbol_in_place;
mod symbol_in_place_drawn;
mod symbol_inspector;
mod symbol_inspector_drawn;
mod symbol_pin_checks;
mod symbol_pin_table_drawn;
mod symbol_project_data;
mod symbol_schematic_pins_drawn;
mod symbol_surface_requests;
mod symbol_touch;
mod toolbar_lane_drawn;
mod touch_flow;
mod transient_annotations;
mod typed_distance;
mod visibility_options_drawn;
mod wiring;
mod wiring_acceptance;

use egui::accesskit::{Node, Role};
use egui::{Context, Rect, pos2, vec2};

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use crate::workbench::features::{self, Registered};
use rspice_app_design::workbench::design::DesignFeature;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_design::workbench::design::test_host::DesignTestHost;
use rspice_app_state::state::{
    Cell, CellViewRef, Component, ComponentType, Library, LibraryCellInstance,
    ModelBoundSymbolDefinition, Point, SymbolDefinitionImport, View, ViewType,
};
use rspice_app_state::workbench::workspace::Workspace;

use super::replay::Replay;

/// A whole application on the Design workspace of an open project.
fn design_app() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    app
}

/// A whole application made of the design test host: its four fields moved
/// into a new application. The host's `Default` and one-liners are
/// `AppState`'s own lines, so a fixture built on the host makes the
/// application the same fixture made on `AppState`, for a test that reads
/// past the host.
pub(crate) fn app_state_of(host: DesignTestHost) -> AppState {
    let DesignTestHost {
        design,
        model,
        workbench,
        runs,
    } = host;
    let mut state = AppState::default();
    state.design = design;
    state.model = model;
    state.workbench = workbench;
    state.runs = runs;
    state
}

pub(crate) fn state_with_work_cell(cell_name: &str) -> AppState {
    let mut state = AppState::default();
    let mut library = Library::new("work");
    let mut cell = Cell::new(cell_name);
    cell.add_view(View::new("schematic", ViewType::Schematic));
    library.add_cell(cell);
    state.model.library_manager.add_library(library);
    state.open_workspace_view(CellViewRef::new("work", cell_name, "schematic"));
    state
}

/// [`state_with_populated_user_library`](rspice_app_design::workbench::app::actions::workspace::tests::state_with_populated_user_library)
/// made a whole application.
pub(crate) fn state_with_populated_user_library() -> AppState {
    app_state_of(
        rspice_app_design::workbench::app::actions::workspace::tests::state_with_populated_user_library(),
    )
}

/// A cell view with two sheets
/// ([`seed_two_sheets`](rspice_app_design::schematic::view::sheet_visibility::seed_two_sheets))
/// in a new whole application.
fn two_sheet_state(active_ids: &[u64], hidden_ids: &[u64]) -> AppState {
    let mut state = AppState::default();
    rspice_app_design::schematic::view::sheet_visibility::seed_two_sheets(
        &mut state.model,
        active_ids,
        hidden_ids,
    );
    state
}

/// The application made of a new host is a new application, on the four
/// fields the host lends. A map's `Debug` order is its own per instance, so
/// the state is compared by its sorted lines; the model, which has no
/// `Debug`, by the session it writes. A new session mints its own project,
/// plan and source identities, so those are compared by where each recurs,
/// not by value.
#[test]
fn the_application_made_of_a_new_host_is_a_new_application() {
    fn lines(value: &impl std::fmt::Debug) -> Vec<String> {
        let mut lines = format!("{value:#?}")
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        lines.sort();
        lines
    }
    fn session(state: &AppState) -> serde_json::Value {
        fn is_identity(text: &str) -> bool {
            text.len() == 36
                && text.char_indices().all(|(index, c)| match index {
                    8 | 13 | 18 | 23 => c == '-',
                    _ => c.is_ascii_hexdigit(),
                })
        }
        fn renumber(value: &mut serde_json::Value, seen: &mut Vec<String>) {
            match value {
                serde_json::Value::String(text) if is_identity(text) => {
                    let ordinal = match seen.iter().position(|id| id == text) {
                        Some(ordinal) => ordinal,
                        None => {
                            seen.push(text.clone());
                            seen.len() - 1
                        }
                    };
                    *text = format!("identity {ordinal}");
                }
                serde_json::Value::Array(items) => {
                    items.iter_mut().for_each(|item| renumber(item, seen));
                }
                serde_json::Value::Object(fields) => {
                    fields.values_mut().for_each(|item| renumber(item, seen));
                }
                _ => {}
            }
        }
        let mut session = serde_json::to_value(state).expect("the session serializes");
        renumber(&mut session, &mut Vec::new());
        session
    }
    let made = app_state_of(DesignTestHost::default());
    let new = AppState::default();

    assert_eq!(lines(&made.design), lines(&new.design));
    assert_eq!(lines(&made.workbench), lines(&new.workbench));
    assert_eq!(lines(&made.runs), lines(&new.runs));
    assert_eq!(session(&made), session(&new));
}

/// Place a resistor on the open schematic; its id.
fn resistor(app: &mut RSpiceApp, at: Point) -> u64 {
    app.state
        .model
        .schematic
        .add_component(ComponentType::Resistor, at)
}

/// Three frames of the whole application; the last one's AccessKit nodes.
fn frame_nodes(app: &mut RSpiceApp) -> Vec<Node> {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut frame = eframe::Frame::_new_kittest();
    let mut nodes = Vec::new();
    for pass in 1..=3 {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1440.0, 900.0))),
                time: Some(f64::from(pass) * 0.1),
                focused: true,
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
        nodes = output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default();
    }
    nodes.into_iter().map(|(_, node)| node).collect()
}

/// Three frames of the whole application; whether the last one drew a
/// dialog titled `title`.
fn draws_dialog(app: &mut RSpiceApp, title: &str) -> bool {
    frame_nodes(app)
        .iter()
        .any(|node| node.role() == Role::Dialog && node.label() == Some(title))
}

/// How many of the last of three frames' nodes are labelled `label`.
fn labelled(app: &mut RSpiceApp, label: &str) -> usize {
    frame_nodes(app)
        .iter()
        .filter(|node| node.label() == Some(label))
        .count()
}

#[test]
fn place_bus_tap_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::PlaceBusTap.key());
    assert!(draws_dialog(&mut app, "Place bus tap"));
    assert!(app.state.design.bus_tap.open);
}

/// The net label is an entry on the canvas, not a dialog: the card it draws
/// carries its title.
#[test]
fn net_label_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    let before = labelled(&mut app, "Net label");
    let dialog_modal_open = app.state.dialog_modal_open();
    assert!(rspice_app_design::workbench::app::dialogs::placement::net_label::open_net_label_placement_in(
        &mut app.state.design.net_label_placement,
        &mut app.state.model,
        &mut app.state.workbench,
        dialog_modal_open,
        Point::new(0, 0)
    ));
    assert_eq!(labelled(&mut app, "Net label"), before + 1);
    assert!(app.state.design.net_label_placement.open);
}

#[test]
fn create_pins_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::PlacePin.key());
    assert!(draws_dialog(&mut app, "Create pins"));
    assert!(app.state.design.pin_port.open);
}

#[test]
fn place_text_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::PlaceText.key());
    assert!(draws_dialog(&mut app, "Place text or design note"));
    assert!(app.state.design.design_note.open);
}

/// Each Place, Shape command arms its shape at once: the frame draws no
/// dialog to ask which, and the toolbar carries the Shape flyout.
#[test]
fn each_shape_command_arms_its_shape_with_no_dialog() {
    for command in [
        DesignCommand::PlaceRectangle,
        DesignCommand::PlaceLine,
        DesignCommand::PlacePolygon,
        DesignCommand::PlaceArc,
        DesignCommand::PlaceCallout,
    ] {
        let mut app = design_app();
        app.execute_command_key(command.key());
        let editor = &app.state.model.schematic.session.editor;
        assert_eq!(
            editor.tool,
            rspice_app_state::state::Tool::DocumentationShape,
            "{command:?}"
        );
        assert_eq!(
            editor
                .pending_documentation_shape
                .as_ref()
                .map(|pending| pending.kind),
            command.documentation_shape(),
            "{command:?}"
        );
        let nodes = frame_nodes(&mut app);
        assert!(
            !nodes.iter().any(|node| node.role() == Role::Dialog),
            "{command:?} opens no dialog"
        );
        assert!(
            nodes.iter().any(|node| node.label() == Some("Draw shape")),
            "the toolbar carries the Shape flyout"
        );
    }
}

#[test]
fn create_array_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    let id = resistor(&mut app, Point::new(0, 0));
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_only_component(id);
    app.execute_command_key(DesignCommand::ArraySelection.key());
    assert!(draws_dialog(&mut app, "Create array"));
    assert!(app.state.design.array_selection.open);
}

#[test]
fn net_label_properties_open_and_draw_in_the_frame() {
    let mut app = design_app();
    let label = app
        .state
        .model
        .schematic
        .add_net_label(Point::new(0, 0), "sense".to_owned());
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_only_net_label(label);
    app.execute_command_key(DesignCommand::ObjectProperties.key());
    assert!(draws_dialog(&mut app, "Net label properties"));
    assert!(app.state.design.object_properties.open);
}

#[test]
fn rename_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    let id = resistor(&mut app, Point::new(0, 0));
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_only_component(id);
    app.execute_command_key(DesignCommand::RenameSelection.key());
    assert!(draws_dialog(&mut app, "Rename"));
    assert!(app.state.design.rename_selection.open);
}

/// Find and replace is the Navigator's Find with its Replace row unfolded:
/// the Navigator comes forward with the search box focused, and no dialog
/// covers the canvas the hits are shown on.
#[test]
fn find_and_replace_unfolds_the_navigators_replace_row() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::FindReplace.key());
    assert!(app.state.design.find_replace.replacing);
    assert!(app.state.workbench.navigator_visible);
    assert!(
        app.state
            .workbench
            .outbox
            .peek::<rspice_app_workbench::workbench::framework::requests::FocusNavigatorSearch>()
            .is_some()
    );
    assert!(!draws_dialog(&mut app, "Find and replace"));
}

/// Find works on a view that can only be read; it is Replace that says why
/// nothing there changes.
#[test]
fn find_and_replace_is_offered_on_a_read_only_view() {
    let mut app = design_app();
    app.state.model.schematic.session.read_only = true;
    assert!(app.command_key_enabled(DesignCommand::FindReplace.key()));
}

/// Properties over several instances opens no second form: it brings the
/// inspector forward, whose panel for the selection edits what they share.
#[test]
fn properties_on_several_instances_brings_the_inspector_forward() {
    let mut app = design_app();
    let first = resistor(&mut app, Point::new(0, 0));
    let second = resistor(&mut app, Point::new(100, 0));
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_component(first);
    selection.select_component(second);
    app.state.workbench.inspector_visible = false;
    // The window lays out once, wide enough to dock the inspector.
    assert!(labelled(&mut app, "2 selected") == 0);
    app.execute_command_key(DesignCommand::ObjectProperties.key());
    assert!(app.state.workbench.inspector_visible);
    assert_eq!(
        app.state.workbench.drawer, None,
        "the docked inspector opens no drawer over itself"
    );
    assert!(!draws_dialog(&mut app, "Properties"));
    assert!(
        labelled(&mut app, "2 selected") > 0,
        "the inspector shows the set"
    );
}

#[test]
fn grid_snap_and_routing_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::GridSnapRouting.key());
    assert!(draws_dialog(&mut app, "Grid, snap and wire routing"));
    assert!(app.state.design.grid_snap_routing.open);
}

#[test]
fn display_options_open_and_draw_in_the_frame() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::VisibilityOptions.key());
    assert!(draws_dialog(&mut app, "Display options"));
    assert!(app.state.design.schematic_visibility_dialog.open);
}

/// An instance of a schematic cell placed on the open schematic and
/// selected; the master it descends into.
fn selected_hierarchy_instance(app: &mut RSpiceApp) -> CellViewRef {
    let mut cell = Cell::new("afe_core");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    let mut library = Library::new("hierarchy_test");
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    let mut instance =
        Component::new(91, ComponentType::CellInstance, Point::new(100, 100)).with_library_cell(
            LibraryCellInstance::new("hierarchy_test", "afe_core", "schematic"),
        );
    instance.name = "XAFE".to_owned();
    let schematic = &mut app.state.model.schematic;
    schematic.document_mut_for_test().components.push(instance);
    schematic.session.editor.selection.select_only_component(91);
    CellViewRef::new("hierarchy_test", "afe_core", "schematic")
}

#[test]
fn descend_into_hierarchy_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    selected_hierarchy_instance(&mut app);
    app.execute_command_key(DesignCommand::DescendHierarchy.key());
    assert!(draws_dialog(&mut app, "Descend into hierarchy"));
    assert!(app.state.design.descend_hierarchy.open);
}

/// A descent chosen in a frame is carried out in that frame: the master
/// opens, the dialog closes and the status bar says so.
#[test]
fn a_descent_is_carried_out_in_the_frame_it_is_chosen() {
    let mut app = design_app();
    let child = selected_hierarchy_instance(&mut app);
    app.execute_command_key(DesignCommand::DescendHierarchy.key());
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut frame = eframe::Frame::_new_kittest();
    let mut run = |app: &mut RSpiceApp, time: f64, events: Vec<egui::Event>| {
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1440.0, 900.0))),
                time: Some(time),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut frame),
        );
    };
    run(&mut app, 0.1, Vec::new());
    run(&mut app, 0.2, Vec::new());
    assert!(app.state.design.descend_hierarchy.open);
    assert_ne!(app.state.model.workspace.content.active_view, child);
    // The form's first control takes the caret, and a focused control keeps
    // Enter for itself; with nothing focused, Enter is the primary.
    ctx.memory_mut(|memory| {
        if let Some(id) = memory.focused() {
            memory.surrender_focus(id);
        }
    });
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: Some(egui::Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    run(&mut app, 0.3, vec![enter]);
    assert_eq!(app.state.model.workspace.content.active_view, child);
    assert!(!app.state.design.descend_hierarchy.open);
    assert_eq!(
        app.state.prompt_text(),
        Some("Entered hierarchy_test/afe_core/schematic.")
    );
}

#[test]
fn import_symbol_definition_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    rspice_app_design::workbench::app::dialogs::symbol_definition::open_symbol_import_dialog(
        &mut app.state.design.symbol_import,
        &app.state.model,
        &mut app.state.workbench,
        &app.state.platform,
    );
    assert!(draws_dialog(&mut app, "Import symbol definition"));
    assert!(app.state.design.symbol_import.open);
}

#[test]
fn the_component_form_designer_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    let library_name = app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();
    let template = ModelBoundSymbolDefinition::review_only(&library_name, "review_form");
    let imported = SymbolDefinitionImport::from_bytes(
        br#"<svg><rect x="0" y="0" width="40" height="20"/></svg>"#,
        "review.svg",
        Some(template),
    )
    .expect("typed review definition");
    let library = app
        .state
        .model
        .library_manager
        .get_library_mut(&library_name)
        .expect("project library");
    rspice_app_state::state::prepare_symbol_construction(&imported.definition, library)
        .expect("construction plan")
        .commit(library)
        .expect("commit definition");
    app.state
        .model
        .library_manager
        .select_view(&library_name, "review_form", "symbol");
    rspice_app_design::workbench::app::dialogs::symbol_definition::open_symbol_parameter_form_dialog(
        &mut app.state.design.symbol_parameter_form,
        &app.state.model,
        &mut app.state.workbench,
        &app.state.platform,
    );
    assert!(draws_dialog(&mut app, "Open component form designer"));
    assert!(app.state.design.symbol_parameter_form.open);
}

#[test]
fn design_review_comments_open_and_draw_in_the_frame() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::ReviewComments.key());
    assert!(draws_dialog(&mut app, "Design review comments"));
    assert!(app.state.design.design_review_comments.open);
}

#[test]
fn design_rule_setup_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    app.execute_command_key(DesignCommand::RuleSetup.key());
    assert!(draws_dialog(&mut app, "Design rule setup"));
    assert!(app.state.design.rule_setup.open);
}

#[test]
fn bulk_edit_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    resistor(&mut app, Point::new(100, 100));
    app.execute_command_key(DesignCommand::SelectionBulkEdit.key());
    assert!(draws_dialog(&mut app, "Bulk edit"));
    assert!(app.state.design.selection_bulk_edit.open);
}

#[test]
fn engineering_table_view_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    resistor(&mut app, Point::new(100, 100));
    app.execute_command_key(DesignCommand::EngineeringTableView.key());
    assert!(draws_dialog(&mut app, "Object table"));
    assert!(app.state.design.engineering_table.open);
}

#[test]
fn stimulus_link_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePulse, Point::new(100, 100));
    let reference = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .expect("the source is placed")
        .spice_instance_name();
    rspice_app_design::workbench::app::dialogs::stimulus_link::open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        rspice_app_design::workbench::app::dialogs::stimulus_link::StimulusLinkMode::Extract,
    )
    .expect("the save dialog opens");
    assert!(draws_dialog(
        &mut app,
        &format!("Save {reference} as a definition")
    ));
    assert!(app.state.design.stimulus_link.open);
}

#[test]
fn create_model_bound_symbol_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    rspice_app_design::workbench::app::dialogs::create_model_bound_symbol::open_create_model_bound_symbol_dialog(
        &mut app.state.design.create_model_bound_symbol,
        &app.state.model,
        &mut app.state.workbench,
        app.state.models.selected_model.as_deref(),
    );
    assert!(draws_dialog(&mut app, "Create model-bound symbol"));
    assert!(app.state.design.create_model_bound_symbol.open);
}

#[test]
fn the_component_editor_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    let id = resistor(&mut app, Point::new(0, 0));
    let name = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .expect("the placed resistor")
        .name
        .clone();
    app.state.open_property_editor(id);
    assert!(draws_dialog(&mut app, &format!("{name} properties")));
    assert!(app.state.design.tabbed_property_dialog.open);
}

/// Re-adopting a stimulus from the component editor reopens the editor on
/// the instance's new card in the frame the reader chose it, and the status
/// bar says so.
#[test]
fn a_readoption_reopens_the_editor_in_the_frame_it_is_chosen() {
    use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
    use rspice_app_state::state::stimulus_library::draft::DefinitionDraft;
    use rspice_app_state::state::stimulus_library::now_unix_ms;

    let mut replay = Replay::of(RSpiceApp::test_instance());
    replay.app.state.workbench.activate(Workspace::Design);
    let model = &mut replay.app.state.model;
    let mut definition =
        StimulusDefinition::new("sensor_drive", ComponentType::VoltageSourceSin, now_unix_ms)
            .expect("a definition");
    definition.value = "0".to_owned();
    definition.params = "va=1 freq=1k".to_owned();
    let mut source = Component::new(7, ComponentType::VoltageSourceSin, Point::origin());
    source.name = "V1".to_owned();
    definition.adopt_onto(&mut source).expect("adopt");
    let library = &mut model.workspace.content.stimulus_library;
    library.insert(definition).expect("insert");
    let mut draft = DefinitionDraft::new(library.get("sensor_drive").expect("held").clone());
    draft.edit(|working| working.params = "va=1 freq=2k".to_owned());
    library.apply(&mut draft, now_unix_ms);
    model
        .schematic
        .document_mut_for_test()
        .components
        .push(source);
    replay.app.state.open_property_editor(7);

    replay.click("Re-adopt r2", Role::Button);

    let state = &replay.app.state;
    let source = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == 7)
        .expect("the source");
    assert!(source.params.contains("freq=2k"), "{}", source.params);
    assert!(state.design.tabbed_property_dialog.open);
    assert_eq!(state.design.tabbed_property_dialog.component_id, Some(7));
    assert_eq!(
        state.prompt_text(),
        Some("V1 re-adopted sensor_drive r2; its card is the library's again.")
    );
}

#[test]
fn the_connectivity_manager_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    resistor(&mut app, Point::new(0, 0));
    rspice_app_design::workbench::app::dialogs::connectivity_manager::open_connectivity_manager(
        &mut app.state.design.connectivity_manager,
        &mut app.state.model,
        &mut app.state.workbench,
        &app.state.platform,
    );
    assert!(draws_dialog(
        &mut app,
        "Connectivity, buses and global nets"
    ));
    assert!(app.state.design.connectivity_manager.open);
}

/// A net revealed from the connectivity manager is revealed in the frame it
/// is chosen: the manager closes and the canvas selects what the net joins.
#[test]
fn a_connectivity_reveal_is_carried_out_in_the_frame_it_is_chosen() {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    replay.app.state.workbench.activate(Workspace::Design);
    replay
        .app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    rspice_app_design::workbench::app::dialogs::connectivity_manager::open_connectivity_manager(
        &mut replay.app.state.design.connectivity_manager,
        &mut replay.app.state.model,
        &mut replay.app.state.workbench,
        &replay.app.state.platform,
    );
    let at = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.role == Role::Button && control.label == "Reveal")
        .expect("a net row offers Reveal")
        .center;
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(at), press(true)]);
    replay.frames(vec![press(false)]);
    let state = &replay.app.state;
    assert!(!state.design.connectivity_manager.open);
    assert_eq!(state.workbench.workspace, Workspace::Design);
    assert!(!state.model.schematic.session.editor.selection.is_empty());
}

/// Three resistors in a chain with the first two selected; the ids of the
/// selected two.
fn two_of_three_resistors_selected(app: &mut RSpiceApp) -> (u64, u64) {
    let schematic = &mut app.state.model.schematic;
    let first = schematic.add_component(ComponentType::Resistor, Point::origin());
    let second = schematic.add_component(ComponentType::Resistor, Point::new(80, 0));
    schematic.add_component(ComponentType::Resistor, Point::new(160, 0));
    schematic.add_wire(vec![Point::new(20, 0), Point::new(60, 0)]);
    schematic.add_wire(vec![Point::new(100, 0), Point::new(140, 0)]);
    schematic.session.editor.selection.select_component(first);
    schematic.session.editor.selection.select_component(second);
    (first, second)
}

#[test]
fn create_hierarchy_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    two_of_three_resistors_selected(&mut app);
    rspice_app_design::workbench::app::dialogs::hierarchy::create::open_create_hierarchy_dialog(
        &mut app.state.design.create_hierarchy,
        &app.state.model,
        &mut app.state.workbench,
    );
    assert!(draws_dialog(&mut app, "Create hierarchical cell"));
    assert!(app.state.design.create_hierarchy.open);
}

/// An extraction chosen in Create hierarchy is carried out in the frame it is
/// chosen: the new cell opens and the form closes.
#[test]
fn an_extraction_is_carried_out_in_the_frame_it_is_chosen() {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    replay.app.state.workbench.activate(Workspace::Design);
    two_of_three_resistors_selected(&mut replay.app);
    let parent = replay.app.state.model.workspace.content.active_view.clone();
    rspice_app_design::workbench::app::dialogs::hierarchy::create::open_create_hierarchy_dialog(
        &mut replay.app.state.design.create_hierarchy,
        &replay.app.state.model,
        &mut replay.app.state.workbench,
    );
    let child = replay.app.state.design.create_hierarchy.cell_name.clone();
    replay.click("Create and descend", Role::Button);
    let state = &replay.app.state;
    assert!(!state.design.create_hierarchy.open);
    assert_eq!(
        state.model.workspace.content.active_view,
        CellViewRef::new(&parent.library, &child, "schematic")
    );
}

/// A voltage source placed and selected alone; its id.
fn selected_voltage_source(app: &mut RSpiceApp) -> u64 {
    let schematic = &mut app.state.model.schematic;
    let id = schematic.add_component(ComponentType::VoltageSource, Point::origin());
    schematic.session.editor.selection.select_only_component(id);
    id
}

#[test]
fn replace_instance_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    selected_voltage_source(&mut app);
    rspice_app_design::workbench::app::dialogs::replace_instance::open_replace_instance_dialog(
        &mut app.state.design.replace_instance,
        &app.state.design.property_registry,
        &app.state.model,
        &mut app.state.workbench,
    );
    assert!(draws_dialog(&mut app, "Replace instance"));
    assert!(app.state.design.replace_instance.open);
}

/// Replace swaps the selected instance for the chosen master in the frame it
/// is pressed, closes the form and says what it kept.
#[test]
fn a_replacement_is_carried_out_in_the_frame_it_is_chosen() {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    replay.app.state.workbench.activate(Workspace::Design);
    selected_voltage_source(&mut replay.app);
    rspice_app_design::workbench::app::dialogs::replace_instance::open_replace_instance_dialog(
        &mut replay.app.state.design.replace_instance,
        &replay.app.state.design.property_registry,
        &replay.app.state.model,
        &mut replay.app.state.workbench,
    );
    assert!(replay.app.state.design.replace_instance.open);
    replay.click("Replace", Role::Button);
    let state = &replay.app.state;
    assert!(!state.design.replace_instance.open);
    assert!(
        state
            .prompt_text()
            .is_some_and(|text| text.starts_with("Replaced ")),
        "{:?}",
        state.prompt_text()
    );
}

/// The lookup-table XSPICE device's placement form, opened over the open
/// schematic; the device's display name.
fn open_lookup_table_placement(app: &mut RSpiceApp) -> &'static str {
    let descriptor = rspice_app_state::state::engine_only_xspice_devices()
        .iter()
        .find(|descriptor| descriptor.model_type == "d_lut")
        .expect("the lookup-table device");
    let ports =
        rspice_app_state::state::builtin_xspice_vector_ports(descriptor).expect("its vector ports");
    let source = rspice_app_design::workbench::app::schematic::edit_authority::schematic_editor_request_source(&app.state);
    app.state.design.builtin_xspice_placement.open(
        descriptor.stable_id,
        descriptor.display_name,
        ports,
        source,
    );
    descriptor.display_name
}

#[test]
fn builtin_xspice_placement_opens_and_draws_in_the_frame() {
    let mut app = design_app();
    let name = open_lookup_table_placement(&mut app);
    assert!(draws_dialog(&mut app, &format!("Configure {name}")));
    assert!(app.state.design.builtin_xspice_placement.open);
}

/// Place arms the configured device in the frame it is pressed and closes
/// the form.
#[test]
fn a_configured_device_is_armed_in_the_frame_it_is_placed() {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    replay.app.state.workbench.activate(Workspace::Design);
    open_lookup_table_placement(&mut replay.app);
    replay.click("Place", Role::Button);
    let state = &replay.app.state;
    assert!(!state.design.builtin_xspice_placement.open);
    assert!(
        state
            .prompt_text()
            .is_some_and(|text| text.ends_with("is armed; it will snap to the schematic grid.")),
        "{:?}",
        state.prompt_text()
    );
}

/// One pass of the surface the design feature registers, drawn over `app`
/// in the context the shell lends it.
fn design_surface_pass(app: &mut RSpiceApp) {
    let surface = DesignFeature::registry()
        .surface_section()
        .expect("the design feature registers its surface");
    rspice_app_workbench::ui::raster::render(vec2(720.0, 480.0), |ui, background| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(background))
            .show(ui, |ui| {
                (surface.show)(
                    &mut features::surface_cx::<DesignFeature>(app, |_| false),
                    ui,
                )
            });
    });
}

/// Where the touch strip goes is this frame's alone: each pass of the
/// surface sets it afresh, whatever a pass before left there.
#[test]
fn each_pass_of_the_surface_says_afresh_where_the_touch_strip_goes() {
    let mut app = RSpiceApp::test_instance();
    assert_eq!(
        app.state.model.workspace.content.active_view_type(),
        Some(ViewType::Schematic)
    );
    let stale = Rect::from_min_size(pos2(-50.0, -50.0), vec2(10.0, 10.0));
    app.state.design.touch_strip_canvas = Some(stale);

    design_surface_pass(&mut app);

    let canvas = app
        .state
        .design
        .touch_strip_canvas
        .expect("a schematic's pass leaves the canvas it drew for the strip");
    assert_ne!(
        canvas, stale,
        "the pass must not keep an earlier frame's canvas"
    );
    assert!(
        canvas.width() > 0.0 && canvas.height() > 0.0,
        "the strip lays out over the canvas the document drew: {canvas:?}"
    );
}

/// What the design feature's passes leave for the shell never crosses the
/// session store: the canvas the strip lays out over, whether the sheet's
/// section takes the inspector's place, and the instance a failed inline
/// commit holds. A restored workbench holds none of them until its first
/// pass sets them.
#[test]
fn a_restored_session_holds_none_of_the_design_passes_state() {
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

    let mut app = RSpiceApp::test_instance();
    app.state.design.touch_strip_canvas =
        Some(Rect::from_min_size(pos2(0.0, 40.0), vec2(640.0, 440.0)));
    app.state.design.inspector_yields_to_sheet = true;
    app.state.design.inspector_holds_failed_edit = Some(7);
    let mut storage = MemoryStorage::default();
    app.state.store_session(&mut storage);

    let restored = crate::workbench::AppState::restore_eframe_session(&storage)
        .expect("RSpice must be able to restore a session it just saved");

    assert_eq!(restored.design.touch_strip_canvas, None);
    assert!(!restored.design.inspector_yields_to_sheet);
    assert_eq!(restored.design.inspector_holds_failed_edit, None);
}
