//! How the engine reads the deck the Netlist page shows: the source it is
//! read from, the dialect its options declare, the one edit that declares
//! another, and the card that names the program that wrote it.

use std::ops::Range;
use std::path::PathBuf;

use rspice_core::netlist::{SourceKind, comment_start};

pub(crate) use crate::state::netlist_diagnostics::{DeckReading, Dialect};

use super::{Model, NetlistDocumentState, NetlistRoot};
use crate::workbench::MessageId;
use crate::workbench::text_editor::text_editor_commands::EditorSyntax;

/// Where the shown document is read from, and whether it is read as the root
/// deck: what decides, with its text, how the engine reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ShownSource {
    /// The file, or a name that carries its extension; empty for text that is
    /// no file, such as the generated netlist.
    pub path: PathBuf,
    pub root: bool,
}

impl ShownSource {
    /// How the engine reads `text` from here.
    pub(crate) fn kind(&self, text: &str) -> SourceKind {
        SourceKind::of(&self.path, text, self.root)
    }

    /// The syntax the editor edits the source in: Spectre for a file that is
    /// Spectre from its first line, which its name alone decides.
    pub(crate) fn syntax(&self) -> EditorSyntax {
        if self.kind("") == SourceKind::Spectre {
            EditorSyntax::Spectre
        } else {
            EditorSyntax::Spice
        }
    }
}

/// The source the page shows, over the model and the netlist editor's state;
/// `None` for the comparison, which is a diff rather than a deck.
pub(crate) fn shown_source_in(
    model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<ShownSource> {
    if let Some(dependency) = super::active_dependency_in(model, netlist) {
        let locator = dependency.locator();
        return Some(ShownSource {
            path: PathBuf::from(
                locator
                    .native_origin()
                    .unwrap_or_else(|| locator.logical_identity()),
            ),
            root: false,
        });
    }
    let path = match netlist.front.root_kind() {
        NetlistRoot::Deck => super::active_deck_file_in(netlist).map(|file| file.path.clone()),
        NetlistRoot::Generated | NetlistRoot::RunInput => None,
        NetlistRoot::Comparison => return None,
    };
    Some(ShownSource {
        path: path.unwrap_or_default(),
        root: netlist.front.include().is_none(),
    })
}

/// Names used on the chip and in its menu.
pub(crate) const fn dialect_name(dialect: Dialect) -> MessageId {
    match dialect {
        Dialect::Rspice => MessageId::NetlistDialectRspice,
        Dialect::Ngspice => MessageId::NetlistDialectNgspice,
        Dialect::Xyce => MessageId::NetlistDialectXyce,
        Dialect::Ltspice => MessageId::NetlistDialectLtspice,
        Dialect::Qspice => MessageId::NetlistDialectQspice,
    }
}

/// What the program whose decks `dialect` reads is called.
pub(crate) const fn program_name(dialect: Dialect) -> MessageId {
    match dialect {
        Dialect::Ltspice => MessageId::NetlistDialectLtspiceProgram,
        Dialect::Qspice => MessageId::NetlistDialectQspiceProgram,
        dialect => dialect_name(dialect),
    }
}

pub(crate) const fn reading_name(reading: DeckReading) -> MessageId {
    match reading {
        DeckReading::Declared { dialect, .. } => dialect_name(dialect),
        DeckReading::Spectre => MessageId::NetlistDialectSpectre,
    }
}

pub(crate) const fn reading_detail(reading: DeckReading) -> MessageId {
    match reading {
        DeckReading::Declared {
            dialect: Dialect::Xyce,
            ..
        } => MessageId::NetlistDialectXyceDetail,
        DeckReading::Declared { .. } => MessageId::NetlistDialectDetail,
        DeckReading::Spectre => MessageId::NetlistDialectSpectreDetail,
    }
}

/// One edit to a deck: the bytes at `range` replaced by `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeckEdit {
    pub range: Range<usize>,
    pub text: String,
}

impl DeckEdit {
    /// The edit that turns `before` into `after`: the stretch between what
    /// they share at each end.
    fn between(before: &str, after: &str) -> Option<Self> {
        if before == after {
            return None;
        }
        let prefix = before
            .char_indices()
            .zip(after.chars())
            .find(|((_, old), new)| old != new)
            .map_or(before.len().min(after.len()), |((index, _), _)| index);
        let suffix = before[prefix..]
            .chars()
            .rev()
            .zip(after[prefix..].chars().rev())
            .take_while(|(old, new)| old == new)
            .map(|(old, _)| old.len_utf8())
            .sum::<usize>();
        Some(Self {
            range: prefix..before.len() - suffix,
            text: after[prefix..after.len() - suffix].to_owned(),
        })
    }

