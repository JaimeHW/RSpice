//! Opening a project whose schematic hierarchy no longer holds together.
//!
//! A placement outlives the master it names by design, so neither a missing
//! master nor a loop through one may cost the reader their project. Both are
//! repaired on the way in and both are reported, which is the whole difference
//! between this pass and the layout one it mirrors.

use super::*;

use crate::state::{LibraryCellInstance, Point, SchematicState};

/// Place the catalog converter `stable_id` at `at` with `params`.
fn place_converter(
    schematic: &mut SchematicState,
    stable_id: &str,
    params: &str,
    at: Point,
) -> u64 {
    use rspice_design::schematic::converter_catalog::{
        conform_converter, converter_library_binding, converter_part,
    };
    let descriptor = converter_part(stable_id).expect("a catalog converter");
    let id = schematic.add_library_cell_component(at, converter_library_binding(descriptor));
    let component = schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("placed");
    component.params = params.to_owned();
    conform_converter(component).expect("settings the part takes");
    id
}

/// A converter names no master in any library, so the load has nothing to
/// repair: it opens as it was saved, with its settings, the pins they draw
/// and the wires on those pins.
#[test]
fn a_placed_converter_opens_as_it_was_saved() {
    let mut libraries = LibraryManager::with_primitives();
    let mut workspace = ProjectWorkspace::new_bootstrapped(&mut libraries);
    let top = workspace.content.active_view.clone();
    {
        let mut handle = workspace
            .schematic_editor_mut(&top.key())
            .expect("the bootstrapped top buffer");
        let schematic = &mut handle.editor;
        let adc = place_converter(
            schematic,
            "rspice.converter.adc",
            "bits=12 reference=\"REF+ and REF- pins\" sampling=Continuously",
            Point::new(0, 0),
        );
        let dac = place_converter(
            schematic,
            "rspice.converter.dac",
            "bits=12 output=Current",
            Point::new(400, 0),
        );
        let pin = |schematic: &SchematicState, id: u64, name: &str| {
            schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == id)
                .expect("placed")
                .terminal_positions_resolved(None)
                .into_iter()
                .find(|(pin, _)| pin == name)
                .map(|(_, point)| point)
                .expect("the pin its settings draw")
        };
        for bit in 0..12 {
            let name = format!("D{bit}");
            let from = pin(schematic, adc, &name);
            let to = pin(schematic, dac, &name);
            schematic.add_wire(vec![from, to]).expect("a wire");
        }
    }
    let saved = workspace.content.schematic_buffers[&top.key()]
        .document()
        .clone();
    let json = serialize_project_file(&ProjectSnapshot::new(workspace, libraries))
        .expect("the project saves");

    let loaded = load_project_text(&json, None).expect("the project opens");

    assert!(loaded.file.load_repairs.is_empty());
    let restored = loaded.file.workspace.schematic_buffers[&top.key()].document();
    assert_eq!(restored.components, saved.components);
    assert_eq!(restored.wires, saved.wires);
    let pins = restored
        .components
        .iter()
        .map(|component| component.terminal_positions_resolved(None).len())
        .collect::<Vec<_>>();
    // IN, REF+, REF-, D11..D0 and OVR; D11..D0 and OUT.
    assert_eq!(pins, [16, 13]);
}

#[test]
fn load_repairs_missing_instance_master() {
    let mut libraries = LibraryManager::with_primitives();
    let mut workspace = ProjectWorkspace::new_bootstrapped(&mut libraries);
    let top = workspace.content.active_view.clone();
    let mut binding = LibraryCellInstance::new("user", "ghost", "schematic");
    binding.module_name = Some("ghost".to_owned());
    binding.source_path = Some(std::path::PathBuf::from("cells/ghost.sp"));
    workspace
        .schematic_editor_mut(&top.key())
        .expect("the bootstrapped top buffer")
        .editor
        .add_library_cell_component(Point::new(10, 10), binding);
    let json = serialize_project_file(&ProjectSnapshot::new(workspace, libraries))
        .expect("a project may name a master it has lost");

    let loaded =
        load_project_text(&json, None).expect("a project whose master vanished still opens");

    let restored = loaded
        .file
        .workspace
        .schematic_buffers
        .get(&top.key())
        .expect("the parent drawing loads");
    assert_eq!(
        restored.document().components.len(),
        1,
        "the placement is repaired, not dropped"
    );
    let binding = restored.document().components[0]
        .library_cell
        .as_ref()
        .expect("it still names the master it wants");
    assert_eq!(binding.cell, "ghost");
    assert!(
        binding.module_name.is_none() && binding.source_path.is_none(),
        "nothing may netlist a master the project no longer holds"
    );
    let warning = loaded.file.load_repairs.join(" ");
    assert!(
        warning.contains("user/ghost/schematic"),
        "the warning has to name the missing master: {warning}"
    );
}

#[test]
fn load_breaks_an_instantiation_cycle_and_names_both_ends() {
    let mut libraries = LibraryManager::with_primitives();
    let mut workspace = ProjectWorkspace::new_bootstrapped(&mut libraries);
    let top = workspace.content.active_view.clone();
    let amp = CellViewRef::new("user", "amp", "schematic");
    {
        let library = libraries
            .get_library_mut("user")
            .expect("the default project library");
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
    }
    let mut amp_schematic = SchematicState::default();
    amp_schematic.add_library_cell_component(
        Point::new(0, 0),
        LibraryCellInstance::new("user", "top", "schematic"),
    );
    workspace.insert_schematic_editor(amp.key(), amp_schematic);
    workspace
        .schematic_editor_mut(&top.key())
        .expect("the bootstrapped top buffer")
        .editor
        .add_library_cell_component(
            Point::new(10, 10),
            LibraryCellInstance::new("user", "amp", "schematic"),
        );
    let json = serialize_project_file(&ProjectSnapshot::new(workspace, libraries))
        .expect("a recursive hierarchy can be written");

    let loaded = load_project_text(&json, None).expect("a recursive hierarchy still opens");

    let placements = loaded.file.workspace.schematic_buffers[&top.key()]
        .document()
        .components
        .len()
        + loaded.file.workspace.schematic_buffers[&amp.key()]
            .document()
            .components
            .len();
    assert_eq!(
        placements, 1,
        "exactly the edge that closes the loop is cut"
    );
    let warning = loaded.file.load_repairs.join(" ");
    assert!(
        warning.contains("user/top/schematic") && warning.contains("user/amp/schematic"),
        "a broken loop has to name both of its ends: {warning}"
    );
}

