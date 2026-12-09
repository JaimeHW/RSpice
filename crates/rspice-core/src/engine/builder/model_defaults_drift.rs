//! The parameter reference against the engine's own devices, both ways.
//!
//! Forward: for every device type and every parameter with a default, the
//! card with that parameter at its default builds the same device as the
//! bare card, and another value of it builds another device.
//!
//! Back: every name a device reads is in a table of its type. A device reads
//! a name when a card that gives it builds another device than the bare
//! card. The names tried are every identifier the device code and the
//! builder spell as a string, so a reader that learns a new name and no row
//! for it fails here.

use crate::config::SpiceDialect;
use crate::library::{DEVICE_MODEL_DEFAULTS, DeviceModelDefaults};

const DIALECTS: [SpiceDialect; 3] = [
    SpiceDialect::BestAvailable,
    SpiceDialect::Ngspice,
    SpiceDialect::Xyce,
];

/// A deck placing one device of `defaults`' type on model `m`, with `card`.
fn deck(defaults: &DeviceModelDefaults, card: &str) -> String {
    let element = match defaults.spice_type {
        "D" => "D1 a 0 m",
        "NPN" | "PNP" => "Q1 a b 0 m",
        "NMOS" | "PMOS" if defaults.level == Some(18) => "M1 a b 0 m",
        "NMOS" | "PMOS" => "M1 a b 0 0 m L=2u W=10u",
        "NJF" | "PJF" => "J1 a b 0 m",
        "NMF" | "PMF" | "NHFET" | "PHFET" => "Z1 a b 0 m",
        "VDMOS" => "M1 a b 0 m",
        "R" => "R1 a b 1k m",
        "C" => "C1 a b 1p m",
        "L" => "L1 a b 1u m",
        "SW" | "VSWITCH" | "SWITCH" => "S1 a 0 b 0 m",
        "CSW" | "ISWITCH" => "W1 a 0 VB m",
        other => panic!("no element places a {other} model"),
    };
    format!("defaults\nVA a 0 DC 1\nVB b 0 DC 0.5\nRB b 0 1k\n{element}\n{card}\n.end\n")
}

/// Every device the deck builds in `dialect`, as the engine holds it, or why
/// the engine refused the deck.
fn devices(deck: &str, dialect: SpiceDialect) -> Result<String, String> {
    let netlist = crate::Netlist::parse(deck).map_err(|error| error.to_string())?;
    // Away from the nominal temperature, so a temperature coefficient is
    // seen in the device it scales.
    let config = crate::SimulationConfig {
        temperature: 348.15,
        ..crate::SimulationConfig::default()
    }
    .with_spice_dialect(dialect);
    let circuit = crate::Engine::new(config)
        .build_circuit(&netlist)
        .map_err(|error| error.to_string())?;
    Ok(without_hash_maps(format!(
        "{}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
        circuit.num_nodes(),
        circuit.resistors,
        circuit.capacitors,
        circuit.inductors,
        circuit.diodes,
        circuit.bjts,
        circuit.mosfets,
        circuit.vdmoses,
        circuit.jfets,
        circuit.vswitches,
        circuit.iswitches,
        circuit.bsim3v3,
        circuit.bsim4v8,
        circuit.b3soi,
        circuit.b3soi_fd,
        circuit.b3soi_pd,
        circuit.generic_switches,
    )))
}

/// `text` without the hash maps a switch's control program holds its node
/// names in: they print in no fixed order, and the nodes they name are in
/// the device's bindings.
fn without_hash_maps(text: String) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find("_map: {") {
        let open = at + "_map: ".len();
        let close = open + rest[open..].find('}').expect("a map is closed");
        kept.push_str(&rest[..open]);
        rest = &rest[close + 1..];
    }
    kept.push_str(rest);
    kept
}

/// The dialects that run a card of `defaults`' type and level on its device.
fn dialects_of(defaults: &DeviceModelDefaults) -> impl Iterator<Item = SpiceDialect> + '_ {
    DIALECTS
        .into_iter()
        .filter(|dialect| defaults.read_in(*dialect))
}

/// What a card of `defaults`' type and level cannot run without: the
/// legacy BSIM levels refuse a card with no oxide thickness.
fn required(defaults: &DeviceModelDefaults) -> &'static [(&'static str, f64)] {
    match (defaults.spice_type, defaults.level) {
        ("NMOS" | "PMOS", Some(4 | 5)) => &[("TOX", 2e-8)],
        _ => &[],
    }
}

