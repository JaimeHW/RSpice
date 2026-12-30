//! What Bulk edit finds, what one apply writes, and how its dialog stands.
//!
//! An apply is checked whole before it touches anything and lands as one undo
//! step; each listed part shows what it reads and what it will read, or why
//! the property does not reach it; `default` clears a property to what the
//! part inherits.

use super::*;
#[cfg(test)]
use crate::state::SchematicState;
use crate::state::{LibraryCellInstance, Point};
#[cfg(test)]
use crate::workbench::design::test_host::DesignTestHost;

pub fn component(id: u64, name: &str) -> Component {
    Component::new(id, ComponentType::CellInstance, Point::new(id as i32, 0))
        .with_name_value(name, "OPA189")
        .with_library_cell(LibraryCellInstance::new("analog", "OPA189", "symbol"))
}

#[test]
fn wildcard_filter_is_case_insensitive_and_anchored_when_requested() {
    assert!(wildcard_match("OPA*", "opa189/tt"));
    assert!(wildcard_match("*189*", "OPA189/tt"));
    assert!(!wildcard_match("OPA*", "xOPA189"));
    assert!(!wildcard_match("*189", "OPA189/tt"));
}

/// The open dialog reads the project's parts once and plans them once: the
/// rows again when a drawing or the filter changes, the plan alone when the
/// new value or a tick does.
#[test]
fn the_rows_and_the_plan_stand_until_what_they_are_read_from_changes() {
    let mut state = DesignTestHost::default();
    let part = |id: u64| {
        let at = Point::new(i32::try_from(id).expect("a small id") * 40, 0);
        let mut part = Component::new(id, ComponentType::Resistor, at);
        part.name = format!("R{id}");
        part.value = "1k".to_owned();
        part
    };
    state.model.schematic.document_mut_for_test().components = (1..=500).map(part).collect();
    let mut dialog = SelectionBulkEditDialogState::default();
    open_selection_bulk_edit_dialog(
        &mut dialog,
        &SelectionBulkFilterSession::default(),
        &state.model,
    );
    let shown = |dialog: &mut SelectionBulkEditDialogState, state: &DesignTestHost| {
        let reader = FieldReader {
            registry: &state.design.property_registry,
            locale: state.workbench.number_locale,
        };
        let listed = shown_rows(dialog, &state.model);
        let plan = shown_plan(dialog, &state.model, reader, &listed);
        let authority = dialog.authority.as_ref().expect("an open dialog");
        (listed, plan, authority.stale_reason(&state.model))
    };
    let first = shown(&mut dialog, &state);
    assert_eq!(
        (first.0.rows.len(), first.1.reached, first.1.ticked),
        (500, 500, 0)
    );
    let again = shown(&mut dialog, &state);
    assert!(Arc::ptr_eq(&first.0, &again.0) && Arc::ptr_eq(&first.1, &again.1));
    assert_eq!(again.2, None);

    dialog.selected.insert(first.0.rows[0].key.clone());
    dialog.new_value = "2k".to_owned();
    let typed = shown(&mut dialog, &state);
    assert!(
        Arc::ptr_eq(&first.0, &typed.0),
        "a new value finds the same parts"
    );
    assert_eq!((typed.1.changed(), typed.1.ticked), (1, 1));

    let document = state.model.schematic.document_mut_for_test();
    document.components.push(part(501));
    let edited = shown(&mut dialog, &state);
    assert_eq!(edited.0.rows.len(), 501);
    assert!(
        edited.2.is_some(),
        "the drawing was edited under the dialog"
    );
}

/// A pattern without `*` is the whole text, so `value = 1k` does not tick
/// 5.1k, 11k or 1k5; with `*`, a piece is found wherever it falls, so `R*0`
/// finds R100 though R's first 0 is not its last character.
#[test]
fn a_pattern_is_exact_unless_a_star_is_typed_and_a_star_finds_any_run() {
    assert!(wildcard_match("1k", "1K"));
    for other in ["5.1k", "11k", "1k5"] {
        assert!(!wildcard_match("1k", other), "{other}");
    }
    assert!(wildcard_match("R*0", "R100"));
    assert!(wildcard_match("1*0", "100"));
    assert!(wildcard_match("*0", "100"));
    assert!(wildcard_match("a*b*c", "abc"));
    assert!(wildcard_match("*", "anything"));
    assert!(!wildcard_match("R*0", "R101"));
    assert!(!wildcard_match("ab*ba", "aba"), "the ends do not overlap");

    let mut state = DesignTestHost::default();
    let mut parts = Vec::new();
    for (id, value) in [(1, "1k"), (2, "5.1k"), (3, "11k")] {
        let mut part = Component::new(id, ComponentType::Resistor, Point::new(id as i32 * 100, 0));
        part.name = format!("R{id}");
        part.value = value.to_owned();
        parts.push(part);
    }
    state.model.schematic.document_mut_for_test().components = parts;
    let filter = SelectionBulkFilter {
        current_property: "value = 1k".to_owned(),
        ..SelectionBulkFilter::default()
    };
    let rows = build_rows(&state.model, &filter);
    assert_eq!(
        rows.iter()
            .map(|row| row.object.as_str())
            .collect::<Vec<_>>(),
        vec!["R1"]
    );
}

