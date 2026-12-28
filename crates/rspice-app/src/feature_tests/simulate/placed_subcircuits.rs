//! A subcircuit put on the sheet from a model file with Place: an instance
//! of the subcircuit the test's model files define, and of no cell of the
//! project. The run reads the file once, the sections the test chooses, and
//! finds the subcircuit there or refuses the part by its name.

use std::time::{Duration, Instant};

use egui::accesskit::Role;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
use rspice_app_state::state::model_library::ModelFileChoice;
use rspice_app_state::state::part_placement::PartPlacement;
use rspice_app_state::state::{ComponentType, Point, PortDirection, SymbolDocument, SymbolPin};
use rspice_app_state::workbench::workspace::Workspace;

use crate::feature_tests::engineer::Engineer;

/// Two dividers: `half` outside every section, and `third` in `tt`.
const DIVIDERS: &str = "\
.subckt half in out
r1 in out 1k
r2 out 0 1k
.ends
.lib tt
.subckt third in out r=2k
r1 in out {r}
r2 out 0 1k
.ends
.endl
";

/// A project reading `parts.lib` with its section `tt`, the divider `part`
/// placed from it between 6 V and the net `b`, and `b` measured.
fn divider_placed(part: &str) -> Engineer {
    let folder = std::env::temp_dir().join(format!("rspice-dividers-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("parts.lib");
    std::fs::write(&file, DIVIDERS).expect("the model file is written");

    let mut e = Engineer::new_project("placed-subcircuit");
    let library = e.add_model_file(&file).expect("the model file is added");
    placed_between_six_volts_and_b(&mut e, library, &["tt"], part);
    e
}

/// `part` of the model file `library`, read with its `sections`, placed
/// between 6 V and the net `b`, and `b` measured.
fn placed_between_six_volts_and_b(
    e: &mut Engineer,
    library: String,
    sections: &[&str],
    part: &str,
) {
    e.top_sheet();
    let model = &mut e.replay.app.state.model;
    model.sim_setup.model_file_choices = vec![ModelFileChoice {
        file: library,
        enabled: true,
        sections: sections
            .iter()
            .map(|section| (*section).to_owned())
            .collect(),
    }];
    let catalog = model.parts_index();
    let Some(Ok(PartPlacement::CellInstance(binding))) = catalog
        .parts
        .iter()
        .find(|row| row.name == part)
        .expect("the file's parts are listed")
        .placement(&model.model_library_manager)
    else {
        panic!("{part} is placed as an instance");
    };
    model
        .schematic
        .add_library_cell_component(Point::new(300, 100), *binding);
    e.replay.app.state.sync_active_schematic_to_workspace();
    e.step(Vec::new());
    let pins = e.pins_of(&e.last_part());
    e.connect(&pins, &["a", "b"]);
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "V1")],
    );
    let document = e.replay.app.state.model.schematic.document_mut_for_test();
    for component in &mut document.components {
        if component.kind == ComponentType::VoltageSource {
            component.value = "6".to_owned();
        }
    }
    e.replay.app.state.sync_active_schematic_to_workspace();
    e.connect(&pins, &["a", "0"]);
    e.transient("1u", "10u");
    e.plan_measurement("vb", ".meas tran vb find v(b) at=10u");
}

/// A browser hands a file over by its name alone. A vendor's file whose
/// include names a subfolder, handed over with that include beside it, is
/// kept with the include where the file names it, so the part placed from
/// it runs as it would read from the vendor's folder.
#[test]
fn a_file_whose_include_sits_in_a_subfolder_handed_over_flat_places_and_runs() {
    use rspice_app_models::workbench::models::ModelsFeature;
    use rspice_app_state::state::model_library::file_reading::HandedModelFiles;

    let mut e = Engineer::new_project("flat-include");
    e.replay.app.state.workbench.activate(Workspace::Models);
    e.step(Vec::new());
    let file = |name: &str, text: &str| (name.to_owned(), text.as_bytes().to_vec());
    ModelsFeature::add_handed_files(
        &mut crate::workbench::features::cx(&mut e.replay.app),
        HandedModelFiles::picked(vec![
            file(
                "dividers.lib",
                ".include 'parts/half.inc'\n.subckt halves in out\nx1 in out half\n.ends\n",
            ),
            file(
                "half.inc",
                ".subckt half in out\nr1 in out 1k\nr2 out 0 1k\n.ends\n",
            ),
        ]),
    );
    let started = Instant::now();
    while !e.replay.app.state.models.model_files.is_read() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the files are read"
        );
        e.step(Vec::new());
        std::thread::sleep(Duration::from_millis(20));
    }
    e.press("Add 2 files", Role::Button);
    e.step(Vec::new());
    e.replay.app.state.workbench.activate(Workspace::Design);
    placed_between_six_volts_and_b(&mut e, "dividers".to_owned(), &[], "halves");
    let vb = measured(&mut e, "vb");
    assert!((vb - 3.0).abs() < 1e-6, "{vb} V");

    let kept = e
        .replay
        .app
        .state
        .model
        .model_library_manager
        .get_library("dividers")
        .expect("the file joined the project");
    let mut names = kept
        .source_contents
        .iter()
        .map(|content| content.path.to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>();
    names.sort();
    assert!(
        names[0].ends_with("/dividers.lib") && names[1].ends_with("/parts/half.inc"),
        "the include stands where the file names it: {names:?}"
    );
}

