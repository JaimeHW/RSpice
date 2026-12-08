//! How the Stimulus Library's browser is looking at the library.
//!
//! Runtime facts, and none of them is the project: which slice of the
//! library the scope strip is showing and in which order, which rows are
//! selected, the name being typed into a row, and the waveform each row
//! draws. They are readings rather than data — a reader who narrowed the
//! list to the stimuli nothing follows has not changed the library — so they
//! live here, beside the editor's readings, and are cleared with them
//! whenever the project changes.
//!
//! The minis are here rather than in the painter because a painter has no
//! frames. Evaluating a fourteen row library is fourteen engine parses and
//! nearly a thousand sample steps; doing it per frame would cost that on every
//! pointer move, and nothing on screen would show it. The cache is the link
//! dialog's own ([`crate::properties::source_preview::MiniCache`]), keyed by
//! what draws each stimulus and the plot timing it was drawn at, so the
//! browser's row and the dialog's row are one evaluation of one picture at two
//! sizes.

use std::collections::HashMap;

use crate::properties::source_preview::{self, MiniCache, MiniGap, MiniKey};
use crate::simulation::stimulus_realize::{PreviewTiming, WaveformTrace};
use crate::state::StimulusLibrary;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use crate::ui::widgets::Problem;
use crate::workbench::MessageId;
use rspice_core::netlist::SourceRules;

/// Which slice of the library the browser is showing.
///
/// Use is the axis a stimulus cannot state about itself, and what a reader
/// tidying a library is looking for; problems are what a reader about to run
/// is looking for. A strip over type would return the list the tree's own
/// groups already separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StimulusScope {
    /// Every stimulus the project owns.
    #[default]
    All,
    /// The stimuli a source in the project follows.
    InUse,
    /// The stimuli nothing follows.
    Unused,
    /// The stimuli the Problems page lists something about.
    HasProblems,
}

impl StimulusScope {
    /// The scopes, in the order the strip offers them.
    pub const ALL: [Self; 4] = [Self::All, Self::InUse, Self::Unused, Self::HasProblems];

    /// The words the picker offers it by.
    #[must_use]
    pub const fn label(self) -> MessageId {
        match self {
            Self::All => MessageId::StimulusScopeAll,
            Self::InUse => MessageId::StimulusScopeInUse,
            Self::Unused => MessageId::StimulusScopeUnused,
            Self::HasProblems => MessageId::StimulusScopeHasProblems,
        }
    }

    /// Whether a stimulus this many sources follow, with or without a
    /// problem, belongs to this scope.
    #[must_use]
    pub const fn admits(self, users: usize, has_problems: bool) -> bool {
        match self {
            Self::All => true,
            Self::InUse => users > 0,
            Self::Unused => users == 0,
            Self::HasProblems => has_problems,
        }
    }
}

/// The order each type's stimuli are listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StimulusOrder {
    /// By name, numbers in names counted as numbers.
    #[default]
    Name,
    /// Most followed first, then by name.
    Uses,
}

impl StimulusOrder {
    /// The orders, in the order the menu offers them.
    pub const ALL: [Self; 2] = [Self::Name, Self::Uses];

    /// The word in the menu.
    #[must_use]
    pub const fn label(self) -> MessageId {
        match self {
            Self::Name => MessageId::StimulusSortName,
            Self::Uses => MessageId::StimulusSortUses,
        }
    }

    /// The order said in full, for the menu button's hover.
    #[must_use]
    pub const fn stated(self) -> MessageId {
        match self {
            Self::Name => MessageId::StimulusSortedByName,
            Self::Uses => MessageId::StimulusSortedByUses,
        }
    }
}

/// What a row and the strip's counts read off one stimulus.
#[derive(Debug, Clone)]
pub(crate) struct RowFacts {
    /// How many problems the Problems page lists about it.
    pub problems: usize,
    /// The mark of the worst of them.
    pub worst: Option<Problem>,
    /// The one number that tells it apart from others of its type.
    pub figure: String,
    /// What its mini shows where it has no curve.
    pub gap: MiniGap,
}

