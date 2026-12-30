//! A part's text as its file writes it, and its parameters read from that
//! text beside the engine's reference: what the card sets, what it leaves at
//! the engine's default, and what the device does not read.

use rspice_core::library::{DeviceModelDefaults, ModelParameterDefault, card_defaults};

pub(crate) use rspice_app_state::workbench::app_state::parts_index::{card_number, part_text};

/// A SPICE number with its scale letter and any unit after it: `4n`, `1meg`,
/// `2.2kOhm`. `None` for text that is not one number.
pub(crate) fn read_number(text: &str) -> Option<f64> {
    let text = text.trim();
    let end =
        text.char_indices()
            .take_while(|(at, c)| {
                c.is_ascii_digit()
                    || *c == '.'
                    || ((*c == '-' || *c == '+')
                        && (*at == 0 || matches!(text.as_bytes()[at - 1], b'e' | b'E')))
                    || ((*c == 'e' || *c == 'E')
                        && text[at + 1..].chars().next().is_some_and(|next| {
                            next.is_ascii_digit() || next == '-' || next == '+'
                        }))
            })
            .map(|(at, c)| at + c.len_utf8())
            .last()?;
    let mantissa = text[..end].parse::<f64>().ok()?;
    let rest = text[end..].to_ascii_lowercase();
    let scale = [
        ("meg", 1e6),
        ("mil", 25.4e-6),
        ("t", 1e12),
        ("g", 1e9),
        ("k", 1e3),
        ("m", 1e-3),
        ("u", 1e-6),
        ("n", 1e-9),
        ("p", 1e-12),
        ("f", 1e-15),
    ]
    .into_iter()
    .find(|(letter, _)| rest.starts_with(letter))
    .map_or((1.0, 0), |(letter, scale)| (scale, letter.len()));
    rest[scale.1..]
        .chars()
        .all(char::is_alphabetic)
        .then_some(mantissa * scale.0)
}

/// One `NAME=value` the card writes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Written {
    pub name: String,
    pub text: String,
    /// The value, when the text is one number.
    pub value: Option<f64>,
    /// The line of the part's text it stands on, from zero.
    pub line: usize,
    pub columns: std::ops::Range<usize>,
}

/// Something the card's text says that cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextProblem {
    pub line: usize,
    pub columns: std::ops::Range<usize>,
    pub message: String,
}

/// What a part's text says: its type and level for a card, every value it
/// writes, and what cannot be read.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReadCard {
    pub spice_type: Option<String>,
    pub level: Option<u32>,
    pub written: Vec<Written>,
    pub problems: Vec<TextProblem>,
}

/// Read `text`, a `.model` card or a `.subckt` block's `PARAMS:`, as the
/// table shows it. A subcircuit's parameters are on its first line and the
/// `+` lines that continue it.
pub(crate) fn read_card(text: &str, subcircuit: bool) -> ReadCard {
    let mut card = ReadCard::default();
    let lines = text.lines().collect::<Vec<_>>();
    let header = rspice_core::library::card_lines(&lines, 0);
    for (line, source) in lines.into_iter().enumerate() {
        let code = if source.trim_start().starts_with('*') {
            ""
        } else {
            source.split(';').next().unwrap_or_default()
        };
        let code = if subcircuit && !header.contains(&line) {
            ""
        } else if line == 0 && !subcircuit {
            // `.model NAME TYPE(`: the type is the third word.
            let mut words = code.split_whitespace();
            let _ = words.next();
            let _ = words.next();
            if let Some(kind) = words.next() {
                let kind = kind.split('(').next().unwrap_or_default();
                if !kind.is_empty() && !kind.contains('=') {
                    card.spice_type = Some(kind.to_owned());
                }
            }
            code
        } else {
            code
        };
        let bytes = code.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let Some(equals) = code[at..].find('=').map(|found| at + found) else {
                break;
            };
            let name_end = code[..equals].trim_end().len();
            let name_start = code[..name_end]
                .rfind(|c: char| c.is_whitespace() || c == '(' || c == '+' || c == ',')
                .map_or(0, |found| found + 1);
            let value_start =
                equals + 1 + (code[equals + 1..].len() - code[equals + 1..].trim_start().len());
            // An expression runs to its closing brace or quote, spaces and all.
            let closing = match code[value_start..].chars().next() {
                Some('{') => Some('}'),
                Some('\x27') => Some('\x27'),
                _ => None,
            };
            let value_end = match closing {
                Some(close) => code[value_start + 1..]
                    .find(close)
                    .map_or(code.len(), |found| value_start + 1 + found + 1),
                None => code[value_start..]
                    .find(|c: char| c.is_whitespace() || c == ')' || c == ',')
                    .map_or(code.len(), |found| value_start + found),
            };
            let name = code[name_start..name_end].to_owned();
            let value_text = code[value_start..value_end].to_owned();
            at = value_end.max(equals + 1);
            if name.is_empty() || name.eq_ignore_ascii_case("params:") {
                continue;
            }
            // A brace or a quote opens an expression, and a word names a
            // parameter the file sets with `.param`; both are read at run time.
            let expression = value_text.starts_with(['{', '\''])
                || value_text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
            let value = if expression {
                None
            } else {
                read_number(&value_text)
            };
            if value.is_none() && !expression {
                card.problems.push(TextProblem {
                    line,
                    columns: value_start..value_end.max(value_start + 1),
                    message: if value_text.is_empty() {
                        format!("{name} has no value after its equals sign.")
                    } else {
                        format!("{name} = {value_text} is not a number.")
                    },
                });
            }
            if name.eq_ignore_ascii_case("level") {
                card.level = value.map(|level| level as u32);
                continue;
            }
            card.written.push(Written {
                name,
                text: value_text,
                value,
                line,
                columns: name_start..value_end,
            });
        }
    }
    card
}