/// The dialog proposes nothing: it opens with no value and Apply says
/// what it is waiting for.
#[test]
fn bulk_edit_opens_with_no_value_and_apply_waits_for_one() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1")];

    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );

    let dialog = &state.design.selection_bulk_edit;
    assert!(dialog.open);
    assert_eq!(dialog.new_value, "");
    assert!(missing_value_reason(dialog).is_some());
}

/// Bulk edit opened on three selected resistors ticks those three and no
/// other part the filter lists; a different property keeps the ticks; with
/// nothing selected nothing is ticked, so an Apply cannot reach parts the
/// reader never chose.
#[test]
fn bulk_edit_starts_from_the_selection() {
    let mut state = DesignTestHost::default();
    let mut parts = Vec::new();
    for id in 1..=5 {
        let mut part = Component::new(id, ComponentType::Resistor, Point::new(id as i32 * 100, 0));
        part.name = format!("R{id}");
        part.value = "1k".to_owned();
        parts.push(part);
    }
    state.model.schematic.document_mut_for_test().components = parts;
    for id in 1..=3 {
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(id);
    }
    let ticked = |state: &DesignTestHost| -> Vec<u64> {
        state
            .design
            .selection_bulk_edit
            .selected
            .iter()
            .map(|key| key.object_id)
            .collect()
    };

    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    assert_eq!(ticked(&state), vec![1, 2, 3]);

    state.design.selection_bulk_edit.property = SelectionBulkProperty::Tolerance;
    handle_selection_bulk_body_action(
        &mut state.design.selection_bulk_edit,
        &mut state.design.schematic_bulk_edit_filters,
        &state.model,
        SelectionBulkBodyAction::PropertyChanged,
    );
    assert_eq!(
        ticked(&state),
        vec![1, 2, 3],
        "a new property keeps the ticks"
    );

    state.model.schematic.session.editor.selection.clear();
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    assert!(ticked(&state).is_empty());
}

/// The value is what is most often changed in bulk: every 10k resistor to
/// 12k. It is a property of its own and is written to the part's value,
/// and `value=` is refused as a parameter override, which would have added
/// a parameter named value to the card and left the value at 10k.
#[test]
fn bulk_edit_sets_the_value_of_the_ticked_parts() {
    let mut state = DesignTestHost::default();
    let mut parts = Vec::new();
    for (id, value) in [(1, "10k"), (2, "10k"), (3, "10k")] {
        let mut part = Component::new(id, ComponentType::Resistor, Point::new(id as i32 * 100, 0));
        part.name = format!("R{id}");
        part.value = value.to_owned();
        parts.push(part);
    }
    state.model.schematic.document_mut_for_test().components = parts;
    state.model.schematic.init_undo_history();
    for id in [1, 2] {
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(id);
    }
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    assert_eq!(
        state.design.selection_bulk_edit.property,
        SelectionBulkProperty::Value
    );
    state.design.selection_bulk_edit.new_value = "12k".to_owned();

    commit(&mut state).expect("the value applies");

    let values: Vec<(&str, &str)> = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|part| (part.value.as_str(), part.params.as_str()))
        .collect();
    assert_eq!(values, vec![("12k", ""), ("12k", ""), ("10k", "")]);
    let prompt = state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
        .unwrap_or_default();
    assert!(
        prompt.starts_with("Bulk edit changed 2 objects") && !prompt.contains("undo step"),
        "{prompt}"
    );
    assert!(
        validate_bulk_value(
            SelectionBulkProperty::ParameterOverride,
            "value=12k",
            SelectionBulkUnsetBehavior::SetExplicitValue,
            None,
        )
        .is_err()
    );
}