/// The card of `defaults`' type with `parameters`, and what it requires.
fn card_with<'a>(
    defaults: &DeviceModelDefaults,
    parameters: impl IntoIterator<Item = (&'a str, f64)>,
) -> String {
    let mut stated = parameters.into_iter().collect::<Vec<_>>();
    for (name, value) in required(defaults) {
        if !stated
            .iter()
            .any(|(given, _)| given.eq_ignore_ascii_case(name))
        {
            stated.push((name, *value));
        }
    }
    defaults.card_with("m", stated)
}

fn bare(defaults: &DeviceModelDefaults, dialect: SpiceDialect) -> String {
    let built = devices(&deck(defaults, &card_with(defaults, [])), dialect)
        .unwrap_or_else(|error| panic!("{} {dialect:?}: {error}", entry(defaults, dialect)));
    assert_eq!(
        Ok(&built),
        devices(&deck(defaults, &card_with(defaults, [])), dialect).as_ref(),
        "{}: a deck builds the same devices twice",
        entry(defaults, dialect)
    );
    built
}

/// What a table entry is called in a failure: its type, level and dialect.
fn entry(defaults: &DeviceModelDefaults, dialect: SpiceDialect) -> String {
    match defaults.level {
        Some(level) => format!("{} LEVEL={level} {dialect:?}", defaults.spice_type),
        None => format!("{} {dialect:?}", defaults.spice_type),
    }
}

#[test]
fn every_default_is_the_engines_own() {
    let mut drifted = Vec::new();
    for defaults in DEVICE_MODEL_DEFAULTS {
        for dialect in dialects_of(defaults) {
            let bare = bare(defaults, dialect);
            let built = |parameters: &[(&str, f64)]| {
                devices(
                    &deck(defaults, &card_with(defaults, parameters.iter().copied())),
                    dialect,
                )
            };
            // Every other level of the table builds the device its level does.
            for other in defaults.also_levels {
                let card = card_with(defaults, []);
                let card = match defaults.level {
                    Some(level) => {
                        card.replacen(&format!("LEVEL={level}"), &format!("LEVEL={other}"), 1)
                    }
                    None => card.replacen(" (", &format!(" ( LEVEL={other}"), 1),
                };
                if devices(&deck(defaults, &card), dialect).as_ref() != Ok(&bare) {
                    drifted.push(format!(
                        "{}: LEVEL={other} builds another device",
                        entry(defaults, dialect)
                    ));
                }
            }
            // Every other name of the type is one the engine builds.
            for alias in defaults.type_aliases {
                let card = card_with(defaults, []).replacen(
                    &format!(" {} (", defaults.spice_type),
                    &format!(" {alias} ("),
                    1,
                );
                if let Err(error) = devices(&deck(defaults, &card), dialect) {
                    drifted.push(format!(
                        "{}: a {alias} card is refused: {error}",
                        entry(defaults, dialect)
                    ));
                }
            }
            let mut stated = Vec::new();
            for parameter in defaults.parameters {
                let Some(default) = parameter.default else {
                    continue;
                };
                stated.push((parameter.name, default));
                if built(&[(parameter.name, default)]).as_ref() != Ok(&bare) {
                    drifted.push(format!(
                        "{} {}={default}",
                        entry(defaults, dialect),
                        parameter.name
                    ));
                }
                // A parameter the comparison cannot see would pass whatever
                // its default: another value of it must build another device.
                // A selector moves by a whole step either way, a length
                // stays short of the channel it is cut from.
                let moved = [
                    if default == 0.0 {
                        if parameter.unit == "m" { 1e-7 } else { 0.25 }
                    } else {
                        default * 1.5
                    },
                    default + 1.0,
                    default - 1.0,
                ];
                if moved
                    .iter()
                    .all(|value| built(&[(parameter.name, *value)]).as_ref() == Ok(&bare))
                {
                    drifted.push(format!(
                        "{} {}: no value of it changes the device the comparison sees",
                        entry(defaults, dialect),
                        parameter.name
                    ));
                }
            }
            if built(&stated).as_ref() != Ok(&bare) {
                drifted.push(format!("{}: the whole card", entry(defaults, dialect)));
            }
        }
    }
    assert!(
        drifted.is_empty(),
        "these defaults build a different device than the bare card:\n{}",
        drifted.join("\n")
    );
}

