//! Which names a subcircuit reads get their values from its instances, over
//! the whole deck.
//!
//! An `.if` in a subcircuit may be decided once, as its card is read, only if
//! no instance can change what its condition reads. The parser sees the
//! subcircuit's own cards as it reaches them; what the X lines set, and what
//! the subcircuits those lines stand in define (an instance reads the names
//! of the one that holds it), can follow later in the deck. This scan finds
//! those ahead of the first card. It matches words, not grammar, and errs
//! toward calling a name an instance's: such a condition is then decided per
//! instance, which gives every instance the same answer when nothing differs.

use rustc_hash::{FxHashMap, FxHashSet};

use super::{ParseWithAbortError, poll_parse_abort};
use crate::abort_signal::AbortSignal;

/// What the instances of a deck's subcircuits give them.
#[derive(Debug, Default)]
pub(super) struct InstanceNames {
    definitions: Vec<Definition>,
    /// The definitions of each name, in upper case.
    by_name: FxHashMap<String, Vec<usize>>,
    /// The X lines that name each subcircuit, by its name in upper case.
    callers: FxHashMap<String, Callers>,
}

#[derive(Debug)]
struct Definition {
    /// The definition whose body this one stands in.
    parent: Option<usize>,
    name: String,
    /// Every parameter and function its cards define, in upper case.
    own: FxHashSet<String>,
}

/// The X lines that name one subcircuit.
#[derive(Debug, Default)]
struct Callers {
    /// Every parameter they set, in upper case.
    set: FxHashSet<String>,
    /// The definitions they stand in.
    within: FxHashSet<usize>,
    /// Whether one stands at the top level.
    at_top: bool,
}

impl InstanceNames {
    /// Scan the deck's physical lines from `body_start`. `None` when no
    /// `.if` stands inside a subcircuit, so that nothing asks.
    pub(super) fn scan(
        lines: &[&str],
        body_start: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, ParseWithAbortError> {
        if !has_conditional_in_subcircuit(lines, body_start, abort)? {
            return Ok(None);
        }
        let mut found = Self::default();
        found.read_definitions(lines, body_start, abort)?;
        found.read_instances(lines, body_start, abort)?;
        Ok(Some(found))
    }

    fn read_definitions(
        &mut self,
        lines: &[&str],
        body_start: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let mut open = Vec::new();
        for_each_card(lines, body_start, abort, |card| match card.kind {
            Kind::Subcircuit => {
                let name = card.words().nth(1).unwrap_or_default();
                let index = self.definitions.len();
                self.by_name.entry(name.clone()).or_default().push(index);
                self.definitions.push(Definition {
                    parent: open.last().copied(),
                    name,
                    own: card.assigned().collect(),
                });
                open.push(index);
            }
            Kind::Ends => {
                open.pop();
            }
            Kind::Definition => {
                if let Some(&index) = open.last() {
                    let own = &mut self.definitions[index].own;
                    own.extend(card.words().nth(1));
                    own.extend(card.assigned());
                }
            }
            Kind::Instance => {}
        })
    }

    fn read_instances(
        &mut self,
        lines: &[&str],
        body_start: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let mut open = Vec::new();
        let mut next = 0;
        for_each_card(lines, body_start, abort, |card| match card.kind {
            Kind::Subcircuit => {
                open.push(next);
                next += 1;
            }
            Kind::Ends => {
                open.pop();
            }
            Kind::Definition => {}
            Kind::Instance => {
                for word in card.words().skip(1) {
                    if self.by_name.contains_key(&word) {
                        let callers = self.callers.entry(word).or_default();
                        callers.within.extend(open.last());
                        callers.at_top |= open.is_empty();
                        callers.set.extend(card.assigned());
                    }
                }
            }
        })
    }

    /// Whether an instance of `subcircuit` can read `name` from its own line
    /// or from a subcircuit that holds it. What `subcircuit` and those its
    /// definition stands in define themselves is not counted: the parser has
    /// that at hand.
    pub(super) fn gives(&self, subcircuit: &str, name: &str) -> bool {
        let name = name.to_ascii_uppercase();
        let subcircuit = subcircuit.to_ascii_uppercase();
        let lexical: FxHashSet<usize> = self
            .by_name
            .get(&subcircuit)
            .into_iter()
            .flatten()
            .flat_map(|&definition| self.enclosing(definition))
            .collect();
        let mut seen = FxHashSet::default();
        let mut pending = vec![subcircuit.as_str()];
        while let Some(callee) = pending.pop() {
            if !seen.insert(callee) {
                continue;
            }
            let Some(callers) = self.callers.get(callee) else {
                continue;
            };
            if callers.set.contains(&name) {
                return true;
            }
            for holder in callers
                .within
                .iter()
                .flat_map(|&caller| self.enclosing(caller))
            {
                let definition = &self.definitions[holder];
                if !lexical.contains(&holder) && definition.own.contains(&name) {
                    return true;
                }
                pending.push(&definition.name);
            }
        }
        false
    }

    /// Whether the deck has an instance of `subcircuit`: an X line at the top
    /// level, or in a subcircuit that has one.
    pub(super) fn places(&self, subcircuit: &str) -> bool {
        let subcircuit = subcircuit.to_ascii_uppercase();
        let mut seen = FxHashSet::default();
        let mut pending = vec![subcircuit.as_str()];
        while let Some(callee) = pending.pop() {
            let Some(callers) = self.callers.get(callee).filter(|_| seen.insert(callee)) else {
                continue;
            };
            if callers.at_top {
                return true;
            }
            let holders = callers.within.iter();
            pending.extend(holders.map(|&holder| self.definitions[holder].name.as_str()));
        }
        false
    }

    /// `definition`, and every definition it stands in.
    fn enclosing(&self, definition: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(definition), |&index| self.definitions[index].parent)
    }
}

