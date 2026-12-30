//! `.model` cards of RSpice's own functional parts.
//!
//! `.model LM317 RSPICE_FN_LINREG(TYPE=1 VREF=1.25)` names a device that runs
//! on a functional part, as `.model 2N3904 NPN(IS=...)` names one that runs on
//! the transistor. `X1 in adj out LM317` then places the part with the card's
//! values where the part's own defaults would stand, and what the `X` line
//! sets counts before both. The card stays a model card, so a sweep of its
//! values, an `AKO:` card and a list of the deck's models read it as they read
//! any other.

use rustc_hash::FxHashMap;

use super::parser::param_is_part_annotation;
use super::{ModelDef, ParametricValue, SubcircuitDef};

/// What every functional part's name begins with.
const PART_PREFIX: &str = "RSPICE_FN_";

/// Whether a `.model` card of type `model_type` is one of a functional part.
pub fn is_functional_part_type(model_type: &str) -> bool {
    model_type
        .get(..PART_PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(PART_PREFIX))
}

/// Whether the parameter `name` of a part's card only says who makes the
/// device or what it is sold as, which no part reads.
pub(super) fn is_card_annotation(name: &str) -> bool {
    param_is_part_annotation(name) && !name.eq_ignore_ascii_case("TYPE")
}

/// Where each of the functional parts' cards among `models` is, by its name in
/// upper case. A name written twice stands for its first card.
pub(super) fn part_cards(models: &[ModelDef]) -> FxHashMap<String, usize> {
    let mut cards = FxHashMap::default();
    for (index, model) in models.iter().enumerate() {
        if is_functional_part_type(&model.model_type) {
            cards
                .entry(model.name.to_ascii_uppercase())
                .or_insert(index);
        }
    }
    cards
}

/// The circuit of the functional part called `part`: the deck's own, if it
/// has one of that name, or the one this build holds.
pub(super) fn part_circuit<'a>(
    subcircuits: &'a [SubcircuitDef],
    part: &str,
) -> Option<&'a SubcircuitDef> {
    subcircuits
        .iter()
        .find(|circuit| circuit.name.eq_ignore_ascii_case(part))
        .or_else(|| super::builtin_subcircuit(&part.to_ascii_uppercase()))
}

/// Whether the setting `name` of `part` is a number.
fn is_number_setting(part: &SubcircuitDef, name: &str) -> bool {
    (part.params.iter().map(|(declared, _)| declared))
        .chain(part.expr_params.iter().map(|(declared, _)| declared))
        .any(|declared| declared.eq_ignore_ascii_case(name))
}

/// Whether `part` has a setting called `name`: one its `.subckt` line gives a
/// default.
pub(super) fn has_setting(part: &SubcircuitDef, name: &str) -> bool {
    is_number_setting(part, name)
        || (part.string_params.iter()).any(|(declared, _)| declared.eq_ignore_ascii_case(name))
}

/// Why `card` gives `part` values it cannot take, if it does.
pub(super) fn unusable_setting(card: &ModelDef, part: &SubcircuitDef) -> Option<String> {
    let name = super::name_without_branches(&card.name);
    let part_name = super::name_without_branches(&part.name);
    let written = (card.params.iter().map(|(name, _)| name))
        .chain(card.expr_params.iter().map(|(name, _)| name))
        .chain(card.string_params.iter().map(|(name, _)| name))
        .chain(card.string_vector_params.iter().map(|(name, _)| name))
        .chain(card.real_vector_params.iter().map(|(name, _)| name))
        .chain(card.real_vector_expr_params.iter().map(|(name, _)| name))
        .chain(card.integer_vector_params.iter().map(|(name, _)| name));
    for setting in written {
        if !has_setting(part, setting) && !is_card_annotation(setting) {
            return Some(format!(
                "Model {name} sets {setting}, but {part_name} has no setting of that name"
            ));
        }
    }
    if let Some((setting, text)) =
        (card.string_params.iter()).find(|(setting, _)| is_number_setting(part, setting))
    {
        return Some(format!(
            "Model {name} sets {setting} to \"{text}\", but {setting} of {part_name} is a number"
        ));
    }
    let lists = (card.string_vector_params.iter().map(|(name, _)| name))
        .chain(card.real_vector_params.iter().map(|(name, _)| name))
        .chain(card.real_vector_expr_params.iter().map(|(name, _)| name))
        .chain(card.integer_vector_params.iter().map(|(name, _)| name));
    lists.into_iter().next().map(|setting| {
        format!(
            "Model {name} sets {setting} to a list, but {setting} of {part_name} is a single value"
        )
    })
}