/// A name being typed into its row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StimulusRename {
    /// The stimulus being renamed.
    pub id: StimulusId,
    /// What has been typed.
    pub text: String,
    /// Whether the field takes the keyboard on the next frame.
    pub focus: bool,
}

/// What the library browser is showing, and the waveforms it has evaluated.
#[derive(Debug, Clone, Default)]
pub struct StimulusBrowserState {
    /// Which slice of the library the scope strip is on.
    pub scope: StimulusScope,
    /// The order each type's stimuli are listed in.
    pub order: StimulusOrder,
    /// The stimuli selected, the open one among them, in the order the
    /// reader picked them: what Delete, Duplicate, Copy and Export act on.
    selected: Vec<StimulusId>,
    /// The rows in the order the list last drew them, folded groups left
    /// out: what Shift selects along and where Delete lands next.
    shown: Vec<StimulusId>,
    /// The stimulus whose name is being typed into its row.
    pub rename: Option<StimulusRename>,
    /// The open stimulus the list last brought into view. Another one open
    /// is one the reader arrived at, and the list shows it.
    revealed: Option<StimulusId>,
    minis: MiniCache,
    /// Each stimulus's row facts, beside the version of it they were read
    /// from. The generator's line, the contract and the key figure each read
    /// the whole record, a PWL table point by point; a frame that changed
    /// nothing compares the record and reads none of it.
    facts: HashMap<StimulusId, (StimulusDefinition, RowFacts)>,
    /// The rules the row facts were read by.
    facts_read_by: Option<SourceRules>,
    /// How many minis have been evaluated since this browser was opened. The
    /// cache is a claim about per-frame cost, and this is what lets a test hold
    /// the browser to it.
    evaluations: u64,
}

impl StimulusBrowserState {
    /// Evaluate whatever the library holds that has not been drawn yet, and
    /// hand back every mini the rows will paint.
    ///
    /// A stimulus whose saved card the engine refuses is cached as that
    /// refusal, so the row shows its type mark rather than asking again on
    /// the next frame.
    pub fn minis(
        &mut self,
        library: &StimulusLibrary,
        data_root: Option<&std::path::Path>,
        timing: PreviewTiming,
        variables: &crate::simulation::stimulus_realize::PreviewVariables,
    ) -> &MiniCache {
        let evaluated =
            source_preview::ensure_minis(&mut self.minis, library, data_root, timing, variables);
        self.evaluations = self.evaluations.saturating_add(evaluated as u64);
        &self.minis
    }

    /// Read the row facts of every stimulus that changed since they were
    /// last read, by `rules`, and drop those of stimuli the library no
    /// longer holds. Rules other than the ones they were read by read every
    /// row again: what the deck refuses depends on them.
    pub(crate) fn facts(
        &mut self,
        library: &StimulusLibrary,
        rules: SourceRules,
        read: impl Fn(&StimulusDefinition) -> RowFacts,
    ) {
        if self.facts_read_by != Some(rules) {
            self.facts.clear();
            self.facts_read_by = Some(rules);
        }
        self.facts.retain(|id, _| library.get(*id).is_some());
        for definition in library.definitions() {
            let fresh = self
                .facts
                .get(&definition.id())
                .is_some_and(|(held, _)| held == definition);
            if !fresh {
                self.facts
                    .insert(definition.id(), (definition.clone(), read(definition)));
            }
        }
    }

    /// One stimulus's row facts, as last read.
    #[must_use]
    pub(crate) fn row_facts(&self, definition: &StimulusDefinition) -> Option<&RowFacts> {
        self.facts
            .get(&definition.id())
            .filter(|(held, _)| held == definition)
            .map(|(_, facts)| facts)
    }

    /// The mini for one stimulus as the project holds it, if it has been
    /// evaluated.
    #[must_use]
    pub fn mini(&self, definition: &StimulusDefinition) -> Option<&Result<WaveformTrace, String>> {
        self.minis.get(&MiniKey::of(definition))
    }

