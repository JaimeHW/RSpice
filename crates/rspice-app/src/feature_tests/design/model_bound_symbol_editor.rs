//! A symbol bound to a subcircuit in the symbol editor, through a whole
//! application: made by Symbol for subcircuit, its pins are the subcircuit's
//! formals with their types and sides; the editor states the subcircuit as
//! its interface wherever it states one; editing the drawing keeps the
//! binding; and it is saved, checked, reverted and undone as a drawn symbol
//! is.

use std::path::{Path, PathBuf};

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame_with, themed_context};
use crate::workbench::app_state::AppState;
use rspice_app_design::workbench::app::dialogs::subcircuit_symbol::{
    OPEN, PLACE, open_subcircuit_symbol_dialog,
};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    DestinationAuthority, SaveScope, has_unsaved_changes,
};
use rspice_app_state::diagnostics::LogAnchor;
use rspice_app_state::state::{
    CellViewRef, ModelBoundSymbolDefinition, Point, PortDirection, SymbolDocument,
    SymbolEditorMetadata, SymbolElectricalType, SymbolPin, SymbolPinSide,
};
use rspice_app_state::workbench::app_state::diagnostic_store::{DiagnosticInputs, DiagnosticRoute};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

fn unique_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "rspice-model-bound-{label}-{}-{}.rspiceproj",
        std::process::id(),
        uuid::Uuid::new_v4()
    ))
}

fn remove_project_artifacts(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".rspice.lock");
    let _ = std::fs::remove_file(PathBuf::from(lock));
}

/// The AccessKit labels and values (a plain label's text is its value) of
/// the last of two whole-application frames.
fn labels(ctx: &egui::Context, app: &mut RSpiceApp) -> Vec<String> {
    frame_with(ctx, app, DESKTOP, Vec::new());
    frame_with(ctx, app, DESKTOP, Vec::new())
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .flat_map(|(_, node)| [node.label(), node.value()])
        .flatten()
        .map(str::to_owned)
        .collect()
}

/// Press the button labelled `name` the way assistive technology does.
fn press(ctx: &egui::Context, app: &mut RSpiceApp, name: &str) {
    use egui::accesskit::{Action, ActionRequest, Role, TreeId};

    frame_with(ctx, app, DESKTOP, Vec::new());
    let output = frame_with(ctx, app, DESKTOP, Vec::new());
    let button = output
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .find(|(_, node)| node.role() == Role::Button && node.label() == Some(name))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("the page offers {name}"));
    frame_with(
        ctx,
        app,
        DESKTOP,
        vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: button,
            data: None,
        })],
    );
    frame_with(ctx, app, DESKTOP, Vec::new());
}

/// A project holding the vendor op-amp `OPA_CORE`, its model library an
/// external one the project names by its path.
fn state_with_vendor_amplifier() -> AppState {
    use rspice_app_state::state::model_library::{
        ModelLibrary, ModelLibraryManager, ModelSourceAuthority, ModelSubcircuitInterface,
    };
    let mut state = AppState::default();
    state.open_project_session();
    state
        .model
        .library_manager
        .add_library(rspice_app_state::state::Library::new("analog_blocks"));
    state.model.library_manager.selected_library = Some("analog_blocks".to_owned());
    let mut library = ModelLibrary::new("vendor_analog");
    library.subcircuits.insert(
        "OPA_CORE".to_owned(),
        ModelSubcircuitInterface {
            name: "OPA_CORE".to_owned(),
            ports: ["inp", "inn", "out", "vcc", "vee"]
                .map(str::to_owned)
                .to_vec(),
            parameter_defaults: Default::default(),
            description: None,
            // Deliberately a Windows identity, whatever host is running: a
            // project authored there is opened on macOS and Linux, and its
            // symbol bindings are checked again on load.
            file_path: Some(PathBuf::from(r"C:\models\opa.lib")),
            source_line: Some(1),
            section: None,
            calls: Vec::new(),
            power_mosfet: None,
        },
    );
    library.source_authority = ModelSourceAuthority::External;
    library.root_path = Some(PathBuf::from(r"C:\models"));
    let mut models = ModelLibraryManager::new();
    models.add_library(library);
    state.model.model_library_manager = models;
    state
}