/// Why the instance `instance` of `card` cannot take what its line sets: a
/// name the part has no setting for is a misspelled one.
pub(super) fn unknown_instance_setting(
    instance: &str,
    card: &str,
    part: &SubcircuitDef,
    line: &[(String, ParametricValue)],
) -> Option<String> {
    let (setting, _) = (line.iter())
        .find(|(name, _)| !name.eq_ignore_ascii_case("M") && !has_setting(part, name))?;
    Some(format!(
        "{instance} sets {setting}, but model {} has no setting of that name",
        super::name_without_branches(card)
    ))
}

/// Why `card` cannot stand for a part: nothing defines the one it names.
pub(super) fn unknown_part(card: &ModelDef) -> String {
    format!(
        "Model {} is a card of {}, but RSpice has no part of that name",
        super::name_without_branches(&card.name),
        card.model_type
    )
}

#[cfg(test)]
mod tests {
    use super::super::flattener::flatten_netlist_with_models;
    use super::super::output_symbols::collect_interface_node_aliases;
    use super::super::{Netlist, ParseError, builtin_subcircuit, functional_library};

    fn parse(deck: &str) -> Netlist {
        Netlist::parse(deck).unwrap_or_else(|error| panic!("{deck}\n{error}"))
    }

    /// Everything the instances of `deck` place, as it is built.
    fn placed(deck: &str) -> Result<String, String> {
        let flat = flatten_netlist_with_models(&parse(deck)).map_err(|error| error.to_string())?;
        Ok(format!(
            "{:?}\n{:?}\n{:?}\n{:?}",
            flat.elements,
            flat.scoped_initial_conditions,
            flat.scoped_node_sets,
            flat.functional_drive_hints
        ))
    }

    fn refusal(deck: &str) -> ParseError {
        Netlist::parse(deck)
            .err()
            .unwrap_or_else(|| panic!("{deck}\nis read"))
    }

    /// Each part, with every number of its own given a new value, is the same
    /// circuit to the last bit whether a card or the instance gives them.
    #[test]
    fn a_card_places_every_part_as_its_values_on_the_line_do() {
        let mut placed_parts = 0;
        for part in functional_library() {
            let circuit = builtin_subcircuit(&part.name.to_ascii_uppercase()).expect("a part");
            let nodes = (0..part.ports.len())
                .map(|port| format!("n{port}"))
                .collect::<Vec<_>>()
                .join(" ");
            for scale in [1.0, 1.1] {
                let values = (circuit.params.iter())
                    .map(|(name, value)| format!(" {name}={:e}", value * scale))
                    .collect::<String>();
                let name = &part.name;
                let by_card = placed(&format!(
                    "card\nX1 {nodes} DEVICE\n.model device {name}({values})\n"
                ));
                let by_line = placed(&format!("line\nX1 {nodes} {name}{values}\n"));
                assert_eq!(by_card, by_line, "{name}{values}");
                placed_parts += usize::from(by_card.is_ok());
            }
        }
        assert!(placed_parts > functional_library().len(), "{placed_parts}");
    }

    const DIVIDER: &str = ".subckt RSPICE_FN_HALF a b R={2*UNIT} UNIT=1k\nR1 a b {R}\n.ends\n";