/// What a parameter governs, which groups the table's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Governs {
    Dc,
    Threshold,
    Mobility,
    Subthreshold,
    Resistance,
    Charge,
    Junctions,
    GateCurrent,
    Breakdown,
    Temperature,
    Noise,
    Process,
    Subcircuit,
    Unread,
}

impl Governs {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Dc => "DC",
            Self::Threshold => "Threshold",
            Self::Mobility => "Mobility and saturation",
            Self::Subthreshold => "Subthreshold",
            Self::Resistance => "Resistances",
            Self::Charge => "Capacitance and charge",
            Self::Junctions => "Junctions",
            Self::GateCurrent => "Gate current",
            Self::Breakdown => "Breakdown",
            Self::Temperature => "Temperature",
            Self::Noise => "Noise",
            Self::Process => "Process and geometry",
            Self::Subcircuit => "Subcircuit parameters",
            Self::Unread => "Not read by this device",
        }
    }

    /// Read off the parameter's meaning and unit.
    pub(crate) fn of(parameter: &ModelParameterDefault, mos: bool) -> Self {
        let meaning = parameter.description.to_ascii_lowercase();
        let unit = parameter.unit;
        let has = |words: &[&str]| words.iter().any(|word| meaning.contains(word));
        if has(&["noise"]) {
            Self::Noise
        } else if has(&["temperature", "bandgap"]) || unit.contains("/K") || unit == "°C" {
            Self::Temperature
        } else if has(&["breakdown"]) {
            Self::Breakdown
        } else if mos && has(&["junction", "bulk", "diode", "sidewall"]) {
            Self::Junctions
        } else if has(&["capacitance", "charge", "transit", "overlap", "depletion"])
            || unit.starts_with('F')
            || unit == "s"
        {
            Self::Charge
        } else if mos
            && has(&[
                "threshold",
                "body",
                "short-channel",
                "narrow",
                "dibl",
                "drain-induced",
            ])
        {
            Self::Threshold
        } else if mos && has(&["mobility", "velocity", "saturation"]) {
            Self::Mobility
        } else if mos && has(&["subthreshold", "swing"]) {
            Self::Subthreshold
        } else if mos && has(&["gate"]) && has(&["tunnel", "leakage", "current"]) {
            Self::GateCurrent
        } else if has(&["resistance"]) || unit.contains('Ω') {
            Self::Resistance
        } else if has(&[
            "length",
            "width",
            "area",
            "perimeter",
            "oxide",
            "thickness",
            "doping",
            "selector",
            "version",
            "flag",
            "factor of a part",
            "bin",
        ]) {
            Self::Process
        } else {
            Self::Dc
        }
    }
}

/// One row of the parameter table.
#[derive(Debug, Clone)]
pub(crate) struct ParameterRow {
    pub name: String,
    /// What the card writes, as the table shows it.
    pub value: Option<String>,
    /// The value the engine takes when the card leaves it out.
    pub default: Option<String>,
    pub unit: String,
    pub meaning: String,
    pub governs: Governs,
    /// Where the card writes it.
    pub written: Option<Written>,
    /// The device does not read the name the card writes.
    pub unread: bool,
    /// The card's text for it cannot be read.
    pub problem: Option<String>,
}

