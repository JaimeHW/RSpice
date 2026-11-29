//! The model files a test lists, as its Models page and its Check read them:
//! the path each row names, the sections the file declares, and what is
//! wrong with it, in the words both say.
//!
//! What is wrong is read from the source drift report, which is decided on
//! events and never on a frame: the page asks for a scan when it opens and
//! Check asks for one when it is pressed.

use std::path::Path;

use crate::state::model_library::{
    ModelSourceAuthority, SimulationPlanModelBinding, model_library_source_digest,
};

use super::Model;

/// What stops one listed model file from being read as it was added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanModelProblem {
    /// The file the row names is not there, or the project no longer holds
    /// the library it was read into.
    FileNotFound,
    /// A file the row's file includes is not there.
    IncludeNotFound(String),
    /// The file's bytes are not the ones read when it was added.
    Changed,
    /// The section the row picks is not one the file declares.
    SectionMissing(String),
}

impl PlanModelProblem {
    /// The words the row's Status and a Check finding say.
    pub fn words(&self) -> String {
        match self {
            Self::FileNotFound => "File not found: check the path".to_owned(),
            Self::IncludeNotFound(file) => {
                format!("Included file {file} not found: check the path")
            }
            Self::Changed => "File changed since it was added".to_owned(),
            Self::SectionMissing(section) => format!("Section {section} is not in this file"),
        }
    }
}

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
    /// The words a row and the Add from project list say after the
    /// library's name.
    pub const fn words(self) -> &'static str {
        match self {
            Self::Imported => "imported",
            Self::WrittenInModels => "written in Models",
        }
    }

    /// The origin of a library held with `authority`; none for a file on
    /// disk or the shipped library.
    const fn of(authority: ModelSourceAuthority) -> Option<Self> {
        match authority {
            ModelSourceAuthority::RetainedImport { .. } => Some(Self::Imported),
            ModelSourceAuthority::ProjectOwned { .. } => Some(Self::WrittenInModels),
            ModelSourceAuthority::BuiltIn | ModelSourceAuthority::External => None,
        }
    }
}

impl Model {
    /// The path the row of `binding` names: the file the library was read
    /// from, relative to the project's folder with forward slashes when it
    /// sits under it and whole when it does not; or the library's name when
    /// it is no file on disk or the project no longer holds it.
    pub fn plan_model_file(&self, binding: &SimulationPlanModelBinding) -> String {
        let project = self.workspace.content.project.path.as_deref();
        self.model_library_manager
            .get_library(&binding.library_name)
            .filter(|library| PlanModelOrigin::of(library.source_authority).is_none())
            .and_then(|library| library.root_path.as_deref())
            .map_or_else(
                || binding.library_name.clone(),
                |path| shown_path(path, project),
            )
    }

    /// Where the library of `binding` came from, when it is no file on disk.
    pub fn plan_model_origin(
        &self,
        binding: &SimulationPlanModelBinding,
    ) -> Option<PlanModelOrigin> {
        self.model_library_manager
            .get_library(&binding.library_name)
            .and_then(|library| PlanModelOrigin::of(library.source_authority))
    }

    /// The libraries the project holds that are no file on disk and that the
    /// active test does not list yet, in name order, each with where it came
    /// from: what Add from project offers.
    pub fn plan_model_libraries_to_add(&self) -> Vec<(String, PlanModelOrigin)> {
        let listed = &self.sim_setup.model_bindings;
        self.model_library_manager
            .libraries_sorted()
            .into_iter()
            .filter(|library| {
                !listed
                    .iter()
                    .any(|binding| binding.library_name.eq_ignore_ascii_case(&library.name))
            })
            .filter_map(|library| {
                PlanModelOrigin::of(library.source_authority)
                    .map(|origin| (library.name.clone(), origin))
            })
            .collect()
    }

    /// The sections the file of `binding` declares, in name order; none when
    /// it declares none or the project no longer holds it.
    pub fn plan_model_sections(&self, binding: &SimulationPlanModelBinding) -> Vec<String> {
        let mut sections = self
            .model_library_manager
            .get_library(&binding.library_name)
            .map(|library| {
                library
                    .corners
                    .values()
                    .map(|corner| corner.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        sections.sort();
        sections.dedup();
        sections
    }

    /// What is wrong with the file `binding` names, as of the last drift
    /// scan; `None` when it reads as it did when it was added.
    pub fn plan_model_problem(
        &self,
        binding: &SimulationPlanModelBinding,
    ) -> Option<PlanModelProblem> {
        let Some(library) = self
            .model_library_manager
            .get_library(&binding.library_name)
        else {
            return Some(PlanModelProblem::FileNotFound);
        };
        let findings = self.source_drift_findings(&library.name);
        if let Some(gone) = findings.iter().find(|finding| finding.on_disk.is_none()) {
            let root = library.root_path.as_deref() == Some(gone.path.as_path());
            return Some(if root {
                PlanModelProblem::FileNotFound
            } else {
                PlanModelProblem::IncludeNotFound(file_name(&gone.path))
            });
        }
        let refreshed = !library.source_closure.is_empty()
            && model_library_source_digest(library) != binding.source_digest;
        if !findings.is_empty() || refreshed {
            return Some(PlanModelProblem::Changed);
        }
        binding
            .selected_corner
            .as_deref()
            .filter(|section| {
                !library
                    .corners
                    .values()
                    .any(|corner| corner.name.eq_ignore_ascii_case(section))
            })
            .map(|section| PlanModelProblem::SectionMissing(section.to_owned()))
    }
}

/// `path` as a reader writes it: without the `\\?\` that a canonical Windows
/// path carries, which names the same file.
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

/// The last part of `path`, or all of it when it has none.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}
