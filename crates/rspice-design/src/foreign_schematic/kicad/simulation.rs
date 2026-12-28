//! What a placed KiCad symbol simulates as.
//!
//! KiCad keeps a part's model in its `Sim.*` fields: the device
//! (`Sim.Device`), its model type (`Sim.Type`), parameters (`Sim.Params`),
//! a model or subcircuit a library file defines (`Sim.Library`,
//! `Sim.Name`) and which model pin each symbol pin is (`Sim.Pins`). A part
//! with no device is inferred from its reference and value as KiCad infers
//! one. The importer reads devices in QSPICE's letters, so the outcome is a
//! device letter, the part's value as a SPICE card writes it, and its pins
//! in the device's terminal order.

use crate::foreign_schematic::mapping::number_length;
use crate::foreign_schematic::{ForeignAttribute, ForeignPin, ForeignSymbol};

/// What the importer needs beyond the part itself.
#[derive(Debug, Default)]
pub(super) struct Simulated {
    /// The library file the part's model is read from, beside the drawing.
    pub library: Option<String>,
    /// Why the part does not simulate as KiCad simulates it.
    pub notice: Option<String>,
}

/// One device's model pins in the importer's terminal order, each with
/// the names KiCad gives it.
type Terminals = &'static [&'static [&'static str]];

const TWO: Terminals = &[&["+", "1"], &["-", "2"]];
const DIODE: Terminals = &[&["A", "+"], &["K", "-"]];
const BJT: Terminals = &[&["C"], &["B"], &["E"], &["S"]];
const FET: Terminals = &[&["D"], &["G"], &["S"], &["B"]];
const CONTROLLED: Terminals = &[&["+"], &["-"], &["C+"], &["C-"]];

/// Decides what `symbol` simulates as from its fields, and states it as
/// the importer reads a part: the device letter on its definition, its
/// pins in that device's order, and `Value`, `Prefix` and `SpiceModel` as
/// its card writes them.
pub(super) fn simulate(symbol: &mut ForeignSymbol) -> Simulated {
    let field = |name: &str| {
        symbol
            .attributes
            .iter()
            .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
            .map(|attribute| attribute.value.trim().to_owned())
            .unwrap_or_default()
    };
    let reference = field("InstName");
    let device = field("Sim.Device").to_ascii_uppercase();
    let kind = field("Sim.Type").to_ascii_uppercase();
    let params = parameters(&field("Sim.Params"));
    let library = Some(field("Sim.Library")).filter(|file| !file.is_empty());
    let model = Some(field("Sim.Name")).filter(|name| !name.is_empty());
    let pin_map = field("Sim.Pins");
    // A part drawn before KiCad 7 states its model in `Spice_` fields, which
    // hold the text of its card. With no `Spice_Model` that text is the
    // Value.
    let card_text = field("Spice_Model");
    let states_a_card = device.is_empty()
        && library.is_none()
        && model.is_none()
        && !(card_text.is_empty() && field("Spice_Primitive").is_empty());
    let value = if states_a_card && !card_text.is_empty() {
        card_text
    } else {
        field("Value")
    };
    let Some(definition) = symbol.embedded.as_mut() else {
        return Simulated::default();
    };
    let pin_count = definition.pins.len();
    let prefix = reference
        .chars()
        .next()
        .map(|letter| letter.to_ascii_uppercase())
        .unwrap_or('X');
    // KiCad's own inference: no device stated reads the reference and value.
    let device = if device.is_empty() && library.is_none() && model.is_none() {
        match prefix {
            'R' | 'C' | 'L' | 'V' | 'I' if pin_count == 2 && !value.is_empty() => {
                prefix.to_string()
            }
            _ => String::new(),
        }
    } else if device.is_empty() {
        "SUBCKT".to_owned()
    } else {
        device
    };
    let mut simulated = Simulated {
        library: library.clone(),
        notice: None,
    };
    let param = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| spice_number(value))
    };
    // The model a device reads: the one its library names, else a card of
    // KiCad's built-in model under the part's own name.
    let model_card = |spice_type: &str, level: Option<&str>| -> (String, Option<String>) {
        if let Some(model) = &model {
            return (model.clone(), None);
        }
        let name = format!("{reference}_model");
        let mut words = level
            .map(|level| vec![format!("level={level}")])
            .unwrap_or_default();
        words.extend(
            params
                .iter()
                .map(|(key, value)| format!("{key}={}", spice_number(value))),
        );
        let card = format!(".model {name} {spice_type}({})", words.join(" "));
        (name, Some(card))
    };
    let (letter, terminals, card_value, card): (&str, Terminals, String, Option<String>) =
        match device.as_str() {
            "R" | "C" | "L" | "V" | "I" if states_a_card => {
                (device_letter(&device), TWO, value.clone(), None)
            }
            "R" | "C" | "L" if kind.is_empty() => {
                let key = device.to_ascii_lowercase();
                let written = param(&key).unwrap_or_else(|| inferred_value(&value));
                (device_letter(&device), TWO, written, None)
            }
            "V" | "I" => match source_text(&kind, &param, &value) {
                Ok(text) => (device_letter(&device), TWO, text, None),
                Err(reason) => {
                    simulated.notice = Some(format!(
                        "{reference}: KiCad's {} source {reason}; it imports as a DC source.",
                        kind.to_ascii_lowercase()
                    ));
                    (
                        device_letter(&device),
                        TWO,
                        param("dc").unwrap_or_else(|| "0".to_owned()),
                        None,
                    )
                }
            },
            "D" => {
                let (name, card) = model_card("D", None);
                ("D", DIODE, name, card)
            }
            "NPN" | "PNP" => {
                let level = match kind.as_str() {
                    "VBIC" => Some("4"),
                    "HICUML2" => Some("8"),
                    _ => None,
                };
                let (name, card) = model_card(&device, level);
                let letter = if device == "NPN" { "QN" } else { "QP" };
                (letter, BJT, name, card)
            }
            "NMOS" | "PMOS" => {
                let level = mos_level(&kind);
                let (name, card) = model_card(&device, level);
                let letter = if device == "NMOS" { "MN" } else { "MP" };
                (letter, FET, name, card)
            }
            "NJFET" | "PJFET" => {
                let level = (kind == "PARKERSKELLERN").then_some("2");
                let spice_type = if device == "NJFET" { "NJF" } else { "PJF" };
                let (name, card) = model_card(spice_type, level);
                let letter = if device == "NJFET" { "JN" } else { "JP" };
                (letter, FET, name, card)
            }
            "E" | "G" => (
                device_letter(&device),
                CONTROLLED,
                param("gain").unwrap_or_else(|| "1".to_owned()),
                None,
            ),
            "SUBCKT" if model.is_some() => {
                let name = model.clone().unwrap_or_default();
                order_pins(&mut definition.pins, &pin_map, None);
                set(&mut symbol.attributes, "Prefix", "X");
                set(&mut symbol.attributes, "SpiceModel", &name);
                let instance = params
                    .iter()
                    .map(|(key, value)| format!("{key}={}", spice_number(value)))
                    .collect::<Vec<_>>()
                    .join(" ");
                set(&mut symbol.attributes, "Value", &instance);
                return simulated;
            }
            "" => {
                simulated.notice = Some(format!(
                    "{reference} states no simulation model, so it imports as a cell with no model."
                ));
                set(&mut symbol.attributes, "Value", "");
                return simulated;
            }
            other => {
                let shown = if kind.is_empty() {
                    other.to_owned()
                } else {
                    format!("{other} {kind}")
                };
                simulated.notice = Some(format!(
                    "{reference}: KiCad's {shown} model has no RSpice counterpart, so it imports as a cell with no model."
                ));
                set(&mut symbol.attributes, "Value", "");
                return simulated;
            }
        };
    definition.symbol_type = letter.to_owned();
    order_pins(&mut definition.pins, &pin_map, Some(terminals));
    set(&mut symbol.attributes, "Value", &card_value);
    if let Some(card) = card {
        set(&mut symbol.attributes, "library file", &format!("|{card}"));
    }
    simulated
}