    fn resistance(deck: &str, name: &str) -> f64 {
        let flat = flatten_netlist_with_models(&parse(deck))
            .unwrap_or_else(|error| panic!("{deck}\n{error}"));
        (flat.elements.iter())
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .and_then(|element| match &element.kind {
                super::super::ElementKind::Resistor { value, .. } => Some(*value),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{deck}\nhas no {name}"))
    }

    /// The part's own default, the card's value and the line's, each before
    /// the one it follows; and what one part's defaults make of the others.
    #[test]
    fn the_line_counts_before_the_card_and_the_card_before_the_part() {
        for (line, card, expected) in [
            ("", "", 2e3),
            ("", "UNIT=2k", 4e3),
            ("", "R=5", 5.0),
            ("UNIT=3k", "UNIT=2k", 6e3),
            ("R=7", "R=5 UNIT=2k", 7.0),
            ("UNIT=3k", "R=5", 5.0),
        ] {
            let deck =
                format!("t\nX1 a 0 mine {line}\n{DIVIDER}.model MINE RSPICE_FN_HALF({card})\n");
            assert_eq!(resistance(&deck, "X1.R1"), expected, "{deck}");
        }
    }

    /// An expression on the line, and one on the card, read the parameters
    /// around them, not the settings beside them.
    #[test]
    fn a_value_reads_the_parameters_of_its_own_place() {
        let deck = format!(
            "t\n.param UNIT=10\nX1 a 0 mine R={{UNIT}}\nX2 a 0 mine\n\
             {DIVIDER}.model mine RSPICE_FN_HALF(UNIT=2k R={{3*UNIT}})\n"
        );
        assert_eq!(resistance(&deck, "X1.R1"), 10.0);
        assert_eq!(resistance(&deck, "X2.R1"), 30.0);
        // A parameter the deck defines further down.
        let deck = format!(
            "t\nX1 a 0 mine\n{DIVIDER}.model mine RSPICE_FN_HALF(R=LATER)\n.param LATER=8\n"
        );
        assert_eq!(resistance(&deck, "X1.R1"), 8.0);
        // The run temperature.
        let deck = format!(
            "t\n.temp 85\nX1 a 0 mine\n{DIVIDER}.model mine RSPICE_FN_HALF(R={{100+TEMP}})\n"
        );
        assert_eq!(resistance(&deck, "X1.R1"), 185.0);
    }

    /// A card in a subcircuit is that subcircuit's own, and reads what each
    /// instance of it sets.
    #[test]
    fn a_card_in_a_subcircuit_is_read_for_each_instance() {
        let cell = ".subckt cell a OHMS=1\nX1 a 0 mine\n\
                    .model mine RSPICE_FN_HALF(R={2*OHMS})\n.ends\n";
        let deck = format!(
            "t\nXA a cell OHMS=4\nXB a cell OHMS=5\nXC a 0 mine\n\
             {DIVIDER}{cell}.model mine RSPICE_FN_HALF(R=1)\n"
        );
        assert_eq!(resistance(&deck, "XA.X1.R1"), 8.0);
        assert_eq!(resistance(&deck, "XB.X1.R1"), 10.0);
        assert_eq!(resistance(&deck, "XC.R1"), 1.0);
    }

    /// The card is the one of the branch each instance takes.
    #[test]
    fn a_card_in_a_branch_is_the_one_the_instance_takes() {
        let cell = ".subckt cell a BIG=0\nX1 a 0 mine\n.if (BIG==1)\n\
                    .model mine RSPICE_FN_HALF(R=100)\n.else\n\
                    .model mine RSPICE_FN_HALF(R=1)\n.endif\n.ends\n";
        let deck = format!("t\nXA a cell\nXB a cell BIG=1\n{DIVIDER}{cell}");
        assert_eq!(resistance(&deck, "XA.X1.R1"), 1.0);
        assert_eq!(resistance(&deck, "XB.X1.R1"), 100.0);
    }

    #[test]
    fn an_ako_card_starts_from_a_parts_card() {
        let deck = format!(
            "t\nX1 a 0 mine\n{DIVIDER}.model mine AKO:base (UNIT=5)\n\
             .model base RSPICE_FN_HALF(UNIT=2k)\n"
        );
        assert_eq!(resistance(&deck, "X1.R1"), 10.0);
    }

    /// A subcircuit of the deck has the name before a card does, and a card
    /// before one of RSpice's parts.
    #[test]
    fn a_subcircuit_of_the_deck_has_the_name_first() {
        let deck = format!(
            "t\nX1 a 0 mine\n{DIVIDER}.model mine RSPICE_FN_HALF(R=1)\n\
             .subckt mine a b\nR1 a b 50\n.ends\n"
        );
        assert_eq!(resistance(&deck, "X1.R1"), 50.0);
    }

    /// The error stands at the card, names it, and says what is wrong there.
    #[test]
    fn a_card_its_part_cannot_take_is_refused() {
        for (card, expected) in [
            (
                "RSPICE_FN_LINREG(VREF=1.25 VRFE=1)",
                "Model LM317 sets VRFE, but RSPICE_FN_LINREG has no setting of that name",
            ),
            (
                "RSPICE_FN_LINREG(VREF=1.25 dt=1)",
                "Model LM317 sets DT, but RSPICE_FN_LINREG has no setting of that name",
            ),
            (
                "RSPICE_FN_LINREG(TYPE=\"adj\")",
                "Model LM317 sets TYPE to \"adj\", but TYPE of RSPICE_FN_LINREG is a number",
            ),
            (
                "RSPICE_FN_LINREG(VREF=[1 2])",
                "Model LM317 sets VREF to a list, but VREF of RSPICE_FN_LINREG is a single value",
            ),
            (
                "RSPICE_FN_LINEARREG(VREF=1.25)",
                "Model LM317 is a card of RSPICE_FN_LINEARREG, but RSpice has no part of that \
                 name",
            ),
        ] {
            let deck = format!("t\nX1 in adj out LM317\n.model LM317 {card}\n.end\n");
            match refusal(&deck) {
                ParseError::Syntax { line, message } => {
                    assert_eq!((line, message.as_str()), (3, expected), "{deck}");
                }
                error => panic!("{deck}\n{error}"),
            }
            // Nothing runs a card no instance names.
            parse(&format!("t\nR1 a 0 1\n.model LM317 {card}\n.end\n"));
        }
        // Who makes the device is not the part's to read.
        parse("t\nX1 in adj out LM317\n.model LM317 RSPICE_FN_LINREG(VREF=1.25 mfg=TI)\n");
    }

    #[test]
    fn an_instance_that_misspells_a_setting_is_refused() {
        let deck = "t\nV1 in 0 1\nX1 in adj out LM317 ILMI=1\n\
                    .model LM317 RSPICE_FN_LINREG(VREF=1.25)\n";
        let error = flatten_netlist_with_models(&parse(deck)).expect_err("ILMI is no setting");
        let expected = "X1 sets ILMI, but model LM317 has no setting of that name";
        assert!(error.to_string().contains(expected), "{error}");
        let copies = deck.replace("ILMI=1", "M=2");
        flatten_netlist_with_models(&parse(&copies)).expect("two in parallel");
    }

    /// The pins of a device placed by its card are named as the part's are.
    #[test]
    fn the_pins_of_the_instance_can_be_saved() {
        let deck = "t\nV1 in 0 10\nX1 in 0 out LM317\nR1 out 0 1k\n.op\n.save V(X1.OUT) V(X1:COM)\n\
                    .model LM317 RSPICE_FN_LINREG(TYPE=1)\n.end\n";
        let by_card = parse(deck);
        let by_part = parse(&deck.replace("LM317\nR1", "RSPICE_FN_LINREG\nR1"));
        assert_eq!(
            format!("{:?}", by_card.saves),
            format!("{:?}", by_part.saves)
        );
        let aliases = collect_interface_node_aliases(&by_card).expect("the pins resolve");
        assert_eq!(aliases.resolve("X1.OUT"), Some("OUT"));
    }
}
