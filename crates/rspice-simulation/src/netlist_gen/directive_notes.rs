//! SPICE directive notes, written into the deck of the design they are
//! drawn in.
//!
//! A note's lines are written as they stand, between an opening comment that
//! names the note and its cell view and a closing one, so any line of the
//! deck between the two reads back to the note's own line. On the design the
//! deck is written for, they are deck cards. On a block's schematic they are
//! written inside the block's `.subckt` body, so they apply at every
//! occurrence with the block's own names, as a card inside a subcircuit does
//! in SPICE. A card SPICE applies only to a whole deck cannot be scoped that
//! way, so a block refuses it on its line. It also refuses a `.param` naming
//! one of the block's own parameters. The value a placed copy passes wins
//! over such a card, in RSpice as in LTspice and QSPICE, but a copy that passes
//! none would have two defaults to choose from, the card's and the block's,
//! and the programs do not choose alike.

use super::*;
use crate::preparation::{PreparationError, PreparationStage};
use rspice_design::schematic::design_note::{DesignNote, DesignNoteKind};
use rspice_design::schematic::spice_directive::{directive_keyword, refused_directive_lines};
use rspice_simulation_contract::options::{NodeVoltage, StartupKind};

/// Where one line of a SPICE directive note is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DirectiveNoteLine {
    /// The cell view whose schematic draws the note.
    pub cell_view: Option<CellViewRef>,
    pub note: u64,
    /// The note's line, counted from 1.
    pub line: usize,
}

const OPENING: &str = "* SPICE directive note ";
const CLOSING: &str = "* End of SPICE directive note ";

/// Cards SPICE reads for the whole deck, which a `.subckt` body cannot scope.
/// `.global` is not one of them: it shares its nodes with the whole deck
/// wherever it stands, which is what it says.
const DECK_WIDE_CARDS: [&str; 7] = [
    ".options", ".option", ".opt", ".temp", ".include", ".inc", ".lib",
];

/// Where a schematic's directive notes are written.
pub(super) enum DirectiveScope<'p> {
    /// Into the deck itself: the schematic is the design the deck is for.
    Deck,
    /// Into a block's `.subckt` body, whose header declares `parameters`.
    Block { parameters: &'p [String] },
}

impl NetlistGenerator<'_> {
    /// Write every SPICE directive note the schematic draws, or refuse the
    /// lines of each that cannot join the deck here. In the deck itself the
    /// notes end with one blank line, as every section of the deck does.
    pub(super) fn generate_directive_notes(&mut self, scope: DirectiveScope<'_>) {
        let in_deck = matches!(scope, DirectiveScope::Deck);
        let mut written = false;
        let notes = self
            .schematic
            .design_notes
            .iter()
            .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
            .collect::<Vec<_>>();
        for note in notes {
            let refusals = directive_note_refusals(note, &scope);
            if !refusals.is_empty() {
                for (line, message) in refusals {
                    let defect = NetlistDefect::DirectiveLine {
                        place: DirectiveNoteLine {
                            cell_view: self.cell_view.clone(),
                            note: note.id,
                            line,
                        },
                        message,
                    };
                    self.record_defect(None, defect);
                }
                continue;
            }
            let origin = WrittenLine {
                note: Some(note.id),
                ..self.cell_origin()
            };
            let place = self
                .cell_view
                .as_ref()
                .map(CellViewRef::display_path)
                .unwrap_or_default();
            self.lines
                .push_for(format!("{OPENING}{} ({place})", note.id), origin.clone());
            self.lines.push_for(note.text.clone(), origin.clone());
            self.lines.push_for(format!("{CLOSING}{}", note.id), origin);
            written = true;
        }
        if in_deck && written {
            self.lines.push(String::new());
        }
    }
}