/// The engine's reference for a card of `spice_type` at `level`.
pub(crate) fn reference(
    spice_type: &str,
    level: Option<u32>,
) -> Option<&'static DeviceModelDefaults> {
    card_defaults(spice_type, level)
}

/// The table's rows for `card`: every parameter the device reads, the ones
/// the card sets first in each group, and the names the card writes that
/// the device does not read under their own group, last.
pub(crate) fn parameter_rows(card: &ReadCard, subcircuit: bool) -> Vec<ParameterRow> {
    let problem_at = |written: &Written| {
        card.problems
            .iter()
            .find(|problem| {
                problem.line == written.line
                    && written.columns.end >= problem.columns.end
                    && written.columns.start <= problem.columns.start
            })
            .map(|problem| problem.message.clone())
    };
    if subcircuit {
        return card
            .written
            .iter()
            .map(|written| ParameterRow {
                name: written.name.clone(),
                value: Some(shown_value(written)),
                default: None,
                unit: String::new(),
                meaning: String::new(),
                governs: Governs::Subcircuit,
                written: Some(written.clone()),
                unread: false,
                problem: problem_at(written),
            })
            .collect();
    }
    if let Some(part) = (card.spice_type.as_deref()).and_then(|kind| {
        (crate::state::functional_parts().iter())
            .find(|part| part.subcircuit.eq_ignore_ascii_case(kind))
    }) {
        return part_rows(card, part, problem_at);
    }
    let reference = card
        .spice_type
        .as_deref()
        .and_then(|kind| reference(kind, card.level));
    let mos = card
        .spice_type
        .as_deref()
        .is_some_and(|kind| kind.to_ascii_uppercase().ends_with("MOS"));
    let mut rows = Vec::new();
    if let Some(reference) = reference {
        for parameter in reference.parameters {
            let written = card
                .written
                .iter()
                .find(|written| parameter.is_named(&written.name));
            rows.push(ParameterRow {
                name: written.map_or_else(
                    || parameter.name.to_owned(),
                    |written| written.name.to_ascii_uppercase(),
                ),
                value: written.map(shown_value),
                default: parameter.default.map(card_number),
                unit: parameter.unit.to_owned(),
                meaning: sentence(parameter.description),
                governs: Governs::of(parameter, mos),
                written: written.cloned(),
                unread: false,
                problem: written.and_then(problem_at),
            });
        }
    }
    for written in &card.written {
        if reference.is_some_and(|reference| reference.parameter(&written.name).is_some()) {
            continue;
        }
        rows.push(ParameterRow {
            name: written.name.to_ascii_uppercase(),
            value: Some(shown_value(written)),
            default: None,
            unit: String::new(),
            meaning: if reference.is_some() {
                "This device does not read it; the card's value has no effect.".to_owned()
            } else {
                String::new()
            },
            governs: Governs::Unread,
            written: Some(written.clone()),
            unread: reference.is_some(),
            problem: problem_at(written),
        });
    }
    rows.sort_by_key(|row| (row.governs, row.written.is_none()));
    rows
}