/// Temperature reached every ticked part, so a source took `temp=` and the
/// netlist refused it. A part whose kind takes no temperature is skipped
/// with the reason in its To column, and the footer counts it; the other
/// ticked part still changes.
#[test]
fn temperature_reaches_only_parts_that_take_one() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        resistor(1, "R1", "1k"),
        Component::new(2, ComponentType::VoltageSource, Point::new(100, 0))
            .with_name_value("V1", "5"),
    ];
    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.property = SelectionBulkProperty::Temperature;
    state.design.selection_bulk_edit.new_value = "85".to_owned();
    let (rows, plan) = plan_of(&state);
    assert_eq!(names(&rows), ["R1", "V1"]);
    assert_eq!(
        plan.rows,
        [
            RowChange::Changes(Reading::Inherited, Reading::Held("85".to_owned())),
            RowChange::Skipped("Takes no temperature".to_owned()),
        ]
    );
    assert_eq!(
        plan_hint(&state.design.selection_bulk_edit, &plan).0,
        "1 part changes; 1 is skipped."
    );
}

/// A distribution is stored as its keyword, and only on parts a tolerance
/// applies to.
#[test]
fn a_distribution_bulk_edit_reaches_the_parts_it_applies_to() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components =
        vec![resistor(1, "R1", "1k"), resistor(2, "R2", "1k")];
    let distribution = SelectionBulkProperty::ToleranceDistribution;
    apply_to_all(&mut state, distribution, "Uniform").expect("a distribution");
    assert_eq!(params(&state), ["tol_dist=uniform"; 2]);

    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1")];
    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ToleranceDistribution;
    state.design.selection_bulk_edit.new_value = "uniform".to_owned();
    assert_eq!(
        plan_of(&state).1.rows,
        [RowChange::Skipped("Has no tolerance".to_owned())]
    );
}

/// A cell's `m` is how many copies it stands for, which has a field of its
/// own: an override goes there, and `default` takes it away.
#[test]
fn a_parameter_override_goes_where_the_part_keeps_it_and_default_clears_it() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1")];
    let copies = |state: &DesignTestHost| {
        let part = &state.model.schematic.document().components[0];
        assert!(part.params.is_empty(), "{}", part.params);
        part.multiplicity.map(|copies| copies.value())
    };
    let parameter = SelectionBulkProperty::ParameterOverride;
    apply_to_all(&mut state, parameter, "m=4").expect("four copies");
    assert_eq!(copies(&state), Some(4.0));
    apply_to_all(&mut state, parameter, "m=default").expect("one copy");
    assert_eq!(copies(&state), None);
}

#[test]
fn invalid_numeric_value_leaves_document_and_undo_history_unchanged() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1")];
    state.model.schematic.init_undo_history();
    let temperature = SelectionBulkProperty::Temperature;
    assert!(apply_to_all(&mut state, temperature, "-300").is_err());
    assert_eq!(params(&state), [""]);
    assert!(!state.model.schematic.can_undo());
}

/// Each ticked part takes the new value as its own field reads it, and a part
/// whose field refuses it says why on its row and keeps what it has.
#[test]
fn each_part_reads_the_new_value_as_its_own_field_does() {
    let mut state = DesignTestHost::default();
    let parts = vec![
        resistor(1, "R1", "10k"),
        Component::new(2, ComponentType::VoltageSource, Point::new(200, 0))
            .with_name_value("V1", "5"),
    ];
    state.model.schematic.document_mut_for_test().components = parts;
    let values = |state: &DesignTestHost| {
        let components = &state.model.schematic.document().components;
        [components[0].value.clone(), components[1].value.clone()]
    };
    let value = SelectionBulkProperty::Value;
    apply_to_all(&mut state, value, "4k7").expect("resistor code");
    assert_eq!(values(&state), ["4.7k", "4.7k"]);

    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.new_value = "10kk".to_owned();
    for row in plan_of(&state).1.rows {
        assert!(
            matches!(
                &row,
                RowChange::Refused(Reading::Held(value), why)
                    if value == "4.7k" && why.contains("10kk")
            ),
            "{row:?}"
        );
    }
    assert!(commit(&mut state).is_err());
    assert_eq!(values(&state), ["4.7k", "4.7k"]);
}

/// A parameter with a space in it is stored so that the part's parameters
/// still read, and one that decides what a part draws redraws it.
#[test]
fn a_setting_is_stored_whole_and_redraws_its_parts() {
    use rspice_design::schematic::functional_catalog::{
        functional_library_binding, functional_part,
    };
    let placed = |id: u64, name: &str, part: &str| {
        Component::new(
            id,
            ComponentType::CellInstance,
            Point::new(id as i32 * 300, 0),
        )
        .with_name_value(name, "")
        .with_library_cell(functional_library_binding(functional_part(part).unwrap()))
    };
    let mut state = DesignTestHost::default();
    let regulator = "rspice.functional.linear_regulator";
    state.model.schematic.document_mut_for_test().components =
        vec![placed(1, "U1", regulator), placed(2, "U2", regulator)];
    let parameter = SelectionBulkProperty::ParameterOverride;
    apply_to_all(&mut state, parameter, "TYPE=Adjustable").expect("a setting");
    for part in &state.model.schematic.document().components {
        let pins = &part.library_cell.as_ref().expect("bound").terminal_order;
        assert!(pins.iter().any(|pin| pin == "ADJ"), "{pins:?}");
    }

    state.model.schematic.document_mut_for_test().components =
        vec![placed(3, "U3", "rspice.functional.inverter")];
    apply_to_all(&mut state, parameter, "OUTPUT=Open drain").expect("a setting");
    let stored = crate::state::parse_params_string(&params(&state)[0]);
    assert_eq!(stored["output"], "Open drain");
    assert_eq!(stored.len(), 1, "{stored:?}");
}