/// The lines of `note` that cannot be written in `scope`, each with why.
fn directive_note_refusals(note: &DesignNote, scope: &DirectiveScope<'_>) -> Vec<(usize, String)> {
    let mut refusals = refused_directive_lines(&note.text)
        .into_iter()
        .map(|refused| (refused.line, refused.reason()))
        .collect::<Vec<_>>();
    if let DirectiveScope::Block { parameters } = scope {
        for (line, keyword, card) in directive_cards(&note.text) {
            if DECK_WIDE_CARDS.contains(&keyword.as_str()) {
                refusals.push((
                    line,
                    format!(
                        "{keyword} applies to the whole netlist, so a block's schematic cannot \
                         hold it: put it on the top design's sheet"
                    ),
                ));
            } else if matches!(keyword.as_str(), ".param" | ".params") {
                for name in defined_parameters(&card) {
                    if parameters
                        .iter()
                        .any(|parameter| parameter.eq_ignore_ascii_case(&name))
                    {
                        refusals.push((
                            line,
                            format!(
                                "{name} is a parameter of this block, which each instance \
                                 sets: change its default in the block's parameters"
                            ),
                        ));
                    }
                }
            }
        }
    }
    refusals.sort_by_key(|(line, _)| *line);
    refusals
}

/// Each dot card of `text`: the line it starts on (from 1), its keyword,
/// and its words with continuation lines joined.
pub fn directive_cards(text: &str) -> Vec<(usize, String, String)> {
    let mut cards: Vec<(usize, String, String)> = Vec::new();
    let mut continues = false;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('+') {
            if continues && let Some((_, _, card)) = cards.last_mut() {
                card.push(' ');
                card.push_str(rest.trim());
            }
            continue;
        }
        continues = false;
        if let Some(keyword) = directive_keyword(line) {
            cards.push((index + 1, keyword, trimmed.trim_end().to_owned()));
            continues = true;
        }
    }
    cards
}