/// Each divider gives its share of the 6 V, whether its file defines it in
/// a section or outside every one, and the deck defines it once.
#[test]
fn a_subcircuit_placed_from_a_model_file_runs_as_the_file_defines_it() {
    for (part, volts) in [("half", 3.0), ("third", 2.0)] {
        let mut e = divider_placed(part);
        let deck =
            SimulationController::prepare_design_netlist_for_inspection(&e.replay.app.state.model)
                .expect("the design netlists");
        let defined = deck
            .lines()
            .filter(|line| line.starts_with(&format!(".subckt {part} ")))
            .count();
        assert_eq!(defined, 1, "{deck}");
        assert!(
            deck.lines().any(|line| line == format!("X1 a b {part}")),
            "{deck}"
        );

        let vb = measured(&mut e, "vb");
        assert!((vb - volts).abs() < 1e-6, "{part}: {vb} V");
    }
}

/// What a run of the design measures as `name`.
fn measured(e: &mut Engineer, name: &str) -> f64 {
    e.run();
    let sheet = e
        .replay
        .app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    sheet
        .rows
        .iter()
        .find(|row| row.measurement.eq_ignore_ascii_case(name))
        .and_then(|row| row.cells.first())
        .and_then(|cell| cell.value)
        .expect("the output is measured")
}

