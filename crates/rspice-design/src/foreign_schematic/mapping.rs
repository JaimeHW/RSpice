//! What each LTspice and QSPICE symbol becomes in RSpice.
//!
//! A symbol RSpice draws natively maps to a component type, with the RSpice
//! terminal each of its pins lands on, in instance-line order. Every other
//! symbol keeps its own drawing and pins and becomes a cell instance whose
//! card is written with the symbol's own device letter.

use rspice_core_base::spice_number::scale_in_place_of_point;

use crate::schematic::component_type::ComponentType;

use super::{ForeignPin, ForeignPoint, ForeignSymbolDefinition, ForeignTool};

/// A symbol RSpice has its own component for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NativeMapping {
    pub kind: NativeKind,
    /// The RSpice terminal each source pin lands on, in instance-line order.
    /// A terminal the source symbol does not have is tied to the terminal
    /// the source simulator ties it to (`tie`).
    pub terminals: &'static [&'static str],
    pub tie: Option<(&'static str, &'static str)>,
}

/// Which component type a native symbol becomes. Sources and switches are
/// decided by their value, not by the symbol alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeKind {
    Fixed(ComponentType),
    VoltageSource,
    CurrentSource,
}

const TWO: &[&str] = &["+", "-"];
const DIODE: &[&str] = &["A", "K"];
const BJT: &[&str] = &["C", "B", "E"];
const BJT4: &[&str] = &["C", "B", "E", "S"];
const MOS3: &[&str] = &["D", "G", "S"];
const MOS4: &[&str] = &["D", "G", "S", "B"];
const CONTROLLED: &[&str] = &["O+", "O-", "C+", "C-"];
const SWITCH: &[&str] = &["1", "2", "c+", "c-"];
const LINE: &[&str] = &["a+", "a-", "b+", "b-"];

const fn fixed(kind: ComponentType, terminals: &'static [&'static str]) -> NativeMapping {
    NativeMapping {
        kind: NativeKind::Fixed(kind),
        terminals,
        tie: None,
    }
}

/// LTspice's built-in symbols that RSpice draws natively, by file name.
pub(super) fn ltspice_native(base_name: &str) -> Option<NativeMapping> {
    use ComponentType as T;
    let name = base_name.to_ascii_lowercase();
    Some(match name.as_str() {
        "res" | "res2" | "europeanresistor" => fixed(T::Resistor, TWO),
        "cap" | "polcap" | "europeancap" | "europeanpolcap" => fixed(T::Capacitor, TWO),
        "ind" | "ind2" => fixed(T::Inductor, TWO),
        "diode" | "zener" | "schottky" | "led" | "varactor" | "tvsdiode" => fixed(T::Diode, DIODE),
        "npn" | "npn2" | "npn3" => fixed(T::NpnBjt, BJT),
        "pnp" | "pnp2" | "pnp3" => fixed(T::PnpBjt, BJT),
        "npn4" => fixed(T::NpnBjt4, BJT4),
        "pnp4" => fixed(T::PnpBjt4, BJT4),
        // LTspice's three-pin MOSFET ties its body to its source.
        "nmos" => NativeMapping {
            kind: NativeKind::Fixed(T::Nmos),
            terminals: MOS3,
            tie: Some(("B", "S")),
        },
        "pmos" => NativeMapping {
            kind: NativeKind::Fixed(T::Pmos),
            terminals: MOS3,
            tie: Some(("B", "S")),
        },
        "nmos4" => fixed(T::Nmos, MOS4),
        "pmos4" => fixed(T::Pmos, MOS4),
        "njf" => fixed(T::Njfet, MOS3),
        "pjf" => fixed(T::Pjfet, MOS3),
        "mesfet" => fixed(T::Nmesfet, MOS3),
        "e" | "e2" => fixed(T::Vcvs, CONTROLLED),
        "g" | "g2" => fixed(T::Vccs, CONTROLLED),
        "bv" | "bi" | "bi2" => fixed(T::BehavioralSource, TWO),
        "sw" => fixed(T::VSwitch, SWITCH),
        "tline" => fixed(T::TransmissionLine, LINE),
        "voltage" | "battery" | "cell" => NativeMapping {
            kind: NativeKind::VoltageSource,
            terminals: TWO,
            tie: None,
        },
        "current" | "load" | "load2" => NativeMapping {
            kind: NativeKind::CurrentSource,
            terminals: TWO,
            tie: None,
        },
        _ => return None,
    })
}

