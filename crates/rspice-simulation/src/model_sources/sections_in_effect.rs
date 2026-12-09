//! The model section each ticked file of a test runs.
//!
//! Read from the test's rows on Simulate's Models card and the catalogue
//! alone: nothing is sealed and no file is read, so the toolbar can say what a
//! run reads without preparing one. Each file is decided by the run's own
//! decision, [`library_corners`], so what the toolbar names is what the run
//! reads.

use std::path::Path;

use rspice_model_library::{ModelCatalog, ModelLibrary, ProcessCorner, SimulationPlanModelBinding};
use rspice_vocabulary::product::ProcessCorner as CornerProcess;

use super::process_binding::{PROCESSES, library_corners, seals};

/// A ticked file with sections, and the section a run at the nominal point
/// reads from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSection {
    /// The file's name, or the library's where it is held without a file.
    pub file: String,
    /// The section, as the file names it.
    pub section: String,
}

/// What the ticked files of a test run at the nominal point.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SectionsInEffect {
    files: Vec<FileSection>,
    /// Some ticked file with sections has none chosen, so the nominal
    /// process names the one it runs.
    left_to_the_process: bool,
    /// The processes at which every ticked file has what a run reads.
    runs_at: Vec<CornerProcess>,
}

impl SectionsInEffect {
    /// Each ticked file with sections and the section it runs, in the rows'
    /// order. A file whose section the run cannot find is left out: the run
    /// is refused before it reads any.
    #[must_use]
    pub fn files(&self) -> &[FileSection] {
        &self.files
    }

    /// The sections the files run, each once, in the rows' order. Two names
    /// that differ only in case are one section, as a run finds them.
    #[must_use]
    pub fn sections(&self) -> Vec<&str> {
        let mut sections: Vec<&str> = Vec::new();
        for file in &self.files {
            if !sections
                .iter()
                .any(|seen| seen.eq_ignore_ascii_case(&file.section))
            {
                sections.push(&file.section);
            }
        }
        sections
    }

    /// Whether the nominal process picks the section of some ticked file: a
    /// file with sections whose row chose none.
    #[must_use]
    pub fn left_to_the_process(&self) -> bool {
        self.left_to_the_process
    }

    /// Whether a run at `process` finds what it reads in every ticked file.
    #[must_use]
    pub fn runs_at(&self, process: CornerProcess) -> bool {
        self.runs_at.contains(&process)
    }
}

/// What the ticked `rows` of a test run at the nominal `process`, read from
/// `catalog`. A row whose library the catalogue no longer holds is left out:
/// the run refuses it before it reads a section.
#[must_use]
pub fn sections_in_effect(
    rows: &[SimulationPlanModelBinding],
    process: CornerProcess,
    catalog: &ModelCatalog,
) -> SectionsInEffect {
    let ticked = rows
        .iter()
        .filter(|row| row.enabled)
        .filter_map(|row| {
            Some((
                catalog.get_library(&row.library_name)?,
                row.selected_corner.as_deref(),
            ))
        })
        .collect::<Vec<_>>();
    let files = ticked
        .iter()
        .filter_map(|(library, chosen)| {
            let read = library_corners([(sections(library), *chosen)], &[], process, true).ok()?;
            let corner = read.into_iter().next().flatten()?;
            Some(FileSection {
                file: shown_name(library),
                section: corner.name.clone(),
            })
        })
        .collect();
    let left_to_the_process = ticked
        .iter()
        .any(|(library, chosen)| chosen.is_none() && sections(library).next().is_some());
    let runs_at = PROCESSES
        .into_iter()
        .filter(|process| {
            library_corners(
                ticked
                    .iter()
                    .map(|(library, chosen)| (sections(library), *chosen)),
                &[],
                *process,
                true,
            )
            .is_ok()
        })
        .collect();
    SectionsInEffect {
        files,
        left_to_the_process,
        runs_at,
    }
}

/// The sections of `library` a run can read.
fn sections(library: &ModelLibrary) -> impl Iterator<Item = &ProcessCorner> + Clone {
    library.corners.values().filter(|corner| seals(corner))
}

/// `library` as a reader knows it: the name of its file, or its own name
/// where it is held without one.
fn shown_name(library: &ModelLibrary) -> String {
    library
        .root_path
        .as_deref()
        .filter(|_| !library.source_authority.uses_retained_bytes())
        .and_then(Path::file_name)
        .map_or_else(
            || library.name.clone(),
            |name| name.to_string_lossy().into_owned(),
        )
}