/// The wires on a converter's outputs go with the outputs when Bulk edit
/// changes its bits, as they do when Properties does.
#[test]
fn a_setting_that_moves_pins_takes_their_wires_along() {
    use crate::state::Wire;
    use rspice_design::schematic::converter_catalog::{
        conform_converter, converter_library_binding, converter_part,
    };
    let descriptor = converter_part("rspice.converter.adc").expect("it ships");
    let mut part = Component::new(1, ComponentType::CellInstance, Point::new(300, 300))
        .with_library_cell(converter_library_binding(descriptor))
        .with_name_value("A1", "adc");
    part.params = "bits=8".to_owned();
    conform_converter(&mut part).expect("bits it takes");
    let output = |part: &Component| {
        let pins = part.terminal_positions_resolved(None);
        let found = pins.into_iter().find(|(name, _)| name == "D3");
        found.expect("the output").1
    };
    let stood = output(&part);
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.wires = vec![Wire::segment(2, stood, Point::new(stood.x + 40, stood.y))];
    document.components = vec![part];

    apply_to_all(
        &mut state,
        SelectionBulkProperty::ParameterOverride,
        "bits=4",
    )
    .expect("a setting");
    let document = state.model.schematic.document();
    let now = output(&document.components[0]);
    assert_ne!(now, stood);
    assert!(
        document.wires.iter().any(|wire| wire.points.contains(&now)),
        "{:?}",
        document.wires
    );
}

/// Working out what Apply would do writes nothing and opens no undo step.
#[test]
fn the_plan_is_exact_without_touching_the_document() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components =
        vec![component(1, "X1"), component(2, "X2")];
    let rows = build_rows(&state.model, &SelectionBulkFilter::default());
    let selected = rows.iter().map(|row| row.key.clone()).collect();

    let plan = plan_rows(
        &state.model,
        reader(&state),
        &rows,
        &selected,
        SelectionBulkProperty::Value,
        "OPA190",
        "",
    );
    assert_eq!(plan.changed(), 2);
    assert_eq!(plan.skipped(), 0);
    assert!(plan.error.is_none());
    assert!(!state.model.schematic.can_undo());
    assert!(
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .all(|component| component.value == "OPA189")
    );
}

#[test]
fn authority_rejects_active_selection_and_external_buffer_drift() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1")];
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(1);
    state
        .model
        .workspace
        .insert_schematic_editor("user/child/schematic".to_owned(), SchematicState::default());
    let authority = SelectionBulkEditAuthority::capture(&state.model);
    assert!(authority.stale_reason(&state.model).is_none());

    state.model.schematic.session.editor.selection.clear();
    assert!(authority.stale_reason(&state.model).is_some());
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(1);
    state
        .model
        .workspace
        .schematic_editor_mut("user/child/schematic")
        .expect("external buffer")
        .editor
        .document_mut_for_test()
        .components
        .push(component(2, "X2"));
    assert!(authority.stale_reason(&state.model).is_some());
}

/// The whole project lists every cell view's parts, and each can be ticked
/// unless its cell view is read-only.
#[test]
fn complete_project_rows_are_editable_unless_their_cell_view_is_read_only() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1")];
    let mut external = SchematicState::default();
    external.document_mut_for_test().components = vec![component(2, "X2")];
    state
        .model
        .workspace
        .insert_schematic_editor("user/child/schematic".to_owned(), external);
    let mut vendor = SchematicState::default();
    vendor.document_mut_for_test().components = vec![component(3, "X3")];
    state
        .model
        .workspace
        .insert_schematic_editor("vendor/ref/schematic".to_owned(), vendor);
    let mut library = crate::state::Library::new("vendor");
    library.read_only = true;
    state.model.library_manager.add_library(library);
    let filter = SelectionBulkFilter {
        hierarchy_scope: SelectionBulkHierarchyScope::CompleteProject,
        ..SelectionBulkFilter::default()
    };
    let rows = build_rows(&state.model, &filter);

    assert_eq!(rows.len(), 3);
    let locks = rows
        .iter()
        .map(|row| (row.object.as_str(), row.lock.as_deref()))
        .collect::<Vec<_>>();
    assert!(locks.contains(&("X1", None)));
    assert!(locks.contains(&("X2", None)));
    assert!(locks.contains(&("X3", Some("Read-only library"))));
}