/// QSPICE's built-in device letters that RSpice draws natively.
pub(super) fn qspice_native(device_type: &str, pin_count: usize) -> Option<NativeMapping> {
    use ComponentType as T;
    Some(match (device_type, pin_count) {
        ("R", 2) => fixed(T::Resistor, TWO),
        ("C", 2) => fixed(T::Capacitor, TWO),
        ("L", 2) => fixed(T::Inductor, TWO),
        ("D", 2) => fixed(T::Diode, DIODE),
        ("QN", 3) => fixed(T::NpnBjt, BJT),
        ("QP", 3) => fixed(T::PnpBjt, BJT),
        ("QN", 4) => fixed(T::NpnBjt4, BJT4),
        ("QP", 4) => fixed(T::PnpBjt4, BJT4),
        ("MN", 4) => fixed(T::Nmos, MOS4),
        ("MP", 4) => fixed(T::Pmos, MOS4),
        ("MN", 3) => NativeMapping {
            kind: NativeKind::Fixed(T::Nmos),
            terminals: MOS3,
            tie: Some(("B", "S")),
        },
        ("MP", 3) => NativeMapping {
            kind: NativeKind::Fixed(T::Pmos),
            terminals: MOS3,
            tie: Some(("B", "S")),
        },
        ("JN", 3) => fixed(T::Njfet, MOS3),
        ("JP", 3) => fixed(T::Pjfet, MOS3),
        ("E", 4) => fixed(T::Vcvs, CONTROLLED),
        ("G", 4) => fixed(T::Vccs, CONTROLLED),
        ("B", 2) => fixed(T::BehavioralSource, TWO),
        ("S", 4) => fixed(T::VSwitch, SWITCH),
        ("V", 2) => NativeMapping {
            kind: NativeKind::VoltageSource,
            terminals: TWO,
            tie: None,
        },
        ("I", 2) => NativeMapping {
            kind: NativeKind::CurrentSource,
            terminals: TWO,
            tie: None,
        },
        _ => return None,
    })
}

/// Why a QSPICE device whose symbol type is `device_type` (`¥`, `Ã`, `Ø`, …)
/// and whose stated type is `kind` (`D-FLOP`, `RROPAMP`, empty when it
/// states none) is left out, or `None` when RSpice imports its kind.
pub(super) fn qspice_refusal(device_type: &str, kind: &str) -> Option<String> {
    let letter = device_type.chars().next()?;
    // QSPICE's drawings write the Φ of a phase detector's type as Ø.
    let kind = kind.trim().to_uppercase().replace("Ø-DET", "Φ-DET");
    let what = match letter {
        'Ø' => {
            return Some(
                "is a QSPICE C++/Verilog DLL block; RSpice runs behavioral blocks written in Verilog-A, so rewrite it as a Verilog-A module and place that instead"
                    .to_owned(),
            );
        }
        'Ã' if kind == "RROPAMP" => "rail-to-rail op-amp",
        'Ã' => "Gm amplifier",
        '¥' => match kind.as_str() {
            "D-FLOP" => "D flip-flop",
            "JK-FLOP" => "JK flip-flop",
            "SR-FLOP" => "SR flip-flop",
            "T-FLOP" => "toggle flip-flop",
            "PS-FLOP" => "switching-regulator flip-flop",
            "CLOCKSYNC" => "clock synchronizer",
            "MONOSTABLE" => "monostable",
            "ULATOR" => "AM/FM modulator",
            "Φ-DET" => "phase/frequency detector",
            oscillator if oscillator.contains("OSC") || oscillator == "VCO" => "oscillator",
            _ => "digital device",
        },
        '€' => "digital block",
        'Ö' | '£' | '×' | '¢' | 'Æ' => "device",
        _ => return None,
    };
    let device = if kind.is_empty() {
        format!("{letter}-device")
    } else {
        format!("{letter}-device {kind}")
    };
    Some(format!(
        "is a QSPICE behavioral {what} ({device}), which has no RSpice equivalent"
    ))
}

/// The parts LTspice's power and discrete library draws that RSpice will
/// carry as its own parts; until then they come across as the symbol LTspice
/// draws, with their model read in place.
pub(super) const LTSPICE_AWAITING_NATIVE_PARTS: &[&str] = &[
    "scr", "triac", "diac", "xtal", "nigbt", "pigbt", "neonbulb", "triode", "tetrode", "pentode",
];

