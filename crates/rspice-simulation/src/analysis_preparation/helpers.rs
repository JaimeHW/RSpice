//! Shared parsing for analysis setup fields.
//!
//! Reading the counts and step values a user typed, with the field name
//! carried into the error so a rejection says which input was wrong.

use rspice_simulation_contract::config::FrequencySweep;
use rspice_simulation_contract::spice_value::parse_spice_value_checked;

pub fn parse_positive_points(raw: &str, field_name: &str) -> Result<usize, String> {
    let points = raw
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("{} must be a positive integer", field_name))?;
    if points == 0 {
        return Err(format!("{} must be greater than zero", field_name));
    }
    Ok(points)
}

pub fn parse_optional_spice_value(raw: &str) -> Result<Option<f64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    parse_spice_value_checked(trimmed)
        .map(Some)
        .map_err(|error| error.to_string())
}

pub fn map_frequency_sweep(idx: usize) -> FrequencySweep {
    match idx {
        1 => FrequencySweep::Octave,
        2 => FrequencySweep::Linear,
        _ => FrequencySweep::Decade,
    }
}

/// Spell a reference node an analysis form names as the schematic's deck
/// spells it.
///
/// The netlister writes a net named by any ground name (`0`, `GND`, `GND!`,
/// `GROUND`, any case) as node `0`, so the deck has no node under the other
/// spellings, and the dialect it runs under need not fold them back: ngspice
/// folds only `GND`, Xyce without `REPLACEGROUND` folds none. A form that names
/// the drawn ground by any of them names node `0`. Every other name is left
/// as written, and one the deck lacks is refused by the analysis that reads
/// it.
pub(super) fn spell_as_the_deck(node: &mut String) {
    if rspice_design::schematic::ground_names::is_ground_reference(node) {
        "0".clone_into(node);
    }
}

/// Spell every node an expression the run hands the engine names as the
/// schematic's deck spells it: an output probe, an objective, a `.MEAS` card.
///
/// Only a node argument is respelled, where the engine's parser reads one:
/// `V(out,GND!)` and `{V(out)-V(GND!)}` read node `0`, while a parameter, a
/// device or a current probe named `gnd` keeps its name. A node the deck lacks
/// is still refused by the analysis that reads it.
pub(crate) fn spell_expression_as_the_deck(expression: &mut String) {
    *expression = rspice_core::netlist::spell_ground_probe_arguments(
        expression,
        &rspice_design::schematic::ground_names::is_ground_reference,
    );
}

/// Spell every node a plan's saved output names as the schematic's deck
/// spells it, read by the grammar the output is evaluated with.
///
/// `V(out,GND!)` and `V(out)-V(GND!)` measure against the ground the user
/// drew, which the deck holds only as node `0`. An expression that grammar
/// refuses is left as written, for the output's contract to refuse in its own
/// words.
pub(crate) fn spell_output_as_the_deck(
    output: &mut rspice_simulation_contract::saved_output::SavedOutput,
) {
    let deck_node = |node: &str| {
        (node != "0" && rspice_design::schematic::ground_names::is_ground_reference(node))
            .then(|| "0".to_owned())
    };
    if let Ok(Some(spelled)) = rspice_results::saved_output::respell_saved_output_nodes(
        output.kind(),
        &output.source_expression,
        deck_node,
    ) {
        output.source_expression = spelled;
    }
}
