//! Place puts down every kind of part a model file holds: a diode, a
//! bipolar transistor, a JFET, a MOSFET, a power MOSFET of either channel,
//! a switch, a magnetic core and a subcircuit. A binned family is placed by its name, in
//! `binned_family`.

#![cfg(not(target_arch = "wasm32"))]

use rspice_app_state::workbench::workspace::Workspace;

use super::*;

/// One model file holding a part of each kind.
const KINDS: &str = "\
.model d1n4148 D (IS=2.52n RS=0.568 N=1.752)
.model q2n3904 NPN (IS=6.734f BF=416.4)
.model j2n5457 NJF (VTO=-1.8 BETA=1.4m)
.model nch NMOS (LEVEL=1 VTO=0.7 KP=110u)
.model irf540 VDMOS (RG=3 VTO=4 RD=12m KP=20)
.model xfp9540 VDMOS (PCHAN RG=3 VTO=-3.5 RD=0.12 KP=6)
.model relay SW (RON=1 ROFF=1meg VT=2.5)
.model ferrite CORE (MS=4e5 A=26 K=18 C=0.1 AREA=1e-4 PATH=0.1)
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
        ("relay", ComponentType::VSwitch),
        ("ferrite", ComponentType::SaturableInductor),
    ] {
        studio.app.state.workbench.activate(Workspace::Models);
        studio.click(|label| label.starts_with(&format!("Name: {part},")));
        studio.click(|label| label == "Place");
        assert_eq!(
            studio.app.state.workbench.workspace,
            Workspace::Design,
            "Place went to the schematic with {part} on the cursor"
        );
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

/// Place waits for a schematic to go to, and says so, while the project has
/// none or the one it has is in a read-only library; the same project with
/// one that can be changed offers it.
#[test]
fn place_waits_for_a_schematic_to_place_on() {
    use rspice_app_models::workbench::models::commands::ModelsCommand;
    use rspice_app_state::state::{View, ViewType};
    use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("diodes");
    let mut model = DeviceModel::new("d1n4148", ModelType::Diode);
    model.file_path = Some(PathBuf::from("diodes.lib"));
    library.add_model(model);
    app.state.model.model_library_manager.add_library(library);
    let top = app.state.model.workspace.content.active_view.clone();
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: d1n4148,"));
    let place = ModelsCommand::PlacePart.key();

    let cell = studio
        .app
        .state
        .model
        .library_manager
        .get_library_mut(&top.library)
        .and_then(|library| library.get_cell_mut(&top.cell))
        .expect("the project's top cell");
    cell.remove_view(&top.view);
    assert_eq!(
        studio.app.command_availability(place),
        CommandAvailability::Disabled("open a schematic to place this part")
    );

    studio
        .app
        .state
        .model
        .library_manager
        .get_library_mut(&top.library)
        .and_then(|library| library.get_cell_mut(&top.cell))
        .expect("the project's top cell")
        .add_view(View::new(&top.view, ViewType::Schematic));
    for (read_only, offered) in [
        (
            true,
            CommandAvailability::Disabled("top is in user, which is a read-only library"),
        ),
        (false, CommandAvailability::Available),
    ] {
        studio
            .app
            .state
            .model
            .library_manager
            .get_library_mut(&top.library)
            .expect("the project's library")
            .read_only = read_only;
        assert_eq!(studio.app.command_availability(place), offered);
    }
}

/// With a symbol in front, Place goes to the schematic that was last in
/// front, not to the project's top one, and arms the part there.
#[test]
fn place_goes_to_the_schematic_last_in_front() {
    use rspice_app_state::state::{Cell, CellViewRef, View, ViewType};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("diodes");
    let mut model = DeviceModel::new("d1n4148", ModelType::Diode);
    model.file_path = Some(PathBuf::from("diodes.lib"));
    library.add_model(model);
    app.state.model.model_library_manager.add_library(library);
    let top = app.state.model.workspace.content.active_view.clone();
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("schematic", ViewType::Schematic));
    amp.add_view(View::new("symbol", ViewType::Symbol));
    app.state
        .model
        .library_manager
        .get_library_mut(&top.library)
        .expect("the project's library")
        .add_cell(amp);
    let schematic = CellViewRef::new(&top.library, "amp", "schematic");
    app.state.open_workspace_view(schematic.clone());
    app.state
        .open_workspace_view(CellViewRef::new(&top.library, "amp", "symbol"));
    app.state.workbench.activate(Workspace::Models);
    let mut studio = ModelsStudio::open(app);

    studio.click(|label| label.starts_with("Name: d1n4148,"));
    studio.click(|label| label == "Place");
    let state = &studio.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Design);
    assert_eq!(state.model.workspace.content.active_view, schematic);
    assert!(
        state
            .model
            .schematic
            .session
            .editor
            .pending_part_model
            .is_some(),
        "the diode is on the cursor there"
    );
}

/// Among MOSFETs that state no power ratings, as a foundry's do not, and
/// that no design uses, the table draws no column of dashes.
#[test]
fn a_column_with_nothing_in_any_row_shown_is_not_drawn() {
    use rspice_app_models::workbench::surfaces::workspace::DeviceClass;
    use rspice_app_state::workbench::app_state::parts_index::SourceKey;

    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("foundry");
    for name in ["nch", "pch"] {
        let mut model = DeviceModel::new(name, ModelType::Nmos);
        model.file_path = Some(PathBuf::from("foundry.lib"));
        library.add_model(model);
    }
    app.state.model.model_library_manager.add_library(library);
    // The RSpice library's own MOSFETs state theirs.
    app.state.models.workspace.scope = SourceKey::File("foundry".to_owned());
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