/// LTspice's own pins for its primitive symbols, as its symbol library draws
/// them, so a schematic imports on a machine without LTspice installed.
pub(super) fn ltspice_builtin_definition(base_name: &str) -> Option<ForeignSymbolDefinition> {
    let name = base_name.to_ascii_lowercase();
    let (prefix, pins): (&str, &[(&str, i32, i32)]) = match name.as_str() {
        "res" | "ind" | "ind2" => (
            if name == "res" { "R" } else { "L" },
            &[("A", 16, 16), ("B", 16, 96)],
        ),
        "res2" | "cap" | "polcap" => (
            if name == "res2" { "R" } else { "C" },
            &[("A", 16, 0), ("B", 16, 64)],
        ),
        "diode" | "zener" | "schottky" | "led" | "varactor" | "tvsdiode" => {
            ("D", &[("+", 16, 0), ("-", 16, 64)])
        }
        "voltage" | "h" | "bv" => (
            match name.as_str() {
                "voltage" => "V",
                "h" => "H",
                _ => "B",
            },
            &[("+", 0, 16), ("-", 0, 96)],
        ),
        "current" | "f" | "bi" | "csw" | "load2" => (
            match name.as_str() {
                "current" | "load2" => "I",
                "f" => "F",
                "csw" => "W",
                _ => "B",
            },
            &[("+", 0, 0), ("-", 0, 80)],
        ),
        "bi2" => ("B", &[("+", 0, 80), ("-", 0, 0)]),
        "load" => ("I", &[("A", 16, 0), ("B", 16, 64)]),
        "npn" | "pnp" | "npn2" | "pnp2" | "npn3" | "pnp3" => (
            if name.starts_with('n') { "QN" } else { "QP" },
            &[("C", 64, 0), ("B", 0, 48), ("E", 64, 96)],
        ),
        "npn4" | "pnp4" => (
            if name.starts_with('n') { "QN" } else { "QP" },
            &[("C", 64, 0), ("B", 0, 48), ("E", 64, 96), ("S", 64, 48)],
        ),
        "nmos" | "pmos" | "mesfet" => (
            match name.as_str() {
                "nmos" => "MN",
                "pmos" => "MP",
                _ => "Z",
            },
            &[("D", 48, 0), ("G", 0, 80), ("S", 48, 96)],
        ),
        "nmos4" | "pmos4" => (
            if name.starts_with('n') { "MN" } else { "MP" },
            &[("D", 48, 0), ("G", 0, 80), ("S", 48, 96), ("B", 48, 48)],
        ),
        "njf" | "pjf" => (
            if name.starts_with('n') { "JN" } else { "JP" },
            &[("D", 48, 0), ("G", 0, 64), ("S", 48, 96)],
        ),
        "e" => (
            "E",
            &[("+", 0, 16), ("-", 0, 96), ("P", -48, 32), ("N", -48, 80)],
        ),
        "e2" => (
            "E",
            &[("+", 0, 16), ("-", 0, 96), ("P", -48, 80), ("N", -48, 32)],
        ),
        "g" => (
            "G",
            &[
                ("+", 0, 96),
                ("-", 0, 16),
                ("NC+", -48, 32),
                ("NC-", -48, 80),
            ],
        ),
        "g2" => (
            "G",
            &[
                ("+", 0, 96),
                ("-", 0, 16),
                ("NC+", -48, 80),
                ("NC-", -48, 32),
            ],
        ),
        "sw" => (
            "S",
            &[
                ("A", 0, 16),
                ("B", 0, 96),
                ("NC+", -48, 80),
                ("NC-", -48, 32),
            ],
        ),
        "tline" | "ltline" => (
            if name == "tline" { "T" } else { "O" },
            &[
                ("I1", -48, -16),
                ("R1", -48, 16),
                ("I2", 48, -16),
                ("R2", 48, 16),
            ],
        ),
        _ => return None,
    };
    Some(ForeignSymbolDefinition {
        texts: Vec::new(),
        symbol_type: "CELL".to_owned(),
        pins: pins
            .iter()
            .enumerate()
            .map(|(index, (pin, x, y))| ForeignPin {
                name: (*pin).to_owned(),
                spice_order: index + 1,
                position: ForeignPoint::new(*x, *y),
                default_net: None,
                own_net: None,
                name_hidden: false,
                name_offset: None,
                name_at: None,
                name_upward: false,
                ..ForeignPin::default()
            })
            .collect(),
        shapes: Vec::new(),
        attributes: vec![super::ForeignAttribute {
            name: "Prefix".to_owned(),
            value: prefix.to_owned(),
        }],
        windows: Vec::new(),
    })
}

