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
        let library = &self.workspace.content.stimulus_library;
        let name = library
            .drive_of(&expected)
            .stimulus()
            .map(|stimulus| stimulus.name().to_owned());
        let driven = library.driven(&expected);
        if let Some(reference) = crate::simulation::stimulus_realize::data_file_reference(&driven) {
            let path = crate::simulation::table_route::resolved(
                &reference,
                self.workspace.content.project.data_root(),
            );
            if !std::path::Path::new(&path).is_file() {
                return Err(format!(
                    "{} cannot have its own copy: its data file '{reference}' is not on disk, \
                     and only the stimulus stores its contents.",
                    expected.spice_instance_name()
                ));
            }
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
