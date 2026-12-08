//! How the Stimulus Library's browser is looking at the library.
//!
//! Two runtime facts, and neither of them is the project: which slice of the
//! library the scope strip is showing, and the waveform each row draws. Both
//! are readings rather than data — a reader who narrowed the list to the
//! stimuli nothing follows has not changed the library — so they live
//! here, beside the editor's readings, and are cleared with them whenever the
//! project changes.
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

/// Which slice of the library the browser is showing.
///
/// Use is the one axis worth a strip: it is the fact a stimulus cannot
/// state about itself, it is what a reader tidying a library is looking for,
/// and it is the fact the footer already counts. A second strip over family
/// would return the list the tree's own groups already separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StimulusScope {
    /// Every stimulus the project owns.
    #[default]
    All,
    /// The stimuli a source in the project follows.
    InUse,
    /// The stimuli nothing follows.
    Unused,
}

impl StimulusScope {
    /// The three scopes, in the order the strip offers them.
    pub const ALL: [Self; 3] = [Self::All, Self::InUse, Self::Unused];

    /// The word on the switch.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::InUse => "In use",
            Self::Unused => "Unused",
        }
    }

    /// Whether a stimulus this many sources follow belongs to this scope.
    #[must_use]
    pub const fn admits(self, users: usize) -> bool {
        match self {
            Self::All => true,
            Self::InUse => users > 0,
            Self::Unused => users == 0,
        }
    }
}

/// What a row and the strip's counts read off one definition.
#[derive(Debug, Clone)]
pub(crate) struct RowFacts {
    /// What stops it becoming a card: the generator refusing its line, and
    /// each contract refusal.
    pub errors: usize,
    /// The contract's advisories.
    pub advisories: usize,
    /// The one number that tells it apart from others of its type.
    pub figure: String,
    /// What its mini shows where it has no curve.
    pub gap: MiniGap,
}

/// What the library browser is showing, and the waveforms it has evaluated.
#[derive(Debug, Clone, Default)]
pub struct StimulusBrowserState {
    /// Which slice of the library the scope strip is on.
    pub scope: StimulusScope,
    minis: MiniCache,
    /// Each definition's row facts, beside the version of it they were read
    /// from. The generator's line, the contract and the key figure each read
    /// the whole record, a PWL table point by point; a frame that changed
    /// nothing compares the record and reads none of it.
    facts: HashMap<StimulusId, (StimulusDefinition, RowFacts)>,
    /// How many minis have been evaluated since this browser was opened. The
    /// cache is a claim about per-frame cost, and this is what lets a test hold
    /// the browser to it.
    evaluations: u64,
}

impl StimulusBrowserState {
    /// Evaluate whatever the library holds that has not been drawn yet, and
    /// hand back every mini the rows will paint.
    ///
    /// A definition whose saved card the engine refuses is cached as that
    /// refusal, so the row shows its family mark rather than asking again on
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

    /// Read the row facts of every definition that changed since they were
    /// last read, and drop those of definitions the library no longer holds.
    pub(crate) fn facts(
        &mut self,
        library: &StimulusLibrary,
        read: impl Fn(&StimulusDefinition) -> RowFacts,
    ) {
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

    /// One definition's row facts, as last read.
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

    /// Forget everything: the project changed, or its library was reverted.
    pub fn clear(&mut self) {
        self.scope = StimulusScope::default();
        self.minis.clear();
        self.facts.clear();
    }
}
