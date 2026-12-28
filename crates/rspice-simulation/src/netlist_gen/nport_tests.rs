//! S-parameter blocks placed on a schematic from their catalog binding,
//! netlisted and solved: the path a reader takes from the Component shelf,
//! through a file, to a bias.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;
use rspice_design::connectivity::terminal_positions_with_hierarchy;
use rspice_design::hierarchy::HierarchySource;
use rspice_design::library::LibraryCatalog;
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::nport_catalog::nport_library_binding;
use rspice_design::schematic::owned::Schematic;
use rspice_design::schematic::redrawn_pins;
use rspice_design::stimulus_library::definition::StoredDataFile;
use rspice_design::stimulus_library::library::StimulusLibrary;
use rspice_design_model::Point;
use rspice_model_library::ModelCatalog;

use super::source_tables::{NetlistSourceHost, TableRoute};
use super::{GenerationError, NetlistSourceData, generate_netlist_hierarchical};

/// A 50 ohm pad that halves what it passes, from DC up.
const PAD: &str = "! 6 dB pad\n# MHz S RI R 50\n0 0 0 0.5 0 0.5 0 0 0\n1000 0 0 0.5 0 0.5 0 0 0\n";

/// A folder of its own for one test's files, removed when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rspice-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).expect("a folder for the test's files");
        Self(path)
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).expect("the test's file");
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Files read from a disk, with a stored copy written into the folder.
struct Files<'a>(&'a Folder);

impl NetlistSourceHost for Files<'_> {
    fn route_retaining(
        &self,
        stored: &str,
        data_root: Option<&Path>,
        table: Option<&StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        if let Some(table) = table {
            let copy = self.0.0.join("copies");
            std::fs::create_dir_all(&copy).expect("a folder for the copies");
            let path = copy.join(table.file_name());
            std::fs::write(&path, table.bytes()).expect("the copy");
            return (
                TableRoute::Retained(path.to_string_lossy().into_owned()),
                None,
            );
        }
        let path = data_root.map_or_else(|| PathBuf::from(stored), |root| root.join(stored));
        (TableRoute::Named(path.to_string_lossy().into_owned()), None)
    }
    fn is_file(&self, path: &str) -> std::io::Result<bool> {
        std::fs::metadata(path).map(|metadata| metadata.is_file())
    }
    fn engine_refusal(&self, _: &str, _: Option<u16>) -> Option<String> {
        None
    }
    fn named_file_matches(&self, _: &str, _: &StoredDataFile) -> Option<bool> {
        None
    }
    fn subcircuits_in(&self, path: &str) -> std::collections::BTreeSet<String> {
        super::included_subcircuits(path)
    }
    fn reads_named_files(&self) -> bool {
        true
    }
}

/// 1 V through 50 ohms into port 1 of a block with `params`, 50 ohms from
/// `out` to `back`, and `back` tied to ground by 1 kohm.
fn bench(params: &str, nets: &[&str]) -> Schematic {
    let mut schematic = Schematic::default();
    let mut id = 0;
    let mut place = |component: Component, nets: &[&str]| {
        let libraries = LibraryCatalog::default();
        let buffers: HashMap<String, Schematic> = HashMap::new();
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let terminals = terminal_positions_with_hierarchy(&component, Some(&hierarchy));
        assert_eq!(terminals.len(), nets.len(), "{}", component.name);
        let document = schematic.document_mut_for_test();
        for ((_, point), net) in terminals.into_iter().zip(nets) {
            id += 1;
            document
                .net_labels
                .push(NetLabel::new(1000 + id, point, *net));
        }
        document.components.push(component);
    };
    let at = |index: u64| Point::new(400 * index as i32, 0);
    let part = |index: u64, kind: ComponentType, name: &str, value: &str| {
        Component::new(index, kind, at(index)).with_name_value(name, value)
    };
    place(
        part(1, ComponentType::VoltageSource, "V1", "1"),
        &["in", "0"],
    );
    place(part(2, ComponentType::Resistor, "R1", "50"), &["in", "a"]);
    let mut block = Component::new(3, ComponentType::CellInstance, at(3))
        .with_library_cell(nport_library_binding());
    block.name = "S1".to_owned();
    block.params = params.to_owned();
    redrawn_pins::conform(&mut block).expect("settings the block takes");
    place(block, nets);
    place(
        part(4, ComponentType::Resistor, "R2", "50"),
        &["out", "back"],
    );
    place(part(5, ComponentType::Resistor, "R3", "1k"), &["back", "0"]);
    schematic
}

fn generated(
    schematic: &Schematic,
    folder: &Folder,
    models: Option<&ModelCatalog>,
) -> Result<String, Vec<GenerationError>> {
    let libraries = LibraryCatalog::default();
    let mut buffers = HashMap::new();
    buffers.insert("user/top/schematic".to_owned(), schematic.clone());
    let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
    let files = Files(folder);
    let mut data = NetlistSourceData::project(&files, Some(&folder.0), StimulusLibrary::empty());
    if let Some(models) = models {
        data = data.with_model_files(models);
    }
    let generated = generate_netlist_hierarchical(schematic, &[], &hierarchy, &data);
    if generated.errors.is_empty() {
        Ok(generated.netlist)
    } else {
        Err(generated.errors)
    }
}