/// Whether an `.if` stands between a `.subckt` and its `.ends`.
fn has_conditional_in_subcircuit(
    lines: &[&str],
    body_start: usize,
    abort: &dyn AbortSignal,
) -> Result<bool, ParseWithAbortError> {
    let mut depth = 0usize;
    for (index, line) in lines.iter().enumerate().skip(body_start) {
        poll_parse_abort(abort, index)?;
        let line = line.trim_start().as_bytes();
        if line.first() != Some(&b'.') {
            continue;
        }
        if starts_word(line, b".if") && depth > 0 {
            return Ok(true);
        } else if starts_word(line, b".subckt") {
            depth += 1;
        } else if starts_word(line, b".ends") {
            depth = depth.saturating_sub(1);
        }
    }
    Ok(false)
}

fn starts_word(line: &[u8], word: &[u8]) -> bool {
    line.get(..word.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(word))
        && !line
            .get(word.len())
            .is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_')
}

#[derive(Clone, Copy)]
enum Kind {
    Subcircuit,
    Ends,
    /// A `.PARAM` or `.FUNC` card.
    Definition,
    /// An X line.
    Instance,
}

impl Kind {
    fn of(line: &str) -> Option<Self> {
        let line = line.as_bytes();
        match line.first()? {
            b'x' | b'X' => Some(Self::Instance),
            b'.' if starts_word(line, b".subckt") => Some(Self::Subcircuit),
            b'.' if starts_word(line, b".ends") => Some(Self::Ends),
            b'.' if [
                &b".param"[..],
                b".params",
                b".parameters",
                b".csparam",
                b".func",
            ]
            .iter()
            .any(|word| starts_word(line, word)) =>
            {
                Some(Self::Definition)
            }
            _ => None,
        }
    }
}

/// One card, its `+` lines included.
struct Card<'a> {
    kind: Kind,
    lines: &'a [&'a str],
}

impl Card<'_> {
    /// Its words in upper case, the card's own name first.
    fn words(&self) -> impl Iterator<Item = String> + '_ {
        self.lines
            .iter()
            .filter(|line| !line.trim_start().starts_with('*'))
            .flat_map(|line| line.split(separates))
            .filter(|word| !word.is_empty() && *word != "+")
            .map(|word| word.trim_start_matches('+').to_ascii_uppercase())
    }

    /// Every name it writes `=` after, in upper case.
    fn assigned(&self) -> impl Iterator<Item = String> + '_ {
        let written = self
            .lines
            .iter()
            .filter(|line| !line.trim_start().starts_with('*'));
        written.flat_map(|line| {
            line.match_indices('=').filter_map(|(at, _)| {
                let before = &line[..at];
                if before.ends_with(['=', '<', '>', '!']) || line[at + 1..].starts_with('=') {
                    return None;
                }
                let name = before.trim_end().rsplit(separates).next()?;
                let name = name.trim_start_matches('+');
                (!name.is_empty()).then(|| name.to_ascii_uppercase())
            })
        })
    }
}

