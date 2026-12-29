//! What a part stores, as the deck writes it.
//!
//! The values of a card are told apart by the spaces between them, so each is
//! one word: a number or a name as it stands, a formula in braces. Without
//! them the simulator reads the level `vhi - 1` of a pulse as three values
//! and moves every later one along.

use super::component::parameter_key;
use super::{PropertyCatalog, PropertyDefinition, PropertyType};
use crate::parameters::{
    decode_parameter_value, is_one_group, parameter_entries, set_parameter_value,
    valid_parameter_name,
};
use crate::schematic::component::Component;
use crate::stimulus_library::definition::StimulusFamily;
use rspice_core_netlist::netlist::expr::parse_expression;
use rspice_core_netlist::netlist::lexer::parse_spice_value_complete;
use std::borrow::Cow;

/// A numeric card word, including scaled SPICE literals. Preserve invalid
/// nonfinite values as numbers so range checks can reject them before a
/// leading sign turns them into a braced expression.
pub fn card_number(value: &str) -> Option<f64> {
    parse_spice_value_complete(value)
        .ok()
        .or_else(|| value.trim().parse().ok())
}

/// `value` as one word of a card: a formula in braces, anything else as it
/// stands.
pub fn card_word(value: &str) -> Cow<'_, str> {
    let value = value.trim();
    let one_word = value.is_empty()
        || is_one_group(value)
        || card_number(value).is_some()
        || valid_parameter_name(value);
    if one_word || parse_expression(value).is_err() {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(format!("{{{value}}}"))
    }
}

/// `part` with every number it stores as one word of a card. Text, such as a
/// model's name, a file or a list, is left as it is stored.
pub fn with_card_words(part: &Component) -> Cow<'_, Component> {
    let mut written = Cow::Borrowed(part);
    let sheet = PropertyCatalog::shared().get(part.kind);
    let is_number = |key: &str| {
        sheet.is_some_and(|sheet| {
            sheet.iter().any(|definition| {
                holds_a_number(definition)
                    && parameter_key(part.kind, &definition.name).eq_ignore_ascii_case(key)
            })
        })
    };
    if let Cow::Owned(word) = card_word(&part.value)
        && is_number(super::component::get_primary_property_name(part.kind))
        && !is_whole_waveform(part)
    {
        written.to_mut().value = word;
    }
    for entry in parameter_entries(&part.params).map_while(Result::ok) {
        let Some(raw) = entry.value else {
            continue;
        };
        let value = decode_parameter_value(raw);
        let word = card_word(&value);
        if word != raw
            && is_number(entry.key)
            && let Ok(params) = set_parameter_value(&written.params, entry.key, &word)
        {
            written.to_mut().params = params;
        }
    }
    written
}

fn holds_a_number(definition: &PropertyDefinition) -> bool {
    matches!(
        definition.prop_type,
        PropertyType::Number | PropertyType::Expression
    )
}

/// Whether the value of the source `part` is a whole waveform, `SIN(0 1 1k)`,
/// rather than a level. The functions of the same names take one value.
fn is_whole_waveform(part: &Component) -> bool {
    StimulusFamily::of(part.kind).is_some()
        && part.value.split_once('(').is_some_and(|(name, arguments)| {
            [
                "PULSE", "SIN", "SINE", "EXP", "SFFM", "AM", "PWL", "PAT", "TRNOISE", "TRRANDOM",
                "LFSR",
            ]
            .iter()
            .any(|waveform| name.trim().eq_ignore_ascii_case(waveform))
                && arguments.trim_end_matches(')').trim().contains([' ', ','])
        })
}
