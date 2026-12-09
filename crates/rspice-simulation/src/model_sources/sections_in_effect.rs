//! The model section each ticked file of a test runs.
//!
//! Read from the test's choices on Simulate's Models card and the catalogue
//! alone: nothing is sealed and no file is read, so the toolbar can say what a
//! run reads without preparing one. Each file with sections runs the section
//! the test chose of it, as the run reads it.

use std::path::Path;

use rspice_model_library::{ModelCatalog, ModelFileChoice, ModelLibrary};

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
}

impl SectionsInEffect {
    /// Each ticked file with sections and the section it runs, in the rows'
    /// order. A file whose section the run cannot find, or of which the test
    /// chose none, is left out: the run is refused before it reads any.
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
}

/// What a test making `choices` runs at the nominal point, read from
/// `catalog`: each file the test reads, in lookup order, with the section
/// its choice names.
#[must_use]
pub fn sections_in_effect(choices: &[ModelFileChoice], catalog: &ModelCatalog) -> SectionsInEffect {
    let files = catalog
        .sources_read(choices)
        .iter()
        .filter_map(|(library, chosen)| {
            let chosen = chosen.as_deref()?;
            let section = library
                .corners
                .values()
                .filter(|section| super::seals(section))
                .find(|section| section.name.eq_ignore_ascii_case(chosen))?;
            Some(FileSection {
                file: shown_name(library),
                section: section.name.clone(),
            })
        })
        .collect();
    SectionsInEffect { files }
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