/// The default scope reaches the blocks the cell view in front places, and
/// the blocks those place, never the cell views above; an Apply that changes
/// parts in front and in a block is one undo step. It reached the parent
/// cells, every row locked, and never the blocks below.
#[test]
fn the_default_scope_edits_the_blocks_below_as_one_undo_step() {
    let mut state = DesignTestHost::default();
    let top = state.model.workspace.content.active_schematic_reference();
    let resistor = |id: u64, name: &str| {
        let mut part = Component::new(id, ComponentType::Resistor, Point::new(id as i32, 0));
        part.name = name.to_owned();
        part.value = "1k".to_owned();
        part
    };
    let block = |id: u64, cell: &str| {
        let mut part = Component::new(id, ComponentType::CellInstance, Point::new(id as i32, 0));
        part.name = format!("X{id}");
        part.library_cell = Some(LibraryCellInstance::new(&top.library, cell, "schematic"));
        part
    };
    let held = |state: &mut DesignTestHost, cell: &str, parts: Vec<Component>| {
        let mut buffer = SchematicState::default();
        buffer.document_mut_for_test().components = parts;
        buffer.init_undo_history();
        state.model.workspace.insert_schematic_editor(
            crate::state::CellViewRef::new(&top.library, cell, "schematic").key(),
            buffer,
        );
    };
    held(
        &mut state,
        "amp",
        vec![resistor(1, "R10"), block(2, "bias")],
    );
    held(&mut state, "bias", vec![resistor(1, "R20")]);
    held(&mut state, "parent", vec![resistor(1, "R30")]);
    state.model.schematic.document_mut_for_test().components =
        vec![resistor(1, "R1"), block(2, "amp")];
    state.model.schematic.init_undo_history();

    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    assert_eq!(
        state.design.selection_bulk_edit.filter.hierarchy_scope,
        SelectionBulkHierarchyScope::CellAndBlocksBelow
    );
    state.design.selection_bulk_edit.filter.current_property = "value = 1k".to_owned();
    act(&mut state, SelectionBulkBodyAction::FilterChanged);
    let rows = build_rows(&state.model, &state.design.selection_bulk_edit.filter);
    let mut listed = rows
        .iter()
        .map(|row| (row.object.as_str(), row.editable()))
        .collect::<Vec<_>>();
    listed.sort_unstable();
    assert_eq!(
        listed,
        [("R1", true), ("R10", true), ("R20", true)],
        "the cell in front and both blocks below, not the parent"
    );

    state.design.selection_bulk_edit.new_value = "2k".to_owned();
    commit(&mut state).expect("the edit reaches every ticked part");
    let value_in = |state: &DesignTestHost, cell: &str| {
        state.model.workspace.content.schematic_buffers
            [&crate::state::CellViewRef::new(&top.library, cell, "schematic").key()]
            .document()
            .components[0]
            .value
            .clone()
    };
    assert_eq!(state.model.schematic.document().components[0].value, "2k");
    assert_eq!(value_in(&state, "amp"), "2k");
    assert_eq!(value_in(&state, "bias"), "2k");
    assert_eq!(value_in(&state, "parent"), "1k");

    let undone = crate::workbench::app::actions::workspace::history::undo_project_design(
        state.design.schematic_restore_parts(),
        &mut state.model,
        &mut state.workbench,
        &state.runs,
        None,
    )
    .expect("the step undoes");
    assert!(undone.is_some());
    assert_eq!(state.model.schematic.document().components[0].value, "1k");
    assert_eq!(value_in(&state, "amp"), "1k");
    assert_eq!(value_in(&state, "bias"), "1k");
}

/// A port or a ground symbol is not a part: no property here edits one, so
/// neither is listed. Ports were listed and locked for all but Display.
#[test]
fn ports_and_grounds_are_not_listed() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        resistor(1, "R1", "1k"),
        Component::new(2, ComponentType::Port, Point::new(200, 0)).with_name_value("VIN", ""),
        Component::new(3, ComponentType::Ground, Point::new(300, 0)),
    ];
    let rows = build_rows(&state.model, &SelectionBulkFilter::default());
    assert_eq!(names(&rows), ["R1"]);
}

