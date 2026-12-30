//! Using a stimulus on a placed source, and making a follower local again:
//! each one component transaction on the open sheet.

use crate::state::CellViewRef;
use crate::state::stimulus_library::definition::StimulusId;
use crate::workbench::app_state::model::Model;

use super::TestChoosing;

mod index;

pub use index::{StimulusUseIndex, StimulusUseMemo};

/// One source that follows a stimulus, wherever in the project it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StimulusUser {
    /// The cell view the source is drawn in.
    pub cell_view: CellViewRef,
    /// The source's id in that cell view.
    pub component_id: u64,
    /// The source's deck spelling.
    pub reference: String,
    /// Where it is drawn, which Show centres the drawing on.
    pub position: crate::state::Point,
}

/// Everything in the project that uses one stimulus: each source that
/// follows it, and each test that chooses it for sources on its testbench.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StimulusUses {
    pub followers: Vec<StimulusUser>,
    pub tests: Vec<TestChoosing>,
}

impl StimulusUses {
    /// How many uses: each source that follows the stimulus, and each
    /// source a test drives with it.
    #[must_use]
    pub fn count(&self) -> usize {
        self.followers.len()
            + self
                .tests
                .iter()
                .map(|choosing| choosing.sources.len())
                .sum::<usize>()
    }

    /// Whether nothing uses the stimulus.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }
}

impl Model {
    /// What uses `stimulus` across the project: the library's one answer to
    /// "is this stimulus used", which a test's choice of it is part of.
    #[must_use]
    pub fn stimulus_uses(&self, stimulus: StimulusId) -> StimulusUses {
        let index = self.stimulus_use_index();
        StimulusUses {
            followers: index.followers(stimulus).to_vec(),
            tests: index.tests(stimulus).to_vec(),
        }
    }

    /// Every source in every schematic of the project that follows
    /// `stimulus`, whether the active plan reaches it or not: the answer for
    /// what a change to the stimulus, or its deletion, reaches.
    #[must_use]
    pub fn stimulus_users(&self, stimulus: StimulusId) -> Vec<StimulusUser> {
        self.stimulus_use_index().followers(stimulus).to_vec()
    }

    /// Draw every source in the project that follows `stimulus` as the type
    /// the stimulus has now, in every cell view the workspace holds, and
    /// count them. A change of a stimulus's type calls this, so a follower's
    /// symbol is never another type's.
    pub fn retype_followers(&mut self, stimulus: StimulusId) -> usize {
        let Some(kind) = self
            .workspace
            .content
            .stimulus_library
            .get(stimulus)
            .map(|held| held.component_type())
        else {
            return 0;
        };
        let active_key = self.workspace.content.active_key();
        let mut retyped = 0;
        self.workspace.for_each_schematic_editor_mut(|key, buffer| {
            let count = buffer.retype_followers(stimulus, kind);
            if !key.eq_ignore_ascii_case(&active_key) {
                retyped += count;
            }
        });
        retyped + self.schematic.retype_followers(stimulus, kind)
    }

    /// Make the source `component_id` follow `stimulus`, keeping every field
    /// the source owns, and say what happened.
    ///
    /// Every surface that offers Use — the component's menu, Component
    /// Properties, the library — comes through here, so one use is one
    /// transaction and one console sentence wherever it is asked for.
    pub fn use_stimulus(
        &mut self,
        component_id: u64,
        stimulus: StimulusId,
    ) -> Result<String, String> {
        self.use_stimulus_on(&[component_id], stimulus)
    }

    /// Make every source of `component_ids` on the open sheet follow
    /// `stimulus`, each keeping the fields it owns, as one undo step, and say
    /// what happened. Nothing changes when any one of them cannot use it.
    pub fn use_stimulus_on(
        &mut self,
        component_ids: &[u64],
        stimulus: StimulusId,
    ) -> Result<String, String> {
        let held = self
            .workspace
            .content
            .stimulus_library
            .get(stimulus)
            .cloned()
            .ok_or_else(|| "This project no longer has that stimulus.".to_owned())?;
        let mut edits = Vec::with_capacity(component_ids.len());
        for &component_id in component_ids {
            let expected = self.placed_component(component_id)?;
            let mut candidate = expected.clone();
            held.use_on(&mut candidate)?;
            edits.push((expected, candidate));
        }
        let references = references_of(&edits);
        self.edit_sources_transaction(&edits, "use stimulus")?;
        Ok(match edits.len() {
            1 => format!("{references} follows {}.", held.name()),
            _ => format!("{references} follow {}.", held.name()),
        })
    }

