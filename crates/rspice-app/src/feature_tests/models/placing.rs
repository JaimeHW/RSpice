//! A part found in a list of parts is placed, or chosen for a component,
//! and runs: one of the Verilog-A models RSpice is built with, and one in a
//! library folder, whose file the project takes a copy of.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::feature_tests::engineer::{Engineer, Pins};
use egui::accesskit::Role;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::Point;
use rspice_app_state::workbench::preferences::FolderListPreference;
use rspice_app_state::workbench::workspace::Workspace;

/// What the row of the part `name` in the table on show says.
fn row_of(e: &mut Engineer, name: &str) -> Option<String> {
    let named = format!("Name: {name},");
    let shown = e.step(Vec::new()).iter();
    let mut rows = shown.filter(|control| control.role == Role::Row);
    let row = rows.find(|control| control.label.starts_with(&named))?;
    Some(row.label.clone())
}

/// The part `name`, found on the Models page by `query` and put down at
/// `at` with Place. Its pins.
fn place_from_the_page(e: &mut Engineer, query: &str, name: &str, at: (i32, i32)) -> Pins {
    let origin = Point::new(at.0, at.1);
    e.replay.app.state.workbench.activate(Workspace::Models);
    e.press("Filter parts", Role::TextInput);
    e.retype(query, false);
    let row = row_of(e, name).unwrap_or_else(|| panic!("{query:?} lists no {name}"));
    e.press(&row, Role::Row);
    e.press("Place", Role::Button);
    e.tap(origin);
    e.escape();
    e.escape();
    let placed = e.last_part();
    assert_eq!(placed.pos, origin, "{name} lands where it was put down");
    e.pins_of(&placed)
}

/// Five volts at `in`, and 1 kΩ from it to `a`.
fn five_volts_through_a_kilohm(e: &mut Engineer) {
    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "v1"), ("DC voltage, V", "5")],
    );
    e.connect(&source, &["in", "0"]);
    let resistor = e.place(
        "resistor",
        "Resistor",
        (250, 100),
        &[("Name", "r1"), ("Resistance, \u{3a9}", "1k")],
    );
    e.connect(&resistor, &["in", "a"]);
    e.transient("10n", "100n");
}

/// The voltage the run ends with on `node`.
fn ends_at(e: &mut Engineer, node: &str) -> f64 {
    let run = e.run();
    let wave = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find(|wave| wave.name.eq_ignore_ascii_case(&format!("V({node})")))
        .unwrap_or_else(|| panic!("no V({node}) in the run"));
    *wave
        .y
        .read_whole()
        .expect("the samples read")
        .last()
        .expect("a sample")
}

/// The CMC's resistor model, found by its module's name: one square of 100
/// ohms, as its parameters default, under the 1 kΩ.
#[cfg(feature = "generated-veriloga-catalog")]
#[test]
fn a_built_in_veriloga_model_is_found_placed_and_runs() {
    let mut e = Engineer::new_project("compact");
    five_volts_through_a_kilohm(&mut e);
    let pins = place_from_the_page(&mut e, "r2_cmc", "R2", (400, 100));
    e.connect(&pins, &["a", "0"]);
    let used = e.replay.app.state.model.parts_index();
    let part = used
        .parts
        .iter()
        .find(|part| part.name == "R2")
        .expect("the model is listed");
    assert_eq!(part.used_by.len(), 1, "the placed model is counted");
    let across = ends_at(&mut e, "a");
    let expected = 5.0 * 100.0 / 1100.0;
    assert!(
        (across - expected).abs() < 0.02,
        "V(a) {across} against {expected}"
    );
}

/// A library folder of Preferences holding one file of one diode, and the
/// folder's removal once the test is done with it.
struct SharedFolder(PathBuf);

/// The diode's saturation current: a hundred times the one a diode with no
/// model has, so its voltage says which of the two ran.
const IS: f64 = 1e-12;
const SHARED: &str = "bench diodes.lib";

impl SharedFolder {
    fn listed_for(e: &mut Engineer) -> Self {
        let folder = unique_temp_dir("library-folder");
        std::fs::create_dir_all(&folder).expect("the folder is made");
        let text = format!(".model DBENCH D(Is={IS:e} N=1)\n.model QBENCH NPN(Is=1f Bf=80)\n");
        std::fs::write(folder.join(SHARED), text).expect("the file is written");
        let preferences = &mut e.replay.app.state.model.preferences;
        preferences
            .set_folders(FolderListPreference::LibraryFolders, vec![folder.clone()])
            .expect("the folder is a library folder");
        Self(folder)
    }
}