/// Which native mapping a symbol takes, if any.
pub(super) fn native_mapping(
    tool: ForeignTool,
    base_name: &str,
    definition: Option<&ForeignSymbolDefinition>,
) -> Option<NativeMapping> {
    let mapping = match tool {
        ForeignTool::Ltspice => ltspice_native(base_name)?,
        // A KiCad part's device is decided from its simulation fields and
        // stated in QSPICE's device letters.
        ForeignTool::Qspice | ForeignTool::Kicad => {
            let definition = definition?;
            qspice_native(definition.symbol_type.trim(), definition.pins.len())?
        }
    };
    // A symbol whose pins disagree with the mapping's is a different part
    // under a familiar name; it keeps its own drawing.
    match definition {
        Some(definition) if definition.pins.len() != mapping.terminals.len() => None,
        _ => Some(mapping),
    }
}

/// The source simulator's spelling of a number, in RSpice's: the micro sign
/// is `u`.
pub(super) fn spice_text(text: &str) -> String {
    text.trim().replace(['\u{B5}', '\u{3BC}'], "u")
}

/// The numbers of `text` that RSpice reads otherwise than the program they
/// were typed for, written as every program reads them.
///
/// LTspice, QSPICE and ngspice ignore the letters after a scale letter and
/// read `M` as milli in either case, so `10MHz` is 10 milli and is written
/// `10M`; `x` is no scale there, so `10x` is written `10`. LTspice and QSPICE
/// also read a scale letter in the place of the point, `letter_is_point`:
/// `4k7` is written `4.7k`. A name that looks like such a number is left
/// alone where one can stand: in quotes, in a `V()` or `I()`, and before a
/// parenthesis (`2N2222(VAF)`).
pub(super) fn plain_numbers(text: &str, letter_is_point: bool) -> String {
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '\\' | ':' | '#');
    let mut plain = String::with_capacity(text.len() + 1);
    let mut rest = text;
    let mut previous = ' ';
    let mut quoted = false;
    while let Some(character) = rest.chars().next() {
        let mut taken = character.len_utf8();
        if character == '"' {
            quoted = !quoted;
        } else if !quoted && in_name(character) && !in_name(previous) {
            let (number, tail) = rest.split_at(number_length(rest));
            let tail = &tail[..tail.find(|c| !in_name(c)).unwrap_or(tail.len())];
            taken = number.len() + tail.len();
            if rest[taken..].starts_with('(') {
                if matches!(
                    rest[..taken].to_ascii_lowercase().as_str(),
                    "v" | "i" | "ib" | "ic" | "ie" | "id" | "ig" | "is" | "ix"
                ) {
                    taken = rest.find(')').unwrap_or(rest.len());
                }
            } else if let Some(written) = plain_number(number, tail, letter_is_point) {
                plain.push_str(&written);
                previous = '0';
                rest = &rest[taken..];
                continue;
            }
        }
        plain.push_str(&rest[..taken]);
        previous = rest[..taken].chars().next_back().unwrap_or(character);
        rest = &rest[taken..];
    }
    plain
}

/// How many bytes of `text` are the digits of a number, with its point and
/// its exponent, before any letter of a scale or a unit.
pub(super) fn number_length(text: &str) -> usize {
    let digits = |from: usize| text[from..].bytes().take_while(u8::is_ascii_digit).count();
    let whole = digits(0);
    let mut end = whole;
    if text[end..].starts_with('.') {
        let decimals = digits(end + 1);
        if whole + decimals == 0 {
            return 0;
        }
        end += 1 + decimals;
    }
    if end > 0 && text[end..].starts_with(['e', 'E']) {
        let sign = usize::from(text[end + 1..].starts_with(['+', '-']));
        let exponent = digits(end + 1 + sign);
        if exponent > 0 {
            end += 1 + sign + exponent;
        }
    }
    end
}

