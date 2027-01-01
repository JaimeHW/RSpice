//! What in a project names files on this computer, and what of it changes when
//! the project gets copies of files from other folders.

use std::path::PathBuf;
use std::sync::Arc;

use rspice_design::deck::DeckId;
use rspice_design::project_sources::ProjectSourceBundle;
use rspice_design::schematic::owned::FileText;
use rspice_design::stimulus_library::definition::StimulusId;
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::product::{AnalysisInstanceId, SimulationPlanId};

/// One thing of a project that names files.
#[derive(Debug, Clone)]
pub enum Names {
    /// A model file, with all it includes.
    ModelFile {
        library: String,
        /// Where they are, when the file is linked.
        files: Vec<PathBuf>,
        /// What they say, which can name data.
        texts: Vec<(PathBuf, Arc<str>)>,
    },
    /// The bias point that an analysis of a test starts from.
    Bias {
        test: SimulationPlanId,
        analysis: AnalysisInstanceId,
        file: String,
    },
    /// A sheet: each text of an object on it that can name a file.
    Sheet {
        sheet: CellViewRef,
        texts: Vec<(u64, FileText, String)>,
    },
    Source(Box<ProjectSourceBundle>),
    Stimulus {
        id: StimulusId,
        file: String,
    },
    /// A netlist that is kept as a file.
    Deck {
        id: DeckId,
        file: PathBuf,
    },
    /// A library in a folder of its own, with the files there.
    Library {
        name: String,
        folder: PathBuf,
        files: Vec<PathBuf>,
    },
}

/// Files from other folders that are in the project's folder now, and what of
/// the project has to change so that it reads them there.
#[derive(Debug, Default)]
pub struct CopiedFiles {
    /// What was in another folder, by name.
    pub names: Vec<String>,
    /// Linked model files that the project is to hold itself, each with the
    /// texts that name copies.
    pub(crate) model_files: Vec<(String, Vec<ChangedText>)>,
    /// Libraries that it is to hold itself.
    pub(crate) libraries: Vec<String>,
    /// What names a file, as it was and as it is to be.
    pub(crate) changes: Vec<(Names, Names)>,
    pub(crate) written: WrittenFiles,
}

/// A text of a model file as it was and as it is to be.
#[derive(Debug, Clone)]
pub(crate) struct ChangedText {
    pub path: PathBuf,
    pub before: Arc<str>,
    pub after: String,
}

/// What was written for copies. It is taken back unless it is kept.
#[derive(Debug, Default)]
pub(crate) struct WrittenFiles {
    /// Files that were not there before.
    pub new: Vec<PathBuf>,
    /// Files of the project that name copies now.
    pub changed: Vec<ChangedFile>,
}

/// A file as it was and as it is.
#[derive(Debug, Clone)]
pub(crate) struct ChangedFile {
    pub path: PathBuf,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
}

impl ChangedFile {
    /// Write the file as it is to be, or with `back` as it was. Refused when
    /// it holds anything else by now.
    pub fn write(&self, back: bool) -> Result<(), String> {
        let (from, to) = if back {
            (&self.after, &self.before)
        } else {
            (&self.before, &self.after)
        };
        let name = || (self.path.file_name()).map(|name| name.to_string_lossy().into_owned());
        let cannot = |why: &dyn std::fmt::Display| {
            format!(
                "“{}” could not be written: {why}.",
                name().unwrap_or_default()
            )
        };
        let there = std::fs::read(&self.path).map_err(|error| cannot(&error))?;
        if there == *to {
            return Ok(());
        }
        if there != *from {
            return Err(cannot(&"it changed since"));
        }
        write_whole(&self.path, to).map_err(|error| cannot(&error))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_whole(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    rspice_output::write_atomic(path, |file| file.write_all(bytes))
        .map_err(rspice_output::AtomicArtifactError::into_io_error)
}

#[cfg(target_arch = "wasm32")]
fn write_whole(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

impl WrittenFiles {
    /// Leave the files as they are written.
    pub fn keep(&mut self) -> Vec<ChangedFile> {
        self.new.clear();
        std::mem::take(&mut self.changed)
    }
}

impl Drop for WrittenFiles {
    fn drop(&mut self) {
        for file in &self.changed {
            if let Err(why) = file.write(true) {
                log::warn!("a file that names a copy was left as it is: {why}");
            }
        }
        for path in &self.new {
            if let Err(error) = std::fs::remove_file(path) {
                log::warn!("the copy {} was left: {error}", path.display());
            }
        }
    }
}
