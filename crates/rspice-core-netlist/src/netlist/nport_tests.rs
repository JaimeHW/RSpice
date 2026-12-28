//! The N-port's three netlist forms, its refusals, and the include-chain
//! rule for every file a card names.

use super::*;
use std::path::PathBuf;

/// A fresh folder for one test's files.
fn fixture(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("rspice-nport-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create the fixture folder");
    root
}

const TWO_PORT: &str = "# Hz S RI R 50\n1e6 0 0 1 0 1 0 0 0\n";

fn nports(netlist: &Netlist) -> Vec<&Element> {
    netlist
        .elements
        .iter()
        .filter(|element| matches!(element.kind, ElementKind::NPort { .. }))
        .collect()
}

fn nport_file(netlist: &Netlist, element: &Element) -> String {
    let ElementKind::NPort {
        model,
        string_params,
        ..
    } = &element.kind
    else {
        panic!("{} is not an N-port", element.name);
    };
    if let Some((_, file)) = string_params.iter().find(|(name, _)| name == "file") {
        return file.clone();
    }
    let model = model.as_deref().expect("a model card names the file");
    let card = netlist
        .models
        .iter()
        .find(|card| card.name.eq_ignore_ascii_case(model))
        .expect("the model card is read");
    card.string_params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("tstonefile") || name == "file")
        .map(|(_, file)| file.clone())
        .expect("the card names its file")
}

fn same_file(found: &str, expected: &Path) {
    let found = std::fs::canonicalize(found).expect("the resolved file exists");
    assert_eq!(found, std::fs::canonicalize(expected).unwrap());
}

#[test]
fn the_three_forms_read_as_one_element() {
    let root = fixture("forms");
    std::fs::write(root.join("amp.s2p"), TWO_PORT).unwrap();
    let decks = [
        (
            "hspice.cir",
            "hspice form\nS1 in out 0 amp m=2 relerr=0.005\n.model amp S TSTONEFILE=amp.s2p\n.end\n",
            "S1",
            NPortTerminals::GroundOrShared,
            3,
        ),
        (
            "xyce.cir",
            "xyce form\nYLIN YLIN1 in 0 out 0 amp_mod INTERPOLATION=1\n.MODEL amp_mod LIN TSTONEFILE=amp.s2p\n.end\n",
            "YLIN!YLIN1",
            NPortTerminals::Pairs,
            4,
        ),
        (
            "spectre.scs",
            "simulator lang=spectre\ns1 (in 0 out 0) nport file=\"amp.s2p\" interp=spline\n",
            "YLIN!s1",
            NPortTerminals::Pairs,
            4,
        ),
    ];
    for (file, text, name, terminals, node_count) in decks {
        let path = root.join(file);
        std::fs::write(&path, text).unwrap();
        let netlist = Netlist::parse_file(&path).unwrap_or_else(|error| panic!("{file}: {error}"));
        let found = nports(&netlist);
        assert_eq!(found.len(), 1, "{file}");
        let element = found[0];
        assert!(
            element.name.eq_ignore_ascii_case(name),
            "{file}: {}",
            element.name
        );
        assert_eq!(element.nodes.len(), node_count, "{file}");
        let ElementKind::NPort {
            terminals: read, ..
        } = &element.kind
        else {
            unreachable!()
        };
        assert_eq!(*read, terminals, "{file}");
        same_file(&nport_file(&netlist, element), &root.join("amp.s2p"));
    }
}

#[test]
fn a_ylin_file_keeps_its_case_when_the_instance_is_folded() {
    for file in ["Filter-a.s2p", "\"My Filter.s2p\""] {
        let deck = Netlist::parse(&format!(
            "filter\nYLIN pad in 0 Out 0 file = {file}\n.end\n"
        ))
        .unwrap();
        let device = nports(&deck)[0];
        assert_eq!(device.name, "YLIN!PAD");
        assert_eq!(device.nodes, ["IN", "0", "OUT", "0"]);
        assert_eq!(nport_file(&deck, device), file.trim_matches('"'));
    }
}

/// The words a card's settings take are read bare or in quotes, on the card
/// as on the element's line.
#[test]
fn a_model_card_takes_its_words_bare_or_quoted() {
    let root = fixture("words");
    std::fs::write(root.join("amp.s2p"), TWO_PORT).unwrap();
    let path = root.join("words.cir");
    std::fs::write(
        &path,
        "words\nYLIN Y1 a 0 b 0 amp\n\
         .model amp LIN TSTONEFILE=amp.s2p passivity=enforce noisemodel=\"internal\"\n\
         + isnoisy=no ratorder=4\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&path).expect("the card reads");
    let card = &netlist.models[0];
    let word = |name: &str| {
        card.string_params
            .iter()
            .find(|(held, _)| held.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.to_ascii_lowercase())
    };
    assert_eq!(word("passivity").as_deref(), Some("enforce"));
    assert_eq!(word("noisemodel").as_deref(), Some("internal"));
    assert_eq!(word("isnoisy").as_deref(), Some("no"));
    assert!(
        card.params
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("ratorder") && *value == 4.0)
    );
}