/// QSPICE's letter for a two-terminal or controlled device KiCad names by
/// its SPICE letter.
fn device_letter(device: &str) -> &'static str {
    match device {
        "R" => "R",
        "C" => "C",
        "L" => "L",
        "V" => "V",
        "I" => "I",
        "E" => "E",
        _ => "G",
    }
}

fn mos_level(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "MOS2" => "2",
        "MOS3" => "3",
        "BSIM1" => "4",
        "BSIM2" => "5",
        "MOS6" => "6",
        "BSIM3" => "8",
        "MOS9" => "9",
        "B4SOI" => "10",
        "BSIM4" => "14",
        "VDMOS" => return None,
        _ => return None,
    })
}

/// Sets an attribute, adding it when the part has none of that name.
fn set(attributes: &mut Vec<ForeignAttribute>, name: &str, value: &str) {
    match attributes
        .iter_mut()
        .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
    {
        Some(attribute) => value.clone_into(&mut attribute.value),
        None => attributes.push(ForeignAttribute {
            name: name.to_owned(),
            value: value.to_owned(),
        }),
    }
}

/// Numbers a part's pins in its device's terminal order: each symbol pin
/// is the model pin `Sim.Pins` names (`1=C 2=B 3=E`), else the model pin
/// at its place in number order, as KiCad maps a part that states none.
/// With no terminal list (a subcircuit) the pins take `Sim.Pins`' order.
pub(super) fn order_pins(pins: &mut [ForeignPin], pin_map: &str, terminals: Option<Terminals>) {
    let map = pin_map
        .split_whitespace()
        .filter_map(|pair| pair.split_once('='))
        .collect::<Vec<_>>();
    let mut by_number = (0..pins.len()).collect::<Vec<_>>();
    by_number.sort_by_key(|&index| pins[index].spice_order);
    let place = |index: usize| -> usize {
        let number = pins[index].number.as_str();
        let stated = map
            .iter()
            .position(|(pin, _)| pin.eq_ignore_ascii_case(number));
        match (terminals, stated) {
            (Some(terminals), Some(stated)) => {
                let model = map[stated].1;
                terminals
                    .iter()
                    .position(|names| names.iter().any(|name| name.eq_ignore_ascii_case(model)))
                    .unwrap_or(usize::MAX / 2 + stated)
            }
            (None, Some(stated)) => stated,
            (_, None) => usize::MAX / 2 + by_number.iter().position(|&i| i == index).unwrap_or(0),
        }
    };
    let mut order = (0..pins.len()).collect::<Vec<_>>();
    order.sort_by_key(|&index| place(index));
    for (spice_order, index) in order.into_iter().enumerate() {
        pins[index].spice_order = spice_order + 1;
    }
}

