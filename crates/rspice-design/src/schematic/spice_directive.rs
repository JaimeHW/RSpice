//! What a SPICE directive note may hold.
//!
//! A directive note's lines join the netlist of the design it is drawn in,
//! as written. The plan owns analyses and sweeps, so a card the engine reads
//! as one is refused on its line, never dropped; `.temp` is the one such card
//! a note may carry, as the temperature of a design whose plan states none.
//! An `.end` would hide every card after the note, so it is refused too.

use std::fmt;

/// The analysis cards a typed line can be written into the plan from.
pub const PLAN_ANALYSIS_CARDS: [&str; 6] = [".op", ".tran", ".ac", ".dc", ".noise", ".tf"];

/// Why one line of a directive note cannot join the netlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectiveRefusal {
    /// An analysis, which belongs to the plan.
    Analysis,
    /// A sweep or a Monte Carlo run, which belongs to the plan's run set.
    Sweep,
    /// `.end`, which would end the netlist at the note.
    End,
    /// A `+` line with no line of the note above it to continue.
    Continuation,
}

/// A line of a directive note the netlist cannot take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedDirectiveLine {
    /// The note's line, counted from 1.
    pub line: usize,
    /// The card's keyword, lower case (`.tran`).
    pub keyword: String,
    /// The card on one line, with its continuations and without comments.
    pub card: String,
    pub refusal: DirectiveRefusal,
}

impl RefusedDirectiveLine {
    /// Whether "Add to the plan" can write this card into the plan as the
    /// Analyses page would.
    pub fn adds_to_plan(&self) -> bool {
        self.refusal == DirectiveRefusal::Analysis
            && PLAN_ANALYSIS_CARDS.contains(&self.keyword.as_str())
    }

    /// What is wrong with the line, without where it is.
    pub fn reason(&self) -> String {
        let keyword = &self.keyword;
        match self.refusal {
            DirectiveRefusal::Analysis if self.adds_to_plan() => {
                format!("{keyword} is an analysis, and the test owns analyses")
            }
            DirectiveRefusal::Analysis => format!(
                "{keyword} is an analysis, and the test owns analyses: add it in Simulate ▸ Analyses"
            ),
            DirectiveRefusal::Sweep => format!(
                "{keyword} is a sweep, and the test owns sweeps: set it in Simulate ▸ Corners & sweeps"
            ),
            DirectiveRefusal::End => "the netlist would end at this .end: delete it".to_owned(),
            DirectiveRefusal::Continuation => {
                "a + line continues the line above it, and this note has none".to_owned()
            }
        }
    }
}

impl fmt::Display for RefusedDirectiveLine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Line {}: {}", self.line, self.reason())
    }
}

/// The dot card a line starts, lower case: `.param` for `.PARAM R=1k`. A
/// comment, a continuation or an element card starts none.
pub fn directive_keyword(line: &str) -> Option<String> {
    let word = line.split_whitespace().next()?;
    word.starts_with('.').then(|| word.to_ascii_lowercase())
}

/// The nodes the `.global` cards of `text` share across the whole design,
/// in order.
pub fn global_card_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_card = false;
    for line in text.lines() {
        let line = line.split(';').next().unwrap_or_default().trim();
        let words = match line.strip_prefix('+') {
            Some(rest) if in_card => rest,
            Some(_) => continue,
            None => {
                if line.is_empty() || line.starts_with('*') {
                    continue;
                }
                in_card = directive_keyword(line).as_deref() == Some(".global");
                if !in_card {
                    continue;
                }
                line.split_once(char::is_whitespace)
                    .map_or("", |(_, words)| words)
            }
        };
        names.extend(
            words
                .split(|character: char| character.is_whitespace() || character == ',')
                .filter(|word| !word.is_empty())
                .map(str::to_owned),
        );
    }
    names
}

/// The lines that carry on the card at `card`, each by its place in `lines`:
/// those that start with `+` before the next card. A comment or an empty line
/// between them ends nothing.
fn continuations<'a>(lines: &'a [&str], card: usize) -> impl Iterator<Item = usize> + 'a {
    (card + 1..lines.len())
        .map_while(|at| {
            let line = lines[at].trim_start();
            let carries_on = line.starts_with('+');
            (carries_on || line.is_empty() || line.starts_with(['*', ';']))
                .then_some((at, carries_on))
        })
        .filter_map(|(at, carries_on)| carries_on.then_some(at))
}

