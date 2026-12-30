//! The cards an error of a deck's expansion, or of the build after it, is
//! about.
//!
//! By then a part is one of the expanded deck: it has a name (`X1.R1`) and
//! no line. The parse filed the line of every card, so the card is looked up
//! by the part's name once there is an error to place, and nothing is carried
//! through the expansion for it.

use std::hash::{DefaultHasher, Hasher};
use std::path::PathBuf;

use super::{ModelDef, Netlist, NetlistSourceLocation, ParseError};

/// Where the card an error is about is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPlace {
    /// The card itself: a part's, a model's or a parameter's.
    pub card: NetlistSourceLocation,
    /// What reads that card, by its name in the expanded deck, and its own
    /// card: the instance whose subcircuit holds it, or the part that uses
    /// the model.
    pub used_by: Option<(String, NetlistSourceLocation)>,
}

impl CardPlace {
    /// `message`, about `part`, saying the part's name where it does not, and
    /// what reads the card.
    pub fn words(&self, part: &str, message: &str) -> String {
        let used_by = self.used_by.as_ref();
        let named = says(message, part) || used_by.is_some_and(|(name, _)| name == part);
        let part = if named {
            String::new()
        } else {
            format!("{part}: ")
        };
        let used_by = used_by.map_or_else(String::new, |(name, card)| {
            format!(" (used by {name} at {card})")
        });
        format!("{part}{message}{used_by}")
    }

    /// `text` where it ends as [`Self::words`] does: the words before that,
    /// what reads the card, by its name in the expanded deck, and its own
    /// card.
    pub fn read_by(text: &str) -> Option<(&str, &str, NetlistSourceLocation)> {
        let (before, reader) = text.strip_suffix(')')?.rsplit_once(" (used by ")?;
        let (name, card) = reader.split_once(" at ")?;
        let card = match card.strip_prefix("line ") {
            Some(line) => NetlistSourceLocation::in_memory(line.parse().ok()?),
            None => {
                let (path, line) = card.rsplit_once(':')?;
                NetlistSourceLocation::in_file(path, line.parse().ok()?)
            }
        };
        Some((before, name, card))
    }

    /// `text`, which may end as [`Self::words`] does, with the line of the
    /// card it names there said as `say` says it, or left out where that is
    /// nothing.
    pub fn with_reader_line(text: &str, say: impl Fn(usize) -> Option<String>) -> String {
        match Self::read_by(text) {
            Some((before, name, card)) if card.path.is_none() => {
                let at = say(card.line).map_or_else(String::new, |card| format!(" at {card}"));
                format!("{before} (used by {name}{at})")
            }
            _ => text.to_owned(),
        }
    }

    /// [`Self::words`] after the card's file and line.
    pub fn message(&self, part: &str, message: &str) -> String {
        format!("{}: {}", self.card, self.words(part, message))
    }
}

/// Whether `message` holds the name `part`, whole and in either case.
fn says(message: &str, part: &str) -> bool {
    let (message, part) = (message.to_ascii_uppercase(), part.to_ascii_uppercase());
    let in_a_name = |c: char| c.is_alphanumeric() || "_.:#".contains(c);
    message.match_indices(&part).any(|(at, _)| {
        let after = message[at + part.len()..].trim_start_matches(['.', ':']);
        !message[..at].ends_with(in_a_name) && !after.starts_with(in_a_name)
    })
}

/// An error of a deck's expansion, at the card it is about.
#[derive(Debug)]
pub struct CardError {
    pub place: CardPlace,
    /// The part that could not be expanded, by its name in the expanded deck.
    pub part: String,
    pub error: ParseError,
}

impl CardError {
    /// What is wrong, without the file and line of the card.
    pub fn words(&self) -> String {
        self.place.words(&self.part, &self.error.to_string())
    }
}

impl std::fmt::Display for CardError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.place.card, self.words())
    }
}

impl std::error::Error for CardError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// A value of a `.MODEL` card that the instance reading the card cannot give
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelValueError {
    /// The card's name as the deck files it.
    pub model: String,
    pub message: String,
}

