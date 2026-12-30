//! Reading on past the cards that do not read, for a check that names each
//! of them at once ([`super::NetlistParseOptions::read_past_refused_cards`]).
//!
//! One bad card must not make the good ones after it look bad. The cards of
//! a block whose opening card was refused are passed over to the card that
//! closes it, a card that reads a name a refused card was to define is
//! refused without a word, and once a card that closes a block is refused
//! nothing after it is told, since what it stands in is no longer known.

use super::*;

/// A card that does not read.
#[derive(Debug)]
pub struct RefusedCard {
    /// Where the card is written.
    pub origin: NetlistSourceLocation,
    /// What it is refused for.
    pub error: ParseError,
}

// A refusal is only read once made; its error may hold an `std::io::Error`, which does not say so.
impl std::panic::RefUnwindSafe for RefusedCard {}

impl std::fmt::Display for RefusedCard {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(out)
    }
}

/// The cards refused so far, and what follows from them.
#[derive(Debug, Default)]
pub(super) struct RefusedCards {
    refusals: Vec<RefusedCard>,
    /// The names, in upper case, the refused cards were to define.
    undefined: HashSet<String>,
    /// The block being passed over, and how many of its kind are open.
    passing: Option<(Block, usize)>,
    /// A card that closes a block was refused.
    lost: bool,
}

/// A block a card opens and another one closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Subcircuit,
    Conditional,
    Machine,
    DataTable,
}

impl Block {
    fn opened_by(head: &str) -> Option<Self> {
        Some(match head {
            ".subckt" => Self::Subcircuit,
            ".if" => Self::Conditional,
            ".data" => Self::DataTable,
            _ if head.starts_with(".mach") => Self::Machine,
            _ => return None,
        })
    }

    fn closed_by(head: &str) -> Option<Self> {
        Some(match head {
            ".ends" => Self::Subcircuit,
            ".endif" => Self::Conditional,
            ".enddata" => Self::DataTable,
            _ if head.starts_with(".endmach") => Self::Machine,
            _ => return None,
        })
    }
}

fn head_of(line: &str) -> String {
    let head = line.split_whitespace().next().unwrap_or_default();
    // `.if(x>1)` opens its block as `.if (x>1)` does.
    head.split('(').next().unwrap_or(head).to_ascii_lowercase()
}

/// The words of `text` a name could be, in upper case.
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|character: char| !(character.is_alphanumeric() || "_.$#!".contains(character)))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
}