/// The number whose digits are `number` and whose letters are `tail`, written
/// as every program reads it; `None` when it already is, or is no number.
fn plain_number(number: &str, tail: &str, letter_is_point: bool) -> Option<String> {
    let all_letters = |text: &str| text.chars().all(|c| c.is_ascii_alphabetic());
    if letter_is_point
        && let Some((letter, decimals)) = scale_in_place_of_point(number, tail)
        && all_letters(&tail[letter.len() + decimals.len()..])
    {
        let scale = if letter.eq_ignore_ascii_case("r") {
            ""
        } else {
            letter
        };
        return Some(format!("{number}.{decimals}{scale}"));
    }
    if number.is_empty() || !all_letters(tail) {
        return None;
    }
    if tail.eq_ignore_ascii_case("x") {
        return Some(number.to_owned());
    }
    tail.get(..3)
        .is_some_and(|word| word.eq_ignore_ascii_case("mhz"))
        .then(|| format!("{number}{}", &tail[..1]))
}

/// How much of a `.meas` line says which measurement it is: the card's word,
/// the analysis it measures, when it says one, and the measurement's name.
pub(super) fn measurement_name_end(line: &str) -> usize {
    let word_end = |from: usize| {
        let space = |c: char| c.is_whitespace();
        let start = from + line[from..].find(|c| !space(c)).unwrap_or(0);
        start + line[start..].find(space).unwrap_or(line.len() - start)
    };
    let card = word_end(0);
    let second = word_end(card);
    match line[card..second].trim().to_ascii_lowercase().as_str() {
        "ac" | "dc" | "op" | "tran" | "tf" | "noise" | "sp" => word_end(second),
        _ => second,
    }
}

/// How an independent source's value text reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceValue {
    pub kind: ComponentType,
    /// The waveform or DC value, as the card writes it.
    pub value: String,
    /// `ac`, `acphase`, and the series/parallel parasitics RSpice names.
    pub params: Vec<(String, String)>,
    /// Words RSpice has no field for, kept on the instance.
    pub extra: Vec<String>,
}