/// A model file's part is built from a subcircuit of the file's own, `core`,
/// and the design has a cell drawn under that name. The part runs with the
/// file's, a half, and the cell as it is drawn, two thirds.
#[test]
fn a_cell_drawn_under_a_name_the_model_file_uses_inside_runs_as_drawn() {
    let folder = std::env::temp_dir().join(format!("rspice-helper-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("parts.lib");
    std::fs::write(
        &file,
        ".subckt half in out\nx1 in out core\n.ends\n\
         .subckt core in out\nr1 in out 1k\nr2 out 0 1k\n.ends\n",
    )
    .expect("the model file is written");

    let mut e = Engineer::new_project("helper-name");
    let library = e.add_model_file(&file).expect("the model file is added");
    e.schematic_cell("core");
    for (name, value, x, nets) in [
        ("R1", "1k", 360, ["in", "out"]),
        ("R2", "2k", 560, ["out", "0"]),
    ] {
        let pins = e.place(
            "resistor",
            "Resistor",
            (x, 220),
            &[("Name", name), ("Resistance, Ω", value)],
        );
        e.connect(&pins, &nets);
    }
    e.pins("in", "Input", &[(100, 400)]);
    e.pins("out", "Output", &[(250, 400)]);
    e.symbol_from_schematic("core");
    placed_between_six_volts_and_b(&mut e, library, &[], "half");
    e.top_sheet();
    let pins = e.place("core", "core", (500, 300), &[("Name", "x2")]);
    let nets = pins
        .iter()
        .map(|(pin, _)| if pin == "in" { "a" } else { "c" })
        .collect::<Vec<_>>();
    e.connect(&pins, &nets);
    e.plan_measurement("vc", ".meas tran vc find v(c) at=10u");

    let vb = measured(&mut e, "vb");
    assert!((vb - 3.0).abs() < 1e-6, "the file's part gives {vb} V");
    let vc = measured(&mut e, "vc");
    assert!((vc - 4.0).abs() < 1e-6, "the drawn cell gives {vc} V");
}

/// A divider is drawn with its top resistor as `{rtop}`, a name nothing
/// gives a value. Cell parameters lists the name, and a default typed on its
/// row declares it, as one step of Undo. Placed twice, one copy runs with
/// the default and the other with the value typed on it.
#[test]
fn a_drawn_cells_parameter_takes_each_copys_value_or_its_default() {
    let mut e = Engineer::new_project("cell-parameter");
    e.schematic_cell("div");
    for (name, value, x, nets) in [
        ("R1", "{rtop}", 360, ["in", "out"]),
        ("R2", "1k", 560, ["out", "0"]),
    ] {
        let pins = e.place(
            "resistor",
            "Resistor",
            (x, 220),
            &[("Name", name), ("Resistance, Ω", value)],
        );
        e.connect(&pins, &nets);
    }
    e.pins("in", "Input", &[(100, 400)]);
    e.pins("out", "Output", &[(250, 400)]);
    e.symbol_from_schematic("div");

    e.command("Cell parameters");
    e.table_cell(("name", "rtop"), "Default", "1k");
    e.table_cell(("name", "rtop"), "Unit", "Ω");
    e.press("Save", Role::Button);
    let declared = |e: &Engineer| {
        let model = &e.replay.app.state.model;
        let drawing = model.parameter_drawing().expect("div is drawn");
        model
            .declared_cell_parameters(&drawing)
            .expect("the parameters read")
            .into_iter()
            .map(|parameter| {
                let of = |text: Option<String>| text.unwrap_or_default();
                format!(
                    "{}={} {}",
                    parameter.name,
                    of(parameter.default_value),
                    of(parameter.units)
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(declared(&e), ["rtop=1k Ω"]);
    // A command picked in the palette has run two frames after the press.
    let run = |e: &mut Engineer, command: &str| {
        e.command(command);
        e.step(Vec::new());
        e.step(Vec::new());
    };
    run(&mut e, "Undo");
    assert_eq!(declared(&e), [""; 0]);
    run(&mut e, "Redo");
    assert_eq!(declared(&e), ["rtop=1k Ω"]);

    e.top_sheet();
    let pins = e.place("voltage source", "Voltage Source", (100, 100), &[]);
    e.replay
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components[0]
        .value = "6".to_owned();
    e.replay.app.state.sync_active_schematic_to_workspace();
    e.connect(&pins, &["a", "0"]);
    for (y, net, fields) in [
        (100, "b", &[("Name", "x1")][..]),
        (300, "c", &[("Name", "x2"), ("rtop, Ω", "3k")]),
    ] {
        let pins = e.place("div", "div", (400, y), fields);
        let nets = pins
            .iter()
            .map(|(pin, _)| if pin == "in" { "a" } else { net })
            .collect::<Vec<_>>();
        e.connect(&pins, &nets);
    }
    e.transient("1u", "10u");
    e.plan_measurement("vb", ".meas tran vb find v(b) at=10u");
    e.plan_measurement("vc", ".meas tran vc find v(c) at=10u");

    let vb = measured(&mut e, "vb");
    assert!((vb - 3.0).abs() < 1e-6, "the default gives {vb} V");
    let vc = measured(&mut e, "vc");
    assert!((vc - 1.5).abs() < 1e-6, "3k typed on the copy gives {vc} V");
}

/// A vendor's op-amp, added to the project with Add model file on the
/// toolbar, placed from its row on Models and wired as a follower, settles
/// at its input.
#[test]
fn an_op_amp_placed_from_the_models_page_follows_its_input() {
    let mut e = Engineer::new_project("follower");
    let input = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "vin"), ("DC voltage, V", "1.5")],
    );
    e.connect(&input, &["in", "0"]);

    op_amp_file_added(&mut e);
    if e.replay.app.state.models.workspace.selected.is_none() {
        let row = e
            .step(Vec::new())
            .iter()
            .find(|control| control.label.starts_with("Name: OPA_FAST,"))
            .map(|control| (control.label.clone(), control.role))
            .expect("the op-amp is listed");
        e.press(&row.0, row.1);
    }
    e.press("Place", Role::Button);
    e.replay.app.state.workbench.activate(Workspace::Design);
    e.step(Vec::new());
    e.tap(Point::new(500, 300));
    e.escape();
    e.escape();
    let placed = e.last_part();
    assert_eq!(
        placed.library_cell.as_ref().map(|cell| cell.cell.as_str()),
        Some("OPA_FAST")
    );
    let pins = e.pins_of(&placed);
    let nets = pins
        .iter()
        .map(|(pin, _)| match pin.as_str() {
            "INP" => "in",
            "INN" | "OUT" => "out",
            _ => "0",
        })
        .collect::<Vec<_>>();
    e.connect(&pins, &nets);

    e.transient("1u", "1m");
    e.plan_measurement("vout", ".meas tran vout find v(out) at=1m");
    let vout = measured(&mut e, "vout");
    assert!((vout - 1.5).abs() < 1e-3, "{vout} V");
}

/// The ideal op-amp offers Choose model…, which lists an op-amp
/// subcircuit; the one chosen takes the ideal op-amp's place, turned as it
/// was, its inputs and its output keeping their connections, in one undo
/// step. With its supplies connected, it runs.
#[test]
fn an_op_amp_subcircuit_chosen_for_the_ideal_op_amp_takes_its_place() {
    op_amp_swapped(false);
}

/// One that came with its drawing's own artwork is drawn as the subcircuit
/// too, and its wires go to the pins that are drawn.
#[test]
fn an_op_amp_with_its_drawings_artwork_is_drawn_as_the_subcircuit_chosen_for_it() {
    op_amp_swapped(true);
}

fn op_amp_swapped(imported: bool) {
    let mut e = Engineer::new_project("swap");
    let input = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "vin"), ("DC voltage, V", "1.5")],
    );
    e.connect(&input, &["in", "0"]);
    let mut ideal = e.place("op-amp", "Ideal Op-Amp", (500, 300), &[]);
    if imported {
        let part = e.last_part().id;
        let document = e.replay.app.state.model.schematic.document_mut_for_test();
        let part = (document.components.iter_mut())
            .find(|component| component.id == part)
            .expect("the op-amp is placed");
        part.set_source_symbol(SymbolDocument {
            pins: [("in+", (-60, -40)), ("in-", (-60, 40)), ("out", (80, 0))]
                .into_iter()
                .map(|(name, (x, y))| {
                    SymbolPin::new(name, PortDirection::InOut, Some(Point::new(x, y)))
                })
                .collect(),
            ..SymbolDocument::default()
        });
        ideal = e.pins_of(&e.last_part());
    }
    let nets = ideal
        .iter()
        .map(|(pin, _)| if pin == "in+" { "in" } else { "out" })
        .collect::<Vec<_>>();
    e.connect(&ideal, &nets);
    let ideal = e.last_part();
    assert_eq!(ideal.kind, ComponentType::OpAmp);
    op_amp_file_added(&mut e);

    e.replay.app.state.workbench.activate(Workspace::Design);
    e.top_sheet();
    e.tap(Point::new(500, 300));
    e.press("More", Role::Button);
    e.press("Choose model\u{2026}", Role::Button);
    let row = e
        .step(Vec::new())
        .iter()
        .find(|control| control.role == Role::Row && control.label.starts_with("Name: OPA_FAST,"))
        .map(|control| control.label.clone())
        .expect("Choose model\u{2026} lists the op-amp subcircuit");
    e.press(&row, Role::Row);
    e.press("Choose", Role::Button);

    let document = e.replay.app.state.model.schematic.document();
    assert!(
        !(document.components.iter()).any(|part| part.kind == ComponentType::OpAmp),
        "the ideal op-amp is gone"
    );
    let swapped = (document.components.iter())
        .find(|part| part.kind == ComponentType::CellInstance)
        .cloned()
        .expect("the subcircuit takes the op-amp's place");
    assert_eq!(
        swapped.library_cell.as_ref().map(|cell| cell.cell.as_str()),
        Some("OPA_FAST")
    );
    assert_eq!(swapped.rotation, ideal.rotation);
    assert!(swapped.source_symbol().is_none());
    let pins = e.pins_of(&swapped);
    let labelled = |pin: &str| {
        let at = pins
            .iter()
            .find(|(name, _)| name == pin)
            .expect("the pin")
            .1;
        let labels = &e.replay.app.state.model.schematic.document().net_labels;
        (labels.iter())
            .find(|label| label.pos == at)
            .map(|label| label.name.clone())
    };
    assert_eq!(
        ["INP", "INN", "OUT", "VCC", "VEE"].map(labelled),
        [
            Some("in".to_owned()),
            Some("out".to_owned()),
            Some("out".to_owned()),
            None,
            None
        ],
        "the inputs and the output keep their nets; the supplies are left open"
    );

    assert!(e.replay.app.state.model.schematic.undo(), "one undo step");
    let document = e.replay.app.state.model.schematic.document();
    assert_eq!(
        (document.components.iter())
            .filter(|part| part.kind == ComponentType::OpAmp)
            .count(),
        1,
        "undo brings the ideal op-amp back"
    );
    assert!(
        e.replay.app.state.model.schematic.redo(),
        "and redo the swap"
    );
    e.replay.app.state.sync_active_schematic_to_workspace();

    let supplies = pins
        .iter()
        .filter(|(pin, _)| pin == "VCC" || pin == "VEE")
        .cloned()
        .collect::<Vec<_>>();
    e.connect(&supplies, &["0", "0"]);
    e.transient("1u", "1m");
    e.plan_measurement("vout", ".meas tran vout find v(out) at=1m");
    let vout = measured(&mut e, "vout");
    assert!((vout - 1.5).abs() < 1e-3, "{vout} V");
}