/// Every card of `text` a directive note may not hold, on the line it starts.
pub fn refused_directive_lines(text: &str) -> Vec<RefusedDirectiveLine> {
    let lines = text.lines().collect::<Vec<_>>();
    let card = |at: usize| {
        let words = |line: &str| {
            let line = line.split(';').next().unwrap_or_default().trim();
            line.strip_prefix('+').unwrap_or(line).trim().to_owned()
        };
        std::iter::once(at)
            .chain(continuations(&lines, at))
            .map(|at| words(lines[at]))
            .filter(|words| !words.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    // The first card of the note, which a `+` cannot start: there it would carry on whatever the
    // netlist holds above the note.
    let first = lines.iter().position(|line| {
        let line = line.trim_start();
        !line.is_empty() && !line.starts_with(['*', ';'])
    });
    (lines.iter().enumerate())
        .filter_map(|(index, line)| {
            if first == Some(index) && line.trim_start().starts_with('+') {
                return Some(RefusedDirectiveLine {
                    line: index + 1,
                    keyword: "+".to_owned(),
                    card: line.trim().to_owned(),
                    refusal: DirectiveRefusal::Continuation,
                });
            }
            let keyword = directive_keyword(line)?;
            let refusal = if keyword == ".end" {
                DirectiveRefusal::End
            } else if keyword == ".temp" || !rspice_core::netlist::is_analysis_directive(&keyword) {
                return None;
            } else if matches!(keyword.as_str(), ".step" | ".mc") {
                DirectiveRefusal::Sweep
            } else {
                DirectiveRefusal::Analysis
            };
            Some(RefusedDirectiveLine {
                line: index + 1,
                keyword,
                card: card(index),
                refusal,
            })
        })
        .collect()
}

/// `text` without the card that starts on its line `line` (counted from 1),
/// as when that card has gone to the plan.
pub fn without_card(text: &str, line: usize) -> String {
    let lines = text.lines().collect::<Vec<_>>();
    let card = line.saturating_sub(1);
    let gone = std::iter::once(card)
        .chain(continuations(&lines, card))
        .collect::<Vec<_>>();
    (lines.iter().enumerate())
        .filter(|(at, _)| !gone.contains(at))
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyses_sweeps_and_end_are_refused_on_their_lines_and_temp_is_carried() {
        let refused = refused_directive_lines(
            "* start-up\n.param r=1k\n  .TRAN 1n 1u\n.temp 85\n.step param r 1k 2k 1k\n.four 1k v(out)\n.end",
        );
        let lines = refused
            .iter()
            .map(|refused| {
                (
                    refused.line,
                    refused.keyword.as_str(),
                    refused.adds_to_plan(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                (3, ".tran", true),
                (5, ".step", false),
                (6, ".four", false),
                (7, ".end", false)
            ]
        );
        assert_eq!(
            refused[0].to_string(),
            "Line 3: .tran is an analysis, and the test owns analyses"
        );
        assert_eq!(refused[0].card, ".TRAN 1n 1u");
        assert_eq!(
            refused[1].to_string(),
            "Line 5: .step is a sweep, and the test owns sweeps: set it in Simulate ▸ Corners & sweeps"
        );
    }

    #[test]
    fn a_note_cannot_start_with_a_continuation() {
        let refused = refused_directive_lines("* load\n\n + m=2\n.param r=1k\n+ c=1n");
        assert_eq!(
            refused.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["Line 3: a + line continues the line above it, and this note has none"]
        );
        assert!(!refused[0].adds_to_plan());
        assert_eq!(refused_directive_lines(".model d d is=1f\n+ n=1.1"), []);
    }

    #[test]
    fn a_global_card_lists_its_nodes_across_its_continuations() {
        assert_eq!(
            global_card_names(
                ".param r=1k\n+ x=2\n.GLOBAL vdd, vss ; rails\n* a comment\n+ clk\n.ic v(a)=1\n+ v(b)=2"
            ),
            ["vdd", "vss", "clk"]
        );
    }

    #[test]
    fn a_card_gone_to_the_plan_leaves_the_other_lines_as_they_were() {
        assert_eq!(
            without_card(".param r=1k\n.tran 1n 1u\n.ic v(out)=1", 2),
            ".param r=1k\n.ic v(out)=1"
        );
    }

    /// A card goes to the plan whole, and none of its lines is left to carry
    /// on the card above it.
    #[test]
    fn a_card_takes_the_lines_that_carry_it_on() {
        let note = ".param r=1k\n+ c=1n\n.tran 0 10m ; long\n* the step\n+ 0 1u\n\n+ uic\n.ic v(out)=1\n+ v(in)=0";
        let refused = refused_directive_lines(note);
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].card, ".tran 0 10m 0 1u uic");
        assert_eq!(
            without_card(note, refused[0].line),
            ".param r=1k\n+ c=1n\n* the step\n\n.ic v(out)=1\n+ v(in)=0"
        );
    }
}