/// A display mode changes no analysis, so neither the impact pane nor the
/// status line counts analyses for it. It reported every enabled analysis as
/// affected whatever the property.
#[test]
fn a_display_edit_reports_no_analyses_affected() {
    let mut state = DesignTestHost::default();
    let mut part = Component::new(1, ComponentType::Resistor, Point::new(0, 0));
    part.name = "R1".to_owned();
    part.value = "1k".to_owned();
    state.model.schematic.document_mut_for_test().components = vec![part];
    state.model.schematic.init_undo_history();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(1);
    state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test plan is stable")
        .insert(crate::simulation::plan::AnalysisKind::OperatingPoint)
        .expect("an operating point inserts");
    assert!(state.model.sim_setup.enabled_analysis_instance_count() > 0);
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    state.design.selection_bulk_edit.property = SelectionBulkProperty::Display;
    state.design.selection_bulk_edit.new_value = "value only".to_owned();
    assert!(!changes_the_circuit(
        state.design.selection_bulk_edit.property
    ));

    commit(&mut state).expect("the display mode applies");
    assert_eq!(
        state
            .workbench
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.as_str()),
        Some("Bulk edit changed 1 object.")
    );
    assert!(changes_the_circuit(SelectionBulkProperty::Value));
}

/// Two parts, nothing selected, and the dialog open.
#[cfg(test)]
fn two_parts() -> DesignTestHost {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components =
        vec![component(1, "X1"), component(2, "X2")];
    state.model.schematic.init_undo_history();
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    state
}

#[cfg(test)]
fn act(state: &mut DesignTestHost, action: SelectionBulkBodyAction) {
    handle_selection_bulk_body_action(
        &mut state.design.selection_bulk_edit,
        &mut state.design.schematic_bulk_edit_filters,
        &state.model,
        action,
    );
}

/// The Display list opens on how the first ticked part is lettered, so the
/// value it edits is in view; it opened blank, and Apply waited on a choice
/// even to keep a mode.
#[test]
fn the_display_list_opens_on_the_current_value() {
    let mut state = two_parts();
    state.model.schematic.document_mut_for_test().components[1].display_mode =
        ComponentDisplayMode::NameOnly;
    state.design.selection_bulk_edit.filter.current_property = "name = X2".to_owned();
    act(&mut state, SelectionBulkBodyAction::FilterChanged);
    state.design.selection_bulk_edit.property = SelectionBulkProperty::Display;
    act(&mut state, SelectionBulkBodyAction::PropertyChanged);
    assert_eq!(state.design.selection_bulk_edit.new_value, "name only");
    assert_eq!(
        missing_value_reason(&state.design.selection_bulk_edit),
        None
    );

    state.design.selection_bulk_edit.selected.clear();
    act(&mut state, SelectionBulkBodyAction::PropertyChanged);
    assert_eq!(
        state.design.selection_bulk_edit.new_value, "inherit",
        "with nothing ticked the list opens on Inherit"
    );
}

#[cfg(test)]
fn resistor(id: u64, name: &str, value: &str) -> Component {
    Component::new(id, ComponentType::Resistor, Point::new(id as i32 * 100, 0))
        .with_name_value(name, value)
}

/// Opens the dialog with every listed part ticked.
#[cfg(test)]
fn open_ticking_all(state: &mut DesignTestHost) {
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    let rows = build_rows(&state.model, &state.design.selection_bulk_edit.filter);
    state.design.selection_bulk_edit.selected = rows.into_iter().map(|row| row.key).collect();
}

/// Apply what the dialog holds.
#[cfg(test)]
fn commit(state: &mut DesignTestHost) -> Result<(), String> {
    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
        &state.design.property_registry,
    )
}

/// Open the dialog with every listed part ticked, set `property` to `value`
/// and apply it.
#[cfg(test)]
fn apply_to_all(
    state: &mut DesignTestHost,
    property: SelectionBulkProperty,
    value: &str,
) -> Result<(), String> {
    open_ticking_all(state);
    state.design.selection_bulk_edit.property = property;
    state.design.selection_bulk_edit.new_value = value.to_owned();
    commit(state)
}

#[cfg(test)]
fn reader(state: &DesignTestHost) -> FieldReader<'_> {
    FieldReader {
        registry: &state.design.property_registry,
        locale: state.workbench.number_locale,
    }
}

/// Each part's parameter text.
#[cfg(test)]
fn params(state: &DesignTestHost) -> Vec<String> {
    let components = &state.model.schematic.document().components;
    components.iter().map(|part| part.params.clone()).collect()
}

/// The listed parts and what Apply would do to each, as the dialog draws
/// them.
#[cfg(test)]
fn plan_of(state: &DesignTestHost) -> (Vec<SelectionBulkRow>, BulkPlan) {
    let dialog = &state.design.selection_bulk_edit;
    let rows = build_rows(&state.model, &dialog.filter);
    let plan = plan_rows(
        &state.model,
        reader(state),
        &rows,
        &dialog.selected,
        dialog.property,
        &dialog.new_value,
        &dialog.filter.current_property,
    );
    (rows, plan)
}

