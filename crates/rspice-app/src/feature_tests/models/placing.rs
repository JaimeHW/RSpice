//! A part found on the Models page is placed with Place and runs: one of
//! the Verilog-A models RSpice is built with.

use crate::feature_tests::engineer::{Engineer, Pins};
use egui::accesskit::Role;
use rspice_app_state::state::Point;
use rspice_app_state::workbench::workspace::Workspace;

/// The part `name`, found on the Models page by `query` and put down at
/// `at` with Place. Its pins.
fn place_from_the_page(e: &mut Engineer, query: &str, name: &str, at: (i32, i32)) -> Pins {
    let origin = Point::new(at.0, at.1);
    e.replay.app.state.workbench.activate(Workspace::Models);
    e.press("Filter parts", Role::TextInput);
    e.retype(query, false);
    let named = format!("Name: {name},");
    let row = e
        .step(Vec::new())
        .iter()
        .find(|control| control.role == Role::Row && control.label.starts_with(&named))
        .map(|control| control.label.clone())
        .unwrap_or_else(|| panic!("{query:?} lists no {name}"));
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
