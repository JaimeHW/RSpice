//! The RSpice library's named devices in a whole application: the deck a
//! drawing makes holds a device's card, the saved project keeps its text, and
//! a project another RSpice saved runs the text it keeps until it is given
//! the newer one.

#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::workbench::RSpiceApp;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    DestinationAuthority, SaveScope,
};
use rspice_app_state::state::{ComponentType, Point};

/// A folder of its own under the temporary folder, gone when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        // The clock alone gives two tests that start together one folder.
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let folder = std::env::temp_dir().join(format!(
            "rspice-library-devices-{}-{}-{}",
            std::process::id(),
            rspice_app_state::time_compat::unix_epoch().as_nanos(),
            MADE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&folder).expect("the folder is made");
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The deck a run of the design reads.
fn deck(app: &RSpiceApp) -> String {
    rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &app.state.model,
    )
    .expect("the deck")
}

/// The lines of the log that speak of the project's library models.
fn said(app: &RSpiceApp) -> Vec<String> {
    (app.state.model.log_buffer.entries())
        .filter(|entry| entry.message.contains("library model"))
        .map(|entry| entry.message.to_string())
        .collect()
}

/// `field` of the part `name` typed as `text`, as the Inspector takes it.
fn type_into(app: &mut RSpiceApp, name: &str, field: &str, text: &str) {
    use rspice_app_design::workbench::design::inspector::inline_instance::prepare_field_edit;
    use rspice_app_workbench::workbench::state::console_views::InlineEditField;
    let edited = prepare_field_edit(
        &app.state.design,
        &app.state.model,
        &app.state.workbench,
        &part(app, name),
        &InlineEditField::Parameter(field.to_owned()),
        text,
    )
    .unwrap_or_else(|refusal| panic!("{field} = {text}: {refusal}"));
    let schematic = &mut app.state.model.schematic;
    let held = (schematic.document_mut_for_test().components.iter_mut())
        .find(|component| component.name == name)
        .expect("the part is drawn");
    *held = edited;
    app.state.sync_active_schematic_to_workspace();
}

/// The part `name` of the design.
fn part(app: &RSpiceApp, name: &str) -> rspice_app_state::state::Component {
    (app.state.model.schematic.document().components.iter())
        .find(|component| component.name == name)
        .cloned()
        .expect("the part is drawn")
}

/// The line of the deck that places `name`.
fn line_of(deck: &str, name: &str) -> String {
    (deck.lines())
        .find(|line| line.split_whitespace().next() == Some(name))
        .unwrap_or_else(|| panic!("no line for {name}\n{deck}"))
        .to_owned()
}

