//! Using a stimulus on a placed source, and making a follower local again:
//! each one component transaction on the open sheet.

use crate::state::CellViewRef;
use crate::state::stimulus_library::definition::StimulusId;
use crate::workbench::app_state::model::Model;

/// One source that follows a stimulus, wherever in the project it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StimulusUser {
    /// The cell view the source is drawn in.
    pub cell_view: CellViewRef,
    /// The source's id in that cell view.
    pub component_id: u64,
    /// The source's deck spelling.
    pub reference: String,
}

impl Model {
    /// Every source in every schematic of the project that follows
    /// `stimulus`, whether the active plan reaches it or not: the answer for
    /// what a change to the stimulus, or its deletion, reaches.
    #[must_use]
    pub fn stimulus_users(&self, stimulus: StimulusId) -> Vec<StimulusUser> {
        self.schematic_documents()
            .into_iter()
            .flat_map(|(cell_view, document)| {
                document
                    .components
                    .iter()
                    .filter(|component| component.follows == Some(stimulus))
                    .map(move |component| StimulusUser {
                        cell_view: cell_view.clone(),
                        component_id: component.id,
                        reference: component.spice_instance_name(),
                    })
            })
            .collect()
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
        let held = self
            .workspace
            .content
            .stimulus_library
            .get(stimulus)
            .cloned()
            .ok_or_else(|| "This project no longer has that stimulus.".to_owned())?;
        let expected = self.placed_component(component_id)?;
        let mut candidate = expected.clone();
        held.use_on(&mut candidate)?;
        let reference = candidate.spice_instance_name();
        self.edit_component_transaction(&expected, candidate, "use stimulus")?;
        Ok(format!("{reference} follows {}.", held.name()))
    }

    /// Give the follower `component_id` its stimulus's values as its own and
    /// stop it following, and say what happened. The line it writes does not
    /// change.
    ///
    /// A local source reads its data file from disk, never from a stimulus's
    /// stored copy, so a file follower is made local only while the file it
    /// names is there to be read; otherwise the copy is refused with the
    /// reason, rather than leaving a source whose data has gone.
    pub fn make_local_copy(&mut self, component_id: u64) -> Result<String, String> {
        let expected = self.placed_component(component_id)?;
        let name = self
            .workspace
            .content
            .stimulus_library
            .drive_of(&expected)
            .stimulus()
            .map(|stimulus| stimulus.name().to_owned());
        if let Some(refusal) = self.local_copy_refusal(&expected) {
            return Err(refusal);
        }
        let mut candidate = expected.clone();
        self.workspace
            .content
            .stimulus_library
            .make_local_copy(&mut candidate)?;
        let reference = candidate.spice_instance_name();
        self.edit_component_transaction(&expected, candidate, "make local copy")?;
        Ok(match name {
            Some(name) => format!("{reference} has its own copy of {name}'s values."),
            None => format!("{reference} has its own values."),
        })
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
    /// the line never reads it, would both lie.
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
