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

pub fn component(id: u64, name: &str, section: Option<&str>) -> Component {
    let mut component = Component::new(id, ComponentType::CellInstance, Point::new(id as i32, 0))
        .with_name_value(name, "OPA189");
    let mut binding = LibraryCellInstance::new("analog", "OPA189", "symbol");
    binding.model_section = section.map(str::to_owned);
    component.library_cell = Some(binding);
    component
}

#[test]
fn wildcard_filter_is_case_insensitive_and_anchored_when_requested() {
    assert!(wildcard_match("OPA*", "opa189/tt"));
    assert!(wildcard_match("*189*", "OPA189/tt"));
    assert!(!wildcard_match("OPA*", "xOPA189"));
    assert!(!wildcard_match("*189", "OPA189/tt"));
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

#[test]
fn exact_mockup_default_section_filter_matches_an_inherited_binding() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "U1", None)];
    let filter = SelectionBulkFilter {
        model_cell: "OPA189*".to_owned(),
        current_property: "section = default".to_owned(),
        ..SelectionBulkFilter::default()
    };

    let rows = build_rows(&state.model, &filter);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].object, "U1");
    assert!(rows[0].editable());
}

/// The dialog proposes nothing: it opens with no value and Apply says
/// what it is waiting for.
#[test]
fn bulk_edit_opens_with_no_value_and_apply_waits_for_one() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1", None)];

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

    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("the value applies");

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
        plan_hint(&state.design.selection_bulk_edit, &rows, &plan).0,
        "1 part changes; 1 is skipped."
    );
}

/// The sections offered are the bound library's own, not a fixed list,
/// and a library that defines none says so.
#[test]
fn bulk_edit_offers_the_bound_librarys_sections() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1", None)];

    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    assert!(state.design.selection_bulk_edit.bound_sections.is_empty());
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ModelSection;
    assert_eq!(
        missing_value_reason(&state.design.selection_bulk_edit),
        Some(NO_BOUND_SECTIONS)
    );

    let mut library = crate::state::model_library::ModelLibrary::new("analog");
    for (name, default) in [("TT_PRE", true), ("mc_ss", false)] {
        library.corners.insert(
            name.to_owned(),
            rspice_model_library::ProcessCorner::from_composite_section(
                name,
                std::path::PathBuf::from("analog.lib"),
                default,
            ),
        );
    }
    state.model.model_library_manager.add_library(library);

    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ModelSection;
    let dialog = &state.design.selection_bulk_edit;
    assert_eq!(dialog.bound_sections, ["mc_ss", "TT_PRE"]);
    assert_eq!(
        missing_value_reason(dialog),
        Some("Choose a section to apply")
    );
    assert_eq!(
        validate_bulk_value(
            SelectionBulkProperty::ModelSection,
            "TT_PRE",
            SelectionBulkUnsetBehavior::SetExplicitValue,
            None,
        ),
        Ok("TT_PRE".to_owned()),
        "a library's section is applied as it names it"
    );
}