/// A regulator becomes the project's own device by the name typed in its
/// Model row: the sheet shows the device's values as the defaults, a value
/// typed over one goes on the part's line and nothing else does, and an
/// emptied row makes it the part again. A name that only a `.subckt` has is
/// no model of it.
#[test]
fn a_functional_part_runs_as_the_projects_own_device() {
    use rspice_app_design::workbench::app::actions::property_edit::authoritative_component_property_sheet;
    use rspice_app_state::state::{functional_library_binding, functional_part};
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let manager = &mut app.state.model.model_library_manager;
    manager.clear();
    let text = ".model REG1 RSPICE_FN_LINREG(TYPE=1 VREF=2.5 IOUT=1)\n\
                .subckt REG2 a b c\nR1 a c 1\n.ends\n";
    manager
        .load_library_bytes("regulators.lib", text.as_bytes().to_vec(), None)
        .expect("the model file reads");
    let regulator = functional_part("rspice.functional.linear_regulator").expect("the part");
    let schematic = &mut app.state.model.schematic;
    let id = schematic
        .add_library_cell_component(Point::new(0, 0), functional_library_binding(regulator));
    (schematic.document_mut_for_test().components.iter_mut())
        .find(|component| component.id == id)
        .expect("the regulator is placed")
        .name = "X1".to_owned();
    app.state.sync_active_schematic_to_workspace();
    let generic = part(&app, "X1");
    assert!(line_of(&deck(&app), "X1").ends_with(" RSPICE_FN_LINREG"));

    type_into(&mut app, "X1", "VOUT", "3.3");
    type_into(&mut app, "X1", "model", "REG1");
    let device = part(&app, "X1");
    assert_eq!(
        (device.value.as_str(), device.params.as_str()),
        ("REG1", "")
    );
    let binding = device.library_cell.as_ref().expect("a placed part");
    assert_eq!(binding.terminal_order, ["IN", "ADJ", "OUT"]);
    let registry = &app.state.design.property_registry;
    let sheet = authoritative_component_property_sheet(registry, &app.state.model, &device)
        .expect("the sheet reads")
        .expect("the part has one");
    let shown = |name: &str| {
        sheet
            .get(name)
            .map(|field| field.default_value.display_string())
    };
    assert_eq!(shown("VREF").as_deref(), Some("{2.5}"));
    assert_eq!(shown("TYPE").as_deref(), Some("Adjustable"));
    let shipped = deck(&app);
    assert!(line_of(&shipped, "X1").ends_with(" REG1"), "{shipped}");
    assert!(app.state.model.finds_functional_device(&device));

    type_into(&mut app, "X1", "VREF", "2.4");
    assert!(line_of(&deck(&app), "X1").ends_with(" REG1 VREF=2.4"));

    type_into(&mut app, "X1", "model", "REG2");
    assert!(!app.state.model.finds_functional_device(&part(&app, "X1")));
    type_into(&mut app, "X1", "model", "");
    assert_eq!(part(&app, "X1").library_cell, generic.library_cell);
    assert_eq!(part(&app, "X1").value, generic.value);

    // The file's row places the device, and says what it is.
    let index = app.state.model.parts_index();
    let row = index
        .part_named("regulators", "REG1")
        .expect("REG1 is listed");
    assert_eq!(row.kind, regulator.display_name);
    let manager = &app.state.model.model_library_manager;
    assert!(row.runs_on(regulator, manager));
    let placed = row
        .placement(manager)
        .expect("a row that places")
        .expect("a device");
    assert_eq!(placed.armed_label(), "REG1");
}

#[test]
fn a_project_keeps_the_text_of_the_devices_its_drawings_name() {
    let folder = Folder::new();
    let path = folder.0.join("switch.rspiceproj");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    for (name, x) in [("M1", 0), ("M2", 400)] {
        let schematic = &mut app.state.model.schematic;
        let id = schematic.add_component(ComponentType::Nmos, Point::new(x, 0));
        let component = (schematic.document_mut_for_test().components.iter_mut())
            .find(|component| component.id == id)
            .expect("the transistor is placed");
        component.name = name.to_owned();
        component.value = "2N7002".to_owned();
    }
    app.state.sync_active_schematic_to_workspace();

    // The device's card opens with its threshold.
    let card = rspice_core::builtin_lib::parts::named_part("2N7002").expect("the 2N7002 ships");
    let newest = (card.text.split_whitespace())
        .find(|word| word.starts_with("VDMOS("))
        .expect("the card's first word");
    let older = "VDMOS(VTO=1.75";
    let shipped = deck(&app);
    assert_eq!(shipped.matches(newest).count(), 1, "{shipped}");
    assert!(app.state.save_project_to_path(&path), "the project saves");
    let saved = std::fs::read_to_string(&path).expect("the project's file reads");
    assert!(saved.contains(newest), "the file holds the 2N7002's text");
    assert!(
        !saved.contains(".model 1N4148"),
        "and that of no device it does not use"
    );
    assert!(app.state.load_project_from_path(&path), "the project opens");
    assert_eq!(said(&app), [""; 0], "its text is this RSpice's");

    // The file as an RSpice whose 2N7002 had another threshold wrote it.
    std::fs::write(&path, saved.replace(newest, older)).expect("the file is written");
    assert!(
        app.state.load_project_from_path(&path),
        "the older project opens"
    );
    let line = format!(
        "The library model 2N7002 in this project is older than the one RSpice {} ships. The \
         project keeps its own.",
        rspice_core::library::LIBRARY_VERSION
    );
    assert_eq!(said(&app), [line]);
    assert!(deck(&app).contains(older), "it runs the text it keeps");
    (app.state)
        .save_project_scope_to(
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::UserSelected,
        )
        .expect("the older project saves");
    let kept = std::fs::read_to_string(&path).expect("the project's file reads");
    assert!(kept.contains(older), "a save keeps the older text");

    (app.state.model)
        .update_library_device("2N7002")
        .expect("the update applies");
    assert!(deck(&app).contains(newest));
    (app.state.undo_project_design())
        .expect("Undo succeeds")
        .expect("the update is one step");
    assert!(deck(&app).contains(older), "Undo gives the older text back");
    (app.state.redo_project_design())
        .expect("Redo succeeds")
        .expect("the update is one step");
    assert!(
        app.state.save_project_to_path(&path),
        "the updated project saves"
    );
    let updated = std::fs::read_to_string(&path).expect("the project's file reads");
    assert!(updated.contains(newest) && !updated.contains(older));
}