#[cfg(test)]
fn names(rows: &[SelectionBulkRow]) -> Vec<&str> {
    rows.iter().map(|row| row.object.as_str()).collect()
}

/// Each listed part reads what it holds now and what Apply leaves it
/// holding: a ticked part that changes, a ticked one that already reads the
/// value, and an unticked one that keeps its own. Apply writes only the part
/// that changes, as one undo step.
#[test]
fn each_part_reads_from_and_to_and_apply_writes_only_what_changes() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        resistor(1, "R1", "10k"),
        resistor(2, "R2", "12k"),
        resistor(3, "R3", "10k"),
    ];
    state.model.schematic.init_undo_history();
    for id in [1, 2] {
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(id);
    }
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    state.design.selection_bulk_edit.new_value = "12k".to_owned();
    let (rows, plan) = plan_of(&state);
    assert_eq!(names(&rows), ["R1", "R2", "R3"]);
    let held = |value: &str| Reading::Held(value.to_owned());
    assert_eq!(
        plan.rows,
        [
            RowChange::Changes(held("10k"), held("12k")),
            RowChange::Unchanged(held("12k")),
            RowChange::Stays(held("10k")),
        ]
    );
    assert_eq!(
        plan_hint(&state.design.selection_bulk_edit, &plan).0,
        "1 part changes."
    );

    commit(&mut state).expect("R1 changes");
    let values = |state: &DesignTestHost| {
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .map(|part| part.value.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(values(&state), ["12k", "12k", "10k"]);
    let prompt = state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
        .unwrap_or_default();
    assert!(prompt.starts_with("Bulk edit changed 1 object"), "{prompt}");
    assert!(state.model.schematic.undo());
    assert_eq!(values(&state), ["10k", "12k", "10k"]);
    assert!(!state.model.schematic.can_undo(), "one undo step");
}

/// `default`, typed or chosen as Default in a list, clears the property to
/// what the part inherits: the To column reads the inherited default and
/// Apply removes the part's own value.
#[test]
fn default_clears_a_property_to_what_the_part_inherits() {
    let mut state = DesignTestHost::default();
    let mut warm = resistor(1, "R1", "1k");
    warm.params = "temp=85".to_owned();
    let mut spread = resistor(2, "R2", "1k");
    spread.params = "tol_dist=uniform".to_owned();
    state.model.schematic.document_mut_for_test().components = vec![warm, spread];
    state.model.schematic.init_undo_history();
    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.property = SelectionBulkProperty::Temperature;
    state.design.selection_bulk_edit.new_value = "default".to_owned();
    assert_eq!(
        missing_value_reason(&state.design.selection_bulk_edit),
        None
    );
    let (_, plan) = plan_of(&state);
    assert_eq!(
        plan.rows[..2],
        [
            RowChange::Changes(Reading::Held("85".to_owned()), Reading::Inherited),
            RowChange::Unchanged(Reading::Inherited),
        ]
    );
    commit(&mut state).expect("the temperature clears");
    assert!(
        state.model.schematic.document().components[0]
            .params
            .is_empty()
    );

    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ToleranceDistribution;
    state.design.selection_bulk_edit.new_value = DEFAULT_WORD.to_owned();
    let (rows, plan) = plan_of(&state);
    assert_eq!(names(&rows), ["R1", "R2"]);
    assert_eq!(
        plan.rows[1],
        RowChange::Changes(Reading::Held("uniform".to_owned()), Reading::Inherited)
    );
    commit(&mut state).expect("the distribution clears");
    assert!(
        state.model.schematic.document().components[1]
            .params
            .is_empty()
    );
}

/// The Kind list offers every kind the scope holds by its palette name,
/// whichever is chosen, and a chosen kind lists only its parts.
#[test]
fn the_kind_filter_lists_one_kind_of_part() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        resistor(1, "R1", "1k"),
        Component::new(2, ComponentType::Capacitor, Point::new(200, 0)).with_name_value("C1", "1n"),
        resistor(3, "R2", "2k"),
    ];
    let filter = SelectionBulkFilter {
        kind: "Resistor".to_owned(),
        ..SelectionBulkFilter::default()
    };
    let (rows, kinds) = build_rows_and_kinds(&state.model, &filter);
    assert_eq!(names(&rows), ["R1", "R2"]);
    assert_eq!(kinds, ["Capacitor", "Resistor"]);
}