/// Open Symbol for subcircuit on `OPA_CORE`, from the drawing in front when
/// `place_in` holds it.
fn open_for_the_amplifier(state: &mut AppState, place_in: Option<CellViewRef>) {
    open_subcircuit_symbol_dialog(
        &mut state.design.subcircuit_symbol,
        &state.model,
        &mut state.workbench,
        (None, Some("OPA_CORE")),
        None,
        place_in,
    );
}

struct Fixture {
    ctx: egui::Context,
    app: RSpiceApp,
    path: PathBuf,
    symbol: CellViewRef,
}

impl Fixture {
    /// The `OPA_CORE` subcircuit's symbol, made by Symbol for subcircuit in
    /// a project saved to a file, and open in the symbol editor.
    fn new(label: &str) -> Self {
        let ctx = themed_context();
        let mut app = RSpiceApp::test_instance();
        app.state = state_with_vendor_amplifier();
        app.state.workbench.activate(Workspace::Design);
        let path = unique_path(label);
        app.state
            .save_project_scope_to(
                SaveScope::AllDocuments,
                &path,
                DestinationAuthority::UserSelected,
            )
            .expect("the project saves");
        open_for_the_amplifier(&mut app.state, None);
        press(&ctx, &mut app, OPEN);
        let symbol = CellViewRef::new("analog_blocks", "opa_core", "symbol");
        assert_eq!(
            app.state.model.workspace.content.active_view, symbol,
            "creating the symbol opens it in the symbol editor: {:?}",
            app.state.design.subcircuit_symbol.validation_error
        );
        app.state
            .save_project_scope_to(
                SaveScope::AllDocuments,
                &path,
                DestinationAuthority::UserSelected,
            )
            .expect("the project saves");
        Self {
            ctx,
            app,
            path,
            symbol,
        }
    }

    fn document(&self) -> SymbolDocument {
        self.app
            .state
            .model
            .load_symbol_document(&self.symbol)
            .expect("the symbol loads")
    }

    fn metadata(&self) -> SymbolEditorMetadata {
        self.app
            .state
            .model
            .load_symbol_editor_metadata(&self.symbol, &self.document())
            .expect("the symbol's metadata loads")
    }

    fn binding(&self) -> Option<ModelBoundSymbolDefinition> {
        self.app.state.model.symbol_model_binding(&self.symbol)
    }

    /// Replace the symbol in front with what `edit` makes of it, as one
    /// named edit.
    fn edit(&mut self, step: &str, edit: impl FnOnce(&mut SymbolDocument)) {
        let before = self.document();
        let metadata = self.metadata();
        let mut edited = before.clone();
        edit(&mut edited);
        rspice_app_design::workbench::app::actions::workspace::symbol_document::record_symbol_edit(
            &mut self.app.state.design.symbol,
            &self.app.state.model,
            &before,
            step,
        );
        self.app
            .state
            .store_active_symbol_editor_bundle(&edited, &metadata)
            .expect("the edit stores");
    }

    fn pin(&self, name: &str) -> Option<SymbolPin> {
        self.document().pin(name).cloned()
    }

    /// The symbol as the project file on disk holds it, with its binding.
    fn saved(&self) -> (SymbolDocument, Option<ModelBoundSymbolDefinition>) {
        let persisted =
            rspice_app_services::io::load_project_file(&self.path).expect("the project reloads");
        let view = persisted
            .file
            .libraries
            .get_library("analog_blocks")
            .and_then(|library| library.get_cell("opa_core"))
            .and_then(|cell| cell.get_view("symbol"))
            .expect("the file holds the symbol")
            .clone();
        (
            SymbolDocument::load_from_view(&view).expect("the saved symbol loads"),
            rspice_app_state::state::load_model_bound_symbol(&view)
                .expect("the saved binding loads"),
        )
    }

    fn console_lines(&self) -> Vec<String> {
        self.app
            .state
            .model
            .log_buffer
            .entries()
            .map(|entry| entry.message.clone())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        remove_project_artifacts(&self.path);
    }
}

