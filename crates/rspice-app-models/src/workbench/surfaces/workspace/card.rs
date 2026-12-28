//! A part's text as its file writes it, and its parameters read from that
//! text beside the engine's reference: what the card sets, what it leaves at
//! the engine's default, and what the device does not read.

use rspice_core::library::{
    DeviceModelDefaults, ModelParameterDefault, WrittenDefinition, WrittenParameter, card_defaults,
};
use rspice_core::netlist::lexer::parse_spice_value_complete;

pub(crate) use rspice_app_state::workbench::app_state::parts_index::{card_number, part_text};
pub(crate) use rspice_core::library::written_definition;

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
    pub written: Option<WrittenParameter>,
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
pub(crate) fn parameter_rows(card: &WrittenDefinition, subcircuit: bool) -> Vec<ParameterRow> {
    let problem_at = |written: &WrittenParameter| {
        card.problems
            .iter()
            .find(|problem| {
                written.span.start <= problem.span.start && problem.span.end <= written.span.end
            })
            .map(|problem| problem.message.clone())
    };
    if subcircuit {
        return card
            .parameters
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
                .parameters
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
    for written in &card.parameters {
        if reference.is_some_and(|reference| reference.parameter(&written.name).is_some()) {
            continue;
        }
        // No value of the device, but what a run chooses its equations by.
        let version = mos && written.name.eq_ignore_ascii_case("version");
        rows.push(ParameterRow {
            name: written.name.to_ascii_uppercase(),
            value: Some(shown_value(written)),
            default: None,
            unit: String::new(),
            meaning: if version {
                "Version of the model, which chooses the equations a run uses".to_owned()
            } else if reference.is_some() {
                "This device does not read it; the card's value has no effect.".to_owned()
            } else {
                String::new()
            },
            governs: if version {
                Governs::Process
            } else {
                Governs::Unread
            },
            written: Some(written.clone()),
            unread: reference.is_some() && !version,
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
    card: &WrittenDefinition,
    part: &crate::state::FunctionalPartDescriptor,
    problem_at: impl Fn(&WrittenParameter) -> Option<String>,
) -> Vec<ParameterRow> {
    let written_as = |name: &str| {
        (card.parameters.iter()).find(|written| written.name.eq_ignore_ascii_case(name))
    };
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
            default: parse_spice_value_complete(parameter.default)
                .ok()
                .map(card_number),
            unit: parameter.unit.to_owned(),
            meaning: parameter.meaning.to_owned(),
            governs: Governs::Subcircuit,
            written: written.cloned(),
            unread: false,
            problem: written.and_then(&problem_at),
        });
    }
    for written in &card.parameters {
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
fn shown_value(written: &WrittenParameter) -> String {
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
    }

    /// A row's value and whether the device does not read it.
    fn shown(text: &str, name: &str) -> (Option<String>, bool) {
        let read = written_definition(text, false);
        assert_eq!(read.problems, [], "{text}");
        let rows = parameter_rows(&read, false);
        let row = rows
            .iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("{name} has a row"));
        (row.value.clone(), row.unread)
    }

    /// A card of a functional part lists what the part reads: what the card
    /// gives first, a named device's own parameters with it, then the rest; and
    /// what the part does not have last.
    #[test]
    fn a_functional_parts_card_lists_the_settings_the_part_reads() {
        let text = ".model REG1 RSPICE_FN_LINREG(TYPE=1 VREF=1.25 TCV2=-1u VFOO=2)";
        let rows = parameter_rows(&written_definition(text, false), false);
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
    fn the_table_shows_what_the_library_reads_on_a_card() {
        let power = "* from the 2023 data sheet\n\n.model X VDMOS(Rg=3 Vto=-2.5 pchan)\n";
        assert_eq!(shown(power, "PCHAN"), (Some("1".to_owned()), false));
        assert_eq!(shown(power, "VTO"), (Some("-2.5".to_owned()), false));
        assert_eq!(
            shown(".model Q1 NPN(BF 20)", "BF"),
            (Some("20".to_owned()), false)
        );
        let foundry = ".model N1 NMOS LEVEL=54\n* the version\n+ VERSION=4.8.2 MFG=\"2N x\"\n";
        assert_eq!(shown(foundry, "VERSION"), (Some("4.8.2".to_owned()), false));
        assert_eq!(shown(foundry, "MFG"), (Some("\"2N x\"".to_owned()), true));
    }
}
