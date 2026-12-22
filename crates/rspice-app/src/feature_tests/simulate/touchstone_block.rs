//! A Touchstone file worked from the window: Models > Add file… keeps it with
//! the project, the shelf offers it as a part, the part placed from its row
//! is drawn with the file's ports and names it, and a run reads it. The
//! project saved, its file gone from the disk, reopens and runs the same.

use egui::accesskit::Role;
use rspice_app_state::state::SimulationRun;

use crate::feature_tests::engineer::{Engineer, Scratch};

/// A matched pad of 6 dB: half of what comes in at one port leaves the other.
const PAD: &str = "# MHz S RI R 50\n10 0 0 0.5 0 0.5 0 0 0\n1000 0 0 0.5 0 0.5 0 0 0\n";

/// The last value of V(out) in `run`.
fn output(run: &SimulationRun) -> f64 {
    let wave = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find(|wave| wave.name.eq_ignore_ascii_case("V(out)"))
        .expect("V(out) in the run");
    let last = wave.y.read_whole().expect("its samples").len() - 1;
    wave.y.sample(last).expect("a last sample")
}

#[test]
fn a_touchstone_file_added_to_the_project_is_placed_from_the_shelf_and_runs() {
    let file = Scratch::new("pad.s2p", PAD);
    let mut e = Engineer::new_project("pad");
    assert_eq!(e.add_model_file(&file.0), Ok("pad".to_owned()));
    let shown = e.step(Vec::new()).to_vec();
    assert!(
        !shown
            .iter()
            .any(|control| control.role == Role::Row && control.label.contains("pad.s2p")),
        "a run reads no cards from the file, so the test does not list it"
    );

    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "v1"), ("DC voltage, V", "1")],
    );
    e.connect(&source, &["src", "0"]);
    let series = e.place(
        "resistor",
        "Resistor",
        (250, 100),
        &[("Name", "r1"), ("Resistance, \u{3a9}", "50")],
    );
    e.connect(&series, &["src", "in"]);
    let block = e.place("s2p", "pad", (400, 100), &[("Name", "s1")]);
    let placed = e.last_part();
    assert_eq!(placed.params, "file=pad.s2p");
    assert_eq!(
        block
            .iter()
            .map(|(pin, _)| pin.as_str())
            .collect::<Vec<_>>(),
        ["1", "2", "Ref"]
    );
    e.connect(&block, &["in", "out", "0"]);
    let load = e.place(
        "resistor",
        "Resistor",
        (600, 100),
        &[("Name", "r2"), ("Resistance, \u{3a9}", "50")],
    );
    e.connect(&load, &["out", "0"]);
    e.transient("1n", "10n");
    let first = output(&e.run());
    assert!((first - 0.25).abs() < 1e-6, "V(out) is {first}");

    e.replay.app = e.reopened();
    drop(file);
    e.step(Vec::new());
    e.top_sheet();
    let again = output(&e.run());
    assert!((again - first).abs() < 1e-12, "{again} after {first}");
}

/// A block placed before its file is chosen opens its form, where the file is
/// chosen.
#[test]
fn a_block_without_a_file_opens_its_form() {
    let mut e = Engineer::new_project("block");
    e.top_sheet();
    e.place(
        "s-parameter block",
        "S-Parameter Block",
        (100, 100),
        &[("Name", "s1")],
    );
    let block = e.last_part().id;
    e.replay.app.state.open_property_editor(block);
    e.step(Vec::new());
    assert!(e.replay.app.state.design.tabbed_property_dialog.open);
}

/// Whether `shape` paints `text`.
fn paints(shape: &egui::Shape, text: &str) -> bool {
    match shape {
        egui::Shape::Text(painted) => painted.galley.text() == text,
        egui::Shape::Vec(shapes) => shapes.iter().any(|shape| paints(shape, text)),
        _ => false,
    }
}

/// The form says what a block's file holds each time it is opened.
#[test]
fn a_blocks_form_says_what_its_file_holds_whenever_it_is_opened() {
    let file = Scratch::new("pad.s2p", PAD);
    let mut e = Engineer::new_project("pad");
    assert_eq!(e.add_model_file(&file.0), Ok("pad".to_owned()));
    e.top_sheet();
    e.place("s2p", "pad", (100, 100), &[("Name", "s1")]);
    let block = e.last_part().id;
    let facts = e.replay.app.state.model.touchstone_facts("pad.s2p");
    let line = facts.expect("the file reads").line;
    for opened in ["first", "second"] {
        e.replay.app.state.open_property_editor(block);
        e.step(Vec::new());
        let form = e.replay.frame(Vec::new());
        assert!(
            form.shapes
                .iter()
                .any(|clipped| paints(&clipped.shape, &line)),
            "opened for the {opened} time, the form says: {line}"
        );
        e.replay.app.state.design.tabbed_property_dialog.close();
        e.step(Vec::new());
    }
}