/// A section is written to every ticked part, so the list holds only the
/// sections every ticked part's library defines. It offered the union, and
/// a section of one library was written into parts bound to another.
#[test]
fn bulk_edit_offers_only_sections_every_ticked_library_has() {
    let mut state = DesignTestHost::default();
    let mut second = component(2, "X2", None);
    second.library_cell.as_mut().expect("bound").library = "digital".to_owned();
    state.model.schematic.document_mut_for_test().components =
        vec![component(1, "X1", None), second];
    state.model.schematic.init_undo_history();
    for (name, sections) in [("analog", ["tt", "ff"]), ("digital", ["TT", "ss"])] {
        let mut library = crate::state::model_library::ModelLibrary::new(name);
        for (index, section) in sections.into_iter().enumerate() {
            library.corners.insert(
                section.to_owned(),
                rspice_model_library::ProcessCorner::from_composite_section(
                    section,
                    std::path::PathBuf::from(format!("{name}.lib")),
                    index == 0,
                ),
            );
        }
        state.model.model_library_manager.add_library(library);
    }
    for id in [1, 2] {
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(id);
    }
    let act = |state: &mut DesignTestHost, action: SelectionBulkBodyAction| {
        handle_selection_bulk_body_action(
            &mut state.design.selection_bulk_edit,
            &mut state.design.schematic_bulk_edit_filters,
            &state.model,
            action,
        );
    };
    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ModelSection;
    act(&mut state, SelectionBulkBodyAction::PropertyChanged);
    assert_eq!(state.design.selection_bulk_edit.bound_sections, ["tt"]);

    let second_row = state
        .design
        .selection_bulk_edit
        .selected
        .iter()
        .find(|key| key.object_id == 2)
        .cloned()
        .expect("X2 is ticked");
    state
        .design
        .selection_bulk_edit
        .selected
        .remove(&second_row);
    act(&mut state, SelectionBulkBodyAction::TicksChanged);
    assert_eq!(
        state.design.selection_bulk_edit.bound_sections,
        ["ff", "tt"],
        "with X2 unticked, X1's library alone decides"
    );
    state.design.selection_bulk_edit.new_value = "ff".to_owned();

    state
        .design
        .selection_bulk_edit
        .selected
        .insert(second_row.clone());
    act(&mut state, SelectionBulkBodyAction::TicksChanged);
    assert_eq!(state.design.selection_bulk_edit.bound_sections, ["tt"]);
    assert!(
        state.design.selection_bulk_edit.new_value.is_empty(),
        "a section X2's library lacks is let go when X2 is ticked"
    );

    state.design.selection_bulk_edit.new_value = "ff".to_owned();
    let before = state.model.schematic.document().components.clone();
    assert!(
        commit_selection_bulk_edit(
            &mut state.design.selection_bulk_edit,
            &mut state.model,
            &mut state.workbench,
        )
        .is_err(),
        "ff is never written into a part bound to a library without it"
    );
    assert_eq!(state.model.schematic.document().components, before);

    state.design.selection_bulk_edit.new_value = "tt".to_owned();
    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("a section both libraries define applies");
    let sections: Vec<Option<&str>> = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|part| {
            part.library_cell
                .as_ref()
                .and_then(|binding| binding.model_section.as_deref())
        })
        .collect();
    assert_eq!(sections, vec![Some("tt"), Some("tt")]);
}

/// A ticked part in a block below offers the sections of its own library,
/// read from the block's document. Part ids are per document, so the list
/// read the cell in front's part of the same id instead, and a section the
/// block's library lacks was written into the block's part.
#[test]
fn a_ticked_part_in_a_block_below_offers_its_own_librarys_sections() {
    let mut state = DesignTestHost::default();
    let top = state.model.workspace.content.active_schematic_reference();
    for (name, sections) in [("analog", ["tt", "ff"]), ("digital", ["TT", "ss"])] {
        let mut library = crate::state::model_library::ModelLibrary::new(name);
        for (index, section) in sections.into_iter().enumerate() {
            library.corners.insert(
                section.to_owned(),
                rspice_model_library::ProcessCorner::from_composite_section(
                    section,
                    std::path::PathBuf::from(format!("{name}.lib")),
                    index == 0,
                ),
            );
        }
        state.model.model_library_manager.add_library(library);
    }
    let amp = crate::state::CellViewRef::new(&top.library, "amp", "schematic");
    let mut below = component(1, "X10", None);
    below.library_cell.as_mut().expect("bound").library = "digital".to_owned();
    let mut buffer = SchematicState::default();
    buffer.document_mut_for_test().components = vec![below];
    buffer.init_undo_history();
    state
        .model
        .workspace
        .insert_schematic_editor(amp.key(), buffer);
    let mut block = Component::new(2, ComponentType::CellInstance, Point::new(2, 0));
    block.name = "X2".to_owned();
    block.library_cell = Some(LibraryCellInstance::new(&top.library, "amp", "schematic"));
    state.model.schematic.document_mut_for_test().components =
        vec![component(1, "X1", None), block];
    state.model.schematic.init_undo_history();

    open_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &state.design.schematic_bulk_edit_filters,
        &state.model,
    );
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ModelSection;
    act(&mut state, SelectionBulkBodyAction::PropertyChanged);
    let rows = build_rows(&state.model, &state.design.selection_bulk_edit.filter);
    state.design.selection_bulk_edit.selected = rows
        .iter()
        .filter(|row| matches!(row.object.as_str(), "X1" | "X10"))
        .map(|row| row.key.clone())
        .collect();
    assert_eq!(state.design.selection_bulk_edit.selected.len(), 2);
    act(&mut state, SelectionBulkBodyAction::TicksChanged);
    assert_eq!(
        state.design.selection_bulk_edit.bound_sections,
        ["tt"],
        "X10's library is the block's own, not X1's"
    );

    // The block X2 takes no section: ticked, it is skipped, and narrows
    // nothing. It emptied the list.
    state.design.selection_bulk_edit.selected = rows.iter().map(|row| row.key.clone()).collect();
    act(&mut state, SelectionBulkBodyAction::TicksChanged);
    assert_eq!(state.design.selection_bulk_edit.bound_sections, ["tt"]);
    state.design.selection_bulk_edit.new_value = "tt".to_owned();
    let (rows, plan) = plan_of(&state);
    let skipped = rows
        .iter()
        .zip(&plan.rows)
        .filter_map(|(row, change)| match change {
            RowChange::Skipped(reason) => Some((row.object.as_str(), reason.as_str())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(skipped, [("X2", "No model library")]);

    state.design.selection_bulk_edit.new_value = "ff".to_owned();
    assert!(
        commit_selection_bulk_edit(
            &mut state.design.selection_bulk_edit,
            &mut state.model,
            &mut state.workbench,
        )
        .is_err(),
        "ff is never written into the block's part, whose library lacks it"
    );
    assert_eq!(
        state.model.workspace.content.schematic_buffers[&amp.key()]
            .document()
            .components[0]
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_section.as_deref()),
        None
    );
}

#[test]
fn invalid_target_preflight_never_partially_mutates() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components = vec![
        component(1, "X1", Some("tt")),
        component(2, "X2", Some("tt")),
    ];
    schematic.document_mut_for_test().components[1].library_cell = None;
    let before = schematic.document().components.clone();
    let ids = BTreeSet::from([1, 2]);

    assert!(
        apply_bulk_edit(
            &mut schematic,
            &ids,
            SelectionBulkProperty::ModelSection,
            "ff",
            SelectionBulkUnsetBehavior::SetExplicitValue,
            None,
        )
        .is_err()
    );
    assert_eq!(schematic.document().components, before);
    assert!(!schematic.can_undo());
}

