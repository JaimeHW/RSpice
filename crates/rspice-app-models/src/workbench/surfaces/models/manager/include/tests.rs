//! What the definition table claims about a name.
//!
//! Which names more than one library defines, which library is used, where
//! the section came from, and which placed instances the closure cannot
//! answer for.

use super::*;

/// A row as the index builds one, ready to be varied per test.
fn row() -> DefinitionRow {
    DefinitionRow {
        definition: "nch".to_owned(),
        kind: DefinitionKind::Model,
        sources: vec!["foundry".to_owned(), "vendor".to_owned()],
        left_out: Vec::new(),
        named_by: None,
        sections: vec!["tt".to_owned()],
    }
}

#[test]
fn a_name_two_libraries_define_is_used_from_the_first_and_lists_the_other() {
    let twice = row();
    assert!(twice.defined_twice());
    assert_eq!(twice.used_source(), Some("foundry"));
    assert_eq!(twice.other_sources(), "vendor");

    let unique = DefinitionRow {
        sources: vec!["foundry".to_owned()],
        ..row()
    };
    assert!(!unique.defined_twice());
    assert_eq!(unique.used_source(), Some("foundry"));
    assert_eq!(unique.other_sources(), "—");
}

#[test]
fn a_definition_outside_any_section_says_so_rather_than_guessing() {
    // The parser records the section every definition came from, so an empty
    // list is evidence that the name sits in the file's unsectioned body — a
    // different fact from "we did not look".
    assert_eq!(row().section_label(), "tt");
    let unsectioned = DefinitionRow {
        sections: Vec::new(),
        ..row()
    };
    assert_eq!(unsectioned.section_label(), "—");
}

#[test]
fn the_index_carries_the_section_each_library_declares_a_name_inside() {
    let mut state = harness();
    state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("foundry");
    let mut sectioned = DeviceModel::new("nch", crate::state::model_library::ModelType::Nmos);
    sectioned.section = Some("tt".to_owned());
    library.add_model(sectioned);
    library.add_model(DeviceModel::new(
        "pch",
        crate::state::model_library::ModelType::Pmos,
    ));
    state.model.model_library_manager.add_library(library);

    let index = state.model.definition_index();
    let nch = index
        .iter()
        .find(|row| row.definition == "nch")
        .expect("the model is indexed");
    assert_eq!(nch.sections, ["tt"]);
    let pch = index
        .iter()
        .find(|row| row.definition == "pch")
        .expect("the model is indexed");
    assert!(
        pch.sections.is_empty(),
        "a model outside a section carries none"
    );
}

#[test]
fn an_instance_naming_something_the_closure_defines_is_not_unresolved() {
    // The callout's whole claim is "no file in the closure declares this".
    // It is answered out of the index the page already built, so this is also
    // the test that the two cannot drift: the same names decide both.
    let mut state = harness();
    state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("foundry");
    library.add_model(DeviceModel::new(
        "nch",
        crate::state::model_library::ModelType::Nmos,
    ));
    state.model.model_library_manager.add_library(library);
    state.model.workspace.ensure_active_buffer();
    let mut schematic = state
        .model
        .workspace
        .active_schematic()
        .map(|source| source.clone_editor())
        .unwrap_or_default();
    for (id, name, model) in [(1u64, "M1", "nch"), (2, "M2", "comparator_fast")] {
        let mut component = crate::state::Component::new(
            id,
            crate::state::ComponentType::Nmos,
            crate::state::Point::new(id as i32, 0),
        );
        component.name = name.to_owned();
        component.value = model.to_owned();
        schematic.document_mut_for_test().components.push(component);
    }
    state.model.workspace.save_active_schematic(&schematic);

    let definitions = state.model.definition_index();
    let unbound = unbound_instances(&state.model, &definitions);
    assert_eq!(unbound.len(), 1, "only the name nothing declares is listed");
    assert_eq!(unbound[0].instance, "M2");
    assert_eq!(unbound[0].reference, "comparator_fast");
    assert_eq!(unbound[0].component_id, 2);
}