/// The vendor's op-amp `OPA_FAST` added to the project from the Models
/// page, whose file is then removed: the project keeps the text. Leaves
/// the Models page in front.
fn op_amp_file_added(e: &mut Engineer) {
    let folder = std::env::temp_dir().join(format!("rspice-op-amp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("opa_vendor.lib");
    std::fs::write(
        &file,
        "* Vendor op-amp macromodels\n\
         .subckt OPA_FAST INP INN VCC VEE OUT\n\
         RIN INP INN 10MEG\n\
         E1 N1 0 INP INN 100k\n\
         R1 N1 OUT 75\n\
         RS VCC VEE 1MEG\n\
         .ends OPA_FAST\n",
    )
    .expect("the vendor's file is written");

    e.replay.app.state.workbench.activate(Workspace::Models);
    e.step(Vec::new());
    script_next_choice(ScriptedChoice::ChoseSeveral(vec![file]));
    let add = e
        .step(Vec::new())
        .iter()
        .find(|control| control.role == Role::Button && control.label == "Add model file\u{2026}")
        .expect("Add model file is on the toolbar")
        .center;
    e.replay.press_at(add);
    let started = Instant::now();
    while !e.replay.app.state.models.model_files.is_read() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the file is read"
        );
        e.step(Vec::new());
        std::thread::sleep(Duration::from_millis(20));
    }
    e.press("Add file", Role::Button);
    e.step(Vec::new());
    // The project keeps the text, so the part needs no file on disk.
    std::fs::remove_dir_all(&folder).expect("the vendor's folder is removed");
}

