//! Built-in transistors naming SKY130's and IHP SG13G2's own transistor
//! subcircuits: the kit's corner library added on the test's Models page,
//! the CMOS inverter's NMOS and PMOS given the kit's subcircuits as their
//! models, and the inverter run with its input held where its output turns,
//! which every transistor parameter moves. Each kit's output is held to
//! ngspice 46's on the kit's own `X` lines, the references the process-kit
//! conformance test keeps in `tests/process-kits`. GF180's are in
//! `gf180_corners`, beside its corners.
//!
//! IHP's transistors are its Verilog-A PSP 103, which a project takes in
//! through File > Import rather than as a model file, so its deck, as the
//! application writes it, is run on the engine with the kit's PSP 103
//! source read beside it, as the conformance test runs the kit's own.
//!
//! The two kits are too large to vendor. The conformance test fetches them
//! (`cargo test -p rspice-conformance --test process_kits`) into
//! `process-kits` in the target directory, or `RSPICE_PROCESS_KITS_DIR`; a
//! kit not fetched there is skipped, and the test says so.

use std::path::{Path, PathBuf};

use egui::accesskit::Role;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_state::state::model_library::ModelFileChoice;
use rspice_app_state::state::{Component, ComponentType};
use rspice_app_state::workbench::workspace::Workspace;

use crate::feature_tests::engineer::Engineer;
use crate::workbench::app_state::AppState;

/// Transistors whose subcircuits list their pins in three orders: bulk
/// first, the usual one, and under names that say nothing.
const PIN_ORDERS: &str = "\
.subckt nfet_bulk_first b s g d w=1u l=0.15u
m0 d g s b nch w={w} l={l}
.model nch nmos level=1
.ends
.subckt pfet_usual d g s b w=1u l=0.15u
m0 d g s b pch w={w} l={l}
.model pch pmos level=1
.ends
.subckt nfet_numbered 1 2 3 4 w=1u l=0.15u
m0 1 2 3 4 nch w={w} l={l}
.model nch nmos level=1
.ends
";