#[test]
fn an_s_line_on_a_switch_model_stays_a_switch() {
    let netlist =
        Netlist::parse("switch\nS1 a 0 c 0 sw\n.model sw SW vt=1\nV1 c 0 2\nR1 a 0 1k\n.end\n")
            .expect("a switch deck parses");
    assert!(nports(&netlist).is_empty());
    assert!(
        netlist
            .elements
            .iter()
            .any(|element| matches!(element.kind, ElementKind::VSwitch { .. }))
    );
}

#[test]
fn refusals_are_sentences() {
    let root = fixture("refusals");
    std::fs::write(root.join("amp.s2p"), TWO_PORT).unwrap();
    for (text, expected) in [
        (
            "S1 a b 0 amp fmax=10g\n.model amp S TSTONEFILE=amp.s2p\n",
            "belongs to Spectre's convolution method",
        ),
        (
            "S1 a b 0 amp bogus=1\n.model amp S TSTONEFILE=amp.s2p\n",
            "'bogus' is not an N-port parameter",
        ),
        (
            "S1 a b 0 amp\n.model amp S TSTONEFILE=amp.s2p Zo=75\n",
            "HSPICE S-element setting",
        ),
        (
            "YLIN Y1 a 0 b amp\n.model amp LIN TSTONEFILE=amp.s2p\n",
            "node count is even",
        ),
        (
            "YLIN Y1 a 0 b 0 amp INTERPOLATION=2\n.model amp LIN TSTONEFILE=amp.s2p\n",
            "INTERPOLATION=2 is not supported",
        ),
        (
            "S1 a b 0 amp\n.model amp S TSTONEFILE=missing.s2p\n",
            "missing.s2p",
        ),
    ] {
        let path = root.join("deck.cir");
        std::fs::write(&path, format!("refusal\n{text}.end\n")).unwrap();
        let error = Netlist::parse_file(&path).expect_err(text).to_string();
        assert!(error.contains(expected), "{text}\n{error}");
    }
}

#[test]
fn a_library_in_a_subfolder_finds_its_files_beside_it() {
    let root = fixture("library");
    let lib = root.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("amp.s2p"), TWO_PORT).unwrap();
    std::fs::write(lib.join("wave.txt"), "0 0\n1n 1\n").unwrap();
    std::fs::write(lib.join("table.txt"), "0 0\n").unwrap();
    std::fs::write(
        lib.join("parts.lib"),
        ".model amp S TSTONEFILE=amp.s2p\n.model src filesource file=\"table.txt\"\nVPWL w 0 PWL file=wave.txt\n",
    )
    .unwrap();
    let deck = root.join("top.cir");
    std::fs::write(
        &deck,
        "library\n.include lib/parts.lib\nS1 a b 0 amp\nRW w 0 1k\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).expect("the library's files are found beside it");
    let element = nports(&netlist)[0];
    same_file(&nport_file(&netlist, element), &lib.join("amp.s2p"));
    let table = netlist
        .models
        .iter()
        .find(|card| card.name.eq_ignore_ascii_case("src"))
        .and_then(|card| {
            card.string_params
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("file"))
        })
        .map(|(_, file)| file.clone())
        .expect("the code model names its file");
    same_file(&table, &lib.join("table.txt"));
    let pwl = netlist
        .elements
        .iter()
        .find_map(|element| match &element.kind {
            ElementKind::VoltageSource(SourceSpec::PwlFile { path, .. }) => Some(path.clone()),
            ElementKind::VoltageSource(SourceSpec::DcTransient { transient, .. }) => {
                match transient.as_ref() {
                    SourceSpec::PwlFile { path, .. } => Some(path.clone()),
                    _ => None,
                }
            }
            _ => None,
        })
        .expect("the PWL source names its file");
    same_file(&pwl, &lib.join("wave.txt"));
}

#[test]
fn files_beside_the_top_level_deck_are_still_found() {
    let root = fixture("top-level");
    let lib = root.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(root.join("amp.s2p"), TWO_PORT).unwrap();
    std::fs::write(lib.join("parts.lib"), ".model amp S TSTONEFILE=amp.s2p\n").unwrap();
    let deck = root.join("top.cir");
    std::fs::write(
        &deck,
        "top level\n.include lib/parts.lib\nS1 a b 0 amp\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).expect("the deck's own folder is searched next");
    same_file(
        &nport_file(&netlist, nports(&netlist)[0]),
        &root.join("amp.s2p"),
    );
}