    /// Give the follower `component_id` its stimulus's values as its own and
    /// stop it following, and say what happened. The line it writes does not
    /// change.
    pub fn make_local_copy(&mut self, component_id: u64) -> Result<String, String> {
        self.make_local_copies(&[component_id])
    }

    /// Give every follower of `component_ids` on the open sheet its
    /// stimulus's values as its own, as one undo step, and say what happened.
    /// The lines they write do not change.
    ///
    /// A follower of a deleted stimulus has no stimulus values to copy: it
    /// stops following with its type's default drive, as a newly placed
    /// source of its type holds it (the type's default value, and every
    /// driven field empty, so it reads the table the netlister and the
    /// property sheets read), and keeps its own fields.
    ///
    /// A local source reads its data file from disk, never from a stimulus's
    /// stored copy, so a file follower is made local only while the file it
    /// names is there to be read; otherwise the copy is refused with the
    /// reason, rather than leaving a source whose data has gone.
    pub fn make_local_copies(&mut self, component_ids: &[u64]) -> Result<String, String> {
        let library = &self.workspace.content.stimulus_library;
        let mut edits = Vec::with_capacity(component_ids.len());
        let mut stimuli = Vec::new();
        let mut deleted = Vec::new();
        for &component_id in component_ids {
            let expected = self.placed_component(component_id)?;
            if matches!(
                library.drive_of(&expected),
                crate::state::stimulus_library::follow::Drive::Missing(_)
            ) {
                let mut candidate = expected.clone();
                candidate.follows = None;
                candidate.value = candidate.kind.default_value().to_owned();
                candidate.params =
                    crate::state::stimulus_library::ownership::split(&candidate.params).1;
                deleted.push(expected.kind);
                edits.push((expected, candidate));
                continue;
            }
            if let Some(name) = library
                .drive_of(&expected)
                .stimulus()
                .map(|held| held.name())
                && !stimuli.contains(&name)
            {
                stimuli.push(name);
            }
            if let Some(refusal) = self.local_copy_refusal(&expected) {
                return Err(refusal);
            }
            let mut candidate = expected.clone();
            library.make_local_copy(&mut candidate)?;
            edits.push((expected, candidate));
        }
        let line = match (edits.len(), stimuli.as_slice(), deleted.as_slice()) {
            (1, [], [kind]) => format!(
                "{} now has its own {} values; its stimulus was deleted.",
                references_of(&edits),
                crate::state::stimulus_library::definition::StimulusFamily::of(*kind).map_or(
                    "default",
                    crate::state::stimulus_library::definition::StimulusFamily::plain_name
                )
            ),
            (1, [name], _) => format!(
                "{} has its own copy of {name}'s values.",
                references_of(&edits)
            ),
            (1, _, _) => format!("{} has its own values.", references_of(&edits)),
            _ => format!("{} hold their own values now.", references_of(&edits)),
        };
        self.edit_sources_transaction(&edits, "make local copy")?;
        Ok(line)
    }