/// `Sim.Params` as name and value pairs: `dc=0 ampl=1 f=1k`, a value
/// quoted when it holds spaces.
pub(super) fn parameters(text: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut rest = text.trim();
    while let Some((key, after)) = rest.split_once('=') {
        let key = key.trim();
        let after = after.trim_start();
        let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
            match quoted.split_once('"') {
                Some((value, next)) => (value, next),
                None => (quoted, ""),
            }
        } else {
            after.split_once(char::is_whitespace).unwrap_or((after, ""))
        };
        if !key.is_empty() && !key.contains(char::is_whitespace) {
            pairs.push((key.to_owned(), value.trim().to_owned()));
        }
        rest = next.trim_start();
    }
    pairs
}

/// A number of a model parameter, which KiCad writes in the SI notation, as
/// every SPICE reads it; anything else stays as written.
pub(super) fn spice_number(text: &str) -> String {
    let text = text.trim().replace(['\u{B5}', '\u{3BC}'], "u");
    si_number(&text, "fpnumkKGT").unwrap_or(text)
}

/// A passive's value inferred from its Value field as KiCad infers it: a
/// number (`1UF`, `4k7`, `2.2 kΩ`), written as every SPICE reads it; anything
/// else is an expression.
pub(super) fn inferred_value(value: &str) -> String {
    let text = value
        .trim()
        .replace(' ', "")
        .replace(['\u{B5}', '\u{3BC}'], "u");
    let text = if text.contains('.') {
        text.replace(',', "")
    } else {
        text.replace(',', ".")
    };
    si_number(&text, "fFpPnNuUmkKgGtT").unwrap_or_else(|| braced(value))
}

