//! Reload, Copy into project and Remove, for the project's model files, as every
//! place that offers them does them: the Models workspace and Project >
//! Dependencies. Each is one step of Undo, and says what it did.

use crate::state::model_library::{ModelLibraryManager, ModelSourceAuthority};
use crate::workbench::app_state::design_history::{
    publish_model_library_candidate, publish_model_library_set_candidate,
};

use super::Model;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::workbench::app_state::parts_index::PartRow;

/// A part of a library folder once its file is in the project.
#[derive(Debug, Clone)]
pub struct CopiedPart {
    /// The project's own copy of the part, as its parts index lists it.
    pub part: PartRow,
    /// What was done, as a sentence.
    pub receipt: String,
}

impl Model {
    /// Why no file of a library folder can be copied into the project now,
    /// if none can.
    #[must_use]
    pub fn folder_file_copy_refusal(&self) -> Option<String> {
        if !self.project_open.is_open() {
            return Some("Open a project to copy this part's file into.".to_owned());
        }
        self.safe_mode.project_read_only().then(|| {
            "The project is open read-only, so this part's file cannot be copied into it."
                .to_owned()
        })
    }

    /// Copy the file that `part`, of a library folder, is in into the project
    /// with the files it includes, as one step of Undo, and say so in the
    /// log: a run reads its parts from then on.
    pub fn copy_folder_part_into_project(&mut self, part: &PartRow) -> Result<CopiedPart, String> {
        let file = part
            .in_folder
            .clone()
            .ok_or_else(|| format!("{} is in no library folder.", part.name))?;
        if let Some(refusal) = self.folder_file_copy_refusal() {
            return Err(refusal);
        }
        let failed = |error| format!("{} was not copied into the project. {error}", file.name);
        let folder = self.parts_index().folder_named(&file.folder);
        let mut candidate = self.model_library_manager.clone();
        let library = candidate.add_copy_of(&file.library).map_err(failed)?;
        publish_model_library_candidate(
            self,
            candidate,
            &library,
            format!("copy the model file {} into the project", file.name),
        )
        .map_err(failed)?;
        let part = self
            .parts_index()
            .part_named(&library, &part.name)
            .cloned()
            .ok_or_else(|| format!("The copy of {} does not hold {}.", file.name, part.name))?;
        let receipt = format!(
            "Copied {} from the library folder {folder} into the project.",
            file.name
        );
        self.record(LogSeverity::Info, LogSource::Studio, receipt.clone());
        Ok(CopiedPart { part, receipt })
    }

    /// Why the project's model file `library` cannot be read from its disk
    /// again now, if it cannot: in a browser, or when the project holds the
    /// file itself.
    #[must_use]
    pub fn model_file_reload_refusal(&self, library: &str) -> Option<String> {
        if cfg!(target_arch = "wasm32") {
            return Some("A browser cannot read a model file of this computer.".to_owned());
        }
        self.not_linked(library)
    }

    /// Why the project's model file `library` cannot be copied into the
    /// project now, if it cannot: the project is read-only, or holds the
    /// file already.
    #[must_use]
    pub fn model_file_copy_refusal(&self, library: &str) -> Option<String> {
        if self.safe_mode.project_read_only() {
            return Some("The project is open read-only.".to_owned());
        }
        self.not_linked(library)
    }

    /// Why `library` is no linked file, if it is none.
    fn not_linked(&self, library: &str) -> Option<String> {
        let Some(held) = self.model_library_manager.get_library(library) else {
            return Some(format!("{library} is no longer in the project."));
        };
        match held.source_authority {
            ModelSourceAuthority::ProjectOwned { .. } => Some(format!(
                "{library} is written in Models, not a file on disk."
            )),
            _ if !held.has_external_root() => Some(format!("{library} was not read from a file.")),
            ModelSourceAuthority::External => None,
            _ => Some(format!("{library} is copied into the project already.")),
        }
    }

    /// Copy the linked model file `library` into the project as it was read,
    /// with the files it includes, as one step of Undo, and say so.
    pub fn copy_model_file_into_project(&mut self, library: &str) -> Result<String, String> {
        if let Some(refusal) = self.model_file_copy_refusal(library) {
            return Err(refusal);
        }
        let mut candidate = self.model_library_manager.clone();
        candidate.copy_library_into_project(library)?;
        publish_model_library_candidate(
            self,
            candidate,
            library,
            format!("copy the model file {library} into the project"),
        )?;
        Ok(format!(
            "The model file '{library}' is copied into the project now; a run reads the copy wherever its file goes."
        ))
    }

    /// Take the linked model file `library` as `candidate` read it again from
    /// `file`, as one step of Undo, and say so; a file that reads as it did
    /// changes nothing.
    pub fn take_reloaded_model_file(
        &mut self,
        candidate: ModelLibraryManager,
        library: &str,
        file: &str,
    ) -> Result<String, String> {
        let unchanged = self
            .model_library_manager
            .get_library(library)
            .zip(candidate.get_library(library))
            .is_some_and(|(before, after)| {
                before.root_path == after.root_path
                    && before.source_closure == after.source_closure
                    && before.source_authority == after.source_authority
            });
        if unchanged {
            return Ok(format!(
                "The model file '{library}' has not changed on disk since it was read."
            ));
        }
        publish_model_library_candidate(
            self,
            candidate,
            library,
            format!("reload the model file {library}"),
        )?;
        Ok(format!("Reloaded the model file '{library}' from {file}."))
    }

    /// Take the model file `library` out of the project, as one step of
    /// Undo, and say how many components used it. The file itself stays
    /// where it is.
    pub fn remove_model_file(&mut self, library: &str) -> Result<String, String> {
        let used = self.components_using_model_file(library);
        let mut candidate = self.model_library_manager.clone();
        if candidate.remove_library(library).is_none() {
            return Err(format!("{library} is no longer in the project."));
        }
        publish_model_library_set_candidate(
            self,
            candidate,
            format!("remove the model file {library}"),
        )?;
        Ok(match used {
            0 => format!("Removed the model file '{library}'. No component used it."),
            1 => format!(
                "Removed the model file '{library}'. One component used it; Undo puts it back."
            ),
            _ => format!(
                "Removed the model file '{library}'. {used} components used it; Undo puts it back."
            ),
        })
    }

    /// How many components, across every schematic of the project, read a
    /// model or subcircuit from the model file `name`. The open schematic is
    /// counted as it is drawn, edits not yet in its buffer included.
    fn components_using_model_file(&self, name: &str) -> usize {
        let lookup = self.model_lookup();
        let active = self.workspace.content.active_key();
        self.workspace
            .content
            .schematic_buffers
            .iter()
            .map(|(key, schematic)| {
                if *key == active {
                    self.schematic.document()
                } else {
                    schematic.document()
                }
            })
            .flat_map(|document| document.components.iter())
            .filter(|component| {
                self.part_definition_in(&lookup, component)
                    .and_then(|definition| self.library_defining(&definition))
                    .is_some_and(|library| library.name.eq_ignore_ascii_case(name))
            })
            .count()
    }
}