/// The names the card `line` defines, in upper case.
fn defined_by(line: &str) -> Vec<String> {
    let head = head_of(line);
    let name_at = |index: usize| {
        line.split_whitespace()
            .nth(index)
            .and_then(|field| words(field).next())
    };
    match head.as_str() {
        ".func" | ".model" | ".subckt" => name_at(1).into_iter().collect(),
        ".meas" | ".measure" => {
            let after_an_analysis = line
                .split_whitespace()
                .nth(1)
                .is_some_and(|word| super::OutputAnalysisKind::from_keyword(word).is_some());
            name_at(1 + usize::from(after_an_analysis))
                .into_iter()
                .collect()
        }
        _ if head.starts_with(".par") || matches!(&*head, ".csparam" | ".global_param") => line
            .match_indices('=')
            .filter_map(|(at, _)| {
                let before = line[..at].trim_end();
                // `f(x)=x*2` defines `f`.
                let before = match before.strip_suffix(')') {
                    Some(call) => call.rsplit_once('(')?.0,
                    None => before,
                };
                words(before.rsplit([' ', '\t', ',']).next()?).last()
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl RefusedCards {
    /// Whether the card or table row `line` is in a block passed over, whose
    /// opening card was refused.
    pub(super) fn passes(&mut self, line: &str) -> bool {
        let Some((block, open)) = &mut self.passing else {
            return false;
        };
        let head = head_of(line);
        if Block::closed_by(&head) == Some(*block) {
            *open -= 1;
            if *open == 0 {
                self.passing = None;
            }
        } else if Block::opened_by(&head) == Some(*block) {
            *open += 1;
        }
        true
    }

    /// Keep `refusal`, that of the card `line`, which left the block it opens
    /// open when `opened`.
    fn refuse(&mut self, line: &str, opened: bool, refusal: RefusedCard) {
        let follows = self.lost || words(line).any(|word| self.undefined.contains(&word));
        self.undefined.extend(defined_by(line));
        let head = head_of(line);
        if Block::closed_by(&head).is_some() || matches!(&*head, ".else" | ".elseif") {
            self.lost = true;
        } else if let Some(block) = Block::opened_by(&head)
            && !opened
        {
            self.passing = Some((block, 1));
        }
        if !follows {
            self.refusals.push(refusal);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.refusals.is_empty()
    }

    /// The refusals, with `rest`, what the rest of the deck was refused for,
    /// when that is at a place of its own and does not follow from them.
    pub(super) fn into_refusals(mut self, rest: Option<ParseError>) -> Vec<RefusedCard> {
        if let Some(error) = rest
            && !self.lost
            && self.passing.is_none()
            && let Some(origin) = error.source_location().filter(|origin| origin.line > 0)
            && !words(&error.to_string()).any(|word| self.undefined.contains(&word))
        {
            let after = |card: &RefusedCard| {
                card.origin.path == origin.path && card.origin.line > origin.line
            };
            let at = self.refusals.iter().position(after);
            let at = at.unwrap_or(self.refusals.len());
            self.refusals.insert(at, RefusedCard { origin, error });
        }
        self.refusals
    }
}

impl ParseState {
    /// Whether any card was refused and read past.
    pub(super) fn has_refused_cards(&self) -> bool {
        self.refused_cards
            .as_ref()
            .is_some_and(|refused| !refused.is_empty())
    }

    /// Whether `line` stands in a block passed over.
    pub(super) fn passes_over(&mut self, line: &str) -> bool {
        self.refused_cards
            .as_mut()
            .is_some_and(|refused| refused.passes(line))
    }

    /// Whether `row` stands in a `.DATA` table passed over.
    pub(super) fn passes_over_data_row(&mut self, row: &str) -> bool {
        self.refused_cards
            .as_mut()
            .filter(|refused| matches!(refused.passing, Some((Block::DataTable, _))))
            .is_some_and(|refused| refused.passes(row))
    }

    /// Read past the card `line` at `origin`, refused for `error`, in a parse
    /// that names every such card; any other stops at it, and each stops when
    /// it is aborted or a limit is reached. `opened` says whether the card
    /// left the block it opens open.
    pub(super) fn read_past(
        &mut self,
        line: &str,
        origin: &NetlistSourceLocation,
        opened: bool,
        error: ParseWithAbortError,
    ) -> Result<(), ParseWithAbortError> {
        match (&mut self.refused_cards, error) {
            (Some(refused), ParseWithAbortError::Parse(error))
                if !matches!(error, ParseError::ResourceLimit(_)) =>
            {
                let origin = origin.clone();
                refused.refuse(line, opened, RefusedCard { origin, error });
                Ok(())
            }
            (_, error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a parse that reads past refused cards refuses `deck` for: each
    /// refusal's line.
    fn refused_lines(deck: &str) -> Vec<usize> {
        let options = NetlistParseOptions {
            read_past_refused_cards: true,
            ..Default::default()
        };
        let line = |card: &RefusedCard| card.origin.line;
        match parse_netlist_with_options(deck, options) {
            Ok(netlist) => netlist.refused_cards.iter().map(line).collect(),
            Err(ParseError::RefusedCards(cards)) => cards.iter().map(line).collect(),
            Err(error) => error.source_location().iter().map(|at| at.line).collect(),
        }
    }

    #[test]
    fn every_card_that_does_not_read_is_refused_at_its_line() {
        let deck = "title\nR1 a\nV1 a 0 1\nC1 a\n.if (1 +\n.endif\nL1 a\nR2 a 0 1k\n.op\n.end\n";
        assert_eq!(refused_lines(deck), [2, 4, 5, 7]);
        assert!(matches!(
            parse_netlist(deck),
            Err(ParseError::Syntax { line: 2, .. })
        ));
    }

    /// A good card is not refused for a bad one before it: one in a block
    /// whose opening card was refused, and one that reads a name a refused
    /// card was to define.
    #[test]
    fn a_refused_card_makes_no_good_card_after_it_bad() {
        for deck in [
            "title\n.param r=(1\nR1 a 0 {r}\n.param s={2*r}\nR2 a 0 {s}\nV1 a 0 1\n.op\n.end\n",
            "title\n.if (1 +\nR1 a\n.if (1)\nR2 a\n.endif\n.else\n.endif\nV1 a 0 1\n.end\n",
            "title\n.data\n1 2 3\n4 5 6\n.enddata\nV1 a 0 1\nR1 a 0 1\n.op\n.end\n",
        ] {
            assert_eq!(refused_lines(deck), [2], "{deck}");
        }
        assert_eq!(
            refused_lines("title\n.subckt\nR1 a\n.ends\nR2 a\nV1 a 0 1\n.end\n"),
            [2, 5],
            "the cards after the block are read"
        );
    }
}