    /// Why a source of the open sheet cannot be edited now, where the sheet
    /// alone says so: [`Self::make_local_copies`] refuses with it, and the
    /// verbs that call it are greyed with it.
    #[must_use]
    pub fn source_edit_refusal(&self) -> Option<&'static str> {
        let document = self.workspace.content.active_schematic_reference();
        if !self.project_open.is_open() || super::document_read_only(self, &document) {
            return Some(SOURCE_EDIT_READ_ONLY);
        }
        self.canvas_gesture_in_progress()
            .then_some(SOURCE_EDIT_GESTURE)
    }

    /// Replace several sources of the open sheet, none renamed, as one undo
    /// step, under the same rules one component edit keeps.
    fn edit_sources_transaction(
        &mut self,
        edits: &[(crate::state::Component, crate::state::Component)],
        description: &str,
    ) -> Result<bool, String> {
        let document = self.workspace.content.active_schematic_reference();
        let writable = self.project_open.is_open() && !super::document_read_only(self, &document);
        let prepared = self.schematic.prepare_components_transaction(edits)?;
        if !prepared.changes_document() {
            return Ok(false);
        }
        if !writable {
            return Err(SOURCE_EDIT_READ_ONLY.to_owned());
        }
        if prepared.has_pending_operation() {
            return Err(SOURCE_EDIT_GESTURE.to_owned());
        }
        let components = prepared.into_components();
        self.commit_components(components, description)?;
        Ok(true)
    }

    /// Why the follower `expected` cannot have its own copy of what it
    /// drives, if it cannot.
    ///
    /// A local source reads its data file from disk, never from a stimulus's
    /// stored copy, so a file follower is made local only while the file it
    /// names is there to be read.
    pub(super) fn local_copy_refusal(&self, expected: &crate::state::Component) -> Option<String> {
        let driven = self.workspace.content.stimulus_library.driven(expected);
        let reference = crate::simulation::stimulus_realize::data_file_reference(&driven)?;
        let path = crate::simulation::table_route::resolved(
            &reference,
            self.workspace.content.project.data_root(),
        );
        (!std::path::Path::new(&path).is_file()).then(|| {
            format!(
                "{} cannot have its own copy: its data file '{reference}' is not on disk, and \
                 only the stimulus stores its contents.",
                expected.spice_instance_name()
            )
        })
    }

    /// Commit an edit made to `shown`, a source as a surface shows it: what
    /// it drives, for a follower. One component transaction.
    ///
    /// An edit of a follower's own fields keeps it following. An edit of what
    /// it drives (its type, level or shape) makes it a local copy in the same
    /// step, and the second value is the sentence that says so: the edit is
    /// what the reader asked for, and silently dropping it, or writing it where
    /// the line never reads it, would both lie. It is refused where only the
    /// stimulus holds the data the source would still read.
    pub fn edit_shown_component(
        &mut self,
        shown: &crate::state::Component,
        mut candidate: crate::state::Component,
        description: &str,
    ) -> Result<(bool, Option<String>), String> {
        let placed = self.placed_component(shown.id)?;
        if placed.follows.is_none() {
            return Ok((
                self.edit_component_transaction(shown, candidate, description)?,
                None,
            ));
        }
        let library = &self.workspace.content.stimulus_library;
        if *library.driven(&placed) != *shown {
            return Err(
                "The source changed while it was being edited. Edit it again as it is now."
                    .to_owned(),
            );
        }
        let stopped = library.settle_edit(&mut candidate);
        // An edit that names another file, or no file, lets go of nothing.
        let reads = crate::simulation::stimulus_realize::data_file_reference;
        if stopped.is_some()
            && reads(&candidate) == reads(shown)
            && let Some(refusal) = self.local_copy_refusal(&placed)
        {
            return Err(refusal);
        }
        let reference = candidate.spice_instance_name();
        let committed = self.edit_component_transaction(&placed, candidate, description)?;
        Ok((
            committed,
            stopped.filter(|_| committed).map(|stimulus| {
                format!("{reference} no longer follows {stimulus}: it holds its own values now.")
            }),
        ))
    }

    fn placed_component(&self, component_id: u64) -> Result<crate::state::Component, String> {
        self.schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == component_id)
            .cloned()
            .ok_or_else(|| "That instance is no longer on this sheet.".to_owned())
    }
}

/// The sources an edit names, as a sentence lists them: `V1`, `V1 and V2`,
/// `V1, V2 and V3`.
fn references_of(edits: &[(crate::state::Component, crate::state::Component)]) -> String {
    let names: Vec<String> = edits
        .iter()
        .map(|(expected, _)| expected.spice_instance_name())
        .collect();
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// The sentence a source edit is refused with while the project is closed
/// or the sheet is read-only.
const SOURCE_EDIT_READ_ONLY: &str =
    "Component editing requires an open, writable project and document.";
/// The sentence a source edit is refused with while a canvas gesture is
/// still editing the drawing.
const SOURCE_EDIT_GESTURE: &str =
    "Finish or cancel the active schematic gesture before editing properties.";