fn separates(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '{' | '}' | ',' | '=' | '\'' | '"')
}

/// Call `visit` with each card of a [`Kind`], in deck order.
fn for_each_card(
    lines: &[&str],
    body_start: usize,
    abort: &dyn AbortSignal,
    mut visit: impl FnMut(Card<'_>),
) -> Result<(), ParseWithAbortError> {
    let mut index = body_start;
    while index < lines.len() {
        poll_parse_abort(abort, index)?;
        let first = index;
        index += 1;
        let Some(kind) = Kind::of(lines[first].trim_start()) else {
            continue;
        };
        let continued = lines[index..]
            .iter()
            .take_while(|line| {
                let line = line.trim_start();
                line.is_empty() || line.starts_with(['+', '*'])
            })
            .count();
        index += continued;
        visit(Card {
            kind,
            lines: &lines[first..index],
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::NoAbort;

    fn scan(deck: &str) -> Option<InstanceNames> {
        let lines = deck.lines().collect::<Vec<_>>();
        InstanceNames::scan(&lines, 1, &NoAbort).expect("the scan completes")
    }

    #[test]
    fn a_deck_with_no_conditional_in_a_subcircuit_is_not_scanned() {
        let outside =
            "t\n.if (K==1)\n.subckt cell a b\nR1 a b 1k\n.ends\n.endif\nX1 a 0 cell K=2\n";
        assert!(scan(outside).is_none());
    }

    #[test]
    fn an_x_line_gives_the_names_it_sets_on_any_of_its_lines() {
        let names = scan(
            "t\nX1 a 0 cell W = 2\n+ L=3\nX2 a 0 other K=5\n.subckt cell a b\n.if (W>1)\n.endif\n.ends\n\
             .subckt other a b\n.ends\n",
        )
        .unwrap();
        assert!(names.gives("cell", "w"));
        assert!(names.gives("CELL", "L"));
        assert!(!names.gives("cell", "K"));
    }

    #[test]
    fn a_subcircuit_has_an_instance_when_an_x_line_leads_to_it_from_the_top() {
        let names = scan(
            "t\nX1 a 0 outer\n.subckt outer a b\nX1 a b cell\n.ends\n\
             .subckt cell a b\n.if (K==1)\n.endif\n.ends\n\
             .subckt spare a b\nX1 a b part\n.ends\n.subckt part a b\nX1 a b spare\n.ends\n",
        )
        .unwrap();
        assert!(names.places("OUTER") && names.places("cell"));
        assert!(!names.places("spare") && !names.places("part"));
    }

    #[test]
    fn an_instance_reads_the_names_of_the_subcircuits_that_hold_it() {
        let names = scan(
            "t\n.subckt outer a b\n.param K=1\nX1 a b middle\n.ends\n\
             .subckt middle a b M=1\nX1 a b cell\n.ends\n\
             .subckt cell a b\n.if (K==1)\n.endif\n.ends\nX1 a 0 outer Z=1\n",
        )
        .unwrap();
        for given in ["K", "M", "Z"] {
            assert!(names.gives("cell", given), "{given}");
        }
        assert!(
            !names.gives("middle", "M"),
            "its own names are the parser's"
        );
    }

    #[test]
    fn a_nested_definition_reads_its_holders_constants_as_the_parser_does() {
        let names = scan(
            "t\n.subckt outer a b\n.param K=1\n.subckt cell a b\n.if (K==1)\n.endif\n.ends\n\
             X1 a b cell\n.ends\nX1 a 0 outer W={2==2}\n",
        )
        .unwrap();
        assert!(!names.gives("cell", "K"));
        assert!(names.gives("cell", "W"));
    }
}