/// `name = R1*` in Where finds parts by name, and a changed filter ticks
/// what it finds.
#[test]
fn where_finds_parts_by_name() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        resistor(1, "R1", "1k"),
        resistor(2, "R2", "1k"),
        resistor(3, "R10", "1k"),
    ];
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    state.design.selection_bulk_edit.filter.current_property = "name = R1*".to_owned();
    act(&mut state, SelectionBulkBodyAction::FilterChanged);
    let (rows, _) = plan_of(&state);
    assert_eq!(names(&rows), ["R1", "R10"]);
    assert_eq!(
        state
            .design
            .selection_bulk_edit
            .selected
            .iter()
            .map(|key| key.object_id)
            .collect::<Vec<_>>(),
        [1, 3]
    );
}

/// What a source drives comes from the stimulus it follows, so a new value
/// for it would be stored and never run. The row says so and Apply leaves the
/// source alone; what the source itself owns still changes.
#[test]
fn a_source_that_follows_a_stimulus_is_passed_over_for_what_the_stimulus_sets() {
    use rspice_design::stimulus_library::definition::StimulusDefinition;

    let mut state = DesignTestHost::default();
    let mut vdd = StimulusDefinition::new("vdd", ComponentType::VoltageSource).expect("a stimulus");
    vdd.value = "3.3".to_owned();
    let mut follower =
        Component::new(1, ComponentType::VoltageSource, Point::new(0, 0)).with_name_value("V1", "");
    follower.follows = Some(vdd.id());
    let library = &mut state.model.workspace.content.stimulus_library;
    library.insert(vdd).expect("the library takes it");
    let local = Component::new(2, ComponentType::VoltageSource, Point::new(200, 0))
        .with_name_value("V2", "1");
    let document = state.model.schematic.document_mut_for_test();
    document.components = vec![follower.clone(), local];
    state.model.schematic.init_undo_history();

    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.new_value = "5".to_owned();
    let (rows, plan) = plan_of(&state);
    assert_eq!(names(&rows), ["V1", "V2"]);
    assert_eq!(
        plan.rows[0],
        RowChange::Skipped("Follows stimulus vdd".to_owned())
    );
    assert_eq!(plan.changed(), 1);
    commit(&mut state).expect("V2 takes the value");
    let parts = &state.model.schematic.document().components;
    assert_eq!(parts[0], follower, "nothing is stored on the follower");
    assert_eq!(parts[1].value, "5");

    apply_to_all(&mut state, SelectionBulkProperty::ParameterOverride, "rs=2")
        .expect("the series resistance is the source's own");
    assert_eq!(params(&state), ["rs=2", "rs=2"]);
}

/// Where finds a parameter by its own name, underscores and all.
#[test]
fn where_finds_a_parameter_with_an_underscore_in_its_name() {
    let mut drawn = resistor(1, "R1", "1k");
    drawn.params = "tol_dist=uniform w_drawn=1u".to_owned();
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![drawn, resistor(2, "R2", "1k")];
    for (asked, found) in [
        ("tol_dist = uniform", vec!["R1"]),
        ("W_drawn = 1u", vec!["R1"]),
        ("w_drawn = 2u", vec![]),
        ("w drawn", vec![]),
    ] {
        let filter = SelectionBulkFilter {
            current_property: asked.to_owned(),
            ..SelectionBulkFilter::default()
        };
        assert_eq!(names(&build_rows(&state.model, &filter)), found, "{asked}");
    }
}

/// Parts selected on the canvas are listed and ticked whatever was filtered
/// for the last time; with nothing selected the last filter is kept.
#[test]
fn a_filter_of_the_last_edit_hides_none_of_the_selected_parts() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        resistor(1, "R1", "1k"),
        Component::new(2, ComponentType::Capacitor, Point::new(200, 0)).with_name_value("C1", "1n"),
    ];
    state.design.schematic_bulk_edit_filters.active.kind = "Resistor".to_owned();
    let open = |state: &mut DesignTestHost| {
        open_selection_bulk_edit_dialog(
            &mut state.design.selection_bulk_edit,
            &state.design.schematic_bulk_edit_filters,
            &state.model,
        );
        let dialog = &state.design.selection_bulk_edit;
        let rows = build_rows(&state.model, &dialog.filter);
        let ticked = dialog.selected.iter().map(|key| key.object_id);
        (
            rows.into_iter().map(|row| row.object).collect::<Vec<_>>(),
            ticked.collect::<Vec<_>>(),
        )
    };
    let selection = &mut state.model.schematic.session.editor.selection;
    selection.select_component(2);
    assert_eq!(
        open(&mut state),
        (vec!["C1".to_owned(), "R1".to_owned()], vec![2])
    );
    state.model.schematic.session.editor.selection.clear();
    assert_eq!(open(&mut state), (vec!["R1".to_owned()], vec![]));
}