/// Its property sheet offers its multiplicity and the parameters its
/// subcircuit declares, and what is typed there goes on its line.
#[test]
fn a_placed_subcircuits_parameters_and_multiplicity_are_typed_in_the_inspector() {
    let mut e = divider_placed("third");
    e.top_sheet();
    let schematic = &mut e.replay.app.state.model.schematic;
    let part = schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == ComponentType::CellInstance)
        .expect("the divider is placed")
        .id;
    schematic
        .session
        .editor
        .selection
        .select_only_component(part);
    e.step(Vec::new());
    for (field, value) in [("Multiplicity (m)", "2\n"), ("r", "5k\n")] {
        e.replay.click(field, Role::TextInput);
        e.replay.key(egui::Key::A, egui::Modifiers::COMMAND);
        e.replay.type_text(value);
    }
    let deck =
        SimulationController::prepare_design_netlist_for_inspection(&e.replay.app.state.model)
            .expect("the design netlists");
    assert!(
        deck.lines().any(|line| line == "X1 a b third r=5k m=2"),
        "{deck}"
    );
}

/// With its file no longer read by the test, a part placed from it is
/// refused by the name of the subcircuit it needs: the file is not read for
/// the part alone.
#[test]
fn a_placed_subcircuit_whose_file_the_test_does_not_read_is_refused_by_name() {
    let mut e = divider_placed("half");
    let model = &mut e.replay.app.state.model;
    model.sim_setup.model_file_choices[0].enabled = false;
    let deck = SimulationController::prepare_design_netlist_for_inspection(model)
        .expect("the design netlists");
    assert!(!deck.to_lowercase().contains(".subckt"), "{deck}");
    let netlist = rspice_core::netlist::Netlist::parse(&deck).expect("the deck reads");
    let error = rspice_core::engine::Engine::new(rspice_core::engine::SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("the subcircuit is not defined");
    assert!(
        error.to_string().to_lowercase().contains("subcircuit half"),
        "{error}"
    );
}

/// An amplifier whose sections take its pins in two orders.
const TWO_ORDERS: &str = "\
.lib tt
.subckt amp inp inm out
e1 out 0 inp inm 1e5
.ends
.endl
.lib ss
.subckt amp out inp inm
e1 out 0 inp inm 1e5
.ends
.endl
";

/// Place the part `amp` of the project's model files at each of `xs`.
fn place_amps(e: &mut Engineer, xs: &[i32]) {
    let model = &mut e.replay.app.state.model;
    let catalog = model.parts_index();
    let Some(Ok(PartPlacement::CellInstance(binding))) = catalog
        .parts
        .iter()
        .find(|row| row.name == "amp")
        .expect("the file's parts are listed")
        .placement(&model.model_library_manager)
    else {
        panic!("amp is placed as an instance");
    };
    for x in xs {
        model
            .schematic
            .add_library_cell_component(Point::new(*x, 100), (*binding).clone());
    }
    e.replay.app.state.sync_active_schematic_to_workspace();
}

/// What Check says of the order the placed parts take their pins in.
fn pin_order_findings(e: &mut Engineer) -> Vec<rspice_design::drc::DrcViolation> {
    let (checked, _) = e.replay.app.state.model.run_active_design_checks(
        rspice_app_state::workbench::app_state::model::SlotFacts {
            preflight_report_retained: false,
        },
    );
    checked
        .expect("the design is checked")
        .violations()
        .iter()
        .filter(|finding| {
            finding.violation_type == rspice_design::drc::DrcViolationType::PinOrderChanged
        })
        .cloned()
        .collect()
}

/// A run reads a linked file as it is on disk, so once the file on disk
/// lists a subcircuit's pins in another order, Check says so before the
/// project reads the file again.
#[test]
fn check_takes_the_pin_order_of_a_linked_file_from_the_disk() {
    let folder = std::env::temp_dir().join(format!("rspice-pins-now-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("amps.lib");
    // A file that reads another stays where it is, linked by its path.
    std::fs::write(folder.join("rails.lib"), ".param rail=5\n")
        .expect("the second file is written");
    let write = |pins: &str| {
        let text = format!(".include rails.lib\n.subckt amp {pins}\ne1 out 0 inp inm 1e5\n.ends\n");
        std::fs::write(&file, text).expect("the model file is written");
    };
    write("inp inm out");
    let mut e = Engineer::new_project("pins-now");
    e.add_model_file(&file).expect("the model file is added");
    e.top_sheet();
    place_amps(&mut e, &[300]);
    assert!(pin_order_findings(&mut e).is_empty());

    write("out inp inm");
    let findings = pin_order_findings(&mut e);
    let _ = std::fs::remove_dir_all(&folder);
    let [finding] = findings.as_slice() else {
        panic!("one finding, not {findings:#?}");
    };
    assert_eq!(
        finding.message,
        "X1 connects the pins of amp in the order inp, inm, out, but amps.lib takes them as \
         out, inp, inm, so a run joins them to other nets than the drawing shows."
    );
}

/// Two amplifiers placed while the test read `tt` keep tt's order of pins.
/// Check says nothing while the test reads `tt`, and once the test reads
/// `ss`, which takes the pins in another order, it says so once, naming
/// both.
#[test]
fn check_says_once_when_the_section_read_takes_the_pins_in_another_order() {
    let folder = std::env::temp_dir().join(format!("rspice-pin-order-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("amps.lib");
    std::fs::write(&file, TWO_ORDERS).expect("the model file is written");
    let mut e = Engineer::new_project("pin-order");
    let library = e.add_model_file(&file).expect("the model file is added");
    let _ = std::fs::remove_dir_all(&folder);
    e.top_sheet();
    let choose = |e: &mut Engineer, section: &str| {
        e.replay.app.state.model.sim_setup.model_file_choices = vec![ModelFileChoice {
            file: library.clone(),
            enabled: true,
            sections: vec![section.to_owned()],
        }];
    };
    choose(&mut e, "tt");
    place_amps(&mut e, &[300, 500]);

    for (section, said) in [("tt", 0), ("ss", 1)] {
        choose(&mut e, section);
        let findings = pin_order_findings(&mut e);
        assert_eq!(findings.len(), said, "{section}: {findings:#?}");
        if let [finding] = findings.as_slice() {
            assert_eq!(
                finding.message,
                "X1 and 1 more part connect the pins of amp in the order inp, inm, out, but \
                 section ss of amps.lib takes them as out, inp, inm, so a run joins them to \
                 other nets than the drawing shows."
            );
            assert_eq!(finding.related.len(), 1);
        }
    }
}