impl ModelValueError {
    pub(super) fn of(model: &ModelDef, message: String) -> ParseError {
        ParseError::ModelValue(Box::new(Self {
            model: model.name.clone(),
            message,
        }))
    }
}

/// Where the cards were read whose expressions are evaluated after the parse:
/// `.MODEL` cards, and the `.PARAM` cards of subcircuits.
///
/// A model library has more of them than a deck has parts, so a card is two
/// numbers here: its line, and which of the deck's few files holds it, under
/// the hash of its name.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExpressionOrigins {
    files: Vec<Option<PathBuf>>,
    cards: rustc_hash::FxHashMap<u64, (u32, u32)>,
}

impl ExpressionOrigins {
    /// Note where `model` was read, if one of its values is an expression.
    pub(super) fn note_model(&mut self, model: &ModelDef, origin: &NetlistSourceLocation) {
        if !(model.expr_params.is_empty() && model.real_vector_expr_params.is_empty()) {
            self.note(key("", &model.name), origin);
        }
    }

    /// Note where `subcircuit` gives its parameter `name` an expression.
    pub(super) fn note_parameter(
        &mut self,
        subcircuit: &str,
        name: &str,
        origin: &NetlistSourceLocation,
    ) {
        self.note(key(subcircuit, name), origin);
    }

    fn note(&mut self, card: u64, origin: &NetlistSourceLocation) {
        // The card before this one was most likely in the same file.
        let file = self.files.iter().rposition(|file| *file == origin.path);
        let file = file.unwrap_or_else(|| {
            self.files.push(origin.path.clone());
            self.files.len() - 1
        });
        if let (Ok(file), Ok(line)) = (u32::try_from(file), u32::try_from(origin.line)) {
            self.cards.insert(card, (file, line));
        }
    }

    fn at(&self, card: u64) -> Option<NetlistSourceLocation> {
        let (file, line) = *self.cards.get(&card)?;
        Some(NetlistSourceLocation {
            path: self.files.get(file as usize)?.clone(),
            line: line as usize,
        })
    }
}

/// The hash of `name`, defined in `subcircuit` or, when that is empty, a
/// model's own.
fn key(subcircuit: &str, name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    for part in [subcircuit, name] {
        for byte in part.bytes() {
            hasher.write_u8(byte.to_ascii_uppercase());
        }
        hasher.write_u8(0);
    }
    hasher.finish()
}

impl Netlist {
    /// Where the part `part` of the expanded deck (`X1.X2.R1`) is written.
    /// None for a part no card of the deck stands behind.
    pub fn place_of_part(&self, part: &str) -> Option<CardPlace> {
        super::InstanceBodies::new(self).place_of(part)
    }

    /// Where the `.MODEL` card `name` is written, if one of its values is an
    /// expression, which is the only thing about it that can fail once it is
    /// read.
    pub fn place_of_model(&self, name: &str) -> Option<NetlistSourceLocation> {
        self.expression_origins.at(key("", name))
    }

    /// `error` of an expansion, moved from the part it was met at to the model
    /// or parameter card that is wrong.
    pub(super) fn at_the_wrong_card(&self, mut error: ParseError) -> ParseError {
        if let ParseError::AtCard(at) = &mut error {
            let card = match &at.error {
                ParseError::ModelValue(value) => self.place_of_model(&value.model),
                ParseError::UnresolvedSubcircuitParameter(value) => self
                    .expression_origins
                    .at(key(&value.subcircuit_name, &value.parameter_name)),
                _ => None,
            };
            if let Some(card) = card {
                let reader = std::mem::replace(&mut at.place.card, card);
                at.place.used_by = Some((at.part.clone(), reader));
            }
        }
        error
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Netlist, flatten_netlist_with_models};
    use super::{CardPlace, NetlistSourceLocation};