/// Reads an LTspice or QSPICE source value: an optional `DC`, a value or a
/// waveform, an optional `AC magnitude [phase]`, and `Rser=`/`Cpar=`/`Rpar=`
/// parasitics.
pub(super) fn source_value(voltage: bool, text: &str) -> SourceValue {
    use ComponentType as T;
    let text = spice_text(text);
    let tokens = spice_tokens(&text);
    let mut kind = if voltage {
        T::VoltageSource
    } else {
        T::CurrentSource
    };
    let mut value = String::new();
    let mut params = Vec::new();
    let mut extra = Vec::new();
    let mut arguments = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        let upper = token.to_ascii_uppercase();
        let keyword = upper.split('(').next().unwrap_or_default();
        if upper == "DC" {
            index += 1;
            // A DC level written after a waveform stays beside it on the
            // card, where the source simulator read it.
            if !matches!(kind, T::VoltageSource | T::CurrentSource)
                && let Some(level) = tokens
                    .get(index)
                    .filter(|word| is_number_word(word) && !word.eq_ignore_ascii_case("AC"))
            {
                extra.extend([token.clone(), level.clone()]);
                index += 1;
            }
            continue;
        }
        if upper == "AC" {
            let magnitude = tokens.get(index + 1).filter(|word| is_number_word(word));
            let phase = magnitude
                .and(tokens.get(index + 2))
                .filter(|word| is_number_word(word));
            params.push((
                "ac".to_owned(),
                magnitude.cloned().unwrap_or_else(|| "1".to_owned()),
            ));
            if let Some(phase) = phase {
                params.push(("acphase".to_owned(), phase.clone()));
            }
            index += 1 + usize::from(magnitude.is_some()) + usize::from(phase.is_some());
            continue;
        }
        let waveform = match keyword {
            "PULSE" => Some(if voltage {
                T::VoltageSourcePulse
            } else {
                T::CurrentSourcePulse
            }),
            "SINE" | "SIN" => Some(if voltage {
                T::VoltageSourceSin
            } else {
                T::CurrentSourceSin
            }),
            "PWL" => Some(if voltage {
                T::VoltageSourcePwl
            } else {
                T::CurrentSourcePwl
            }),
            "EXP" => Some(if voltage {
                T::VoltageSourceExp
            } else {
                T::CurrentSourceExp
            }),
            "SFFM" => Some(if voltage {
                T::VoltageSourceSffm
            } else {
                T::CurrentSourceSffm
            }),
            _ => None,
        };
        if let Some(waveform) = waveform.filter(|_| value.is_empty()) {
            kind = waveform;
            index += 1;
            // LTspice's `SINE` is SPICE's `SIN`.
            let name = if keyword == "SINE" {
                "SIN"
            } else {
                &token[..keyword.len()]
            };
            if token.contains('(') {
                let written = &token[keyword.len()..];
                value = format!("{name}{written}");
                arguments = written
                    .trim()
                    .strip_prefix('(')
                    .and_then(|inner| inner.strip_suffix(')'))
                    .map(spice_tokens)
                    .unwrap_or_default();
                continue;
            }
            // QSPICE and LTspice also write a waveform's arguments as bare
            // words after its name: `PWL 0 0 .5m 48`.
            arguments = tokens[index..]
                .iter()
                .take_while(|word| {
                    let upper = word.to_ascii_uppercase();
                    is_number_word(word) && upper != "AC" && upper != "DC"
                })
                .cloned()
                .collect::<Vec<_>>();
            index += arguments.len();
            value = format!("{name}({})", arguments.join(" "));
            continue;
        }
        if let Some((key, parameter)) = token.split_once('=') {
            let name = match key.to_ascii_lowercase().as_str() {
                "rser" => Some("rs"),
                "rpar" => Some("rp"),
                "cpar" => Some("cpar"),
                _ => None,
            };
            match name {
                Some(name) => params.push((name.to_owned(), parameter.to_owned())),
                None => extra.push(token.clone()),
            }
            index += 1;
            continue;
        }
        if value.is_empty() && is_number_word(token) {
            value = token.clone();
        } else {
            extra.push(token.clone());
        }
        index += 1;
    }
    // LTspice's `load` flag on a DC, pulse or PWL current is RSpice's
    // constant-current load, whose knee is LTspice's.
    if !voltage && let Some(load) = electronic_load_value(kind, &value, &arguments, &params, &extra)
    {
        return load;
    }
    // The engine reads LTspice's `load` as a current source's last word, and
    // the netlister writes an AC field after the value, so a load's AC stays
    // with the words ahead of its flag.
    if !voltage
        && let Some(flag) = extra
            .iter()
            .position(|word| word.eq_ignore_ascii_case("load"))
    {
        let flag = extra.remove(flag);
        let field = |params: &mut Vec<(String, String)>, name: &str| {
            let at = params.iter().position(|(key, _)| key == name)?;
            Some(params.remove(at).1)
        };
        if let Some(magnitude) = field(&mut params, "ac") {
            extra.extend(["AC".to_owned(), magnitude]);
            extra.extend(field(&mut params, "acphase"));
        }
        extra.push(flag);
    }
    if extra.is_empty()
        && let Some((first, named)) = named_waveform(kind, &arguments)
    {
        value = first;
        params = named.into_iter().chain(params).collect();
    }
    SourceValue {
        kind,
        value,
        params,
        extra,
    }
}

/// A current source carrying LTspice's `load` flag as an electronic load in
/// constant current, when everything it says has a field there: a DC level,
/// a pulse that gives at least its width, or a plain PWL list, with an AC
/// excitation and parallel parasitics. `None` for anything else, which stays
/// a current source with the flag on its card.
fn electronic_load_value(
    kind: ComponentType,
    value: &str,
    arguments: &[String],
    params: &[(String, String)],
    extra: &[String],
) -> Option<SourceValue> {
    use crate::schematic::electronic_load::{FUNCTION, LoadFunction, PWL_DATA};
    use ComponentType as T;
    let [flag] = extra else {
        return None;
    };
    if !flag.eq_ignore_ascii_case("load")
        || params
            .iter()
            .any(|(key, _)| !matches!(key.as_str(), "ac" | "acphase" | "rp" | "cpar"))
    {
        return None;
    }
    let plain = arguments
        .iter()
        .all(|argument| !argument.contains(',') && is_number_word(argument));
    let function = |function: LoadFunction| (FUNCTION.to_owned(), function.token().to_owned());
    let mut fields = match kind {
        T::CurrentSource if is_number_word(value) => vec![("cc".to_owned(), value.to_owned())],
        T::CurrentSourcePulse if plain && (6..=8).contains(&arguments.len()) => {
            std::iter::once(function(LoadFunction::Pulse))
                .chain(
                    ["i1", "i2", "td", "tr", "tf", "pw", "per", "np"]
                        .into_iter()
                        .zip(arguments)
                        .map(|(name, argument)| (name.to_owned(), argument.clone())),
                )
                .collect()
        }
        T::CurrentSourcePwl
            if plain && arguments.len() >= 2 && arguments.len().is_multiple_of(2) =>
        {
            vec![
                function(LoadFunction::Pwl),
                (PWL_DATA.to_owned(), format!("\"{}\"", arguments.join(" "))),
            ]
        }
        _ => return None,
    };
    fields.extend(params.iter().cloned());
    Some(SourceValue {
        kind: T::ElectronicLoad,
        value: String::new(),
        params: fields,
        extra: Vec::new(),
    })
}

