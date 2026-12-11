//! The project's model files as a test's Models page and its Check read
//! them: the path each row names, the sections the file declares, and the
//! section the test picks that the file does not declare. Where each file
//! stands is the one status every place gives it.

use std::path::Path;

use crate::state::model_library::{ModelFileChoice, ModelSourceAuthority};

use super::Model;

/// Where a library the project holds came from, when it is no file on disk:
/// the project keeps its bytes, and the place it reads them from is the
/// project's own, which no reader chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanModelOrigin {
    /// Read from bytes: uploaded in a browser, brought in with a drawing, or
    /// imported in the Models workspace.
    Imported,
    /// A definition written in the Models workspace.
    WrittenInModels,
}

impl PlanModelOrigin {
    /// The words a row says after the library's name, if any. A copied file
    /// says none: its status says it is in the project, as Dependencies
    /// says it.
    pub const fn words(self) -> Option<&'static str> {
        match self {
            Self::Imported => None,
            Self::WrittenInModels => Some("written in Models"),
        }
    }

    /// The origin of a library held with `authority`; none for a file on
    /// disk.
    const fn of(authority: ModelSourceAuthority) -> Option<Self> {
        match authority {
            ModelSourceAuthority::RetainedImport { .. } => Some(Self::Imported),
            ModelSourceAuthority::ProjectOwned { .. } => Some(Self::WrittenInModels),
            ModelSourceAuthority::External => None,
        }
    }
}

impl Model {
    /// The project's libraries the open test reads, in lookup order.
    pub fn files_read(&self) -> Vec<&crate::state::model_library::ModelLibrary> {
        let choices = &self.sim_setup.model_file_choices;
        self.model_library_manager
            .lookup_order()
            .into_iter()
            .filter(|library| crate::state::model_library::reads_model_file(choices, &library.name))
            .collect()
    }

    /// The file `file` names, as the row shows it: its path from the project
    /// folder for a linked file, else its name.
    pub fn plan_model_file(&self, file: &str) -> String {
        let project = self.workspace.content.project.path.as_deref();
        self.model_library_manager
            .get_library(file)
            .filter(|library| PlanModelOrigin::of(library.source_authority).is_none())
            .and_then(|library| library.root_path.as_deref())
            .map_or_else(|| file.to_owned(), |path| shown_path(path, project))
    }

    /// Where the project's file `file` came from, when it is not a linked
    /// file.
    pub fn plan_model_origin(&self, file: &str) -> Option<PlanModelOrigin> {
        self.model_library_manager
            .get_library(file)
            .and_then(|library| PlanModelOrigin::of(library.source_authority))
    }

    /// The sections the file `file` declares, in the file's order, so its
    /// process corners lead where the file puts them first.
    pub fn plan_model_sections(&self, file: &str) -> Vec<String> {
        let Some(library) = self.model_library_manager.get_library(file) else {
            return Vec::new();
        };
        let mut corners = library
            .corners
            .values()
            .map(|corner| corner.name.clone())
            .collect::<Vec<_>>();
        corners.sort();
        corners.dedup();
        let mut sections = Vec::with_capacity(corners.len());
        for declared in library.sections_in_order() {
            if let Some(at) = corners
                .iter()
                .position(|corner| corner.eq_ignore_ascii_case(&declared))
            {
                sections.push(corners.remove(at));
            }
        }
        sections.extend(corners);
        sections
    }

    /// The section a test making `choices` reads of the file `file` that
    /// the file does not declare, if it reads one.
    pub fn plan_model_section_missing(
        &self,
        file: &str,
        choices: &[ModelFileChoice],
    ) -> Option<String> {
        let library = self.model_library_manager.get_library(file)?;
        rspice_model_library::corners_read(library, choices)
            .into_iter()
            .flatten()
            .find(|section| {
                !library
                    .corners
                    .values()
                    .any(|corner| corner.name.eq_ignore_ascii_case(section))
            })
    }
}

fn written(path: &Path) -> String {
    let shown = path.display().to_string();
    if let Some(share) = shown.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    match shown.strip_prefix(r"\\?\") {
        Some(local) => local.to_owned(),
        None => shown,
    }
}

/// `path` as a model file's row shows it: under the folder of
/// `project_file`, relative to that folder with forward slashes, as
/// `models/cmos180.lib`; anywhere else, or with no project file, whole.
fn shown_path(path: &Path, project_file: Option<&Path>) -> String {
    let whole = written(path);
    let Some(folder) = project_file
        .and_then(Path::parent)
        .map(written)
        .filter(|folder| !folder.is_empty())
    else {
        return whole;
    };
    let under = format!("{}/", folder.replace('\\', "/").trim_end_matches('/'));
    let slashed = whole.replace('\\', "/");
    match slashed.get(..under.len()) {
        Some(head) if same_path_text(head, &under) && slashed.len() > under.len() => {
            slashed[under.len()..].to_owned()
        }
        _ => whole,
    }
}

/// Whether two spellings of a path name the same place, as the host
/// compares them: a Windows path ignores case.
fn same_path_text(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}
