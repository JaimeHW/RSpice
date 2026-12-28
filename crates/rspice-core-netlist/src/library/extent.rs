//! The lines a definition of a model file takes.
//!
//! The library reader, a run that blanks a definition and every page that
//! shows, edits or compares one read its extent here, so that none of them
//! holds a part of a card the others hold whole.

use std::ops::Range;

/// The lines a definition takes, counted from zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionLines {
    pub lines: Range<usize>,
    /// Whether it ends where it should: a subcircuit at its `.ends`. A
    /// `.model` card always does.
    pub closed: bool,
}

/// The lines the card that starts at line `start` of `lines` takes: through
/// its last `+` line, past the blank and comment lines between them, which
/// no simulator ends a card at.
#[must_use]
pub fn card_lines(lines: &[&str], start: usize) -> Range<usize> {
    let mut end = start + 1;
    for (index, line) in lines.iter().enumerate().skip(end) {
        let text = line.trim_start();
        if text.starts_with('+') {
            end = index + 1;
        } else if !text.starts_with('*')
            && !crate::netlist::strip_semicolon_comment(text)
                .trim()
                .is_empty()
        {
            break;
        }
    }
    start..end
}

/// The lines the definition that starts at line `start` of `lines` takes. A
/// `.subckt` runs through its own `.ends`, past every subcircuit defined
/// inside it. One with no `.ends` runs to the next `.subckt`, to the start or
/// the end of a `.lib` section, or to the end of the text. Any other card is
/// [`card_lines`].
#[must_use]
pub fn definition_lines(lines: &[&str], start: usize) -> DefinitionLines {
    let is = |line: &str, directive: &str| {
        line.split_whitespace()
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case(directive))
    };
    if !lines.get(start).is_some_and(|first| is(first, ".subckt")) {
        return DefinitionLines {
            lines: card_lines(lines, start),
            closed: true,
        };
    }
    subcircuit_lines(
        lines,
        start,
        |line| is(line, ".subckt"),
        |line| is(line, ".ends"),
    )
}

/// The lines the subcircuit whose header is line `start` takes, where `opens`
/// tells a header and `closes` the card that ends one.
pub(super) fn subcircuit_lines(
    lines: &[&str],
    start: usize,
    opens: impl Fn(&str) -> bool,
    closes: impl Fn(&str) -> bool,
) -> DefinitionLines {
    let mut depth = 1_usize;
    // The first subcircuit after the header. With the header's own end
    // missing it stands on its own, for all a reader can tell.
    let mut next = None;
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate().skip(start + 1) {
        if opens(line) {
            depth += 1;
            next = next.or(Some(index));
        } else if closes(line) {
            depth -= 1;
            if depth == 0 {
                return DefinitionLines {
                    lines: start..index + 1,
                    closed: true,
                };
            }
        } else if bounds_section(line) {
            end = index;
            break;
        }
    }
    DefinitionLines {
        lines: start..next.unwrap_or(end),
        closed: false,
    }
}

/// Whether `line` opens or closes a `.lib` section. A `.lib` card that names
/// a file reads one there and bounds nothing.
fn bounds_section(line: &str) -> bool {
    let line = line.trim_start();
    line.get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case(".endl"))
        || crate::netlist::parse_lib_directive(line).is_some_and(|(_, section)| section.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(source: &str, start: usize) -> (Range<usize>, bool) {
        let lines = source.lines().collect::<Vec<_>>();
        let taken = definition_lines(&lines, start);
        (taken.lines, taken.closed)
    }

    #[test]
    fn a_card_takes_every_line_that_continues_it() {
        let source = ".model nmos nmos level=54\n\n* threshold\n+ vth0=0.4\n; note\n+ u0=0.05\n\
                      \n* the next card\n.model pmos pmos level=54\n";
        assert_eq!(taken(source, 0), (0..6, true));
        assert_eq!(taken(source, 8), (8..9, true));
    }

    #[test]
    fn a_subcircuit_takes_the_ones_defined_inside_it() {
        let source = ".SUBCKT outer a b\n.subckt inner a b\nR1 a b 1k\n.ends inner\n\
                      .lib \"cards.lib\" tt\nX1 a b inner\n.ENDS outer\nR2 a b 1k\n";
        assert_eq!(taken(source, 0), (0..7, true));
        assert_eq!(taken(source, 1), (1..4, true));
    }

    #[test]
    fn a_subcircuit_left_open_stops_at_its_section() {
        let source = ".lib tt\n.subckt open a b\nR1 a b 1k\n.endl tt\n.lib ff\n.ends\n";
        assert_eq!(taken(source, 1), (1..3, false));
        assert_eq!(taken(".subckt open a b\nR1 a b 1k\n", 0), (0..2, false));
    }

    #[test]
    fn a_subcircuit_left_open_stops_at_the_next_one() {
        let source = ".subckt open a b\nR1 a b 1k\n.subckt too a b\nR1 a b 1k\n\
                      .subckt outer a b\n.subckt inner a b\n.ends\nX1 a b inner\n.ends\n\
                      .subckt last a b\n.ends\n";
        assert_eq!(taken(source, 0), (0..2, false));
        assert_eq!(taken(source, 2), (2..4, false));
        assert_eq!(taken(source, 4), (4..9, true));
    }
}