    /// Each error of an expansion leads with the card that is wrong and names
    /// the part, and for a card inside a subcircuit the instance and its line.
    #[test]
    fn an_expansion_error_names_the_card_and_the_instance_that_reads_it() {
        for (body, said) in [
            (
                "X1 in 0 nosub\n",
                "line 3: Subcircuit NOSUB has not been defined for instance X1",
            ),
            (
                ".subckt s a b\nR1 a b {zz}\n.ends\nX1 in 0 s\n",
                "line 4: X1.R1: Undefined parameter: ZZ (used by X1 at line 6)",
            ),
            (
                ".subckt s a b\nR1 a b {zz}\n.ends\n.subckt t a b\nX2 a b s\n.ends\nX1 in 0 t\n",
                "line 4: X1.X2.R1: Undefined parameter: ZZ (used by X1.X2 at line 7)",
            ),
            (
                ".subckt s a b\n.model d1 d(is={qq})\nD1 a b d1\n.ends\nX1 in 0 s\n",
                "line 4: ",
            ),
            (
                ".subckt s a b\n.param k={2*qq}\nR1 a b {k}\n.ends\nX1 in 0 s\n",
                "line 4: Unable to resolve parameter K",
            ),
        ] {
            let deck = format!("title\nV1 in 0 1\n{body}.op\n.end\n");
            let netlist = Netlist::parse(&deck).expect("the deck reads");
            let error = flatten_netlist_with_models(&netlist).expect_err("an unknown name");
            let words = error.to_string();
            assert!(words.starts_with(said), "{words}");
        }
    }

    /// What the words end with is told apart again: the reader and its card,
    /// in a file whose name may hold anything.
    #[test]
    fn the_reader_of_a_card_is_told_from_the_words_that_name_it() {
        let card = NetlistSourceLocation::in_file("C:/my (old) parts/a at b.cir", 4);
        let place = CardPlace {
            card: NetlistSourceLocation::in_memory(1),
            used_by: Some(("X1".to_owned(), card.clone())),
        };
        let words = place.words("X1.R1", "Undefined parameter: ZZ (used by hand)");
        assert_eq!(
            CardPlace::read_by(&words),
            Some(("X1.R1: Undefined parameter: ZZ (used by hand)", "X1", card))
        );
        assert_eq!(CardPlace::read_by("No value (used by hand)"), None);
        assert_eq!(CardPlace::read_by("No value."), None);
    }

    #[test]
    fn a_model_in_a_subcircuit_is_named_with_the_part_that_uses_it() {
        let deck = "title\nV1 in 0 1\n.subckt s a b\n.model d1 d(is={qq})\nD1 a b d1\n.ends\n\
                    X1 in 0 s\n.op\n.end\n";
        let netlist = Netlist::parse(deck).expect("the deck reads");
        let words = flatten_netlist_with_models(&netlist)
            .expect_err("QQ is defined nowhere")
            .to_string();
        assert!(words.ends_with(" (used by X1.D1 at line 5)"), "{words}");
    }

    /// A part of the expanded deck is found where it is written, whatever the
    /// expansion added to its name.
    #[test]
    fn a_part_of_the_expanded_deck_is_found_at_its_card() {
        let deck = "title\n.subckt s a b\nR1 a b 1\n.ends\n.subckt t a b\nX2 a b s\n.ends\n\
                    X1 in 0 t\nV1 in 0 1\n.end\n";
        let netlist = Netlist::parse(deck).expect("the deck reads");
        let place = |part: &str| {
            let place = netlist.place_of_part(part)?;
            Some((
                place.card.line,
                place.used_by.map(|(name, card)| (name, card.line)),
            ))
        };
        assert_eq!(place("V1"), Some((9, None)));
        assert_eq!(place("x1.x2.r1"), Some((3, Some(("x1.x2".to_owned(), 6)))));
        assert_eq!(place("X1.X2"), Some((6, Some(("X1".to_owned(), 8)))));
        assert_eq!(
            place("X1#M2.X2.R1"),
            Some((3, Some(("X1.X2".to_owned(), 6))))
        );
        assert_eq!(place("V1:meter"), Some((9, None)));
        assert_eq!(place("R9"), None);
    }
}
