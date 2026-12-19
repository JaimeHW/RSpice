//! Opening a project that places parts this RSpice no longer has.
//!
//! Such a file is refused whole, with one message naming each part, and is
//! left as it is: opening it with the parts dropped would lose them at the
//! next save.

use super::*;

use crate::state::{ComponentType, Point};
use rspice_design::schematic::functional_catalog::{functional_library_binding, functional_part};
use rspice_design::schematic::removed_parts::{removed_code_model, removed_kind};

/// A project whose top schematic holds two resistors and a potentiometer,
/// as its file stores it.
fn stored_project() -> serde_json::Value {
    let mut libraries = LibraryManager::with_primitives();
    let mut workspace = ProjectWorkspace::new_bootstrapped(&mut libraries);
    let top = workspace.content.active_view.key();
    let mut schematic = workspace.schematic_editor_mut(&top).unwrap();
    schematic
        .editor
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    schematic
        .editor
        .add_component(ComponentType::Resistor, Point::new(200, 0));
    let potentiometer = functional_part("rspice.functional.potentiometer").unwrap();
    schematic.editor.add_library_cell_component(
        Point::new(400, 0),
        functional_library_binding(potentiometer),
    );
    drop(schematic);
    serde_json::to_value(ProjectSnapshot::new(workspace, libraries)).unwrap()
}

/// The stored components of the project's top schematic.
fn components(project: &mut serde_json::Value) -> &mut Vec<serde_json::Value> {
    project["workspace"]["schematic_buffers"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .filter_map(|schematic| schematic["components"].as_array_mut())
        .find(|components| components.len() == 3)
        .expect("the top schematic")
}

/// Bind the stored `component` to the code model the Frequency Divider
/// placed, as a project saved with that part stored it.
fn bind_to_the_frequency_divider(component: &mut serde_json::Value) {
    let binding = &mut component["library_cell"];
    binding["library"] = "rspice".into();
    binding["cell"] = "d_fdiv".into();
    binding["view"] = "xspice".into();
}

/// Write `text` to a file of its own, open it, and return the message it
/// was refused with, checking it is left as it was.
fn refused(name: &str, text: &str) -> String {
    let path = std::env::temp_dir().join(format!(
        "rspice-removed-parts-{name}-{}.rspiceproj",
        std::process::id()
    ));
    std::fs::write(&path, text).unwrap();
    let opened = load_project_file(&path);
    let kept = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(kept, text, "the file is left as it was");
    let Err(ProjectIoError::RemovedParts(message)) = opened else {
        panic!("{name}: refused for its removed parts, not {opened:?}");
    };
    let Err(ProjectIoError::RemovedParts(read)) = load_project_text(text, None) else {
        panic!("{name}: the same text is refused the same way");
    };
    assert_eq!(read, message);
    message
}

/// A removed kind keeps the file from reading at all, and a binding to a
/// removed code model would read: either way the file is refused, the
/// message names each placement by its reference, and the file is
/// unchanged.
#[test]
fn a_project_placing_removed_parts_is_refused_and_left_as_it_is() {
    let mut project = stored_project();
    let parts = components(&mut project);
    let name = |part: &serde_json::Value| part["name"].as_str().unwrap().to_owned();
    let (gate, divider) = (name(&parts[0]), name(&parts[2]));
    parts[0]["kind"] = "XspiceAndGate".into();
    bind_to_the_frequency_divider(&mut parts[2]);
    let message = refused("kind", &serde_json::to_string_pretty(&project).unwrap());
    let (gate_part, divider_part) = (
        removed_kind("XspiceAndGate").unwrap(),
        removed_code_model("rspice", "d_fdiv", "xspice").unwrap(),
    );
    for sentence in [
        format!(
            "{gate} was the {}; use {} in its place.",
            gate_part.name, gate_part.replacement
        ),
        format!(
            "{divider} was the {}; use {} in its place.",
            divider_part.name, divider_part.replacement
        ),
    ] {
        assert!(message.contains(&sentence), "{message}");
    }

    let mut project = stored_project();
    bind_to_the_frequency_divider(&mut components(&mut project)[2]);
    let message = refused("binding", &serde_json::to_string_pretty(&project).unwrap());
    assert!(
        message.starts_with("This file was not opened because it uses parts RSpice no longer has"),
        "{message}"
    );
    assert!(
        message.contains(&format!("{divider} was the {}", divider_part.name)),
        "{message}"
    );
}
