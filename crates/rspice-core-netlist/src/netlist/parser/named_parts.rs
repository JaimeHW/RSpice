//! The named devices a deck uses and leaves to the RSpice library.
//!
//! A deck may write `M1 d g s 2N7002` and define no 2N7002: the library's
//! card of that name is then read as if it stood at the deck's end. A device
//! that runs on one of RSpice's functional parts is placed as a subcircuit
//! is, `X1 in adj out LM317`, and its card is found the same way. Anything
//! the deck, or a file it reads, defines under the name wins, whether that is
//! a card, the cards of a bin family, a subcircuit or a Verilog-A module, so
//! the library is asked last.

use rustc_hash::FxHashSet;

use super::line::process_line_with_abort;
use super::scoping::PendingAkoModel;
use super::state::ParseState;
use super::{ParseWithAbortError, poll_parse_abort};
use crate::abort_signal::AbortSignal;
use crate::builtin_lib::parts::{NamedPart, named_part};
use crate::netlist::model_bin::bin_family_names;
use crate::netlist::part_cards::is_functional_part_type;
use crate::netlist::{ElementKind, NetlistSourceLocation};

/// A model the deck uses and took from the RSpice library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryModel {
    /// The part number.
    pub name: String,
    /// Whether an `AKO:` card of the deck starts from it. No device need then
    /// name it for the circuit to run it.
    pub starts_a_card: bool,
}

/// Read the library's card of every named device the deck uses and does not
/// define.
pub(super) fn read(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (part, starts_a_card) in left_to_the_library(state, abort)? {
        // The library's card says nothing the deck's author could act on.
        let diagnostics = state.diagnostics.len();
        let pending = state.pending_xyce_diode_model_warnings.len();
        let origin = NetlistSourceLocation::in_memory(0);
        process_line_with_abort(&part.card(), 0, &origin, state, abort)?;
        state.diagnostics.truncate(diagnostics);
        state.pending_xyce_diode_model_warnings.truncate(pending);
        state.library_models.push(LibraryModel {
            name: part.name.to_owned(),
            starts_a_card,
        });
    }
    Ok(())
}