impl Drop for SharedFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The Models page, drawn until it lists the folder's parts.
fn read_from_the_page(e: &mut Engineer) {
    e.replay.app.state.workbench.activate(Workspace::Models);
    let started = Instant::now();
    while e
        .replay
        .app
        .state
        .model
        .parts_index()
        .folder_parts()
        .next()
        .is_none()
    {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the folder was not read"
        );
        e.step(Vec::new());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The project's model files, by name.
fn files(e: &Engineer) -> Vec<String> {
    let manager = &e.replay.app.state.model.model_library_manager;
    let files = manager.lookup_order().into_iter();
    files.map(|library| library.name.clone()).collect()
}

/// The project holds one file more than `before`, the copy of the folder's,
/// and the drawn diode runs with the model in it.
fn the_project_has_the_diode(e: &Engineer, before: &[String]) {
    let after = files(e);
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    let index = e.replay.app.state.model.parts_index();
    let copy = index.part_read("DBENCH").expect("a run finds the diode");
    assert!(after.contains(copy.library.as_ref().expect("in a file of the project")));
    assert_eq!(copy.source_name, SHARED);
    assert_eq!(copy.used_by.len(), 1, "the drawn diode uses it");
    assert_eq!(index.folder_parts().count(), 0, "its file is listed once");
}

/// What 5 V through 1 kΩ leaves across the folder's diode, by its own
/// equation at 27 °C.
fn diode_drop() -> f64 {
    let thermal = 1.380_649e-23 * 300.15 / 1.602_176_634e-19;
    (0..50).fold(0.6, |drop: f64, _| {
        thermal * ((5.0 - drop) / 1e3 / IS).ln_1p()
    })
}

fn the_shared_diode_ran(e: &mut Engineer, pins: &Pins) {
    e.connect(pins, &["a", "0"]);
    let across = ends_at(e, "a");
    let expected = diode_drop();
    assert!(
        (across - expected).abs() < 1e-3,
        "V(a) {across} against {expected}"
    );
}

/// A part of a library folder is found from a project that has never seen
/// its file. Placing it copies the file into the project, which the run
/// then reads; until then the project holds nothing of it.
#[test]
fn a_library_folders_part_is_found_placed_and_runs() {
    let mut e = Engineer::new_project("shared");
    five_volts_through_a_kilohm(&mut e);
    let folder = SharedFolder::listed_for(&mut e);
    read_from_the_page(&mut e);
    let before = files(&e);
    assert!(!before.iter().any(|name| name.starts_with("bench")));
    assert!(
        e.replay
            .app
            .state
            .model
            .parts_index()
            .part_read("DBENCH")
            .is_none(),
        "a run finds nothing in a library folder"
    );

    let pins = place_from_the_page(&mut e, "dbench", "DBENCH", (400, 100));
    the_project_has_the_diode(&e, &before);
    // The project's copy is its own: the folder may go.
    drop(folder);
    the_shared_diode_ran(&mut e, &pins);
}

/// Of two files that define a name, the copy picked on the Models page is
/// the one the part placed runs, though a run reads the other file first.
#[test]
fn the_copy_picked_of_a_name_two_files_define_is_the_one_that_runs() {
    let mut e = Engineer::new_project("twice");
    for (file, is) in [("first.lib", 1e-9), ("second.lib", IS)] {
        let card = format!(".model DBENCH D(Is={is:e} N=1)\n");
        e.replay
            .app
            .state
            .model
            .model_library_manager
            .load_library_bytes(file, card.into_bytes(), None)
            .expect("the model file reads");
    }
    five_volts_through_a_kilohm(&mut e);
    e.replay.app.state.workbench.activate(Workspace::Models);
    e.press("Filter parts", Role::TextInput);
    e.retype("dbench", false);
    let shown = e.step(Vec::new()).iter();
    let row = shown
        .filter(|control| control.role == Role::Row)
        .find(|control| control.label.contains("second.lib"))
        .expect("the second file's diode is listed")
        .label
        .clone();
    e.press(&row, Role::Row);
    e.press("Place", Role::Button);
    e.tap(Point::new(400, 100));
    e.escape();
    e.escape();
    let placed = e.last_part();
    let pins = e.pins_of(&placed);
    the_shared_diode_ran(&mut e, &pins);
}

/// The Component shelf offers it too, and copies the file in as it arms the
/// part.
#[test]
fn the_shelf_places_a_library_folders_part() {
    let mut e = Engineer::new_project("shared");
    five_volts_through_a_kilohm(&mut e);
    let _folder = SharedFolder::listed_for(&mut e);
    let before = files(&e);
    read_from_the_page(&mut e);
    e.top_sheet();
    let pins = e.place("dbench", "DBENCH", (400, 100), &[]);
    the_project_has_the_diode(&e, &before);
    the_shared_diode_ran(&mut e, &pins);
}

/// Choose model\u{2026} gives a drawn diode the folder's model, with its file.
#[test]
fn choose_model_takes_a_library_folders_part() {
    let mut e = Engineer::new_project("shared");
    five_volts_through_a_kilohm(&mut e);
    e.top_sheet();
    let pins = e.place("diode", "Diode", (400, 100), &[]);
    let _folder = SharedFolder::listed_for(&mut e);
    let before = files(&e);
    read_from_the_page(&mut e);
    e.top_sheet();
    e.tap(Point::new(400, 100));
    e.press("Choose model\u{2026}", Role::Button);
    e.press("Filter models", Role::TextInput);
    e.retype("dbench", false);
    let row = row_of(&mut e, "DBENCH").expect("Choose model\u{2026} lists the folder's diode");
    e.press(&row, Role::Row);
    e.press("Choose", Role::Button);
    the_project_has_the_diode(&e, &before);
    e.escape();
    the_shared_diode_ran(&mut e, &pins);
}