/// Every identifier the device code and the builder spell as a string, in
/// capitals: the names a device could read off a card.
fn spelled_names() -> Vec<String> {
    fn visit(path: &std::path::Path, names: &mut std::collections::BTreeSet<String>) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).expect("a source directory") {
                visit(&entry.expect("a source entry").path(), names);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let source = std::fs::read_to_string(path).expect("a source file");
            for literal in source.split('"').skip(1).step_by(2) {
                let identifier = !literal.is_empty()
                    && literal.len() <= 16
                    && literal.starts_with(|ch: char| ch.is_ascii_alphabetic())
                    && literal
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
                if identifier {
                    names.insert(literal.to_ascii_uppercase());
                }
            }
        }
    }
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut names = std::collections::BTreeSet::new();
    for source in [
        manifest.join("../rspice-core-devices/src/device"),
        manifest.join("src/engine/builder"),
        manifest.join("src/engine/builder.rs"),
    ] {
        visit(&source, &mut names);
    }
    names.into_iter().collect()
}

/// What says which model a card is, rather than a value of it.
fn selects_the_model(name: &str) -> bool {
    ["LEVEL", "VERSION"]
        .iter()
        .any(|selector| selector.eq_ignore_ascii_case(name))
}

/// The names in `candidates` a card of `defaults`' type reads in `dialect`:
/// each changes the device the bare card builds at some value. Names are
/// tried together and halved where the device changes, so the names it
/// does not read cost one build per group.
fn names_read(
    defaults: &DeviceModelDefaults,
    dialect: SpiceDialect,
    bare: &str,
    candidates: &[&str],
) -> Vec<String> {
    let mut read = Vec::new();
    for value in [0.37, 2.0, 1e-8] {
        let mut pending = candidates
            .chunks(64)
            .map(<[&str]>::to_vec)
            .collect::<Vec<_>>();
        while let Some(group) = pending.pop() {
            if group.iter().all(|name| read.contains(&(*name).to_owned())) {
                continue;
            }
            let card = card_with(defaults, group.iter().map(|name| (*name, value)));
            match devices(&deck(defaults, &card), dialect) {
                Ok(built) if built == bare => {}
                // A name refused alone is one the device does not take.
                Err(_) if group.len() == 1 => {}
                _ if group.len() == 1 => read.push(group[0].to_owned()),
                _ => {
                    let (left, right) = group.split_at(group.len() / 2);
                    pending.push(left.to_vec());
                    pending.push(right.to_vec());
                }
            }
        }
    }
    read.sort();
    read.dedup();
    read
}

/// The types one device serves: it reads every one's names at each.
const SHARED_DEVICES: &[&[&str]] = &[
    &["NPN", "PNP"],
    &["NMOS", "PMOS", "VDMOS"],
    &["NJF", "PJF", "NMF", "PMF", "NHFET", "PHFET"],
    &["SW", "VSWITCH", "SWITCH"],
    &["CSW", "ISWITCH"],
];

/// Whether a table `dialect` reads has a row for `name` under a type the
/// device of `defaults`' type also serves. One device often serves several
/// types and levels and reads all their names at each; a name lives in the
/// table of the type and level it serves.
fn in_a_table(defaults: &DeviceModelDefaults, dialect: SpiceDialect, name: &str) -> bool {
    let shared = SHARED_DEVICES
        .iter()
        .find(|types| types.contains(&defaults.spice_type))
        .copied()
        .unwrap_or(std::slice::from_ref(&defaults.spice_type));
    DEVICE_MODEL_DEFAULTS.iter().any(|table| {
        shared.iter().any(|spice_type| table.reads_type(spice_type))
            && table.read_in(dialect)
            && table.parameter(name).is_some()
    })
}

#[test]
fn every_name_a_device_reads_is_in_its_table() {
    let spelled = spelled_names();
    let missing = std::thread::scope(|scope| {
        let runs = DEVICE_MODEL_DEFAULTS
            .iter()
            .flat_map(|defaults| dialects_of(defaults).map(move |dialect| (defaults, dialect)))
            .map(|(defaults, dialect)| {
                let spelled = &spelled;
                scope.spawn(move || {
                    let candidates = spelled
                        .iter()
                        .map(String::as_str)
                        .filter(|name| {
                            !selects_the_model(name) && !in_a_table(defaults, dialect, name)
                        })
                        .collect::<Vec<_>>();
                    let bare = bare(defaults, dialect);
                    names_read(defaults, dialect, &bare, &candidates)
                        .into_iter()
                        .map(|name| format!("{}: {name}", entry(defaults, dialect)))
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        runs.into_iter()
            .flat_map(|run| run.join().expect("a probe run"))
            .collect::<Vec<_>>()
    });
    assert!(
        missing.is_empty(),
        "these names change a device but have no row in its table:\n{}",
        missing.join("\n")
    );
}