/// The LM317 is placed from its row, drawn as an adjustable regulator, and
/// named in the deck, which holds none of its card. A project saved with
/// another text of it runs that text under a name of its own, says so when it
/// opens, and takes the newer one in one step.
#[test]
fn a_placed_lm317_keeps_its_card_until_it_is_updated() {
    use rspice_app_state::state::part_placement::PartPlacement;
    let folder = Folder::new();
    let path = folder.0.join("supply.rspiceproj");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    let index = app.state.model.parts_index();
    let row = (index.parts.iter())
        .find(|part| part.name == "LM317")
        .expect("the LM317 is listed");
    assert_eq!(row.key_ratings(), ["Vin-Vout 40 V", "Iout 1.5 A"]);
    let placement = row.placement(&app.state.model.model_library_manager);
    let Some(Ok(PartPlacement::CellInstance(binding))) = placement else {
        panic!("the LM317 places as a cell: {placement:?}");
    };
    let schematic = &mut app.state.model.schematic;
    let id = schematic.add_library_cell_component(Point::new(0, 0), *binding);
    (schematic.document_mut_for_test().components.iter_mut())
        .find(|component| component.id == id)
        .expect("the LM317 is placed")
        .name = "X1".to_owned();
    app.state.sync_active_schematic_to_workspace();
    let placed = part(&app, "X1");
    assert_eq!(placed.value, "LM317");
    let binding = placed.library_cell.as_ref().expect("a placed part");
    assert_eq!(binding.terminal_order, ["IN", "ADJ", "OUT"]);
    let shipped = deck(&app);
    assert!(line_of(&shipped, "X1").ends_with(" LM317"), "{shipped}");
    assert!(!shipped.contains(".model LM317"), "{shipped}");

    assert!(app.state.save_project_to_path(&path), "the project saves");
    let saved = std::fs::read_to_string(&path).expect("the project's file reads");
    assert!(saved.contains("VREF=1.25"), "the file holds the card");
    std::fs::write(&path, saved.replace("VREF=1.25", "VREF=1.26")).expect("the file is written");
    assert!(app.state.load_project_from_path(&path), "the project opens");
    assert_eq!(said(&app).len(), 1, "{:?}", said(&app));
    let older = deck(&app);
    assert!(line_of(&older, "X1").contains(" LM317_"), "{older}");
    assert!(older.contains("VREF=1.26"), "{older}");

    let updated = app.state.model.update_functional_device("LM317");
    assert_eq!(updated, Ok(1));
    assert_eq!(deck(&app), shipped);
    (app.state.undo_project_design())
        .expect("Undo succeeds")
        .expect("the update is one step");
    assert_eq!(deck(&app), older);
}
