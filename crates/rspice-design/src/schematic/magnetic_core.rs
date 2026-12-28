//! A drawn coupling's magnetic core. With none the coupling couples its
//! windings linearly by its coefficient; a Jiles-Atherton core links them
//! through one saturating core with hysteresis, each winding counted by its
//! turns on the core.

use crate::properties::card_value::card_word;

/// The coupling's Core setting and its two settings.
pub const CORE: &str = "core";
pub const NO_CORE: &str = "None";
pub const JILES_ATHERTON: &str = "Jiles-Atherton";
/// A library CORE model the core takes in place of its own settings.
pub const MODEL_FIELD: &str = "core_model";
/// Each winding's turns, in the order the coupling lists its windings.
pub const TURNS_FIELD: &str = "core_turns";

/// The core's material and geometry settings, each with the model parameter
/// it writes and the divisor from the sheet's unit to the model's: the model
/// takes its area in cm² and its lengths in cm, the sheet mm² and mm.
pub const SETTINGS: [(&str, &str, f64); 8] = [
    ("core_ms", "MS", 1.0),
    ("core_a", "A", 1.0),
    ("core_k", "K", 1.0),
    ("core_c", "C", 1.0),
    ("core_alpha", "ALPHA", 1.0),
    ("core_area", "AREA", 100.0),
    ("core_path", "PATH", 10.0),
    ("core_gap", "GAP", 10.0),
];

/// How the deck writes a coupling's core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreCard {
    /// The CORE model the coupling's card names after its coefficient.
    pub model: String,
    /// The model card the deck writes for it, or `None` when it names a
    /// library's model.
    pub model_card: Option<String>,
    /// Each winding's turns, written in place of its inductance.
    pub turns: Vec<String>,
}

/// The core a coupling's settings give it, or `None` with no core. `coupling`
/// is the coupling's written name, which names the model the deck writes.
#[must_use]
pub fn core_card(params: &str, coupling: &str) -> Option<CoreCard> {
    let params = crate::parameters::parse_params_string(params);
    let field = |name: &str| {
        params
            .get(name)
            .map(|value| value.trim().trim_matches(['"', '\'']).trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    if !field(CORE).is_some_and(|core| core.eq_ignore_ascii_case(JILES_ATHERTON)) {
        return None;
    }
    let turns = field(TURNS_FIELD)
        .unwrap_or_else(|| "100 100".to_owned())
        .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
        .filter(|turns| !turns.is_empty())
        .map(str::to_owned)
        .collect();
    if let Some(model) = field(MODEL_FIELD) {
        return Some(CoreCard {
            model,
            model_card: None,
            turns,
        });
    }
    // The model is the CORE model's level 2, whose state the small-signal
    // analyses linearize about the operating point as well as the transient
    // integrates. A setting left out takes the model's default, which is the
    // sheet's.
    let settings = std::iter::once("LEVEL=2".to_owned())
        .chain(SETTINGS.iter().filter_map(|(name, parameter, divisor)| {
            let value = field(name)?;
            let written =
                match rspice_core_netlist::netlist::lexer::parse_spice_value_complete(&value) {
                    Ok(number) => (number / divisor).to_string(),
                    Err(_) if *divisor == 1.0 => card_word(&value).into_owned(),
                    Err(_) => format!("{{({})/{divisor}}}", value.trim_matches(['{', '}'])),
                };
            Some(format!("{parameter}={written}"))
        }))
        .collect::<Vec<_>>();
    let model = format!("{coupling}_core");
    let model_card = format!(".model {model} CORE({})", settings.join(" "));
    Some(CoreCard {
        model,
        model_card: Some(model_card),
        turns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_core_writes_its_model_in_centimetres_and_each_winding_s_turns() {
        assert_eq!(core_card("", "K1"), None);
        assert_eq!(core_card("core=None", "K1"), None);
        assert_eq!(
            core_card("core=Jiles-Atherton", "K1"),
            Some(CoreCard {
                model: "K1_core".to_owned(),
                model_card: Some(".model K1_core CORE(LEVEL=2)".to_owned()),
                turns: vec!["100".to_owned(), "100".to_owned()],
            })
        );
        let card = core_card(
            "core=\"jiles-atherton\" core_turns=\"40, 10\" core_ms=1.6e6 core_area=25 \
             core_path=50 core_gap=0.5 core_c={rev}",
            "K2",
        )
        .expect("a core");
        assert_eq!(card.turns, ["40", "10"]);
        assert_eq!(
            card.model_card.as_deref(),
            Some(".model K2_core CORE(LEVEL=2 MS=1600000 C={rev} AREA=0.25 PATH=5 GAP=0.05)")
        );
        let card = core_card("core=Jiles-Atherton core_area={ae}", "K3").expect("a core");
        assert_eq!(
            card.model_card.as_deref(),
            Some(".model K3_core CORE(LEVEL=2 AREA={(ae)/100})")
        );
        let card = core_card("core=Jiles-Atherton core_model=3C90 core_ms=2e6", "K4")
            .expect("a library core");
        assert_eq!((card.model.as_str(), card.model_card), ("3C90", None));
    }
}