/// The created symbol carries the model's terminals as its pins, each with
/// the electrical type, direction and side the model's contract states, and
/// its own pin check finds nothing to say about them.
#[test]
fn a_created_model_bound_symbol_carries_the_models_typed_terminals_on_their_sides() {
    let mut fixture = Fixture::new("created");
    let binding = fixture.binding().expect("the symbol is bound to its model");
    let document = fixture.document();
    let mut declared = binding.pins.clone();
    declared.sort_by_key(|pin| pin.order);
    assert_eq!(
        document
            .pins
            .iter()
            .map(|pin| (
                pin.name.clone(),
                pin.electrical_type(),
                pin.direction,
                pin.side
            ))
            .collect::<Vec<_>>(),
        declared
            .iter()
            .map(|pin| (
                pin.name.clone(),
                pin.electrical_type,
                pin.direction,
                pin.side
            ))
            .collect::<Vec<_>>()
    );
    assert!(
        document.pins.iter().all(|pin| pin.position.is_some()),
        "every terminal is placed"
    );

    fixture.app.state.run_active_symbol_pin_checks();
    assert_eq!(fixture.app.state.active_symbol_pin_finding_count(), Some(0));
    assert!(
        fixture
            .console_lines()
            .iter()
            .any(|line| line == "Symbol pin check: pins match the model."),
        "{:?}",
        fixture.console_lines()
    );
}

/// The model is the interface wherever the editor states one: a terminal the
/// drawing lost is listed with no pin, a pin the model has no terminal for
/// is said not to be in the model, and Update pins from model puts the lost
/// terminal back with the type and side the model states for it.
#[test]
fn the_symbol_editor_answers_a_bound_symbol_to_its_model() {
    let mut fixture = Fixture::new("interface");
    let supply = fixture.pin("vee").expect("the negative supply is drawn");
    fixture.edit("Delete pin", |document| {
        document.pins.retain(|pin| pin.name != "vee");
        document.pins.push(SymbolPin::new(
            "X",
            PortDirection::InOut,
            Some(Point::new(-60, 40)),
        ));
    });

    let ctx = fixture.ctx.clone();
    let labels = labels(&ctx, &mut fixture.app);
    assert!(
        labels.iter().any(|label| label == "vee, no pin, Warning"),
        "the lost terminal is listed: {labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|label| label == "X, not in model, Warning"),
        "the stray pin is named against the model: {labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|label| label == "1 model pin has no symbol pin"),
        "the canvas names the model: {labels:?}"
    );

    press(&ctx, &mut fixture.app, "Update pins from model");

    let restored = fixture
        .pin("vee")
        .expect("Update pins put the terminal back");
    assert!(restored.position.is_some(), "and placed it");
    assert_eq!(restored.electrical_type(), SymbolElectricalType::Power);
    assert_eq!(restored.electrical_type(), supply.electrical_type());
    assert_eq!(restored.direction, supply.direction);
    assert_eq!(restored.side, SymbolPinSide::Bottom, "on the model's side");
    assert!(fixture.binding().is_some(), "the binding stays");
}

/// Generate draws a bound symbol from its model's definition, as Create
/// drew it, not the default artwork for a list of ports, and keeps the
/// binding.
#[test]
fn generate_draws_a_bound_symbol_from_its_model() {
    let mut fixture = Fixture::new("generate");
    let created = fixture.document();
    fixture.edit("Delete pin", |document| {
        document.pins.retain(|pin| pin.name != "vee");
        document.body.clear();
    });

    rspice_app_design::workbench::app::actions::workspace::symbol_document::generate_active_symbol_document(
        &mut fixture.app.state.design.symbol,
        &mut fixture.app.state.model,
    )
    .expect("the symbol generates");

    let generated = fixture.document();
    assert_eq!(
        generated.pins, created.pins,
        "the model's terminals, where it draws them"
    );
    assert_eq!(generated.body, created.body, "the model's artwork");
    assert!(fixture.binding().is_some(), "the binding stays");
}