/// The named devices the deck uses and does not define, each once and in the
/// order it first uses them, with whether an `AKO:` card starts from it.
fn left_to_the_library(
    state: &ParseState,
    abort: &dyn AbortSignal,
) -> Result<Vec<(&'static NamedPart, bool)>, ParseWithAbortError> {
    let mut wanted: Vec<(&'static NamedPart, bool)> = Vec::new();
    // A deck of a million transistors names a handful of models.
    let mut seen = FxHashSet::default();
    let elements = (state.elements.iter())
        .chain((state.subcircuits.iter()).flat_map(|subcircuit| subcircuit.elements()));
    for (index, element) in elements.enumerate() {
        poll_parse_abort(abort, index)?;
        let Some((model, is_subcircuit)) = named_model(&element.kind) else {
            continue;
        };
        if seen.insert((model, is_subcircuit))
            && let Some(part) = named_part(model)
            && is_functional_part_type(part.model_type()) == is_subcircuit
            && wanted.iter().all(|(held, _)| held != &part)
        {
            wanted.push((part, false));
        }
    }
    for card in &state.pending_ako_models {
        let Some(part) = named_part(&card.base_name) else {
            continue;
        };
        if starts_from_a_card_of_the_deck(state, card) {
            continue;
        }
        match wanted.iter_mut().find(|(held, _)| held == &part) {
            Some((_, starts_a_card)) => *starts_a_card = true,
            None => wanted.push((part, true)),
        }
    }
    wanted.retain(|(part, _)| !defined_by_the_deck(state, part.name));
    Ok(wanted)
}

/// The model a semiconductor device or an `X` line names, and whether it is
/// the `X` line that does. A name a subcircuit defines for its own elements is
/// already that subcircuit's own by the time the deck is read.
fn named_model(kind: &ElementKind) -> Option<(&str, bool)> {
    match kind {
        ElementKind::Diode { model, .. }
        | ElementKind::Bjt { model, .. }
        | ElementKind::Mosfet { model, .. }
        | ElementKind::Jfet { model, .. }
        | ElementKind::Mesfet { model, .. } => Some((model, false)),
        ElementKind::Subcircuit { subckt_name, .. } => Some((subckt_name, true)),
        _ => None,
    }
}

/// Whether an `AKO:` card finds its base in the subcircuits around it.
fn starts_from_a_card_of_the_deck(state: &ParseState, card: &PendingAkoModel) -> bool {
    card.enclosing_scopes.iter().any(|scope| {
        let local = super::scoping::qualify_local_model_name(scope, &card.base_name);
        (state.models.iter()).any(|model| model.name.eq_ignore_ascii_case(&local))
    })
}

/// Whether the deck, at its top level, defines something called `name`.
fn defined_by_the_deck(state: &ParseState, name: &str) -> bool {
    let named = |other: &str| other.eq_ignore_ascii_case(name);
    (state.models.iter())
        .any(|model| named(&model.name) || bin_family_names(&model.name).any(named))
        || (state.subcircuits.iter()).any(|subcircuit| named(&subcircuit.name))
        || (state.veriloga_includes.iter()).any(|include| include.declared_model_names().any(named))
}

#[cfg(test)]
mod tests {
    use crate::builtin_lib::parts::NAMED_PARTS;
    use crate::config::ExpressionDialect;
    use crate::netlist::{Netlist, NetlistParseOptions, unresolved_device_model_references};

    fn parse(deck: &str) -> Netlist {
        Netlist::parse(deck).expect("the deck parses")
    }

    /// The names the deck took from the library.
    fn taken(netlist: &Netlist) -> Vec<&str> {
        (netlist.library_models().iter())
            .map(|model| model.name.as_str())
            .collect()
    }

    /// The value the deck's card `name` gives `parameter`.
    fn value(netlist: &Netlist, name: &str, parameter: &str) -> Option<f64> {
        let card = (netlist.models.iter()).find(|model| model.name.eq_ignore_ascii_case(name))?;
        (card.params.iter())
            .find(|(held, _)| held.eq_ignore_ascii_case(parameter))
            .map(|(_, value)| *value)
    }

    /// The line that places a device of `group`, naming `model`.
    fn device(group: &str, model: &str) -> String {
        match group {
            "diodes" => format!("D1 a 0 {model}"),
            "bipolar" => format!("Q1 c b 0 {model}"),
            "jfets" => format!("J1 d g 0 {model}"),
            "mesfets" => format!("Z1 d g 0 {model}"),
            "mosfets" => format!("M1 a g 0 {model}"),
            "regulators" => format!("X1 in a out {model}"),
            group => panic!("no line is written here for the group {group}"),
        }
    }

    /// The card is the one the deck would hold if its author had pasted it,
    /// read by the same rules, and nothing in it is reported to an author who
    /// did not write it.
    #[test]
    fn every_named_device_reads_as_its_card_written_in_the_deck_does() {
        let dialects = [ExpressionDialect::default(), ExpressionDialect::Xyce];
        for (part, expression_dialect) in (NAMED_PARTS.iter())
            .flat_map(|part| dialects.into_iter().map(move |dialect| (part, dialect)))
        {
            let parse = |deck: &str| {
                let options = NetlistParseOptions {
                    expression_dialect,
                    ..NetlistParseOptions::default()
                };
                Netlist::parse_with_options(deck, options).expect("the deck parses")
            };
            let line = device(part.group, part.name);
            let named = parse(&format!("by name\n{line}\n.end\n"));
            let written = parse(&format!("written\n{line}\n{}.end\n", part.text));
            assert_eq!(taken(&named), [part.name]);
            assert_eq!(taken(&written), [""; 0]);
            assert_eq!(
                format!("{:?}", named.models),
                format!("{:?}", written.models)
            );
            assert_eq!(
                unresolved_device_model_references(&named).expect("the deck flattens"),
                Vec::new()
            );
            assert!(named.diagnostics.is_empty(), "{:?}", named.diagnostics);
        }
    }

    #[test]
    fn a_name_in_any_case_and_in_a_subcircuit_finds_its_device_once() {
        let netlist = parse(
            "cases\nX1 a cell\nD1 a 0 1n4148\nD2 a 0 1N4148\n\
             .subckt cell a\nD3 a 0 1n4733a\n.ends\n.end\n",
        );
        assert_eq!(taken(&netlist), ["1N4148", "1N4733A"]);
    }

    #[test]
    fn a_deck_that_names_no_shipped_device_takes_nothing() {
        let netlist = parse("none\nD1 a 0 1N4149\nR1 a 0 1N4148\nD2 a 0 D\n.end\n");
        assert_eq!(taken(&netlist), [""; 0]);
        assert_eq!(netlist.models.len(), 0);
    }

    /// Whatever the deck defines under the name, wherever it stands.
    #[test]
    fn what_the_deck_defines_wins() {
        let own = parse("own\nD1 a 0 1N4148\n.model 1n4148 D(IS=5n)\n.end\n");
        assert_eq!(taken(&own), [""; 0]);
        assert_eq!(value(&own, "1N4148", "IS"), Some(5e-9));

        for deck in [
            "local\nX1 a cell\n.subckt cell a\nD1 a 0 1N4148\n.model 1N4148 D(IS=5n)\n.ends\n.end\n",
            "outer\nX1 a cell\n.subckt cell a\n.model 1N4148 D(IS=5n)\nX2 a inner\n\
             .subckt inner a\nD1 a 0 1N4148\n.ends\n.ends\n.end\n",
            "bins\nM1 d g 0 0 2N7002 L=1u W=1u\n.model 2N7002.1 NMOS(LEVEL=1 LMIN=0 LMAX=1)\n.end\n",
            "subcircuit\nM1 d g 0 0 2N7002\n.subckt 2N7002 d g s\nR1 d s 1\n.ends\n.end\n",
        ] {
            assert_eq!(taken(&parse(deck)), [""; 0], "{deck}");
        }
    }

    /// One subcircuit's own card is no definition for the rest of the deck.
    #[test]
    fn a_card_of_one_subcircuit_leaves_the_others_to_the_library() {
        let netlist = parse(
            "scopes\nX1 a own\nX2 a bare\n\
             .subckt own a\nD1 a 0 1N4148\n.model 1N4148 D(IS=5n)\n.ends\n\
             .subckt bare a\nD1 a 0 1N4148\n.ends\n.end\n",
        );
        assert_eq!(taken(&netlist), ["1N4148"]);
        assert_eq!(value(&netlist, "1N4148", "IS"), Some(1.322e-9));
        assert_eq!(value(&netlist, "own::1N4148", "IS"), Some(5e-9));
    }

    #[test]
    fn an_ako_card_starts_from_a_shipped_device() {
        let netlist = parse("ako\nD1 a 0 mine\n.model mine AKO:1N4148 (RS=2)\n.end\n");
        assert_eq!(taken(&netlist), ["1N4148"]);
        assert!(netlist.library_models()[0].starts_a_card);
        assert_eq!(value(&netlist, "mine", "RS"), Some(2.0));
        assert_eq!(value(&netlist, "mine", "IS"), Some(1.322e-9));

        let own = parse(
            "ako\nD1 a 0 mine\n.model mine AKO:1N4148 (RS=2)\n.model 1N4148 D(IS=5n)\n.end\n",
        );
        assert_eq!(taken(&own), [""; 0]);
        assert_eq!(value(&own, "mine", "IS"), Some(5e-9));
    }
}