    /// `deck` with the edit made.
    #[cfg(test)]
    pub(crate) fn applied_to(&self, deck: &str) -> String {
        let mut edited = deck.to_owned();
        edited.replace_range(self.range.clone(), &self.text);
        edited
    }

    /// Ask the editor `editor_id`, which shows `deck`, to make this edit as
    /// one step of its own history, saved like any edit.
    pub(crate) fn queue(self, context: &egui::Context, editor_id: egui::Id, deck: &str) {
        let chars = |byte: usize| deck[..byte].chars().count();
        crate::workbench::text_editor::text_editor_commands::queue_text_replacement(
            context,
            editor_id,
            chars(self.range.start)..chars(self.range.end),
            self.text,
        );
    }
}

/// A line's text before its comment, by the engine's rule for a SPICE deck.
fn code_of(line: &str) -> &str {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let end = comment_start(line, SourceKind::Included).unwrap_or(line.len());
    &line[..end]
}

/// A marker should never suggest a change to an explicit choice, including
/// a legacy source-only choice or an invalid declaration the author must fix.
fn declares_dialect(deck: &str) -> bool {
    rspice_core::netlist::root_spice_declarations(deck)
        .is_none_or(|fields| fields.profile.is_some() || fields.source.is_some())
}

/// One undoable edit. Replace only values at the physical offsets the
/// parser read. Preserve separate source, statistics and repeat options.
pub(crate) fn declare(deck: &str, dialect: Dialect) -> Option<DeckEdit> {
    let fields = rspice_core::netlist::root_spice_declarations(deck)?;
    if fields.profile == Some(dialect) || !DeckReading::accepts(fields.source, dialect) {
        return None;
    }
    let value = dialect.name();
    if !fields.values().is_empty() {
        let mut after = deck.to_owned();
        for range in fields.values().iter().rev() {
            after.replace_range(range.clone(), value);
        }
        // An indented .options line becomes a comment under Xyce. Put
        // the declaration in column one when that would hide the edit.
        if dialect != Dialect::Xyce
            || rspice_core::netlist::root_spice_declarations(&after).is_some()
        {
            return DeckEdit::between(deck, &after);
        }
    } else if dialect == Dialect::Rspice && fields.source.is_none() {
        return None;
    }
    let card = format!(".options rspice_dialect={value}");
    let masked = if fields.values().is_empty() {
        None
    } else {
        Some(rspice_core::netlist::mask_overridden_spice_dialect(
            deck, &card,
        )?)
    };
    let base = masked.as_deref().unwrap_or(deck);
    let after = match base.split_once('\n') {
        Some((title, rest)) => {
            let ending = if title.ends_with('\r') { "\r\n" } else { "\n" };
            format!("{title}\n{card}{ending}{rest}")
        }
        None => format!("{base}\n{card}"),
    };
    DeckEdit::between(deck, &after)
}

/// The first other dialect that reads the card at the one-based `line` of
/// `deck`, which is read as `read_as` and does not. Each is given the card
/// alone, so a card refused for what the rest of the deck holds names none.
pub(crate) fn other_that_reads(deck: &str, line: usize, read_as: Dialect) -> Option<Dialect> {
    let mut lines = deck.lines().skip(line.checked_sub(1)?);
    let mut card = lines.next()?.to_owned();
    // A card that names a file is refused for the file.
    if rspice_core::netlist::parse_include_directive(&card).is_some()
        || rspice_core::netlist::parse_lib_directive(&card).is_some()
    {
        return None;
    }
    for more in lines.take_while(|line| line.trim_start().starts_with('+')) {
        card.push('\n');
        card.push_str(more);
    }
    let reads = |dialect: Dialect| {
        let alone = format!(
            "card\n.options rspice_dialect={}\n{card}\n.end\n",
            dialect.name()
        );
        rspice_core::Netlist::parse(&alone).is_ok()
    };
    if reads(read_as) {
        return None;
    }
    DeckReading::CHOICES
        .into_iter()
        .find(|&dialect| dialect != read_as && reads(dialect))
}

/// What a deck that declares no dialect says of the program that wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DialectHint {
    pub dialect: Dialect,
    /// The card that says so.
    pub marker: &'static str,
    /// Its line, from one.
    pub line: usize,
}