    /// How many waveforms this browser has asked the engine for.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn evaluations(&self) -> u64 {
        self.evaluations
    }

    /// The stimuli selected, the open one among them.
    #[must_use]
    pub fn selection(&self) -> &[StimulusId] {
        &self.selected
    }

    /// Select exactly `ids`.
    pub fn select(&mut self, ids: Vec<StimulusId>) {
        self.selected = ids;
    }

    /// Pick `id`'s row as a click picks it, with `open` the stimulus on
    /// screen; whether `id` is to be opened. `toggle` (Ctrl) takes the row
    /// into the selection or out of it, `extend` (Shift) selects every row
    /// from the open one to it; the open stimulus stays open and selected
    /// through both. A plain click selects the row alone and opens it.
    pub(crate) fn pick(
        &mut self,
        id: StimulusId,
        open: Option<StimulusId>,
        toggle: bool,
        extend: bool,
    ) -> bool {
        if toggle {
            if Some(id) != open {
                match self.selected.iter().position(|row| *row == id) {
                    Some(at) => {
                        self.selected.remove(at);
                    }
                    None => self.selected.push(id),
                }
            }
            return false;
        }
        if extend {
            let from = open.and_then(|open| self.shown.iter().position(|row| *row == open));
            let to = self.shown.iter().position(|row| *row == id);
            if let (Some(from), Some(to)) = (from, to) {
                let mut range = self.shown[from.min(to)..=from.max(to)].to_vec();
                if let Some(at) = range.iter().position(|row| Some(*row) == open) {
                    let open = range.remove(at);
                    range.insert(0, open);
                }
                self.selected = range;
                return false;
            }
        }
        self.selected = vec![id];
        true
    }

    /// The stimuli a command on `pressed`'s row acts on: the selection when
    /// the row is among it, else that stimulus alone.
    #[must_use]
    pub(crate) fn targets(&self, pressed: StimulusId) -> Vec<StimulusId> {
        if self.selected.contains(&pressed) {
            self.selected.clone()
        } else {
            vec![pressed]
        }
    }

    /// Note the rows the list drew, in the order it drew them.
    pub(crate) fn set_shown(&mut self, rows: Vec<StimulusId>) {
        self.shown = rows;
    }

    /// The rows the list last drew, in order.
    #[must_use]
    pub fn shown(&self) -> &[StimulusId] {
        &self.shown
    }

    /// The row the list shows after the last of `deleted`, else the one
    /// before the first of them: what is open once they are gone. A list
    /// that has not drawn them reads the library's own order.
    #[must_use]
    pub(crate) fn neighbour(
        &self,
        library: &StimulusLibrary,
        deleted: &[StimulusId],
    ) -> Option<StimulusId> {
        let held: Vec<StimulusId>;
        let rows = if self.shown.iter().any(|row| deleted.contains(row)) {
            self.shown.as_slice()
        } else {
            held = library
                .definitions()
                .iter()
                .map(StimulusDefinition::id)
                .collect();
            held.as_slice()
        };
        let last = rows.iter().rposition(|row| deleted.contains(row))?;
        rows[last + 1..]
            .iter()
            .chain(rows[..last].iter().rev())
            .find(|row| !deleted.contains(row))
            .copied()
    }

    /// Keep the selection to what `library` holds, with `open` in it: a
    /// stimulus opened from anywhere else is the selection, alone, unless it
    /// was already part of it.
    pub(crate) fn settle_selection(&mut self, library: &StimulusLibrary, open: Option<StimulusId>) {
        self.selected.retain(|id| library.get(*id).is_some());
        match open {
            Some(open) if !self.selected.contains(&open) => self.selected = vec![open],
            None => self.selected.clear(),
            Some(_) => {}
        }
        if self
            .rename
            .as_ref()
            .is_some_and(|rename| library.get(rename.id).is_none())
        {
            self.rename = None;
        }
    }

    /// Whether `open` is a stimulus the list has not brought into view yet,
    /// and note it as shown.
    pub(crate) fn arrived(&mut self, open: Option<StimulusId>) -> bool {
        let arrived = open.is_some() && open != self.revealed;
        self.revealed = open;
        arrived
    }

    /// Start typing a new name for `id` in its row, from `name`.
    pub fn start_rename(&mut self, id: StimulusId, name: &str) {
        self.rename = Some(StimulusRename {
            id,
            text: name.to_owned(),
            focus: true,
        });
    }

    /// Forget everything: the project changed, or its library was reverted.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}