#[test]
fn model_section_bulk_edit_is_one_undo_boundary() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components = vec![
        component(1, "X1", Some("tt")),
        component(2, "X2", Some("tt")),
    ];
    let ids = BTreeSet::from([1, 2]);
    let receipt = apply_bulk_edit(
        &mut schematic,
        &ids,
        SelectionBulkProperty::ModelSection,
        "ff",
        SelectionBulkUnsetBehavior::SetExplicitValue,
        None,
    )
    .expect("valid bulk edit");
    assert_eq!(receipt.changed, 2);
    assert!(schematic.can_undo());
    assert_eq!(
        schematic.document().components[0]
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_section.as_deref()),
        Some("ff")
    );
    assert!(schematic.undo());
    assert_eq!(
        schematic.document().components[0]
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_section.as_deref()),
        Some("tt")
    );
    assert!(!schematic.can_undo());
}

#[test]
fn restore_and_leave_unchanged_have_distinct_semantics() {
    let mut schematic = SchematicState::default();
    let mut first = component(1, "X1", None);
    first.params = "temp=27".to_owned();
    let second = component(2, "X2", None);
    schematic.document_mut_for_test().components = vec![first, second];
    let ids = BTreeSet::from([1, 2]);

    let receipt = apply_bulk_edit(
        &mut schematic,
        &ids,
        SelectionBulkProperty::Temperature,
        "85",
        SelectionBulkUnsetBehavior::LeaveUnchanged,
        None,
    )
    .expect("leave unchanged");
    assert_eq!(receipt.changed, 1);
    assert_eq!(schematic.document().components[0].params, "temp=85");
    assert!(schematic.document().components[1].params.is_empty());

    let receipt = apply_bulk_edit(
        &mut schematic,
        &ids,
        SelectionBulkProperty::Temperature,
        "",
        SelectionBulkUnsetBehavior::RestoreInheritedValue,
        None,
    )
    .expect("restore");
    assert_eq!(receipt.changed, 1);
    assert!(schematic.document().components[0].params.is_empty());
}

