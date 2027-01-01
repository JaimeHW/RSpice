//! A project file without the text of files in other folders, for a copy that
//! goes to another computer without them. The project still names the files.

use std::collections::BTreeMap;

use rspice_design::project_sources::{ProjectSourceId, ProjectSourceRegistry};
use rspice_design::stimulus_library::definition::StimulusId;
use rspice_design::stimulus_library::library::StimulusLibrary;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::{RawValue, to_raw_value};

use crate::{ProjectIoError, ProjectModelLibrary};

/// The text and data of files in other folders that a project file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Linked model files, by the name of their library.
    pub model_files: Vec<String>,
    /// Files of Verilog sources, by their logical path.
    pub sources: Vec<(ProjectSourceId, String)>,
    /// Stimuli that keep the data of their file.
    pub stimuli: Vec<StimulusId>,
    /// Whether a netlist of a run can hold such a text.
    pub netlists: bool,
}

/// An object whose values stay as they are written.
type Fields = BTreeMap<String, Box<RawValue>>;

impl LeftOut {
    /// The project file `bytes` without them, and as it is when it holds none.
    /// The same file always gives the same bytes, and nothing is left out
    /// twice.
    pub fn from(&self, bytes: Vec<u8>) -> Result<Vec<u8>, ProjectIoError> {
        if *self == Self::default() {
            return Ok(bytes);
        }
        let left =
            (self.leave_out(&bytes)).map_err(|error| ProjectIoError::unreadable_json(&error))?;
        Ok(left.unwrap_or(bytes))
    }

    /// Returns nothing when there is nothing to leave out.
    fn leave_out(&self, bytes: &[u8]) -> Result<Option<Vec<u8>>, serde_json::Error> {
        let mut holds_some =
            !(self.model_files.is_empty() && self.sources.is_empty() && self.stimuli.is_empty());
        let mut project: Fields = serde_json::from_slice(bytes)?;
        change(&mut project, "execution_context", |context: &mut Fields| {
            let field = "model_libraries";
            change(context, field, |libraries: &mut Vec<Box<RawValue>>| {
                for held in libraries {
                    let mut library: ProjectModelLibrary = serde_json::from_str(held.get())?;
                    if self.model_files.contains(&library.name) {
                        library.leave_out_text();
                        *held = to_raw_value(&library)?;
                    }
                }
                Ok(())
            })
        })?;
        change(&mut project, "workspace", |workspace: &mut Fields| {
            let field = "project_sources";
            change(workspace, field, |sources: &mut ProjectSourceRegistry| {
                sources.leave_out_texts(|id| {
                    let of_it = self.sources.iter().filter(|(source, _)| *source == id);
                    of_it.map(|(_, path)| path.clone()).collect()
                });
                Ok(())
            })?;
            let field = "stimulus_library";
            change(workspace, field, |library: &mut StimulusLibrary| {
                for stimulus in &self.stimuli {
                    if let Some(stimulus) = library.get_mut(*stimulus) {
                        stimulus.data_file = None;
                    }
                }
                Ok(())
            })
        })?;
        if self.netlists {
            change(
                &mut project,
                "simulation_results",
                |results: &mut Fields| {
                    holds_some |= results.remove("executed_decks").is_some();
                    Ok(())
                },
            )?;
        }
        holds_some.then(|| serde_json::to_vec(&project)).transpose()
    }
}

/// Change the value of `field`, if `object` has it.
fn change<T: DeserializeOwned + Serialize>(
    object: &mut Fields,
    field: &str,
    change: impl FnOnce(&mut T) -> Result<(), serde_json::Error>,
) -> Result<(), serde_json::Error> {
    if let Some(held) = object.get_mut(field) {
        let mut value = serde_json::from_str(held.get())?;
        change(&mut value)?;
        *held = to_raw_value(&value)?;
    }
    Ok(())
}