/// The voltage from node `plus` to node `minus` at the bias.
fn bias(text: &str, plus: &str, minus: &str) -> f64 {
    let deck = Netlist::parse(text).unwrap_or_else(|error| panic!("{error}\n{text}"));
    let op = Engine::default()
        .run_dc_op(&deck)
        .unwrap_or_else(|error| panic!("{error}\n{text}"));
    let volts = |node: &str| match node {
        "0" => 0.0,
        _ => op
            .try_voltage_named(node)
            .unwrap_or_else(|| panic!("no node {node}\n{text}")),
    };
    volts(plus) - volts(minus)
}

/// The pad halves the 0.5 V a matched source gives, with its ports sharing
/// a return or with a return each.
#[test]
fn a_placed_block_halves_what_its_pad_passes() {
    let folder = Folder::new("nport-placed");
    folder.write("pad 6 dB.s2p", PAD);
    let shared = bench(r#"file="pad 6 dB.s2p""#, &["a", "out", "0"]);
    let mut grounded = shared.clone();
    // A shared return is the load's return too.
    for label in &mut grounded.document_mut_for_test().net_labels {
        if label.name == "back" {
            label.name = "0".to_owned();
        }
    }
    let volts = bias(
        &generated(&grounded, &folder, None).expect("a deck"),
        "out",
        "0",
    );
    assert!((volts - 0.25).abs() < 1e-9, "{volts}");

    let apart = bench(
        r#"file="pad 6 dB.s2p" returns="One per port""#,
        &["a", "0", "out", "back"],
    );
    let volts = bias(
        &generated(&apart, &folder, None).expect("a deck"),
        "out",
        "back",
    );
    assert!((volts - 0.25).abs() < 1e-9, "{volts}");
}

/// A file the project keeps a copy of is run from the copy, and one it links
/// from where it is; neither is next to the schematic.
#[test]
fn a_block_runs_the_projects_own_touchstone_file() {
    let folder = Folder::new("nport-kept");
    let schematic = bench(
        "file=pad.s2p returns=\"One per port\"",
        &["a", "0", "out", "back"],
    );
    let refused = generated(&schematic, &folder, None).expect_err("no such file");
    assert!(
        refused.iter().any(|reason| **reason
            == *"S1: No file 'pad.s2p' next to the schematic or among the project's model files."),
        "{refused:?}"
    );

    let (_, copy) = crate::model_import::import_project_source_bundle(
        "pad.s2p",
        Some("pad.s2p"),
        vec![("pad.s2p".to_owned(), PAD.as_bytes().to_vec())],
        None,
    )
    .expect("the file is kept");
    assert!(!copy.has_execution_source(), "it holds no cards");
    let mut models = ModelCatalog::default();
    models.add_library(copy);
    let text = generated(&schematic, &folder, Some(&models)).expect("a deck");
    let volts = bias(&text, "out", "back");
    assert!((volts - 0.25).abs() < 1e-9, "{volts}");
}

/// The words of the sheet are the engine's words on the model card, the
/// numbers are on the block's line, and the tolerance the sheet shows in
/// percent is the engine's share.
#[test]
fn a_blocks_settings_reach_the_engine() {
    let folder = Folder::new("nport-settings");
    folder.write("pad.s2p", PAD);
    let schematic = bench(
        "file=pad.s2p returns=\"One per port\" m=2 passivity=Enforce acmodel=\"Fitted model\" \
         fit_tolerance=0.5 ratorder=4 trise=25 noisemodel=Thermal isnoisy=false",
        &["a", "0", "out", "back"],
    );
    let text = generated(&schematic, &folder, None).expect("a deck");
    let deck = Netlist::parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"));
    let engine = Engine::default();
    engine
        .run_dc_op(&deck)
        .unwrap_or_else(|error| panic!("{error}\n{text}"));
    let line = text
        .lines()
        .find(|line| line.starts_with("YLIN S1 "))
        .unwrap_or_else(|| panic!("no block\n{text}"));
    for number in ["m=2", "relerr=0.005", "ratorder=4", "trise=25"] {
        assert!(line.contains(number), "{number}: {line}");
    }
    let card = text
        .lines()
        .find(|line| line.to_ascii_uppercase().starts_with(".MODEL S1_MODEL LIN"))
        .unwrap_or_else(|| panic!("no model card\n{text}"));
    for word in [
        "passivity=enforce",
        "acmodel=timedomain",
        "noisemodel=internal",
        "isnoisy=no",
    ] {
        assert!(card.contains(word), "{word}: {card}");
    }
}

/// A setting given as a variable or an expression, as a sweep writes the one
/// it sets, is worked out when the deck runs.
#[test]
fn a_blocks_settings_take_variables() {
    let folder = Folder::new("nport-variables");
    folder.write("pad.s2p", PAD);
    let schematic = bench(
        "file=pad.s2p returns=\"One per port\" m=copies fit_tolerance={share*2} scale=\"1+shift\"",
        &["a", "0", "out", "back"],
    );
    let text = generated(&schematic, &folder, None).expect("a deck");
    let (title, cards) = text.split_once('\n').expect("a title");
    let with =
        |copies: usize| format!("{title}\n.param copies={copies} share=0.25 shift=0\n{cards}");
    let one = bias(&with(1), "out", "back");
    assert!((one - 0.25).abs() < 1e-9, "{one}\n{text}");
    // Two pads in parallel load the source twice: the bias moves with the
    // variable.
    let two = bias(&with(2), "out", "back");
    assert!((two - one).abs() > 1e-3, "{two} after {one}\n{text}");
}