#[test]
fn display_override_changes_durable_component_state() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components = vec![component(1, "X1", None)];
    let ids = BTreeSet::from([1]);
    apply_bulk_edit(
        &mut schematic,
        &ids,
        SelectionBulkProperty::Display,
        "hidden",
        SelectionBulkUnsetBehavior::SetExplicitValue,
        None,
    )
    .expect("display edit");
    assert_eq!(
        schematic.document().components[0].display_mode,
        ComponentDisplayMode::Hidden
    );
}

/// A part number set across a selection lands on each part's BOM record,
/// and clearing it restores the blank; a distribution is stored as its
/// keyword, and only on parts a tolerance applies to.
#[test]
fn bom_and_distribution_bulk_edits_reach_the_parts_they_apply_to() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components = vec![
        Component::new(1, ComponentType::Resistor, Point::new(0, 0)).with_name_value("R1", "1k"),
        Component::new(2, ComponentType::Resistor, Point::new(1, 0)).with_name_value("R2", "1k"),
    ];
    let ids = BTreeSet::from([1, 2]);
    let edit = |schematic: &mut SchematicState, property, value: &str, unset| {
        apply_bulk_edit(schematic, &ids, property, value, unset, None).expect("bulk edit")
    };
    edit(
        &mut schematic,
        SelectionBulkProperty::Bom(BomField::Mpn),
        " RC0603FR-0710KL ",
        SelectionBulkUnsetBehavior::SetExplicitValue,
    );
    assert!(
        schematic
            .document()
            .components
            .iter()
            .all(|part| part.bom.mpn == "RC0603FR-0710KL" && part.params.is_empty())
    );
    edit(
        &mut schematic,
        SelectionBulkProperty::Bom(BomField::Mpn),
        "",
        SelectionBulkUnsetBehavior::RestoreInheritedValue,
    );
    assert!(
        schematic
            .document()
            .components
            .iter()
            .all(|part| part.bom.mpn.is_empty())
    );

    edit(
        &mut schematic,
        SelectionBulkProperty::ToleranceDistribution,
        "Uniform",
        SelectionBulkUnsetBehavior::SetExplicitValue,
    );
    assert!(
        schematic
            .document()
            .components
            .iter()
            .all(|part| part.params == "tol_dist=uniform")
    );

    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1", None)];
    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ToleranceDistribution;
    state.design.selection_bulk_edit.new_value = "uniform".to_owned();
    assert_eq!(
        plan_of(&state).1.rows,
        [RowChange::Skipped("Has no tolerance".to_owned())]
    );
}

#[test]
fn parameter_override_uses_current_property_key_and_restores_inheritance() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components = vec![component(1, "X1", None)];
    let ids = BTreeSet::from([1]);
    apply_bulk_edit(
        &mut schematic,
        &ids,
        SelectionBulkProperty::ParameterOverride,
        "4",
        SelectionBulkUnsetBehavior::SetExplicitValue,
        Some("m=1"),
    )
    .expect("set parameter override");
    assert_eq!(schematic.document().components[0].params, "m=4");

    apply_bulk_edit(
        &mut schematic,
        &ids,
        SelectionBulkProperty::ParameterOverride,
        "",
        SelectionBulkUnsetBehavior::RestoreInheritedValue,
        Some("m=4"),
    )
    .expect("restore parameter inheritance");
    assert!(schematic.document().components[0].params.is_empty());
}

#[test]
fn invalid_numeric_value_leaves_document_and_undo_history_unchanged() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components = vec![component(1, "X1", None)];
    let before = schematic.document().components.clone();
    let ids = BTreeSet::from([1]);
    assert!(
        apply_bulk_edit(
            &mut schematic,
            &ids,
            SelectionBulkProperty::Temperature,
            "-300",
            SelectionBulkUnsetBehavior::SetExplicitValue,
            None,
        )
        .is_err()
    );
    assert_eq!(schematic.document().components, before);
    assert!(!schematic.can_undo());
}

/// Working out what Apply would do writes nothing and opens no undo step.
#[test]
fn the_plan_is_exact_without_touching_the_document() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        component(1, "X1", Some("tt")),
        component(2, "X2", Some("tt")),
    ];
    let rows = build_rows(&state.model, &SelectionBulkFilter::default());
    let selected = rows.iter().map(|row| row.key.clone()).collect();
    state
        .model
        .model_library_manager
        .add_library(crate::state::model_library::ModelLibrary::new("analog"));

    let plan = plan_rows(
        &state.model,
        &rows,
        &selected,
        SelectionBulkProperty::ModelSection,
        "ff",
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
            .all(|component| {
                component
                    .library_cell
                    .as_ref()
                    .and_then(|binding| binding.model_section.as_deref())
                    == Some("tt")
            })
    );
}