/// A project whose compact models changed since it was saved opens with the
/// models of this version, and says which parts run a changed one. A part that
/// sets a parameter the model has no more is kept as it was, and is named with
/// that parameter each time the project is opened.
#[test]
#[cfg(feature = "generated-veriloga-catalog")]
fn a_project_opens_with_the_compact_models_of_this_version() {
    use crate::state::{generated_veriloga_library_binding, validate_generated_veriloga_binding};
    use rspice_core::device::veriloga_builtins::generated_veriloga_model_descriptor;

    let descriptor = generated_veriloga_model_descriptor("vbic13").unwrap();
    let mut binding = generated_veriloga_library_binding(descriptor).unwrap();
    let contract = binding.generated_veriloga.as_mut().unwrap();
    // The model changed after the parts were saved.
    contract.source_identity = "0".repeat(64);
    contract.accepted_state_shape_identity = "0".repeat(64);
    contract.checkpoint_identity = "0".repeat(64);
    contract.descriptor_signature = "f".repeat(64);

    let mut libraries = LibraryManager::with_primitives();
    let mut workspace = ProjectWorkspace::new_bootstrapped(&mut libraries);
    let top = workspace.content.active_view.key();
    let mut stored_schematic = workspace.schematic_editor_mut(&top).unwrap();
    let schematic = &mut stored_schematic.editor;
    schematic.add_library_cell_component(Point::new(10, 20), binding.clone());
    schematic.add_library_cell_component(Point::new(200, 20), binding);
    let parts = &mut schematic.document_mut_for_test().components;
    parts[1].params = "no_such=1".to_owned();
    let names = [parts[0].name.clone(), parts[1].name.clone()];
    let before = parts[1].clone();
    drop(stored_schematic);
    let json = serde_json::to_string(&ProjectSnapshot::new(workspace, libraries)).unwrap();

    let current = |part: &crate::state::Component| {
        validate_generated_veriloga_binding(part.library_cell.as_ref().unwrap()).is_ok()
    };
    let loaded = load_project_text(&json, None).expect("a changed model must not cost the project");
    let restored = &loaded.file.workspace.schematic_buffers[&top]
        .document()
        .components;
    assert!(current(&restored[0]), "it runs this version's model");
    assert_eq!(restored[1], before, "its value would be lost");
    let said = loaded.file.load_repairs.join("\n");
    assert!(
        said.contains(&format!("{} runs the new one", names[0])),
        "{said}"
    );
    let lacks = format!("{} was placed with", names[1]);
    assert!(
        said.contains(&lacks) && said.contains("no parameter no_such"),
        "{said}"
    );

    let saved = serialize_project_file(&loaded).expect("it saves");
    let reloaded = load_project_text(&saved, None).expect("it opens again");
    let restored = &reloaded.file.workspace.schematic_buffers[&top]
        .document()
        .components;
    assert!(current(&restored[0]));
    assert_eq!(restored[1], before);
    let said = reloaded.file.load_repairs.join("\n");
    assert!(
        !said.contains("the new one") && said.contains(&lacks),
        "{said}"
    );
}

#[test]
#[cfg(feature = "generated-veriloga-catalog")]
fn a_project_from_before_the_current_binding_schema_does_not_load() {
    use crate::state::generated_veriloga_library_binding;
    use rspice_core::device::veriloga_builtins::generated_veriloga_model_descriptor;

    let descriptor = generated_veriloga_model_descriptor("vbic13").unwrap();
    let binding = generated_veriloga_library_binding(descriptor).unwrap();
    let mut libraries = LibraryManager::with_primitives();
    let mut workspace = ProjectWorkspace::new_bootstrapped(&mut libraries);
    let top = workspace.content.active_view.key();
    let mut stored_schematic = workspace.schematic_editor_mut(&top).unwrap();
    stored_schematic
        .editor
        .add_library_cell_component(Point::new(10, 20), binding);
    drop(stored_schematic);
    let json = serde_json::to_string(&ProjectSnapshot::new(workspace, libraries)).unwrap();

    // The earlier schema wrote neither strong identity.
    let strip = |text: &str, field: &str, value: &str| {
        let written = format!("\"{field}\":\"{value}\",");
        assert!(text.contains(&written), "{field} is a plain field");
        text.replacen(&written, "", 1)
    };
    let earlier = strip(&json, "source_identity", descriptor.source_identity);
    let earlier = strip(
        &earlier,
        "accepted_state_shape_identity",
        &descriptor.accepted_state_shape_identity.to_string(),
    );

    let Err(error) = load_project_text(&earlier, None) else {
        panic!("a binding without its identities has no reading");
    };
    assert!(matches!(
        error,
        ProjectIoError::ParseError {
            damage: rspice_project::FileDamage::Content,
            ..
        }
    ));
    assert!(
        error
            .cause()
            .is_some_and(|cause| cause.contains("missing field `source_identity`")),
        "{error:?}"
    );
}