/// The names a `.param` card defines, in order: `r` and `f` for
/// `.param r=1k f(x)={x*2}`.
pub fn defined_parameters(card: &str) -> Vec<String> {
    let body = card
        .split_once(char::is_whitespace)
        .map_or("", |(_, body)| body);
    let characters = body.chars().collect::<Vec<_>>();
    let mut names = Vec::new();
    let mut depth = 0_i32;
    let mut quoted = false;
    for (index, &character) in characters.iter().enumerate() {
        match character {
            '\'' | '"' => quoted = !quoted,
            '{' | '(' | '[' if !quoted => depth += 1,
            '}' | ')' | ']' if !quoted => depth -= 1,
            '=' if !quoted && depth == 0 => {
                let mut end = index;
                while end > 0 && characters[end - 1].is_whitespace() {
                    end -= 1;
                }
                // A function's name stands before its argument list.
                if end > 0 && characters[end - 1] == ')' {
                    let mut open = 0_i32;
                    while end > 0 {
                        end -= 1;
                        match characters[end] {
                            ')' => open += 1,
                            '(' => {
                                open -= 1;
                                if open == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let mut start = end;
                while start > 0
                    && (characters[start - 1].is_alphanumeric() || characters[start - 1] == '_')
                {
                    start -= 1;
                }
                if start < end {
                    names.push(characters[start..end].iter().collect());
                }
            }
            _ => {}
        }
    }
    names
}

/// What the plan states that a directive note on the design it runs may not
/// state again: nothing silently wins, so a value both state is refused on
/// the note's line, naming where the plan states it.
#[derive(Debug, Clone, Copy)]
pub struct PlanStatements<'a> {
    /// The plan's design variables, which its sweeps and corners vary.
    pub design_variables: &'a [DesignVariable],
    /// The plan's own `.OPTIONS` block, as the run writes it.
    pub options_block: &'a str,
    /// Whether the plan sets a temperature of its own: a reference other than
    /// the default, or a run set that steps temperature.
    pub temperature: bool,
    /// The nets Simulate ▸ Options holds while the operating point is solved
    /// (`.IC`).
    pub initial_conditions: &'a [NodeVoltage],
    /// The nets Simulate ▸ Options starts the operating point's search from
    /// (`.NODESET`).
    pub nodesets: &'a [NodeVoltage],
}

/// Every line of the design's directive notes that states again what the
/// plan states, as the defect that refuses it.
pub fn plan_clashes(
    document: &SchematicDocument,
    cell_view: &CellViewRef,
    plan: PlanStatements<'_>,
) -> Vec<NetlistDefect> {
    let plan_options = plan
        .options_block
        .lines()
        .filter_map(|line| line.trim().strip_prefix('+'))
        .filter_map(|setting| setting.split('=').next())
        .map(|key| key.trim().to_ascii_uppercase())
        .collect::<Vec<_>>();
    let mut defects = Vec::new();
    for note in document
        .design_notes
        .iter()
        .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
    {
        let place = |line| DirectiveNoteLine {
            cell_view: Some(cell_view.clone()),
            note: note.id,
            line,
        };
        for (line, keyword, card) in directive_cards(&note.text) {
            let mut refuse = |message: String| {
                defects.push(NetlistDefect::DirectiveLine {
                    place: place(line),
                    message,
                });
            };
            match keyword.as_str() {
                ".param" | ".params" => {
                    for name in defined_parameters(&card) {
                        if plan
                            .design_variables
                            .iter()
                            .any(|variable| variable.name.eq_ignore_ascii_case(&name))
                        {
                            refuse(format!(
                                "{name} is also a design variable of the test: delete one of them"
                            ));
                        }
                    }
                }
                ".temp" if plan.temperature => refuse(
                    "the test sets the temperature in Simulate ▸ Corners & sweeps: delete this \
                     .temp, or set the temperature there"
                        .to_owned(),
                ),
                ".options" | ".option" | ".opt" => {
                    for word in card.split_whitespace().skip(1) {
                        let key = word.split('=').next().unwrap_or(word).to_ascii_uppercase();
                        if plan_options.contains(&key) {
                            refuse(format!(
                                "the test's options already set {key}: delete it here, or \
                                 change it in Simulate ▸ Options"
                            ));
                        }
                    }
                }
                ".ic" | ".nodeset" => {
                    let (kind, rows) = if keyword == ".ic" {
                        (StartupKind::InitialCondition, plan.initial_conditions)
                    } else {
                        (StartupKind::NodeSet, plan.nodesets)
                    };
                    for net in voltage_nets(&card) {
                        if rows
                            .iter()
                            .any(|row| row.deck_net().eq_ignore_ascii_case(net))
                        {
                            refuse(format!(
                                "the test's {} already set V({net}): delete it here, or change \
                                 it in Simulate ▸ Options",
                                kind.label().to_ascii_lowercase()
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    defects
}

/// The nets a `.ic` or `.nodeset` card sets, each `v(<net>)` after its
/// keyword with the spaces inside the parentheses trimmed: `out` and `x1.n2`
/// for `.ic v( out )=0 V(x1.n2)=1`. A difference of two nets sets neither.
fn voltage_nets(card: &str) -> Vec<&str> {
    let body = card
        .split_once(char::is_whitespace)
        .map_or("", |(_, body)| body);
    let mut nets = Vec::new();
    for (at, character) in body.char_indices() {
        let starts_word = body[..at]
            .chars()
            .next_back()
            .is_none_or(|before| before.is_whitespace() || before == ',');
        if !matches!(character, 'v' | 'V') || !starts_word {
            continue;
        }
        let Some(inside) = body[at + 1..].trim_start().strip_prefix('(') else {
            continue;
        };
        let Some((net, _)) = inside.split_once(')') else {
            continue;
        };
        let net = net.trim();
        if !net.is_empty() && !net.contains(',') {
            nets.push(net);
        }
    }
    nets
}

/// The failure that stops a deck the generator raised `errors` for and
/// whose notes restate what the plan states (`clashes`), with each cause of
/// it. `None` when nothing stops it.
pub fn refusal_of(
    errors: &[GenerationError],
    clashes: &[NetlistDefect],
) -> Option<PreparationError> {
    // Each cause once: the passes over a design each meet a cause they
    // cannot get past, and say it in the same words about the same object.
    let mut met = std::collections::HashSet::new();
    let mut causes = errors
        .iter()
        .cloned()
        .chain(clashes.iter().map(GenerationError::from))
        .collect::<Vec<_>>();
    causes.retain(|error| met.insert((error.cause().to_owned(), error.place().cloned())));
    if causes.is_empty() {
        return None;
    }
    // Two objects may be at fault in the same words, which the message says
    // once.
    let mut said = std::collections::HashSet::new();
    let message = causes
        .iter()
        .map(|error| &**error)
        .filter(|text| said.insert(*text))
        .collect::<Vec<_>>()
        .join("; ");
    Some(PreparationError::new(PreparationStage::Netlist, message).caused_by(causes))
}

/// The directive note line `line` (counted from 1) of `deck` stands on, if
/// it is a line a note wrote.
pub fn directive_note_at_deck_line(deck: &str, line: usize) -> Option<DirectiveNoteLine> {
    let lines = deck.lines().collect::<Vec<_>>();
    let at = line.checked_sub(1)?;
    lines.get(at)?;
    for (index, text) in lines[..at].iter().enumerate().rev() {
        if text.starts_with(CLOSING) {
            return None;
        }
        let Some(rest) = text.strip_prefix(OPENING) else {
            continue;
        };
        let (note, place) = rest.split_once(' ')?;
        let place = place.strip_prefix('(')?.strip_suffix(')')?;
        let cell_view = match place.split('/').collect::<Vec<_>>().as_slice() {
            [library, cell, view] => Some(CellViewRef::new(*library, *cell, *view)),
            _ => None,
        };
        return Some(DirectiveNoteLine {
            cell_view,
            note: note.parse().ok()?,
            line: at - index,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An instance whose cell has no view to run is met by the includes,
    /// the cell definitions and the instance lines alike; the refusal says
    /// it once, with the instance, and the same cause met in another body of
    /// the cell that draws the instance adds nothing. An instance of the same
    /// name on another sheet is a cause of its own, which the message has
    /// said already.
    #[test]
    fn a_cause_every_pass_meets_is_said_once() {
        let cause = "X1 places work/absent, which has no schematic, extracted or spice view";
        let unresolved = |path: &str| NetlistDefect::UnresolvedOccurrence {
            occurrence: InstancePath::parse(path).unwrap(),
            detail: cause.to_owned(),
        };
        let sheet = |cell: &str| CellViewRef::new("work", cell, "schematic");
        let part = |cell: &str| {
            ErrorPlace::Part(DrawnPart {
                cell_view: Some(sheet(cell)),
                component: 7,
                name: "X1".to_owned(),
            })
        };
        let raised =
            |path: &str, cell: &str| GenerationError::from(&unresolved(path)).at(part(cell));
        let errors = [
            GenerationError::from(cause.to_owned()).at(part("top")),
            raised("/X1", "top"),
            raised("/X1", "top"),
            raised("/X2/X1", "stage"),
            raised("/X2/X1", "stage").in_master("stage_2", &sheet("stage")),
        ];
        let refusal = refusal_of(&errors, &[]).expect("the design is refused");
        assert_eq!(refusal.message(), cause);
        assert_eq!(
            refusal
                .generation_errors()
                .iter()
                .map(|error| (error.cause(), error.place().cloned()))
                .collect::<Vec<_>>(),
            [(cause, Some(part("top"))), (cause, Some(part("stage")))]
        );

        let other = NetlistDefect::UnresolvedOccurrence {
            occurrence: InstancePath::parse("/X3").unwrap(),
            detail: "the binding is not supported here".to_owned(),
        };
        assert_eq!(
            other.to_string(),
            "at /X3: the binding is not supported here",
            "a detail that does not name the instance is placed"
        );
    }

    #[test]
    fn a_param_card_names_each_parameter_and_function_it_defines() {
        assert_eq!(
            defined_parameters(".param r = 1k f(x,y)={x*max(y,1)} c='2*r' t={a=b}"),
            ["r", "f", "c", "t"]
        );
    }

    #[test]
    fn continuation_lines_join_the_card_they_continue() {
        assert_eq!(
            directive_cards("* bias\n.param a=1\n+ b=2\nK1 L1 L2 1\n.ic v(out)=0"),
            [
                (2, ".param".to_owned(), ".param a=1 b=2".to_owned()),
                (5, ".ic".to_owned(), ".ic v(out)=0".to_owned()),
            ]
        );
    }

    #[test]
    fn a_note_stating_what_the_plan_states_is_refused_on_its_line() {
        let mut document = SchematicDocument::default();
        document.design_notes.push(
            DesignNote::new(
                4,
                Point::new(0, 0),
                DesignNoteKind::SpiceDirective,
                ".temp 50\n.options reltol=1e-6",
            )
            .expect("a directive note"),
        );
        let cell_view = CellViewRef::new("work", "amp", "schematic");
        let clashes = plan_clashes(
            &document,
            &cell_view,
            PlanStatements {
                design_variables: &[],
                options_block: ".OPTIONS\n+ RELTOL=1e-4",
                temperature: true,
                initial_conditions: &[],
                nodesets: &[],
            },
        );
        let place = |line| DirectiveNoteLine {
            cell_view: Some(cell_view.clone()),
            note: 4,
            line,
        };
        assert_eq!(
            clashes,
            [
                NetlistDefect::DirectiveLine {
                    place: place(1),
                    message: "the test sets the temperature in Simulate ▸ Corners & sweeps: \
                              delete this .temp, or set the temperature there"
                        .to_owned(),
                },
                NetlistDefect::DirectiveLine {
                    place: place(2),
                    message: "the test's options already set RELTOL: delete it here, or change \
                              it in Simulate ▸ Options"
                        .to_owned(),
                },
            ]
        );
    }

    /// A start-up voltage a note sets on a net Simulate ▸ Options already
    /// sets is refused, by the net however the note spaces or cases it;
    /// another kind, or another net, is not.
    #[test]
    fn a_note_setting_a_net_the_options_set_is_refused_on_its_line() {
        let row = |net: &str| NodeVoltage {
            net: net.to_owned(),
            value: "0.4".to_owned(),
        };
        let mut document = SchematicDocument::default();
        document.design_notes.push(
            DesignNote::new(
                5,
                Point::new(0, 0),
                DesignNoteKind::SpiceDirective,
                ".nodeset v( OUT )=0.5 v(mid)=0\n.ic v(out)=0.1\n.ic V(x1.n2, 0)=1 vdd(a)=2",
            )
            .expect("a directive note"),
        );
        let cell_view = CellViewRef::new("work", "amp", "schematic");
        let clashes = plan_clashes(
            &document,
            &cell_view,
            PlanStatements {
                design_variables: &[],
                options_block: "",
                temperature: false,
                initial_conditions: &[row("x1.n2"), row("a")],
                nodesets: &[row("out")],
            },
        );
        assert_eq!(
            clashes,
            [NetlistDefect::DirectiveLine {
                place: DirectiveNoteLine {
                    cell_view: Some(cell_view.clone()),
                    note: 5,
                    line: 1,
                },
                message: "the test's node sets already set V(OUT): delete it here, or change \
                          it in Simulate ▸ Options"
                    .to_owned(),
            }]
        );
        assert_eq!(
            voltage_nets(".ic v( out )=0 V(x1.n2)=1 v(a,b)=2 vdd(c)=3"),
            ["out", "x1.n2"]
        );
    }

    #[test]
    fn a_deck_line_inside_a_note_reads_back_to_the_note_and_its_line() {
        let deck = "title\nR1 a 0 1k\n* SPICE directive note 7 (work/amp/schematic)\n\
                    .param r=1k\n.ic v(a)=1\n* End of SPICE directive note 7\n.end";
        assert_eq!(
            directive_note_at_deck_line(deck, 5),
            Some(DirectiveNoteLine {
                cell_view: Some(CellViewRef::new("work", "amp", "schematic")),
                note: 7,
                line: 2,
            })
        );
        assert_eq!(directive_note_at_deck_line(deck, 2), None);
        assert_eq!(directive_note_at_deck_line(deck, 7), None);
    }
}