/// A number in KiCad's notation: a multiplier, one of `multipliers` or `M`,
/// which is mega, and a unit after it. Digits after the multiplier, or after
/// an `R` where one would stand, are the decimals (`4k7`, `4R7`). Written
/// with no unit, and with `Meg` for `M`, so that every SPICE reads one number
/// from it.
fn si_number(text: &str, multipliers: &str) -> Option<String> {
    let sign = usize::from(text.starts_with(['+', '-']));
    let digits = number_length(&text[sign..]);
    if digits == 0 {
        return None;
    }
    let (number, rest) = text.split_at(sign + digits);
    let decimals_follow = |rest: &str| rest[1..].starts_with(|c: char| c.is_ascii_digit());
    let (multiplier, rest) = if rest
        .get(..3)
        .is_some_and(|word| word.eq_ignore_ascii_case("meg"))
    {
        ("Meg", &rest[3..])
    } else {
        match rest.chars().next() {
            Some('M') => ("Meg", &rest[1..]),
            Some('K') => ("k", &rest[1..]),
            Some(letter) if multipliers.contains(letter) => rest.split_at(1),
            Some('R' | 'r') if decimals_follow(rest) => ("", &rest[1..]),
            _ => ("", rest),
        }
    };
    let decimals_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let (decimals, unit) = rest.split_at(decimals_end);
    let is_unit = unit.is_empty()
        || ["ohm", "hz", "f", "h", "r", "v", "a", "s", "m"]
            .iter()
            .any(|known| unit.eq_ignore_ascii_case(known))
        || matches!(unit, "\u{3A9}" | "\u{2126}");
    is_unit.then(|| {
        if decimals.is_empty() || number.contains(['.', 'e', 'E']) {
            format!("{number}{multiplier}")
        } else {
            format!("{number}.{decimals}{multiplier}")
        }
    })
}

/// Whether a source's Value field starts with a SPICE waveform, as an older
/// KiCad schematic states one (`SINE(0 1.5 1k)`).
fn names_a_waveform(value: &str) -> bool {
    let word = value
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(
        word.as_str(),
        "SIN" | "SINE" | "PULSE" | "EXP" | "PWL" | "SFFM"
    )
}

fn braced(value: &str) -> String {
    let value = value.trim();
    if value.starts_with('{') {
        value.to_owned()
    } else {
        format!("{{{value}}}")
    }
}

/// An independent source's value as a SPICE card writes it, from KiCad's
/// model type and parameters, or the Value field of a source that states
/// none. `Err` says why a type has no RSpice counterpart.
fn source_text(
    kind: &str,
    param: &dyn Fn(&str) -> Option<String>,
    value: &str,
) -> Result<String, String> {
    let positional = |names: &[&str]| {
        let given = names
            .iter()
            .rposition(|name| param(name).is_some())
            .map_or(0, |last| last + 1);
        names[..given]
            .iter()
            .map(|name| param(name).unwrap_or_else(|| "0".to_owned()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut text = match kind {
        "" | "DC" => param("dc").unwrap_or_else(|| {
            let value = value.trim();
            let value = value
                .strip_prefix("DC ")
                .or_else(|| value.strip_prefix("dc "))
                .unwrap_or(value);
            if value.is_empty() || value.contains('=') {
                "0".to_owned()
            } else if names_a_waveform(value) {
                // KiCad writes a Value it cannot read as a level after
                // `DC`, where ngspice reads the waveform it names.
                format!("DC {value}")
            } else {
                inferred_value(value)
            }
        }),
        "SIN" => format!(
            "SIN({})",
            positional(&["dc", "ampl", "f", "td", "theta", "phase"])
        ),
        "PULSE" => format!(
            "PULSE({})",
            positional(&["y1", "y2", "td", "tr", "tf", "tw", "per", "np"])
        ),
        "EXP" => format!(
            "EXP({})",
            positional(&["y1", "y2", "td1", "tau1", "td2", "tau2"])
        ),
        "PWL" => format!("PWL({})", param("pwl").unwrap_or_default()),
        _ => return Err("has no RSpice counterpart".to_owned()),
    };
    if let Some(ac) = param("ac") {
        text.push_str(&format!(" AC {ac}"));
        if let Some(phase) = param("ph") {
            text.push_str(&format!(" {phase}"));
        }
    }
    Ok(text)
}