#[test]
fn authority_rejects_active_selection_and_external_buffer_drift() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1", Some("tt"))];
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
        .push(component(2, "X2", Some("tt")));
    assert!(authority.stale_reason(&state.model).is_some());
}

/// The whole project lists every cell view's parts, and each can be ticked
/// unless its cell view is read-only.
#[test]
fn complete_project_rows_are_editable_unless_their_cell_view_is_read_only() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![component(1, "X1", Some("tt"))];
    let mut external = SchematicState::default();
    external.document_mut_for_test().components = vec![component(2, "X2", Some("ff"))];
    state
        .model
        .workspace
        .insert_schematic_editor("user/child/schematic".to_owned(), external);
    let mut vendor = SchematicState::default();
    vendor.document_mut_for_test().components = vec![component(3, "X3", Some("ss"))];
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
    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("the edit reaches every ticked part");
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

/// A manufacturer or a display mode changes no analysis, so neither the
/// impact pane nor the status line counts analyses for it. Both reported
/// every enabled analysis as affected whatever the property.
#[test]
fn a_bom_edit_reports_no_analyses_affected() {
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
    state.design.selection_bulk_edit.property = SelectionBulkProperty::Bom(BomField::Manufacturer);
    state.design.selection_bulk_edit.new_value = "Vishay".to_owned();
    assert!(!changes_the_circuit(
        state.design.selection_bulk_edit.property
    ));

    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("the manufacturer applies");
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

/// Two parts bound to libraries with different sections, nothing selected,
/// and the dialog open.
#[cfg(test)]
fn two_libraries() -> DesignTestHost {
    let mut state = DesignTestHost::default();
    let mut second = component(2, "X2", None);
    second.library_cell.as_mut().expect("bound").library = "digital".to_owned();
    state.model.schematic.document_mut_for_test().components =
        vec![component(1, "X1", None), second];
    state.model.schematic.init_undo_history();
    for (name, sections) in [("analog", ["tt", "ff"]), ("digital", ["TT", "ss"])] {
        let mut library = crate::state::model_library::ModelLibrary::new(name);
        for (index, section) in sections.into_iter().enumerate() {
            library.corners.insert(
                section.to_owned(),
                rspice_model_library::ProcessCorner::from_composite_section(
                    section,
                    std::path::PathBuf::from(format!("{name}.lib")),
                    index == 0,
                ),
            );
        }
        state.model.model_library_manager.add_library(library);
    }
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
    let mut state = two_libraries();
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

/// The listed parts and what Apply would do to each, as the dialog draws
/// them.
#[cfg(test)]
fn plan_of(state: &DesignTestHost) -> (Vec<SelectionBulkRow>, BulkPlan) {
    let dialog = &state.design.selection_bulk_edit;
    let rows = build_rows(&state.model, &dialog.filter);
    let plan = plan_rows(
        &state.model,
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
        plan_hint(&state.design.selection_bulk_edit, &rows, &plan).0,
        "1 part changes."
    );

    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("R1 changes");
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
    state.model.schematic.document_mut_for_test().components = vec![
        warm,
        resistor(2, "R2", "1k"),
        component(3, "X3", Some("tt")),
    ];
    state.model.schematic.init_undo_history();
    state
        .model
        .model_library_manager
        .add_library(crate::state::model_library::ModelLibrary::new("analog"));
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
    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("the temperature clears");
    assert!(
        state.model.schematic.document().components[0]
            .params
            .is_empty()
    );

    open_ticking_all(&mut state);
    state.design.selection_bulk_edit.property = SelectionBulkProperty::ModelSection;
    state.design.selection_bulk_edit.new_value = DEFAULT_WORD.to_owned();
    let (rows, plan) = plan_of(&state);
    assert_eq!(names(&rows), ["R1", "R2", "X3"]);
    assert_eq!(
        plan.rows[2],
        RowChange::Changes(Reading::Held("tt".to_owned()), Reading::Inherited)
    );
    commit_selection_bulk_edit(
        &mut state.design.selection_bulk_edit,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("the section clears");
    assert_eq!(
        state.model.schematic.document().components[2]
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_section.as_deref()),
        None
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