/// The cards that name the program a deck was written for: LTspice writes
/// `.backanno` into every netlist it exports, and a `.control` block is
/// ngspice's. No other marker is read: a guess is worse than none.
const MARKERS: [(&str, Dialect); 2] = [
    (".backanno", Dialect::Ltspice),
    (".control", Dialect::Ngspice),
];

/// The first marker card in the root deck `deck`, when it declares no
/// dialect.
pub(crate) fn hint(deck: &str) -> Option<DialectHint> {
    if declares_dialect(deck) {
        return None;
    }
    deck.split('\n')
        .enumerate()
        .skip(1)
        .find_map(|(line, text)| {
            let head = code_of(text).split_whitespace().next()?;
            MARKERS
                .iter()
                .find(|(marker, _)| head.eq_ignore_ascii_case(marker))
                .map(|&(marker, dialect)| DialectHint {
                    dialect,
                    marker,
                    line: line + 1,
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::{MessageCatalog, UiTextLocale};

    /// How the engine reads the SPICE deck `deck`.
    fn checked(deck: &str) -> DeckReading {
        let netlist = rspice_core::Netlist::parse(deck).expect("the deck parses");
        DeckReading::of(&netlist, deck, false)
    }

    fn named(reading: DeckReading) -> String {
        MessageCatalog::new(UiTextLocale::EnglishUnitedStates).text(reading_name(reading))
    }

    #[test]
    fn the_chip_names_the_dialect_the_check_read() {
        let deck = |options: &str| format!("amp\n{options}\nR1 a 0 1k\n.op\n.end\n");
        for (options, name) in [
            ("", "RSpice"),
            (".options rspice_dialect=best_available", "RSpice"),
            (".options rspice_dialect=ngspice", "ngspice"),
            (".OPTION RSPICE_SOURCE=LTSPICE", "LTspice (partial)"),
            (".options rspice_source=qspice", "QSPICE (partial)"),
            (".options rspice_dialect=ltspice", "LTspice (partial)"),
            (".options rspice_dialect=qspice", "QSPICE (partial)"),
            (".options rspice_dialect=xyce", "Xyce"),
            (".options rspice_dialect=xyce rspice_source=ltspice", "Xyce"),
            (
                ".options rspice_dialect=ngspice rspice_source=qspice",
                "ngspice",
            ),
            (
                ".options rspice_dialect=rspice rspice_source=qspice",
                "RSpice",
            ),
        ] {
            assert_eq!(named(checked(&deck(options))), name, "{options}");
        }
        let messages = MessageCatalog::new(UiTextLocale::EnglishUnitedStates);
        let xyce = checked(&deck(".options rspice_dialect=xyce"));
        assert!(xyce.choosable());
        assert!(messages.text(reading_detail(xyce)).contains("logical XOR"));
    }

    #[test]
    fn a_spectre_deck_is_read_as_spectre_and_offers_no_choice() {
        let reading = DeckReading::empty(true);
        assert_eq!(reading, DeckReading::Spectre);
        assert_eq!(named(reading), "Spectre");
        assert!(!reading.choosable());
    }

    #[test]
    fn a_choice_rewrites_only_active_dialect_values_in_place() {
        for (deck, dialect, after) in [
            (
                "amp\nR1 a 0 1k\n",
                Dialect::Ltspice,
                "amp\n.options rspice_dialect=ltspice\nR1 a 0 1k\n",
            ),
            (
                "amp\r\nR1 a 0 1k\r\n",
                Dialect::Ngspice,
                "amp\r\n.options rspice_dialect=ngspice\r\nR1 a 0 1k\r\n",
            ),
            (
                "amp",
                Dialect::Qspice,
                "amp\n.options rspice_dialect=qspice",
            ),
            (
                "amp\n.options reltol=1e-4 rspice_dialect=ngspice\n",
                Dialect::Ltspice,
                "amp\n.options reltol=1e-4 rspice_dialect=ltspice\n",
            ),
            (
                "amp\n.OPTIONS RSPICE_DIALECT = LTSPICE\n",
                Dialect::Qspice,
                "amp\n.OPTIONS RSPICE_DIALECT = qspice\n",
            ),
            (
                "amp\n.options rspice_dialect=ngspice ; why\n.options rspice_source=ltspice\n",
                Dialect::Rspice,
                "amp\n.options rspice_dialect=rspice ; why\n.options rspice_source=ltspice\n",
            ),
            (
                "amp\n.options\n+ rspice_dialect ; why\n+ = ngspice\n+ reltol=1e-4\n",
                Dialect::Xyce,
                "amp\n.options\n+ rspice_dialect ; why\n+ = xyce\n+ reltol=1e-4\n",
            ),
            (
                "amp\n* .options rspice_dialect=ngspice\n",
                Dialect::Ngspice,
                "amp\n.options rspice_dialect=ngspice\n* .options rspice_dialect=ngspice\n",
            ),
            (
                "amp\n.lib tt\n.options rspice_dialect=xyce\n.endl tt\n.end\n",
                Dialect::Ngspice,
                "amp\n.options rspice_dialect=ngspice\n.lib tt\n.options rspice_dialect=xyce\n.endl tt\n.end\n",
            ),
        ] {
            let edit = declare(deck, dialect).expect("the deck changes");
            assert_eq!(edit.applied_to(deck), after, "{deck:?} to {dialect:?}");
        }
        assert_eq!(
            declare("amp\n.options rspice_dialect=LTSPICE\n", Dialect::Ltspice),
            None
        );
        assert_eq!(
            declare("amp\n* .options rspice_source=ltspice\n", Dialect::Rspice),
            None
        );
    }

    #[test]
    fn profile_edits_protect_separate_source_repeat_and_statistics_options() {
        let settings =
            ".options rspice_source=ltspice rspice_exp_repeat=ltspice rspice_statistics=nominal";
        let deck = format!("amp\n{settings}\nR1 a 0 1k\n.op\n.end\n");
        assert_eq!(declare(&deck, Dialect::Qspice), None);
        for dialect in [Dialect::Ngspice, Dialect::Xyce, Dialect::Rspice] {
            let chosen = declare(&deck, dialect).unwrap().applied_to(&deck);
            assert!(chosen.contains(settings));
            assert_eq!(checked(&chosen).dialect(), Some(dialect));
        }
    }

    #[test]
    fn the_engine_reads_every_choice_as_chosen() {
        for deck in [
            "amp\nR1 a 0 1k\n.op\n.end\n",
            "amp\n.options reltol=1e-4 rspice_dialect=xyce\nR1 a 0 1k\n.op\n.end\n",
            "amp\n.options rspice_dialect=ltspice\n+ reltol=1e-4\nR1 a 0 1k\n.op\n.end\n",
            "amp\n.options rspice_dialect=ngspice\n.opts rspice_dialect=NGSPICE\nR1 a 0 1k\n.op\n.end\n",
            "amp\n .options rspice_dialect=ngspice\nR1 a 0 1k\n.op\n.end\n",
        ] {
            for dialect in DeckReading::CHOICES {
                let chosen = declare(deck, dialect)
                    .map_or_else(|| deck.to_owned(), |edit| edit.applied_to(deck));
                assert_eq!(
                    checked(&chosen).dialect(),
                    Some(dialect),
                    "{deck:?} as {dialect:?}: {chosen:?}"
                );
            }
        }
        let source = "amp\n.param p={3^2}\nR1 a 0 1k\n.op\n.end\n";
        let chosen = declare(source, Dialect::Xyce).unwrap().applied_to(source);
        let parsed = rspice_core::Netlist::parse(&chosen).unwrap();
        assert_eq!(parsed.params.get("p"), Some(0.0));
    }

    #[test]
    fn a_deck_that_declares_nothing_is_hinted_by_its_marker_card() {
        let ltspice = "* C:\\sim\\amp.asc\nR1 a 0 1k\n.backanno\n.end\n";
        assert_eq!(
            hint(ltspice),
            Some(DialectHint {
                dialect: Dialect::Ltspice,
                marker: ".backanno",
                line: 3,
            })
        );
        let read = declare(ltspice, hint(ltspice).expect("hinted").dialect)
            .expect("the line is added")
            .applied_to(ltspice);
        assert_eq!(
            read,
            "* C:\\sim\\amp.asc\n.options rspice_dialect=ltspice\nR1 a 0 1k\n.backanno\n.end\n"
        );
        assert_eq!(hint(&read), None);

        let ngspice = "amp\nR1 a 0 1k\n.control\nrun\nplot v(a)\n.endc\n.end\n";
        assert_eq!(
            hint(ngspice).map(|hint| (hint.dialect, hint.line)),
            Some((Dialect::Ngspice, 3))
        );
        assert_eq!(hint("amp\n* .backanno\nR1 a 0 1k ; .control\n"), None);
        assert_eq!(
            hint(".backanno\nR1 a 0 1k\n"),
            None,
            "a title is not a card"
        );
    }
}
