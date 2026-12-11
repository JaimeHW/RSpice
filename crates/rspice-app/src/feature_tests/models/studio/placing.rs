//! Place puts down every kind of part a model file holds: a diode, a
//! bipolar transistor, a JFET, a MOSFET, a power MOSFET of either channel
//! and a subcircuit. A binned family is placed by its name, in
//! `binned_family`.

#![cfg(not(target_arch = "wasm32"))]

use super::*;

/// One model file holding a part of each kind.
const KINDS: &str = "\
.model d1n4148 D (IS=2.52n RS=0.568 N=1.752)
.model q2n3904 NPN (IS=6.734f BF=416.4)
.model j2n5457 NJF (VTO=-1.8 BETA=1.4m)
.model nch NMOS (LEVEL=1 VTO=0.7 KP=110u)
.model irf540 VDMOS (RG=3 VTO=4 RD=12m KP=20)
.model xfp9540 VDMOS (PCHAN RG=3 VTO=-3.5 RD=0.12 KP=6)
.subckt amp in out vcc vee
r1 in out 10k
.ends amp
";

/// Each part of the file, chosen and placed, arms the cursor for itself:
/// a device naming its model, a subcircuit as an instance of its cell.
#[test]
fn place_puts_down_every_kind_of_part() {
    let folder = std::env::temp_dir().join(format!("rspice-placing-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let path = folder.join("kinds.lib");
    std::fs::write(&path, KINDS).expect("the model file is written");
    let mut app = RSpiceApp::test_instance();
    let manager = &mut app.state.model.model_library_manager;
    manager.clear();
    manager
        .load_library_file(&path, None)
        .expect("the model file reads");
    let mut studio = ModelsStudio::open(app);
    let _ = std::fs::remove_dir_all(&folder);

    for (part, device) in [
        ("d1n4148", ComponentType::Diode),
        ("q2n3904", ComponentType::NpnBjt),
        ("j2n5457", ComponentType::Njfet),
        ("nch", ComponentType::Nmos),
        ("irf540", ComponentType::NVdmos),
        ("xfp9540", ComponentType::PVdmos),
    ] {
        studio.click(|label| label.starts_with(&format!("Name: {part},")));
        studio.click(|label| label == "Place");
        let editor = &studio.app.state.model.schematic.session.editor;
        let armed = editor
            .pending_part_model
            .as_ref()
            .map(|pending| (pending.model.as_str(), pending.tool));
        assert_eq!(
            armed,
            Some((part, rspice_app_state::state::Tool::Place(device))),
            "Place armed the cursor for {part}"
        );
    }

    studio.click(|label| label.starts_with("Name: amp,"));
    studio.click(|label| label == "Place");
    let cell = studio
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .map(|pending| pending.binding.cell.as_str());
    assert_eq!(cell, Some("amp"), "Place armed the subcircuit's instance");
}

/// Among MOSFETs that state no power ratings, as a foundry's do not, and
/// that no design uses, the table draws no column of dashes.
#[test]
fn a_column_with_nothing_in_any_row_shown_is_not_drawn() {
    use rspice_app_models::workbench::surfaces::workspace::DeviceClass;

    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("foundry");
    for name in ["nch", "pch"] {
        let mut model = DeviceModel::new(name, ModelType::Nmos);
        model.file_path = Some(PathBuf::from("foundry.lib"));
        library.add_model(model);
    }
    app.state.model.model_library_manager.add_library(library);
    app.state.models.workspace.class = Some(DeviceClass::Mosfet);
    let studio = ModelsStudio::open(app);
    for heading in [
        "Sort by Vds",
        "Sort by Rds(on)",
        "Sort by Qg",
        "Sort by Used",
    ] {
        assert!(
            !studio.announces(|label| label.starts_with(heading)),
            "no part shown fills the column {heading:?}; the page announces {:#?}",
            studio.announcements()
        );
    }
    assert!(studio.announces(|label| label.starts_with("Sort by Name")));
}
