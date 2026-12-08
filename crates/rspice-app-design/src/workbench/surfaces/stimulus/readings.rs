//! What each stimulus says as the project holds it, read once per change of
//! it.
//!
//! The library's rows, the instrument on a record nobody is typing into and
//! the Problems page all read the same things off a stimulus: the line the
//! generator writes for it, what the contract says about it, what the
//! engine's parser refuses, the findings those make, and the figure and gap
//! its row shows. Read by each of them on every frame, that was the library
//! times the generator on every pointer move, and an edit to one stimulus
//! read every other one again. So each stimulus's reading is kept beside the
//! record it was read from, and a record is known unchanged by being the same
//! shared record: the library holds each record behind an `Arc` and copies
//! one only to change it, and a reading holds its record too, so a record
//! that has changed in any way is another allocation, never the same one
//! changed in place.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rspice_core::netlist::SourceRules;

use crate::properties::PropertyEditorSchema;
use crate::properties::source_preview::{self, MiniGap};
use crate::simulation::placed_sources;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use crate::state::{SourceContractFinding, StimulusLibrary};
use crate::ui::widgets::Problem;

use super::{Finding, Severity};

/// Everything read off one stimulus as the project holds it.
#[derive(Debug)]
pub struct StoredReading {
    /// The specification the generator writes for it, or its refusals.
    pub spec: Arc<Result<String, Vec<String>>>,
    /// What the source contract says about it.
    pub contract: Arc<Vec<SourceContractFinding>>,
    /// What the engine's parser says when it refuses its card.
    pub engine_refusal: Arc<Option<String>>,
    /// Every finding about it, errors first.
    pub findings: Vec<Finding>,
    /// How many of the findings are problems.
    pub problems: usize,
    /// The mark of the worst of them.
    pub worst: Option<Problem>,
    /// The one number that tells it apart from others of its type.
    pub figure: String,
    /// What its mini shows where it has no curve.
    pub(crate) gap: MiniGap,
}

impl StoredReading {
    /// The findings the Problems page lists and a row counts: those the deck
    /// refuses and those that are most likely a mistake. A note says what a
    /// field does, and is no problem.
    pub fn problem_findings(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|finding| finding.severity != Severity::Note)
    }
}

/// Each stimulus's reading, beside the record it was read from.
///
/// Runtime only, and cleared whenever the project changes: a reading is a
/// fact about a record, and the record it holds is what says whether it is
/// still the project's.
#[derive(Debug, Clone, Default)]
pub struct StimulusReadings {
    /// The rules every reading was read by: what the deck refuses depends on
    /// them, so other rules read every stimulus again.
    read_by: Option<SourceRules>,
    held: HashMap<StimulusId, (Arc<StimulusDefinition>, Arc<StoredReading>)>,
    /// The library, by its stamp, every one of whose records was read when
    /// it stood: a frame on that library reads nothing and compares nothing.
    settled: Option<u64>,
}

impl StimulusReadings {
    /// Forget every reading.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Read every stimulus `library` holds that changed since it was last
    /// read, by `rules`, and forget those it no longer holds.
    pub fn settle(
        &mut self,
        registry: &PropertyEditorSchema,
        library: &StimulusLibrary,
        rules: SourceRules,
    ) {
        self.read_by(rules);
        if self.settled == Some(library.stamp()) {
            return;
        }
        let held: HashSet<StimulusId> = library
            .definitions()
            .iter()
            .map(|record| record.id())
            .collect();
        self.held.retain(|id, _| held.contains(id));
        for record in library.definitions() {
            self.read(registry, record, rules);
        }
        self.settled = Some(library.stamp());
    }

    /// `record`'s reading by `rules`, read now only if `record` is not the
    /// record it was last read from.
    pub fn of(
        &mut self,
        registry: &PropertyEditorSchema,
        record: &Arc<StimulusDefinition>,
        rules: SourceRules,
    ) -> Arc<StoredReading> {
        self.read_by(rules);
        self.read(registry, record, rules)
    }

    /// The reading of `record`, if it is the record last read.
    #[must_use]
    pub fn get(&self, record: &Arc<StimulusDefinition>) -> Option<&StoredReading> {
        self.held
            .get(&record.id())
            .filter(|(held, _)| Arc::ptr_eq(held, record))
            .map(|(_, reading)| &**reading)
    }

    fn read_by(&mut self, rules: SourceRules) {
        if self.read_by != Some(rules) {
            self.held.clear();
            self.settled = None;
            self.read_by = Some(rules);
        }
    }

    fn read(
        &mut self,
        registry: &PropertyEditorSchema,
        record: &Arc<StimulusDefinition>,
        rules: SourceRules,
    ) -> Arc<StoredReading> {
        if let Some((held, reading)) = self.held.get(&record.id())
            && Arc::ptr_eq(held, record)
        {
            return Arc::clone(reading);
        }
        let reading = Arc::new(stored_reading(registry, record, rules));
        self.held
            .insert(record.id(), (Arc::clone(record), Arc::clone(&reading)));
        // A record read on its own may not be the one the settled library
        // holds, so the next settle looks again.
        self.settled = None;
        reading
    }
}

/// Read everything one stimulus says, as the project holds it, by `rules`.
fn stored_reading(
    registry: &PropertyEditorSchema,
    record: &StimulusDefinition,
    rules: SourceRules,
) -> StoredReading {
    let read = super::stored_findings(registry, record, rules);
    let problems = read
        .findings
        .iter()
        .filter(|finding| finding.severity != Severity::Note)
        .count();
    let worst = if read.findings.iter().any(|finding| finding.blocking()) {
        Some(Problem::Failure)
    } else if problems == 0 {
        None
    } else {
        Some(Problem::Warning)
    };
    StoredReading {
        spec: Arc::new(read.spec),
        contract: Arc::new(read.contract),
        engine_refusal: Arc::new(read.engine_refusal),
        findings: read.findings,
        problems,
        worst,
        figure: placed_sources::source_key_figure_spelled(
            &record.transient_component(),
            source_preview::display_spelling,
        ),
        gap: MiniGap::of(record),
    }
}
