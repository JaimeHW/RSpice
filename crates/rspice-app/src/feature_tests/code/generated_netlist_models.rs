//! The generated netlist on the Netlist page knows every model and
//! subcircuit a run of it is given: it is the deck Run runs, which carries
//! the cards the project's model files define in the sections the test
//! reads, and a name is also looked up in the RSpice library. A name none of
//! them defines is still an unknown model or subcircuit.

use std::path::Path;

use egui::accesskit::Role;
use rspice_app_code::workbench::documents::netlist_document::NetlistTab;
use rspice_app_state::state::ComponentType;

use crate::feature_tests::engineer::{Engineer, Scratch};

/// A vendor's diode in the section `tt`, and a faster one in `ff`, which
/// the test does not read.
const VENDOR: &str = "* A vendor's diodes, by process section.\n\
                      .lib tt\n\
                      .model vd4148 d(is=2.52n n=1.752)\n\
                      .endl tt\n\
                      .lib ff\n\
                      .model vdfast d(is=1n)\n\
                      .endl ff\n";

/// What the Netlist page finds unknown, as its findings say it.
fn unknown(e: &Engineer) -> Vec<String> {
    e.replay
        .app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .filter(|finding| {
            matches!(
                finding.canonical.code.as_ref(),
                "SPICE-UNKNOWN-MODEL" | "SPICE-UNKNOWN-SUBCIRCUIT"
            )
        })
        .map(|finding| finding.message.clone())
        .collect()
}

/// Open generated netlist, from the command search: the generated netlist
/// in front of the Netlist page, checked.
fn open_generated_netlist(e: &mut Engineer) {
    e.command("Open generated netlist");
    e.step(Vec::new());
    assert_eq!(
        e.replay.app.state.code.netlist.front,
        NetlistTab::Generated,
        "the generated netlist is in front"
    );
}

/// Diodes naming a vendor's card, a card only a section the test does not
/// read defines, and a card nothing defines: before the file is added each
/// name is unknown. Models > Add file… adds it, the generated netlist, the
/// deck Run runs, then carries the card the file's `tt` section defines, and
/// the netlist page finds the card its
/// `tt` section defines, as a run of the netlist does, and still finds the
/// other two unknown.
#[test]
fn the_generated_netlist_knows_what_the_projects_model_files_define() {
    let file = Scratch::new("vendor.lib", VENDOR);
    let mut e = Engineer::new_project("vendor-parts");
    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "v1"), ("DC voltage, V", "5")],
    );
    e.connect(&source, &["in", "0"]);
    for (name, model, x) in [
        ("d1", "VD4148", 250),
        ("d2", "VDFAST", 400),
        ("d3", "VD9999", 550),
    ] {
        let diode = e.place(
            "diode",
            "Diode",
            (x, 100),
            &[("Name", name), ("Model", model)],
        );
        e.connect(&diode, &["in", "0"]);
    }

    open_generated_netlist(&mut e);
    let before = unknown(&e);
    for name in ["VD4148", "VDFAST", "VD9999"] {
        assert!(
            before.iter().any(|finding| finding.contains(name)),
            "with no model file, {name} is unknown: {before:?}"
        );
    }

    assert_eq!(
        e.add_model_file(&file.0),
        Ok("vendor".to_owned()),
        "the file is listed"
    );
    let shown = e.step(Vec::new()).to_vec();
    assert!(
        shown.iter().any(|control| control.role == Role::Row
            && control.label.contains("vendor.lib")
            && control.label.contains("Section: tt")),
        "the test reads the file's tt section"
    );
    open_generated_netlist(&mut e);
    let deck = e
        .replay
        .app
        .state
        .model
        .netlist_artifacts
        .generated_source
        .to_ascii_lowercase();
    assert!(
        deck.contains(".model vd4148"),
        "the deck Run runs carries the card the tt section defines:\n{deck}"
    );
    assert!(
        !deck.contains(".model vdfast"),
        "and no card from the ff section, which the test does not read:\n{deck}"
    );
    let after = unknown(&e);
    assert!(
        !after.iter().any(|finding| finding.contains("VD4148")),
        "the file's tt section defines VD4148: {after:?}"
    );
    for unknown in ["VDFAST", "VD9999"] {
        assert!(
            after.iter().any(|finding| finding.contains(unknown)),
            "no section the test reads defines {unknown}: {after:?}"
        );
    }
}

/// GF180's own transistors, `nmos_3p3` and `pmos_3p3`, subcircuits the
/// kit's top file defines in the sections its `typical` reads, named by the
/// CMOS inverter's transistors: once the kit is added, the netlist page
/// finds neither unknown, nor anything else the kit defines.
#[test]
fn the_generated_netlist_knows_a_kits_transistors_from_the_section_it_reads() {
    let kit = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root")
        .join("tests")
        .join("gf180mcu")
        .join("models")
        .join("sm141064.ngspice");
    let mut e = Engineer::new_project("gf180-netlist");
    e.add_model_file(&kit).expect("the kit is added");
    e.top_sheet();
    let state = &mut e.replay.app.state;
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut state.model.schematic,
    );
    for component in &mut state.model.schematic.document_mut_for_test().components {
        let (model, size) = match component.kind {
            ComponentType::Nmos => ("nmos_3p3", "w=1u l=0.28u"),
            ComponentType::Pmos => ("pmos_3p3", "w=2u l=0.28u"),
            _ => continue,
        };
        model.clone_into(&mut component.value);
        size.clone_into(&mut component.params);
    }
    state.sync_active_schematic_to_workspace();

    open_generated_netlist(&mut e);
    let netlist = e
        .replay
        .app
        .state
        .model
        .simulation
        .source
        .netlist_content
        .as_str()
        .to_ascii_lowercase();
    for transistor in ["nmos_3p3", "pmos_3p3"] {
        assert!(
            netlist.contains(transistor),
            "the generated netlist names {transistor}: {netlist}"
        );
    }
    let found = unknown(&e);
    assert!(found.is_empty(), "the kit defines them: {found:?}");
}