/// The rows for `card`, a card of the functional part `part`: what the part
/// reads, its settings and what only a device's card gives, those the card
/// writes first; then the names the part does not have.
fn part_rows(
    card: &ReadCard,
    part: &crate::state::FunctionalPartDescriptor,
    problem_at: impl Fn(&Written) -> Option<String>,
) -> Vec<ParameterRow> {
    let written_as =
        |name: &str| (card.written.iter()).find(|written| written.name.eq_ignore_ascii_case(name));
    // What a selector holds, by its label.
    let held = |name: &str| {
        let setting = (part.parameters.iter()).find(|setting| setting.name == name)?;
        let Some(written) = written_as(name) else {
            return Some(setting.default);
        };
        (setting.choices.iter())
            .find(|choice| choice.value == written.text)
            .map(|choice| choice.label)
    };
    let mut rows = Vec::new();
    for setting in part.parameters {
        let written = written_as(setting.name);
        let read = setting.shown_when.is_none_or(|(selector, labels)| {
            held(selector).is_none_or(|label| labels.contains(&label))
        });
        if written.is_none() && !read {
            continue;
        }
        let choice = Some(setting.name)
            .filter(|_| !setting.choices.is_empty())
            .and_then(held);
        rows.push(ParameterRow {
            name: setting.name.to_owned(),
            value: written.map(shown_value),
            default: Some(
                (setting.choices.iter())
                    .find(|choice| choice.label == setting.default)
                    .map_or(setting.default, |choice| choice.value)
                    .to_owned(),
            ),
            unit: setting.unit.to_owned(),
            meaning: match choice {
                Some(choice) => format!("{}: {choice}", setting.label),
                None => setting.label.to_owned(),
            },
            governs: Governs::Subcircuit,
            written: written.cloned(),
            unread: false,
            problem: written.and_then(&problem_at),
        });
    }
    for parameter in part.device_parameters() {
        let written = written_as(parameter.name);
        rows.push(ParameterRow {
            name: parameter.name.to_owned(),
            value: written.map(shown_value),
            default: read_number(parameter.default).map(card_number),
            unit: parameter.unit.to_owned(),
            meaning: parameter.meaning.to_owned(),
            governs: Governs::Subcircuit,
            written: written.cloned(),
            unread: false,
            problem: written.and_then(&problem_at),
        });
    }
    for written in &card.written {
        let known = |row: &ParameterRow| row.name.eq_ignore_ascii_case(&written.name);
        if rows.iter().any(known) {
            continue;
        }
        rows.push(ParameterRow {
            name: written.name.to_ascii_uppercase(),
            value: Some(shown_value(written)),
            default: None,
            unit: String::new(),
            meaning: format!("The {} has no such setting.", part.display_name),
            governs: Governs::Unread,
            written: Some(written.clone()),
            unread: true,
            problem: problem_at(written),
        });
    }
    rows.sort_by_key(|row| (row.governs, row.written.is_none()));
    rows
}

/// A written value as the table shows it: a number in engineering
/// notation, anything else as written.
fn shown_value(written: &Written) -> String {
    written
        .value
        .map_or_else(|| written.text.clone(), card_number)
}

/// The reference's meaning as a reader's phrase: its first letter capital.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_as_an_engineer_writes_them() {
        assert_eq!(card_number(1e-14), "10f");
        assert_eq!(card_number(2.52e-9), "2.52n");
        assert_eq!(card_number(0.568), "0.568");
        assert_eq!(card_number(1108.0), "1108");
        assert_eq!(card_number(0.000702), "702u");
        assert_eq!(card_number(2.2e6), "2.2meg");
        assert_eq!(card_number(0.0), "0");
        assert_eq!(read_number("4n"), Some(4e-9));
        assert_eq!(read_number("1meg"), Some(1e6));
        assert_eq!(read_number("2.5.2n"), None);
    }

    /// A card of a functional part lists what the part reads: what the card
    /// gives first, a named device's own parameters with it, then the rest; and
    /// what the part does not have last.
    #[test]
    fn a_functional_parts_card_lists_the_settings_the_part_reads() {
        let text = ".model REG1 RSPICE_FN_LINREG(TYPE=1 VREF=1.25 TCV2=-1u VFOO=2)";
        let rows = parameter_rows(&read_card(text, false), false);
        let row = |name: &str| rows.iter().find(|row| row.name == name);
        assert_eq!(rows[0].name, "TYPE");
        assert!(
            rows[0].meaning.ends_with(": Adjustable"),
            "{}",
            rows[0].meaning
        );
        assert_eq!(
            row("VREF").and_then(|row| row.value.as_deref()),
            Some("1.25")
        );
        assert_eq!(row("VREF").map(|row| row.unit.as_str()), Some("V"));
        assert!(row("BW").is_some_and(|row| row.value.is_none() && row.default.is_some()));
        let bend = row("TCV2").expect("the circuit reads it");
        assert_eq!(bend.value.as_deref(), Some("-1u"));
        assert!(!bend.unread && !bend.meaning.is_empty());
        assert!(
            row("VOUT").is_none(),
            "an adjustable regulator reads no VOUT"
        );
        assert!(
            rows.last()
                .is_some_and(|row| row.name == "VFOO" && row.unread)
        );
    }

    #[test]
    fn a_subcircuit_reads_the_parameters_on_the_lines_continuing_its_first() {
        let card = read_card(
            ".subckt AMP IN OUT\n+ GAIN=10 GBW=1meg\n+ VOS=0\nE1 OUT 0 IN 0 {GAIN}\n.ends AMP\n",
            true,
        );
        let names = card
            .written
            .iter()
            .map(|written| (written.name.as_str(), written.line))
            .collect::<Vec<_>>();
        assert_eq!(names, [("GAIN", 1), ("GBW", 1), ("VOS", 2)]);
    }
}