/// A family's name is a definition an instance binds: it is indexed with the
/// libraries that define it, so two of them define it twice here like a card,
/// and an instance naming it is not reported as unbound.
#[test]
fn a_binned_family_is_indexed_under_the_name_it_binds() {
    use crate::state::model_library::ModelType;
    let mut state = harness();
    state.model.model_library_manager.clear();
    for name in ["kit", "vendor"] {
        let mut library = ModelLibrary::new(name);
        for bin in ["nch.1", "nch.2"] {
            let mut card = DeviceModel::new(bin, ModelType::Nmos);
            card.section = Some("tt".to_owned());
            library.add_model(card);
        }
        state.model.model_library_manager.add_library(library);
    }
    let index = state.model.definition_index();
    let family = index
        .iter()
        .find(|row| row.definition == "nch")
        .expect("the family is indexed");
    assert_eq!(family.sources, ["kit", "vendor"]);
    assert_eq!(family.sections, ["tt"]);
    assert!(family.defined_twice());

    state.model.workspace.ensure_active_buffer();
    let mut schematic = state
        .model
        .workspace
        .active_schematic()
        .map(|source| source.clone_editor())
        .unwrap_or_default();
    let mut component = crate::state::Component::new(
        1,
        crate::state::ComponentType::Nmos,
        crate::state::Point::new(0, 0),
    );
    component.name = "M1".to_owned();
    component.value = "nch".to_owned();
    schematic.document_mut_for_test().components.push(component);
    state.model.workspace.save_active_schematic(&schematic);
    assert!(unbound_instances(&state.model, &state.model.definition_index()).is_empty());
}

/// Two libraries defining `desd`, the foundry's first in lookup order, and a
/// diode `D1` on the open sheet naming `desd` from the vendor's, on a test
/// that reads the vendor's library as `vendor_read` says.
fn name_desd_from_the_vendor_library(model: &mut Model, vendor_read: bool) {
    use crate::state::model_library::{ModelFileChoice, ModelType};
    model.model_library_manager.clear();
    for name in ["foundry", "vendor"] {
        let mut library = ModelLibrary::new(name);
        library.add_model(DeviceModel::new("desd", ModelType::Diode));
        model.model_library_manager.add_library(library);
    }
    model.sim_setup.model_file_choices = vec![ModelFileChoice {
        file: "vendor".to_owned(),
        enabled: vendor_read,
        sections: Vec::new(),
    }];
    let mut diode = crate::state::Component::new(
        1,
        crate::state::ComponentType::Diode,
        crate::state::Point::new(0, 0),
    );
    diode.name = "D1".to_owned();
    diode.value = "desd".to_owned();
    diode.params = "model_library=vendor".to_owned();
    model
        .schematic
        .document_mut_for_test()
        .components
        .push(diode);
}

/// A part naming the library it takes a model from is what a run reads the
/// name from, so the page says that library, and that the part chose it.
#[test]
fn a_name_a_part_takes_from_its_library_is_used_from_that_library() {
    let mut state = harness();
    name_desd_from_the_vendor_library(&mut state.model, true);
    let index = state.model.definition_index();
    let desd = index
        .iter()
        .find(|row| row.definition == "desd")
        .expect("the diode is indexed");
    assert_eq!(desd.used_source(), Some("vendor"));
    assert_eq!(desd.other_sources(), "foundry");
    assert_eq!(desd.resolution(), "named by D1");
    assert!(desd.defined_twice());
}

/// A library the open test leaves out serves nothing, the one a part names
/// included: the run reads the name from the first library the test reads,
/// and the page says so, listing the one left out last.
#[test]
fn a_named_library_the_test_leaves_out_is_listed_last_and_not_used() {
    let mut state = harness();
    name_desd_from_the_vendor_library(&mut state.model, false);
    let index = state.model.definition_index();
    let desd = index
        .iter()
        .find(|row| row.definition == "desd")
        .expect("the diode is indexed");
    assert_eq!(desd.used_source(), Some("foundry"));
    assert_eq!(desd.other_sources(), "vendor (left out)");
    assert_eq!(desd.resolution(), "unique");
    assert!(!desd.defined_twice());
}

/// An instance naming a model that only a library the test leaves out
/// defines is one the run cannot find, and the callout says why.
#[test]
fn an_instance_whose_model_only_a_left_out_library_defines_is_unresolved() {
    use crate::state::model_library::{ModelFileChoice, ModelType};
    let mut state = harness();
    state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("vendor");
    library.add_model(DeviceModel::new("dsch", ModelType::Diode));
    state.model.model_library_manager.add_library(library);
    state.model.sim_setup.model_file_choices = vec![ModelFileChoice {
        file: "vendor".to_owned(),
        enabled: false,
        sections: Vec::new(),
    }];
    state.model.workspace.ensure_active_buffer();
    let mut schematic = state
        .model
        .workspace
        .active_schematic()
        .map(|source| source.clone_editor())
        .unwrap_or_default();
    let mut component = crate::state::Component::new(
        1,
        crate::state::ComponentType::Diode,
        crate::state::Point::new(0, 0),
    );
    component.name = "D2".to_owned();
    component.value = "dsch".to_owned();
    schematic.document_mut_for_test().components.push(component);
    state.model.workspace.save_active_schematic(&schematic);

    let definitions = state.model.definition_index();
    let unbound = unbound_instances(&state.model, &definitions);
    assert_eq!(unbound.len(), 1);
    assert_eq!(unbound[0].instance, "D2");
    assert!(unbound[0].left_out);
}