/// A positional `PULSE` or `SIN` as the named fields RSpice's own sources
/// keep: the first argument as the value, the rest by name. Only a list
/// that gives every argument the named form writes is read, so the card
/// written from the fields is the source's own: `PULSE` with seven or eight
/// arguments, `SIN` with three to six (the delay, damping and phase written
/// for absent ones are 0, SPICE's own defaults). A `PWL` keeps its time and
/// value pairs as its value, the list its card writes between `PWL(` and
/// `)`. Any other list, and one written with commas, stays as written.
fn named_waveform(
    kind: ComponentType,
    arguments: &[String],
) -> Option<(String, Vec<(String, String)>)> {
    use ComponentType as T;
    let count = arguments.len();
    let plain = arguments
        .iter()
        .all(|argument| !argument.contains(',') && is_number_word(argument));
    if matches!(kind, T::VoltageSourcePwl | T::CurrentSourcePwl) {
        return (plain && count >= 2 && count.is_multiple_of(2))
            .then(|| (arguments.join(" "), Vec::new()));
    }
    let names: &[&str] = match kind {
        T::VoltageSourcePulse if (7..=8).contains(&count) => {
            &["v1", "v2", "td", "tr", "tf", "pw", "per", "np"]
        }
        T::CurrentSourcePulse if (7..=8).contains(&count) => {
            &["i1", "i2", "td", "tr", "tf", "pw", "per", "np"]
        }
        T::VoltageSourceSin if (3..=6).contains(&count) => {
            &["vo", "va", "freq", "td", "theta", "phase"]
        }
        T::CurrentSourceSin if (3..=6).contains(&count) => {
            &["io", "ia", "freq", "td", "theta", "phase"]
        }
        _ => return None,
    };
    if !plain {
        return None;
    }
    let (first, rest) = arguments.split_first()?;
    let named = names[1..]
        .iter()
        .zip(rest)
        .map(|(name, argument)| ((*name).to_owned(), argument.clone()))
        .collect();
    Some((first.clone(), named))
}

/// A value word: a number, a braced expression, or a parameter name.
fn is_number_word(word: &str) -> bool {
    !word.contains('=') && !word.contains('(')
        || word.starts_with('{')
        || word.starts_with('(') && word.ends_with(')')
}

/// Splits SPICE text at spaces outside parentheses, braces and quotes, so a
/// waveform such as `PULSE(0 5 0 1n)` stays one token.
pub(super) fn spice_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut depth = 0_i32;
    let mut quoted = false;
    for character in text.chars() {
        match character {
            '"' => quoted = !quoted,
            '(' | '{' if !quoted => depth += 1,
            ')' | '}' if !quoted => depth -= 1,
            _ => {}
        }
        if character.is_whitespace() && depth <= 0 && !quoted {
            // `PULSE (0 5)` and `Rser = 1` are written apart; keep them whole.
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        if (character == '(' && depth == 1 || character == '=')
            && current.is_empty()
            && let Some(previous) = tokens.pop()
        {
            current = previous;
        }
        current.push(character);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    // Rejoin `key =value` and `key= value` written with spaces.
    let mut joined: Vec<String> = Vec::new();
    for token in tokens {
        match joined.last_mut() {
            Some(last) if last.ends_with('=') => last.push_str(&token),
            _ => joined.push(token),
        }
    }
    joined
}