/// A built-in transistor's drain, gate, source and bulk go to the pins of
/// those names in the subcircuit it is an instance of, in whatever order the
/// kit lists them, and in that order to pins whose names do not say.
#[test]
fn a_built_in_transistor_is_connected_to_its_subcircuits_pins_by_name() {
    let folder = std::env::temp_dir().join(format!("rspice-pins-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("orders.lib");
    std::fs::write(&file, PIN_ORDERS).expect("the kit is written");
    for (nmos, line) in [
        ("nfet_bulk_first", "xmn 0 0 in out nfet_bulk_first"),
        ("nfet_numbered", "xmn out in 0 0 nfet_numbered"),
    ] {
        let mut engineer = Engineer::new_project("pin-orders");
        engineer
            .add_model_file(&file)
            .expect("the model file is added");
        inverter_naming(
            &mut engineer,
            [nmos, "pfet_usual"],
            ["w=1u l=0.15u", "w=2u l=0.15u"],
            1.8,
            0.9,
        );
        let deck = design_deck(&engineer).to_lowercase();
        assert!(deck.lines().any(|card| card.starts_with(line)), "{deck}");
        assert!(
            deck.lines()
                .any(|card| card.starts_with("xmp out in ") && card.contains(" pfet_usual")),
            "{deck}"
        );
    }
}

/// One transistor whose two sections list its pins in different orders.
const PIN_ORDER_BY_SECTION: &str = "\
.lib tt
.subckt nfet d g s b w=1u l=0.15u
m0 d g s b nch w={w} l={l}
.model nch nmos level=1
.ends
.endl tt
.lib ss
.subckt nfet b s g d w=1u l=0.15u
m0 d g s b nch w={w} l={l}
.model nch nmos level=1
.ends
.endl ss
";

/// A built-in transistor is connected by the pins of the section its test
/// reads. A test reading two sections that list them in different orders
/// writes one netlist for both, so it is refused and told why.
#[test]
fn a_built_in_transistor_takes_its_pin_order_from_the_section_read() {
    let folder = std::env::temp_dir().join(format!("rspice-sections-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("sections.lib");
    std::fs::write(&file, PIN_ORDER_BY_SECTION).expect("the kit is written");
    let mut e = Engineer::new_project("pin-order-by-section");
    let library = e.add_model_file(&file).expect("the model file is added");
    inverter_naming(
        &mut e,
        ["nfet", "nfet"],
        ["w=1u l=0.15u", "w=2u l=0.15u"],
        1.8,
        0.9,
    );
    let mut deck_reading = |sections: &[&str]| {
        let model = &mut e.replay.app.state.model;
        model.sim_setup.model_file_choices = vec![ModelFileChoice {
            file: library.clone(),
            enabled: true,
            sections: sections
                .iter()
                .map(|section| (*section).to_owned())
                .collect(),
        }];
        SimulationController::prepare_design_netlist_for_inspection(model)
            .map_err(|error| error.to_string())
    };
    for (section, line) in [
        ("tt", "XMN out in 0 0 nfet l=0.15u w=1u"),
        ("ss", "XMN 0 0 in out nfet l=0.15u w=1u"),
    ] {
        let deck = deck_reading(&[section]).expect("the design netlists");
        assert!(
            transistor_lines(&deck).contains(&line),
            "section {section}: {deck}"
        );
    }
    let refused = deck_reading(&["tt", "ss"]).expect_err("one line cannot serve both sections");
    assert!(
        refused.contains(
            "MN names nfet, whose pins are d, g, s, b in section tt and b, s, g, d in section ss."
        ),
        "{refused}"
    );
}

/// A transistor sized in micrometres, as SKY130's are, beside two plain
/// cards, which are sized in metres.
const MICROMETRES: &str = "\
.subckt nfet_um d g s b w=1 l=0.15
m0 d g s b nch w={w*1u} l={l*1u}
.model nch nmos level=1
.ends
.model nch_card nmos level=1
.model pch_card pmos level=1
";

/// Choose model gives an NMOS drawn 1 wide and 0.15 long a subcircuit
/// that takes those as micrometres, its fields then state no unit of their
/// own, and Check asks no range in metres of them. Check asks one while the
/// model is a card, and again once the test stops reading the subcircuit's
/// file.
#[test]
fn a_kit_transistor_is_sized_in_the_unit_its_subcircuit_takes() {
    let folder = std::env::temp_dir().join(format!("rspice-sizes-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("the fixture folder is made");
    let file = folder.join("sizes.lib");
    std::fs::write(&file, MICROMETRES).expect("the kit is written");
    let mut e = Engineer::new_project("kit-sizes");
    let library = e.add_model_file(&file).expect("the model file is added");
    inverter_naming(
        &mut e,
        ["nch_card", "pch_card"],
        ["w=1 l=0.15", "w=2u l=0.15u"],
        1.8,
        0.9,
    );
    assert_eq!(out_of_range(&mut e), 2, "a card's width and length");
    let width_unit = |e: &Engineer| {
        let state = &e.replay.app.state;
        rspice_app_design::workbench::app::actions::property_edit::authoritative_component_property_sheet(
            &state.design.property_registry,
            &state.model,
            &nmos(e),
        )
        .expect("the form resolves")
        .and_then(|sheet| sheet.get("w")?.unit.clone())
    };
    assert_eq!(width_unit(&e).as_deref(), Some("m"));

    e.replay.app.state.workbench.activate(Workspace::Design);
    let id = nmos(&e).id;
    let selection = &mut e.replay.app.state.model.schematic.session.editor.selection;
    selection.clear();
    selection.select_component(id);
    e.step(Vec::new());
    e.press("Choose model\u{2026}", Role::Button);
    e.step(Vec::new());
    let row = e
        .replay
        .frames(Vec::new())
        .iter()
        .find(|control| control.label.starts_with("Name: nfet_um,"))
        .expect("the kit's transistor is offered")
        .center;
    e.replay.press_at(row);
    e.press("Choose", Role::Button);
    e.step(Vec::new());
    assert_eq!(nmos(&e).value, "nfet_um", "the choice is taken");
    assert_eq!(width_unit(&e), None);
    let deck = design_deck(&e);
    assert!(
        transistor_lines(&deck).contains(&"XMN out in 0 0 nfet_um l=0.15 w=1"),
        "{deck}"
    );

    assert_eq!(out_of_range(&mut e), 0);
    let state = &mut e.replay.app.state;
    let root = state.model.workspace.content.simulation_root_reference();
    let current = |state: &AppState| state.design_check_status(&root).current_receipt().is_some();
    assert!(current(state));
    state.model.sim_setup.model_file_choices = vec![ModelFileChoice {
        file: library,
        enabled: false,
        sections: Vec::new(),
    }];
    assert!(!current(state), "the test no longer reads the subcircuit");
    assert_eq!(out_of_range(&mut e), 2, "nothing says what unit it takes");
}

/// The inverter's NMOS, as it is drawn.
fn nmos(engineer: &Engineer) -> Component {
    let document = engineer.replay.app.state.model.schematic.document();
    document
        .components
        .iter()
        .find(|component| component.kind == ComponentType::Nmos)
        .expect("the inverter has an NMOS")
        .clone()
}

/// How many values a check of the design finds out of range.
fn out_of_range(engineer: &mut Engineer) -> usize {
    rspice_app_runs::workbench::preflight::check_design(&mut engineer.replay.app.state)
        .expect("the design checks")
        .violations()
        .iter()
        .filter(|finding| {
            finding.violation_type == rspice_design::drc::DrcViolationType::ValueOutOfRange
        })
        .count()
}

/// The volare release of SKY130 the references were taken at.
const SKY130_RELEASE: &str = "sky130-fa87f8f4bbcc7255b6f0c0fb506960f531ae2392";

/// The IHP-Open-PDK commit the references were taken at.
const IHP_COMMIT: &str = "e73adb4045731ddec21634146d536380057f6a26";

/// How far the output may be from ngspice's, volts: what the process-kit
/// test allows over a whole sweep.
const OUTPUT_TOLERANCE: f64 = 1e-3;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the workspace root")
        .to_path_buf()
}

/// Where the conformance test keeps fetched kits.
fn kits_folder() -> PathBuf {
    if let Some(folder) = std::env::var_os("RSPICE_PROCESS_KITS_DIR") {
        return PathBuf::from(folder);
    }
    let exe = std::env::current_exe().expect("the test's own path");
    // target/<profile>/deps/rspice_app-<hash>
    exe.ancestors()
        .nth(3)
        .expect("the target directory")
        .join("process-kits")
}

/// `release`'s kit root, when the conformance test has fetched it, or why
/// a test of the kit is skipped.
fn fetched(release: &str, root: &str) -> Result<PathBuf, String> {
    let folder = kits_folder().join(release);
    if folder.join(".fetched").is_file() {
        Ok(folder.join(root))
    } else {
        Err(format!(
            "not fetched to {}; the process-kit conformance test fetches it",
            folder.display()
        ))
    }
}

/// ngspice's output at the reference row whose input is `vin`, in `corner`'s
/// column of `kit`'s table.
fn ngspice_output(kit: &str, corner: &str, vin: f64) -> f64 {
    let table = std::fs::read_to_string(
        workspace()
            .join("tests/process-kits")
            .join(format!("{kit}.tsv")),
    )
    .expect("the kit's references");
    let mut rows = table.lines().filter(|line| !line.starts_with('#'));
    let header = rows.next().expect("the table's header");
    let column = header
        .split('\t')
        .position(|name| name == corner)
        .expect("the corner's column");
    rows.map(|row| row.split('\t').collect::<Vec<_>>())
        .find(|row| (row[0].parse::<f64>().expect("an input") - vin).abs() < 1e-9)
        .map(|row| row[column].parse().expect("an output"))
        .expect("a row at the input")
}

/// The CMOS inverter on `models` (n then p), sized `sizes`, supplied by
/// `vdd` with its input held at `vin`, and the output measured at the end
/// of a short transient.
fn inverter_naming(
    engineer: &mut Engineer,
    models: [&str; 2],
    sizes: [&str; 2],
    vdd: f64,
    vin: f64,
) {
    engineer.top_sheet();
    let state = &mut engineer.replay.app.state;
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut state.model.schematic,
    );
    for component in &mut state.model.schematic.document_mut_for_test().components {
        let (model, size) = match component.kind {
            ComponentType::Nmos => (models[0], sizes[0]),
            ComponentType::Pmos => (models[1], sizes[1]),
            ComponentType::VoltageSource => {
                component.value = vdd.to_string();
                continue;
            }
            ComponentType::VoltageSourcePulse => {
                component.value = vin.to_string();
                component.params = format!("v2={vin} td=0 tr=1n tf=1n pw=5n per=10n");
                continue;
            }
            _ => continue,
        };
        model.clone_into(&mut component.value);
        size.clone_into(&mut component.params);
    }
    state.sync_active_schematic_to_workspace();
    engineer.transient("0.1n", "2n");
    engineer.plan_measurement("vout", ".meas tran vout find v(out) at=2n");
}

/// The design's deck, as a run reads it.
fn design_deck(engineer: &Engineer) -> String {
    SimulationController::prepare_design_netlist_for_inspection(&engineer.replay.app.state.model)
        .expect("the design netlists")
}

/// The lines `deck` writes the inverter's transistors, `MP` and `MN`, as.
fn transistor_lines(deck: &str) -> Vec<&str> {
    deck.lines()
        .filter(|line| {
            ["MP ", "MN ", "XMP ", "XMN "]
                .iter()
                .any(|name| line.starts_with(name))
        })
        .collect()
}

/// The output the last run measured.
fn vout(engineer: &Engineer) -> f64 {
    let sheet = engineer
        .replay
        .app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    let row = sheet
        .rows
        .iter()
        .find(|row| row.measurement.eq_ignore_ascii_case("vout"))
        .expect("the sheet has the measured output");
    let [cell] = row.cells.as_slice() else {
        panic!("one point: {:?}", row.cells);
    };
    cell.value.expect("the output is measured")
}

/// SKY130's `sky130_fd_pr__nfet_01v8` and `__pfet_01v8` on the built-in
/// transistors: written as the kit's `X` lines, whose `w`, `l` and `nf` the
/// subcircuits declare in their bodies, they give ngspice's output at `tt`.
#[test]
#[allow(clippy::print_stdout)] // a run that skips the kit says so
fn built_in_transistors_naming_sky130s_subcircuits_run_as_ngspice_does() {
    let root = match fetched(SKY130_RELEASE, "sky130A") {
        Ok(root) => root,
        Err(why) => {
            println!("SKY130 skipped: {why}");
            return;
        }
    };
    let mut e = Engineer::new_project("sky130-built-in-transistors");
    e.add_model_files(&[root.join("libs.tech/ngspice/sky130.lib.spice")])
        .expect("the kit is added");
    let subcircuits = ["sky130_fd_pr__nfet_01v8", "sky130_fd_pr__pfet_01v8"];
    let vin = 0.864;
    inverter_naming(
        &mut e,
        subcircuits,
        ["w=1 l=0.15 nf=1", "w=2 l=0.15 nf=1"],
        1.8,
        vin,
    );
    // The supply's net is `net3`.
    assert_eq!(
        transistor_lines(&design_deck(&e)),
        [
            "XMP out in net3 net3 sky130_fd_pr__pfet_01v8 l=0.15 nf=1 w=2",
            "XMN out in 0 0 sky130_fd_pr__nfet_01v8 l=0.15 nf=1 w=1",
        ],
        "each transistor is an instance of the kit's subcircuit"
    );
    e.run();
    let (output, reference) = (vout(&e), ngspice_output("sky130", "tt", vin));
    assert!(
        (output - reference).abs() < OUTPUT_TOLERANCE,
        "{output} V against ngspice's {reference} V"
    );
}

/// IHP SG13G2's `sg13_lv_nmos` and `sg13_lv_pmos` on the built-in
/// transistors, its PSP 103 compiled from the kit's own Verilog-A: the
/// fingers the part sets as `nf` go to the subcircuit as its `ng`, and the
/// inverter gives ngspice's output at `mos_tt`.
#[test]
#[allow(clippy::print_stdout)] // a run that skips the kit says so
fn built_in_transistors_naming_ihps_subcircuits_run_as_ngspice_does() {
    let release = format!("ihp-{}", &IHP_COMMIT[..12]);
    let root = match fetched(&release, "ihp-sg13g2") {
        Ok(root) => root,
        Err(why) => {
            println!("IHP SG13G2 skipped: {why}");
            return;
        }
    };
    let mut e = Engineer::new_project("ihp-built-in-transistors");
    e.add_model_files(&[root.join("libs.tech/ngspice/models/cornerMOSlv.lib")])
        .expect("the kit is added");
    let subcircuits = ["sg13_lv_nmos", "sg13_lv_pmos"];
    let vin = 0.576;
    inverter_naming(
        &mut e,
        subcircuits,
        ["w=1u l=0.13u nf=1", "w=2u l=0.13u nf=1"],
        1.2,
        vin,
    );
    let deck = design_deck(&e);
    assert_eq!(
        transistor_lines(&deck),
        [
            "XMP out in net3 net3 sg13_lv_pmos l=0.13u ng=1 w=2u",
            "XMN out in 0 0 sg13_lv_nmos l=0.13u ng=1 w=1u",
        ],
        "each transistor is an instance of the kit's subcircuit"
    );
    let psp103 = root.join("libs.tech/verilog-a/psp103/psp103.va");
    let (title, body) = deck.split_once('\n').expect("the deck has a title");
    let deck = format!(
        "{title}\n.hdl \"{}\"\n{body}",
        psp103.display().to_string().replace('\\', "/")
    );
    let netlist = rspice_core::netlist::Netlist::parse_with_path(
        &deck,
        &std::env::temp_dir().join("rspice-ihp-built-in-transistors.cir"),
    )
    .unwrap_or_else(|error| panic!("the deck reads: {error}"));
    let point = rspice_core::engine::Engine::new(rspice_core::engine::SimulationConfig::default())
        .run_dc_sweep(&netlist, "VIN", vin, vin, 1.0)
        .expect("the inverter solves");
    let (_, solution) = point.first().expect("one point");
    let output = solution.voltage(solution.node_index_named("out").expect("the output node"));
    let reference = ngspice_output("ihp-sg13g2", "mos_tt", vin);
    assert!(
        (output - reference).abs() < OUTPUT_TOLERANCE,
        "{output} V against ngspice's {reference} V"
    );
}
