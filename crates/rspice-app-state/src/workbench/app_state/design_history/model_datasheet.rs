//! Keeping the points read off a part's datasheet with the project's record
//! of the model file that holds the part.

use rspice_model_library::DatasheetCurve;

use super::ModelDefinitionRecord;
use crate::workbench::app_state::model::Model;

impl Model {
    /// Keep `curves` as the datasheet points of `part`, a part of the model
    /// library `library`, as one step of the project's history.
    ///
    /// The library may be a file the project only links: the points are
    /// kept with the project's record of the file, and the file is never
    /// written. No run reads them, so results drawn before stay current.
    pub fn publish_datasheet(
        &mut self,
        library: &str,
        part: &str,
        curves: Vec<DatasheetCurve>,
    ) -> Result<(), String> {
        if !self.project_open.is_open() {
            return Err("Open a project to keep datasheet points.".to_owned());
        }
        if self.safe_mode.project_read_only() {
            return Err("The project is open read-only.".to_owned());
        }
        let before = self
            .model_library_manager
            .get_library(library)
            .ok_or_else(|| format!("The project no longer holds {library}."))?
            .clone();
        if before.datasheet(part) == curves {
            return Ok(());
        }
        let revision = self
            .workspace
            .content
            .project
            .advance_revision()
            .map_err(|error| error.to_string())?;
        let mut after = before.clone();
        after.set_datasheet(part, curves);
        self.model_library_manager.add_library(after.clone());
        self.workspace.content.project_metadata_dirty = true;
        self.record_model_definition_transaction(ModelDefinitionRecord {
            description: format!("save datasheet points of {part}"),
            library: library.to_owned(),
            model: part.to_owned(),
            before: Some(before),
            after: Some(after),
            undo_guard_revision: revision,
            redo_guard_revision: None,
        });
        Ok(())
    }
}