/// Editing the drawing never loses the binding: through an edit, its undo
/// and redo, a save and the file it writes, and Revert to saved.
#[test]
fn editing_a_bound_symbol_keeps_its_binding_through_undo_save_and_revert() {
    let mut fixture = Fixture::new("binding");
    let created = fixture.document();
    let input = fixture
        .pin("inp")
        .and_then(|pin| pin.position)
        .expect("inp");

    fixture.edit("Move pin", |document| {
        let pin = document
            .pins
            .iter_mut()
            .find(|pin| pin.name == "inp")
            .expect("inp");
        pin.position = Some(input + Point::new(0, -20));
    });
    assert!(fixture.binding().is_some(), "an edit keeps the binding");
    assert!(has_unsaved_changes(&fixture.app.state));

    let undo = fixture.app.command_availability(ids::UNDO);
    assert!(undo.is_available(), "{undo:?}");
    fixture.app.execute_command_key(ids::UNDO);
    assert_eq!(fixture.document(), created, "undo puts the drawing back");
    assert!(fixture.binding().is_some(), "undo keeps the binding");
    fixture.app.execute_command_key(ids::REDO);
    assert_eq!(
        fixture.pin("inp").and_then(|pin| pin.position),
        Some(input + Point::new(0, -20)),
        "redo moves it again"
    );

    fixture.app.execute_command_key(ProjectCommand::Save.key());
    assert!(!has_unsaved_changes(&fixture.app.state));
    let (saved, binding) = fixture.saved();
    assert_eq!(
        saved.pin("inp").and_then(|pin| pin.position),
        Some(input + Point::new(0, -20))
    );
    assert_eq!(binding, fixture.binding(), "the file keeps the binding");
    assert!(binding.is_some());

    let moved = fixture.document();
    fixture.edit("Move pin", |document| {
        let pin = document
            .pins
            .iter_mut()
            .find(|pin| pin.name == "inp")
            .expect("inp");
        pin.position = Some(input + Point::new(0, 20));
    });
    let token = rspice_app_services::workbench::lifecycle::project_lifecycle::prepare_revert_active_document(
        &fixture.app.state,
    )
    .expect("the revert is reviewed");
    assert!(fixture.app.state.confirm_revert_active_document(&token));
    assert_eq!(fixture.document(), moved, "the symbol is as last saved");
    assert!(fixture.binding().is_some(), "revert keeps the binding");
}

/// Save checks a bound symbol against its model and saves it: a pin pushed
/// off the grid is a finding on the Problems page whose route lands on that
/// pin in the symbol editor.
#[test]
fn saving_routes_a_bound_symbols_finding_to_its_pin() {
    let mut fixture = Fixture::new("check");
    let input = fixture
        .pin("inp")
        .and_then(|pin| pin.position)
        .expect("inp");
    fixture.edit("Move pin", |document| {
        let pin = document
            .pins
            .iter_mut()
            .find(|pin| pin.name == "inp")
            .expect("inp");
        pin.position = Some(input + Point::new(3, 0));
    });

    fixture.app.execute_command_key(ProjectCommand::Save.key());

    assert!(
        !has_unsaved_changes(&fixture.app.state),
        "the finding did not stop the save"
    );
    let subject = fixture.symbol.clone();
    let route = fixture
        .app
        .state
        .model
        .diagnostics
        .batches()
        .find(|batch| {
            batch.inputs
                == DiagnosticInputs::SymbolPins {
                    subject: subject.clone(),
                }
        })
        .and_then(|batch| {
            batch
                .records
                .iter()
                .find(|record| record.canonical.code.as_ref() == "SYMBOL-PIN-OFF-GRID")
        })
        .and_then(|record| record.route.clone())
        .expect("the off-grid pin is a routed finding");
    let Some(DiagnosticRoute::Anchor(anchor @ LogAnchor::Symbol { .. })) = Some(route) else {
        panic!("the finding routes to a symbol pin");
    };

    // The finding is followed from another view of the cell: its netlist.
    let netlist = CellViewRef::new("analog_blocks", "opa_core", "spice");
    fixture.app.state.open_workspace_view(netlist.clone());
    assert_eq!(
        fixture.app.state.model.workspace.content.active_view,
        netlist
    );
    fixture.app.state.jump_to_log_anchor(anchor);

    assert_eq!(
        fixture.app.state.model.workspace.content.active_view,
        subject
    );
    assert_eq!(
        fixture
            .app
            .state
            .design
            .symbol
            .editor
            .effective_selection()
            .pins,
        std::collections::BTreeSet::from(["inp".to_owned()])
    );
}

