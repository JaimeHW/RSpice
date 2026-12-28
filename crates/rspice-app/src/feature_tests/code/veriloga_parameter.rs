//! A compiled module's parameters become an instance's typed properties.
//!
//! These pins compile real modules and publish them through the frame loop's
//! own poll, then read what the library, the property sheet, the design check
//! and the deck say about an instance of the module.

use super::veriloga_interface::{
    add_module_cell, compile_and_publish, configured_deck, ensure_veriloga_configuration, view,
};
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{open_in_design, open_project_app};
use crate::workbench::app::veriloga_flow_tests::User;
use crate::workbench::app::veriloga_interface_tests::edit_source;
use crate::workbench::app_state::AppState;
use rspice_app_state::state::{
    CellViewRef, Point, PropertySheet, PropertyType, PropertyValue, View, ViewType,
};
use rspice_design::library::metadata::{
    CellParameter, ParameterDeclaration, ParameterRange, ParameterScope, ParameterValueType,
    VERILOGA_PARAMETER_CONTRACT_KEY, cell_parameter_contract,
};

const LIBRARY: &str = "behavioral";

/// Module `name`, a conductance of `gain`, declaring `declarations`.
fn module(name: &str, declarations: &str) -> String {
    format!(
        "module {name}(p, n);\n  inout p, n;\n  electrical p, n;\n{declarations}  analog I(p, n) <+ gain * V(p, n);\nendmodule\n"
    )
}

/// One parameter of each kind the property sheet handles: a described,
/// unit-bearing real with an open lower end, a closed upper end and an
/// excluded value; an integer; one whose default is computed; and one whose
/// bound depends on another parameter.
const KINDS: &str = "  (* desc=\"Small-signal gain\", units=\"S\", type=\"instance\" *)\n  parameter real gain = 2.5 from (0:10] exclude 5;\n  parameter integer stages = 3 from [1:8];\n  parameter real vmax = 0.5*stages;\n  parameter real lim = 1 from (0:vmax];\n";

/// The contract `reference`'s view states, read the way every reader reads it.
fn stated_contract(app: &RSpiceApp, reference: &CellViewRef) -> Vec<CellParameter> {
    let cell = app
        .state
        .model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .expect("the cell");
    cell_parameter_contract(cell, cell.get_view(&reference.view)).expect("a valid contract")
}

fn declaration(parameter: &CellParameter) -> &ParameterDeclaration {
    parameter
        .declaration
        .as_ref()
        .unwrap_or_else(|| panic!("{} carries its declaration", parameter.name))
}

fn range_text(parameter: &CellParameter) -> Option<String> {
    declaration(parameter)
        .range
        .as_ref()
        .map(ParameterRange::source_text)
}

/// Place `reference` on the top schematic as the library shelf does, binding
/// the allowlist its contract states now, under a configuration that executes
/// Verilog-A views.
fn place_from_shelf(state: &mut AppState, reference: &CellViewRef) -> u64 {
    let candidate = rspice_app_state::state::library_cell_placement_candidates(
        &state.model.library_manager,
        &state.model.workspace,
    )
    .into_iter()
    .find(|candidate| {
        candidate.library == reference.library
            && candidate.cell == reference.cell
            && candidate.view == reference.view
    })
    .expect("the view is on the shelf");
    assert!(candidate.ready, "{}", candidate.unavailable_reason);
    state.open_workspace_view(CellViewRef::default_top());
    let id = state
        .model
        .schematic
        .add_library_cell_component(Point::new(20, 20), candidate.binding);
    ensure_veriloga_configuration(state);
    id
}

fn placed(state: &AppState, id: u64) -> rspice_app_state::state::Component {
    state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .cloned()
        .expect("the placed instance")
}

fn set_params(state: &mut AppState, id: u64, params: &str) {
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the placed instance")
        .params = params.to_owned();
}

fn sheet_of(state: &AppState, id: u64) -> PropertySheet {
    rspice_app_design::workbench::app::actions::property_edit::authoritative_component_property_sheet(
        &state.design.property_registry,
        &state.model,
        &placed(state, id),
    )
    .expect("the sheet resolves")
    .expect("an instance of a compiled module has a sheet")
}

fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn type_into(user: &mut User, field: &str, text: &str) {
    user.click_role(field, egui::accesskit::Role::TextInput);
    user.frame(vec![
        key(egui::Key::A, egui::Modifiers::COMMAND),
        egui::Event::Text(text.to_owned()),
    ]);
}

/// Exercise both editors with the actual compiled definition. The module's
/// `value` and the optional caption on the symbol have independent lives.
#[test]
fn compiled_value_and_gain_survive_the_inspector_and_object_properties() {
    use rspice_app_state::state::parse_params_string;
    let mut app = open_project_app();
    let text = module(
        "amp",
        "  parameter real gain=1;\n  parameter real value=1000;\n",
    )
    .replace("gain * V", "gain / value * V");
    let reference = add_module_cell(&mut app.state, "amp", "amp", &text);
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    let original = placed(&app.state, id);
    let mut labeled = original.clone();
    labeled.value = "77".to_owned();
    app.state
        .model
        .edit_component_transaction(&original, labeled, "set label")
        .unwrap();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    let mut user = User::new(app);
    type_into(&mut user, "value", "10M");
    user.frame(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    user.settle();
    assert_eq!(
        parse_params_string(&user.component(id).params)["value"],
        "10Meg"
    );
    assert_eq!(user.component(id).value, "77");
    user.app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .clear();
    user.app.state.open_property_editor(id);
    user.settle();
    type_into(&mut user, "gain", "10M");
    assert_eq!(
        user.app
            .state
            .design
            .tabbed_property_dialog
            .draft
            .get_value("gain"),
        Some(&PropertyValue::number(1e7))
    );
    type_into(&mut user, "gain", "2");
    type_into(&mut user, "value", "2000");
    user.click("OK");
    user.settle();
    let edited = user.component(id);
    assert_eq!(edited.value, "77");
    assert_eq!(
        parse_params_string(&edited.params),
        parse_params_string("value=2000 gain=2")
    );
    let deck = configured_deck(&user.app).expect("the edited module netlists");
    assert!(
        deck.lines()
            .any(|line| line.contains("value=2000") && line.contains("gain=2")),
        "{deck}"
    );
    assert!(user.app.state.model.schematic.undo());
    assert_eq!(
        parse_params_string(&user.component(id).params)["value"],
        "10Meg"
    );
    assert!(user.app.state.model.schematic.redo());
    assert_eq!(user.component(id), edited);
    let drawing = &mut user.app.state.model.schematic;
    drawing.session.editor.selection.select_only_component(id);
    let copied = drawing.copy_selection();
    assert!(drawing.paste_at(&copied, Point::new(560, 200)));
    let copy = drawing
        .document()
        .components
        .iter()
        .find(|part| part.id != id && part.library_cell == edited.library_cell)
        .expect("the pasted instance")
        .clone();
    assert_eq!(copy.value, "77");
    assert_eq!(copy.params, edited.params);
    drawing.session.editor.selection.select_component(id);
    user.settle();
    type_into(&mut user, "value", "3M");
    user.frame(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    user.settle();
    for instance in [id, copy.id] {
        let part = user.component(instance);
        assert_eq!(part.value, "77");
        let value = parse_params_string(&part.params)["value"].to_owned();
        assert_eq!(
            rspice_vocabulary::quantity::parse_engineering_value(&value).unwrap(),
            3e6
        );
    }
    assert!(user.app.state.model.schematic.undo());
    assert_eq!(user.component(id).params, edited.params);
    assert_eq!(user.component(copy.id).params, edited.params);
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope, save_native,
        };
        let folder =
            std::env::temp_dir().join(format!("rspice-parameter-edit-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("edited.rspiceproj");
        save_native(
            &mut user.app.state,
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::UserSelected,
        )
        .unwrap();
        let mut reopened = RSpiceApp::test_instance();
        assert!(reopened.state.load_project_from_path(&path));
        reopened
            .state
            .open_workspace_view(CellViewRef::default_top());
        for instance in [id, copy.id] {
            let part = placed(&reopened.state, instance);
            assert_eq!(part.value, "77");
            assert_eq!(part.params, edited.params);
        }
        let deck = configured_deck(&reopened).expect("both saved instances run");
        assert_eq!(
            deck.lines()
                .filter(|line| line.contains("gain=2") && line.contains("value=2000"))
                .count(),
            2,
            "{deck}"
        );
        drop(reopened);
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// A compile states the module's parameters on its view with everything a
/// property editor needs; a recompile that changes nothing writes nothing and
/// leaves the project clean.
#[test]
fn a_clean_compile_states_the_modules_parameters_and_an_unchanged_one_writes_nothing() {
    let mut app = open_project_app();
    let reference = add_module_cell(&mut app.state, "amp", "amp", &module("amp", KINDS));
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);

    let stated = stated_contract(&app, &reference);
    assert_eq!(
        stated
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>(),
        ["gain", "stages", "vmax", "lim"]
    );
    let gain = declaration(&stated[0]);
    assert_eq!(
        (
            gain.value_type,
            gain.scope,
            stated[0].units.as_deref(),
            stated[0].description.as_deref()
        ),
        (
            ParameterValueType::Real,
            ParameterScope::Instance,
            Some("S"),
            Some("Small-signal gain")
        )
    );
    assert_eq!(stated[0].default_value.as_deref(), Some("2.5"));
    assert_eq!(
        range_text(&stated[0]).as_deref(),
        Some("from (0:10] exclude 5")
    );
    assert_eq!(
        declaration(&stated[1]).value_type,
        ParameterValueType::Integer
    );
    assert_eq!(stated[1].default_value.as_deref(), Some("3"));
    assert_eq!(
        declaration(&stated[1]).scope,
        ParameterScope::Model,
        "an undeclared scope reads as the module's"
    );
    assert_eq!(
        stated[2].default_value, None,
        "vmax is computed from stages"
    );
    assert_eq!(range_text(&stated[3]).as_deref(), Some("from (0:vmax]"));
    assert!(app.state.model.workspace.content.project_metadata_dirty);

    app.state.model.workspace.content.project_metadata_dirty = false;
    let revision = app.state.model.library_manager.revision();
    let before = view(&app, &reference, "veriloga").map(|view| view.metadata.clone());
    compile_and_publish(&mut app);
    assert_eq!(
        view(&app, &reference, "veriloga").map(|view| view.metadata.clone()),
        before
    );
    assert_eq!(app.state.model.library_manager.revision(), revision);
    assert!(
        !app.state.model.workspace.content.project_metadata_dirty,
        "an unchanged recompile dirties nothing"
    );
}

/// A read-only library is never written, whether the module defines the
/// cell's ports or a schematic does; a writable one whose schematic agrees
/// with the module still takes the module's parameters.
#[test]
fn a_read_only_library_is_never_given_a_parameter_contract() {
    let contract_of = |read_only: bool, with_schematic: bool| {
        let mut app = open_project_app();
        let reference = add_module_cell(&mut app.state, "amp", "amp", &module("amp", KINDS));
        if with_schematic {
            app.state
                .model
                .library_manager
                .get_library_mut(LIBRARY)
                .and_then(|library| library.get_cell_mut("amp"))
                .expect("the cell")
                .add_view(View::new("schematic", ViewType::Schematic));
            let mut master = rspice_app_state::state::SchematicState::default();
            for (index, name) in ["p", "n"].into_iter().enumerate() {
                let id = master.add_component(
                    rspice_app_state::state::ComponentType::Port,
                    Point::new(i32::try_from(index).unwrap_or(0) * 40, 0),
                );
                let port = master
                    .document_mut_for_test()
                    .components
                    .iter_mut()
                    .find(|component| component.id == id)
                    .expect("the port");
                port.value = name.to_owned();
                port.params = "dir=inout".to_owned();
            }
            app.state.model.workspace.insert_schematic_editor(
                CellViewRef::new(LIBRARY, "amp", "schematic").key(),
                master,
            );
        }
        app.state
            .model
            .library_manager
            .get_library_mut(LIBRARY)
            .expect("the library")
            .read_only = read_only;
        open_in_design(&mut app.state, &reference);
        compile_and_publish(&mut app);
        view(&app, &reference, "veriloga")
            .and_then(|view| view.metadata.get(VERILOGA_PARAMETER_CONTRACT_KEY))
            .cloned()
    };
    assert_eq!(contract_of(true, false), None);
    assert_eq!(contract_of(true, true), None);
    assert!(
        contract_of(false, true).is_some(),
        "a module whose ports agree with the schematic still states its parameters"
    );
}

/// The parameters an instance's property sheet offers are the allowlist the
/// configured deck binds, both read from the view's one contract.
#[test]
fn the_property_sheet_and_configured_materialization_read_one_allowlist() {
    let mut app = open_project_app();
    let reference = add_module_cell(&mut app.state, "amp", "amp", &module("amp", KINDS));
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);

    let sheet = sheet_of(&app.state, id);
    let offered = sheet
        .iter()
        .map(|definition| definition.name.clone())
        .filter(|name| name != "name" && name != "m")
        .collect::<Vec<_>>();

    let state = &app.state;
    let projection = state
        .model
        .workspace
        .configuration_execution_projection(
            &state.model.library_manager,
            &state.model.workspace.content.active_view,
            &state.model.schematic,
        )
        .expect("the configured design resolves");
    let materialized = projection
        .plan()
        .distinct_bindings()
        .find_map(|execution| {
            execution
                .materialized_binding()
                .filter(|binding| binding.cell == "amp")
        })
        .expect("the instance is materialized");
    assert!(materialized.parameters_declared());
    assert_eq!(
        materialized
            .parameter_order
            .iter()
            .map(|name| name.to_ascii_lowercase())
            .collect::<Vec<_>>(),
        offered
    );
    assert_eq!(offered, ["gain", "stages", "vmax", "lim"]);
}

/// An instance placed before its module gained a parameter takes the new one
/// once the module recompiles, while a name the module never declared is
/// still refused.
#[test]
fn an_instance_placed_before_its_module_gained_a_parameter_takes_it() {
    let mut app = open_project_app();
    let reference = add_module_cell(
        &mut app.state,
        "amp",
        "amp",
        &module("amp", "  parameter real gain = 1m;\n"),
    );
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    assert_eq!(
        placed(&app.state, id)
            .library_cell
            .map(|binding| binding.parameter_order),
        Some(vec!["gain".to_owned()]),
        "the placement took the contract as it stood"
    );

    open_in_design(&mut app.state, &reference);
    edit_source(
        &mut app,
        &module(
            "amp",
            "  parameter real gain = 1m;\n  parameter real offset = 0;\n",
        ),
    );
    compile_and_publish(&mut app);
    app.state.open_workspace_view(CellViewRef::default_top());

    assert!(sheet_of(&app.state, id).get("offset").is_some());
    set_params(&mut app.state, id, "offset=1m");
    let deck = configured_deck(&app).expect("the new parameter netlists");
    assert!(
        deck.lines().any(|line| line.contains("offset=1m")),
        "{deck}"
    );

    set_params(&mut app.state, id, "bogus=1");
    let refusal = configured_deck(&app).expect_err("an undeclared name is refused");
    assert!(refusal.contains("bogus"), "{refusal}");
}

#[test]
fn a_narrow_source_inspector_announces_the_full_range_and_scrolls_to_the_last_parameter() {
    use rspice_ui_kit::{tokens::Tokens, widgets::table::LineHeights};
    use std::fmt::Write;

    let mut app = open_project_app();
    app.state.workbench.inspector_width_custom = true;
    app.state.workbench.inspector_width = 278.0;
    let mut declarations = String::from(
        "  (* desc=\"Small-signal gain\", units=\"S\" *) parameter real gain=3.75 from [0:1] from [3:4] exclude (3.25:3.75) exclude 0.5;\n",
    );
    for index in 1..=68 {
        writeln!(declarations, "  parameter integer stage{index} = {index};").unwrap();
    }
    let reference = add_module_cell(&mut app.state, "amp", "amp", &module("amp", &declarations));
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let mut user = User::new(app);

    let gain = "Name: gain, Type: real, Default: 3.75, Range: [0, 1] or [3, 4], excluding (3.25, 3.75) and 0.5, Units: S";
    let last = "Name: stage68, Type: integer, Default: 68, Range: any";
    let row = user.expect(gain);
    assert!(row.width() <= 278.0, "{row:?}");
    assert_eq!(
        row.height(),
        LineHeights::standard(&Tokens::get(&user.ctx)).row
    );
    assert!(user.find(last).is_none());
    user.click_role(gain, egui::accesskit::Role::Row);
    user.frame(vec![
        egui::Event::PointerMoved(row.center()),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -2400.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    for _ in 0..25 {
        user.frame(Vec::new());
    }
    assert!(user.find(gain).is_none());
    assert!(user.ctx.content_rect().contains(user.expect(last).center()));
}

#[test]
fn excluded_gain_can_be_corrected_in_the_same_property_editor() {
    use rspice_app_state::state::parse_params_string;
    let mut app = open_project_app();
    let source = module(
        "amp",
        "  (* desc=\"Small-signal gain\", units=\"S\" *) parameter real gain=3.75 from [0:1] from [3:4] exclude (3.25:3.75) exclude 0.5;\n\
         parameter real threshold=0.8 from [0:1] from [3:gain+4] exclude (gain:gain+1);\n",
    );
    let reference = add_module_cell(&mut app.state, "amp", "amp", &source);
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    let mut user = User::new(app);
    user.app.state.open_property_editor(id);
    user.settle();
    let original = user.component(id);
    type_into(&mut user, "gain", "3.5");
    user.settle();
    let dialog = &user.app.state.design.tabbed_property_dialog;
    assert!(dialog.open);
    assert_eq!(
        dialog.source.as_ref(),
        Some(&rspice_app_design::workbench::app::schematic::edit_authority::schematic_editor_request_source(&user.app.state)),
        "{:?}", dialog.session_error
    );
    assert_eq!(dialog.session_error, None);
    assert!(dialog.draft.validation_errors["gain"].contains("(3.25, 3.75)"));
    assert_eq!(user.component(id), original);
    type_into(&mut user, "gain", "3.25");
    // The validation row closes and the centered dialog shrinks before OK is clicked.
    user.settle();
    let dialog = &user.app.state.design.tabbed_property_dialog;
    assert_eq!(dialog.session_error, None);
    assert!(
        dialog.draft.validation_errors.is_empty(),
        "{:?}",
        dialog.draft.validation_errors
    );
    assert_eq!(
        dialog.draft.get_value("gain"),
        Some(&PropertyValue::number(3.25))
    );
    user.click("OK");
    user.settle();
    let dialog = &user.app.state.design.tabbed_property_dialog;
    assert!(
        !dialog.open,
        "{:?} {:?}",
        dialog.session_error, dialog.draft.commit_error
    );
    assert_eq!(
        parse_params_string(&user.component(id).params)["gain"],
        "3.25"
    );
}

#[test]
fn interval_sheet_checks_static_holes_and_describes_dependent_terms() {
    let mut app = open_project_app();
    let source = module(
        "amp",
        "  parameter real gain=1 from [0:1] from [3:4] exclude (3.25:3.75) exclude 0.5;\n\
         parameter real threshold=1 from [0:1] from [3:gain+4] exclude (gain:gain+1);\n",
    );
    let reference = add_module_cell(&mut app.state, "amp", "amp", &source);
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    let sheet = sheet_of(&app.state, id);
    let gain = sheet.get("gain").unwrap();
    let clauses = "[0, 1] or [3, 4], excluding (3.25, 3.75) and 0.5";
    assert!(gain.description.contains(clauses), "{}", gain.description);
    for value in [0., 1., 3., 3.25, 3.75, 4.] {
        assert!(gain.validate(&PropertyValue::number(value)).is_ok());
    }
    for value in [2., 3.5, 5.] {
        assert!(
            gain.validate(&PropertyValue::number(value))
                .unwrap_err()
                .contains(clauses)
        );
    }
    assert!(gain.validate(&PropertyValue::number(0.5)).is_err());
    let threshold = sheet.get("threshold").unwrap();
    assert!(
        threshold
            .description
            .contains("[0, 1] or [3, gain+4], excluding (gain, gain+1)")
    );
    assert!(
        threshold
            .description
            .contains("checked by the compiled module")
    );
    assert!(threshold.validate(&PropertyValue::number(2.)).is_err());
    assert!(threshold.validate(&PropertyValue::number(8.)).is_ok());
    assert!(sheet.get("m").unwrap().description.contains("$mfactor"));
}

/// Each parameter is a field typed by its declaration: a real with its unit
/// and its range's open and closed ends, an integer that refuses a fraction,
/// an excluded value refused by name, a bound that depends on another
/// parameter stated rather than enforced, and a computed default that says so.
#[test]
fn each_module_parameter_is_a_typed_range_checked_property() {
    let mut app = open_project_app();
    let reference = add_module_cell(&mut app.state, "amp", "amp", &module("amp", KINDS));
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    let sheet = sheet_of(&app.state, id);
    let field = |name: &str| {
        sheet
            .get(name)
            .unwrap_or_else(|| panic!("a {name} field"))
            .clone()
    };
    let number = PropertyValue::number;

    let gain = field("gain");
    assert_eq!(gain.prop_type, PropertyType::Number);
    assert_eq!(gain.unit.as_deref(), Some("S"));
    assert_eq!(gain.category, "Instance parameters");
    assert_eq!(gain.default_value, number(2.5));
    assert!(
        gain.validate(&number(0.0))
            .is_err_and(|error| error.contains("greater than 0")),
        "the open lower end refuses 0"
    );
    assert!(gain.validate(&number(10.0)).is_ok(), "the closed upper end");
    assert!(gain.validate(&number(10.5)).is_err());
    assert_eq!(
        gain.validate(&number(5.0)),
        Err("gain cannot be 5: that value is excluded".to_owned())
    );

    let stages = field("stages");
    assert_eq!(stages.prop_type, PropertyType::Number);
    assert_eq!(stages.category, "Model parameters");
    assert_eq!(
        stages.validate(&number(1.5)),
        Err("stages must be a whole number".to_owned())
    );
    assert!(stages.validate(&number(3.0)).is_ok());

    let lim = field("lim");
    assert_eq!(
        lim.max_value, None,
        "a dependent bound is the module's to check"
    );
    assert!(lim.validate(&number(1e9)).is_ok());
    assert!(
        lim.validate(&number(0.0)).is_err(),
        "its constant end is not"
    );
    assert!(
        lim.description.contains("from (0:vmax]"),
        "{}",
        lim.description
    );

    let vmax = field("vmax");
    assert_eq!(vmax.prop_type, PropertyType::Expression);
    assert_eq!(vmax.default_value, PropertyValue::expression(""));
    assert_eq!(vmax.default_hint.as_deref(), Some("computed"));

    // The component editor and the design check judge typed values by these
    // fields too.
    let mut component = placed(&app.state, id);
    component.params = "gain=5 stages=1.5".to_owned();
    let refusals = rspice_app_design::properties::property_bridge::validate_component_properties(
        &component,
        Some(&sheet),
    );
    assert!(
        refusals
            .iter()
            .any(|(field, error)| field == "gain" && error.contains("cannot be 5")),
        "{refusals:?}"
    );
    assert!(
        refusals
            .iter()
            .any(|(field, error)| field == "stages" && error.contains("whole number")),
        "{refusals:?}"
    );
}

/// A default the module writes as a number is shown as the module wrote it, in
/// the property sheet and in the compiled-parameter table; one it computes is
/// a value in engineering notation.
#[test]
fn a_module_default_is_shown_as_the_module_wrote_it() {
    let mut app = open_project_app();
    let declarations = "  parameter real gain = 1;\n  parameter real big = 10M from (0:inf);\n  parameter real raw = 1e5;\n  parameter real folded = 2 * 50k;\n  parameter real pa[0:1] = '{1k, 2};\n";
    let reference = add_module_cell(&mut app.state, "amp", "amp", &module("amp", declarations));
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    let sheet = sheet_of(&app.state, id);
    let hint = |name: &str| {
        sheet
            .get(name)
            .unwrap_or_else(|| panic!("a {name} field"))
            .default_hint
            .clone()
    };
    assert_eq!(hint("big").as_deref(), Some("10M"));
    assert_eq!(hint("raw").as_deref(), Some("1e5"));
    assert_eq!(hint("folded").as_deref(), Some("100k"));
    assert_eq!(hint("pa").as_deref(), Some("'{1k, 2}"));
    let array = sheet.get("pa").expect("a pa field");
    assert_eq!(array.prop_type, PropertyType::String);
    assert_eq!(array.value_list.map(|list| list.length), Some(Some(2)));

    let contract = stated_contract(&app, &reference);
    let shown = |name: &str| {
        contract
            .iter()
            .find(|parameter| parameter.name == name)
            .unwrap_or_else(|| panic!("a {name} parameter"))
            .default_display()
    };
    assert_eq!(shown("big").as_deref(), Some("10M"));
    assert_eq!(shown("folded").as_deref(), Some("100k"));
}

/// An instance bound to a model card names the card in the deck, keeps the
/// instance parameters it sets, and writes a list as the engine reads it.
#[test]
fn a_bound_instance_names_its_card_and_an_array_reaches_the_deck_as_a_list() {
    let mut app = open_project_app();
    let declarations = "  parameter real gain = 1;\n  (* type=\"instance\" *) parameter real w = 1;\n  (* type=\"instance\" *) parameter real pa[0:1] = '{1, 2};\n";
    let reference = add_module_cell(&mut app.state, "amp", "amp", &module("amp", declarations));
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    set_params(&mut app.state, id, "w=3 pa=\"[4 5]\"");
    assert!(
        app.state
            .model
            .schematic
            .select_instance_model_card(id, Some("myamp".to_owned()))
    );
    let deck = configured_deck(&app).expect("the instance netlists");
    let line = deck
        .lines()
        .find(|line| line.to_ascii_lowercase().contains(" myamp"))
        .unwrap_or_else(|| panic!("the instance names its card:\n{deck}"));
    assert!(
        line.contains("w=3") && line.contains("pa=[4 5]"),
        "the array reaches the deck as a list: {line}"
    );
}

/// A value an instance sets for a parameter its module has since dropped is
/// found and never reaches the deck; removing it lets the run netlist. A module that drops its last parameter accepts none.
#[test]
fn a_parameter_the_module_dropped_is_found_refused_and_removable() {
    let mut app = open_project_app();
    let reference = add_module_cell(
        &mut app.state,
        "amp",
        "amp",
        &module(
            "amp",
            "  parameter real gain = 1m;\n  parameter real offset = 0;\n",
        ),
    );
    open_in_design(&mut app.state, &reference);
    compile_and_publish(&mut app);
    let id = place_from_shelf(&mut app.state, &reference);
    set_params(&mut app.state, id, "gain=2m offset=1m");
    assert!(configured_deck(&app).is_ok());

    open_in_design(&mut app.state, &reference);
    edit_source(&mut app, &module("amp", "  parameter real gain = 1m;\n"));
    compile_and_publish(&mut app);
    app.state.open_workspace_view(CellViewRef::default_top());

    assert_eq!(
        app.state
            .model
            .undeclared_instance_parameters(&placed(&app.state, id)),
        [("offset".to_owned(), "1m".to_owned())]
    );
    let refusal = configured_deck(&app).expect_err("the stale value is never emitted");
    assert!(
        refusal.contains("parameter `offset` is not declared"),
        "{refusal}"
    );

    assert_eq!(
        app.state
            .model
            .remove_undeclared_instance_parameter(id, "offset"),
        Ok(true)
    );
    assert_eq!(placed(&app.state, id).params, "gain=2m");
    let deck = configured_deck(&app).expect("the run netlists once it is removed");
    assert!(deck.lines().any(|line| line.contains("gain=2m")), "{deck}");

    open_in_design(&mut app.state, &reference);
    edit_source(
        &mut app,
        "module amp(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ 1m * V(p, n);\nendmodule\n",
    );
    compile_and_publish(&mut app);
    app.state.open_workspace_view(CellViewRef::default_top());
    let refusal = configured_deck(&app)
        .expect_err("a module with no parameters accepts none, rather than passing them through");
    assert!(
        refusal.contains("parameter `gain` is not declared"),
        "{refusal}"
    );
}