/// A placed instance of the subcircuit's cell, bound to its netlist view,
/// edits the cell's symbol in place.
#[test]
fn a_placed_bound_instance_edits_its_symbol_in_place() {
    let mut app = RSpiceApp::test_instance();
    app.state = state_with_vendor_amplifier();
    app.state.workbench.activate(Workspace::Design);
    let drawing = app.state.model.workspace.content.active_view.clone();
    open_for_the_amplifier(&mut app.state, Some(drawing.clone()));
    let ctx = themed_context();
    press(&ctx, &mut app, PLACE);
    let binding = app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .expect("the new part is on the cursor")
        .binding
        .clone();
    app.state.model.schematic.cancel_tool();
    let placed = app
        .state
        .model
        .schematic
        .add_library_cell_component(Point::new(0, 0), binding);
    app.state.sync_active_schematic_to_workspace();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(placed);
    assert!(
        app.command_availability(DesignCommand::EditSymbolInPlace.key())
            .is_available()
    );

    app.execute_command_key(DesignCommand::EditSymbolInPlace.key());

    // From a drawing, the cell is made in the drawing's library.
    assert_eq!(
        app.state.model.workspace.content.active_view,
        CellViewRef::new(&drawing.library, "opa_core", "symbol")
    );
}

/// Edit symbol… in the inspector's menu for a placed instance is a descent
/// from that instance, as Edit symbol in place is: the symbol opens, and
/// Return comes back to the sheet it was placed on.
#[test]
fn the_inspectors_edit_symbol_descends_from_the_instance() {
    use egui::accesskit::{Action, ActionRequest, Role, TreeId};

    let mut app = RSpiceApp::test_instance();
    app.state = state_with_vendor_amplifier();
    app.state.workbench.activate(Workspace::Design);
    let drawing = app.state.model.workspace.content.active_view.clone();
    open_for_the_amplifier(&mut app.state, Some(drawing.clone()));
    let ctx = themed_context();
    press(&ctx, &mut app, PLACE);
    let binding = app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .expect("the new part is on the cursor")
        .binding
        .clone();
    app.state.model.schematic.cancel_tool();
    let placed = app
        .state
        .model
        .schematic
        .add_library_cell_component(Point::new(0, 0), binding);
    app.state.sync_active_schematic_to_workspace();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(placed);

    // The inspector's title band: More, then its Edit symbol… row.
    for (name, roles) in [
        ("More", &[Role::Button][..]),
        ("Edit symbol\u{2026}", &[Role::Button, Role::MenuItem][..]),
    ] {
        frame_with(&ctx, &mut app, DESKTOP, Vec::new());
        let output = frame_with(&ctx, &mut app, DESKTOP, Vec::new());
        let target = output
            .platform_output
            .accesskit_update
            .iter()
            .flat_map(|update| update.nodes.iter())
            .find(|(_, node)| roles.contains(&node.role()) && node.label() == Some(name))
            .map(|(id, _)| *id)
            .unwrap_or_else(|| panic!("the inspector offers {name}"));
        frame_with(
            &ctx,
            &mut app,
            DESKTOP,
            vec![egui::Event::AccessKitActionRequest(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: target,
                data: None,
            })],
        );
    }
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    assert_eq!(
        app.state.model.workspace.content.active_view,
        CellViewRef::new(&drawing.library, "opa_core", "symbol")
    );
    assert!(
        app.command_availability(DesignCommand::ExitSymbolInPlace.key())
            .is_available(),
        "the symbol is edited as a descent from its instance"
    );

    app.execute_command_key(DesignCommand::ExitSymbolInPlace.key());
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    assert_eq!(app.state.model.workspace.content.active_view, drawing);
}
