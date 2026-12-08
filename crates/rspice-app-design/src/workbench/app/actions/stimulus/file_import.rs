//! A file imported into a stimulus, read and checked beside the window.
//!
//! A picked file can be as large as the engine reads, or sit on a share that
//! is slow to read; the engine's own loader reads all of it to check it, and
//! the project keeps a copy in its data folder. None of that is done on the
//! window's thread: an import is a job of its own, as the application's other
//! long work is ([`ResultsJob`]), the status bar says what is being imported
//! while it runs, and the stimulus takes the file as one step of Undo on the
//! first frame after the job ends. A file that is refused says why in the
//! status line, and the stimulus is left as it was.

use std::path::Path;
use std::time::Duration;

use rspice_app_services::io::file_exchange::PickedBinary;
use rspice_app_services::workbench::results_job::{JobOutcome, ResultsJob};

use super::library::{edit_field, edit_stimulus, stored_data_file};
use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::stimulus_library::definition::{
    StimulusFamily, StimulusId, StoredDataFile, WAVE_CHANNEL,
};
use crate::workbench::MessageId;
use crate::workbench::app_state::Model;
use crate::workbench::state::{POINTS_FIELD, WorkbenchSession, read_field, write_field};

/// Where a picked file goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportInto {
    /// Read as two columns into the point table.
    Points,
    /// Kept as the stimulus's data file.
    File,
}

impl ImportInto {
    /// Whether a stimulus of this type takes a file picked for `self`: a
    /// point table goes into a PWL shape, and a data file into a shape that
    /// reads one. The type may have changed while the file was chosen, or
    /// while it was read.
    #[must_use]
    pub fn takes(self, family: StimulusFamily) -> bool {
        match self {
            Self::Points => family == StimulusFamily::Pwl,
            Self::File => matches!(family, StimulusFamily::PwlFile | StimulusFamily::WaveFile),
        }
    }
}

/// A file being imported into a stimulus.
#[derive(Debug, Clone)]
pub struct StimulusImport {
    stimulus: StimulusId,
    into: ImportInto,
    name: String,
    job: ResultsJob<Imported>,
}

impl StimulusImport {
    /// The name of the file being imported.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Let an import started while `hold_jobs_for_tests` held jobs work,
    /// and wait at most `patience` for it to end; whether it did.
    #[cfg(any(test, feature = "test-support"))]
    pub fn release_and_wait(&self, patience: Duration) -> bool {
        self.job.release();
        self.job.wait(patience)
    }
}

/// What an imported file turned out to be.
#[derive(Debug)]
enum Imported {
    /// A point table's text.
    Points(String),
    /// A table or a recording, kept where its line names it, with the
    /// channels of a recording.
    File {
        stored: StoredDataFile,
        channels: Option<u16>,
    },
    /// Why the stimulus cannot take the file.
    Refused(String),
}

/// The file the status bar says is being imported: the first import still
/// running.
#[must_use]
pub fn importing(imports: &[StimulusImport]) -> Option<&str> {
    imports
        .iter()
        .find(|import| !import.job.is_finished())
        .map(StimulusImport::name)
}

/// Start importing the picked `file` into `stimulus`, read, checked and kept
/// beside the window.
pub(crate) fn start_import(
    imports: &mut Vec<StimulusImport>,
    model: &Model,
    stimulus: StimulusId,
    into: ImportInto,
    file: PickedBinary,
) {
    let data_root = model
        .workspace
        .content
        .project
        .data_root()
        .map(Path::to_path_buf);
    let name = file.name().to_owned();
    let job = ResultsJob::start("stimulus-import", move |_| {
        let file = file.read()?;
        Ok(read_import(
            into,
            &file.name,
            file.bytes,
            data_root.as_deref(),
        ))
    });
    imports.push(StimulusImport {
        stimulus,
        into,
        name,
        job,
    });
}

/// Put each import that has ended into its stimulus, in the order they were
/// started, and ask for the frames that find the others ended. Called once a
/// frame, whatever the frame shows.
pub fn poll_imports(
    imports: &mut Vec<StimulusImport>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    ctx: &egui::Context,
) {
    while imports
        .first()
        .is_some_and(|import| import.job.is_finished())
    {
        let import = imports.remove(0);
        if let Some(outcome) = import.job.take_outcome() {
            take_in(&import, outcome, model, wb);
        }
    }
    if !imports.is_empty() {
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

/// What the file `name`'s `bytes` become in a stimulus taking them `into`:
/// the import's work, which reads no model and writes nothing but the copy
/// the project keeps.
fn read_import(into: ImportInto, name: &str, bytes: Vec<u8>, data_root: Option<&Path>) -> Imported {
    let read = match into {
        ImportInto::Points => points(bytes).map(Imported::Points),
        ImportInto::File => data_file(name, bytes, data_root)
            .map(|(stored, channels)| Imported::File { stored, channels }),
    };
    read.unwrap_or_else(Imported::Refused)
}

/// A point table's text, a time and a level a line, read as a paste of the
/// whole table is.
fn points(bytes: Vec<u8>) -> Result<String, String> {
    use rspice_design::properties::pwl_table::{PwlTable, pasted_points};
    let text = String::from_utf8(bytes)
        .map_err(|_| "it is not text; a point table is a time and a level a line".to_owned())?;
    pasted_points(&text).map(|points| PwlTable::of(points).text())
}

/// The file `name` as the data a stimulus stores, kept in the project's data
/// folder where the project has one, with the channels of a recording.
///
/// What the bytes hold decides what the stimulus becomes: a WAV recording
/// makes a wave file playing its first channel, and a text table a PWL FILE
/// stimulus. The stimulus stores the bytes, which is what lets a project that
/// has been zipped and mailed still describe the same run. A file the engine
/// would not read is refused before anything is kept: a stimulus that kept
/// bytes the engine refuses would preview as nothing and block every run
/// that follows it.
fn data_file(
    name: &str,
    bytes: Vec<u8>,
    data_root: Option<&Path>,
) -> Result<(StoredDataFile, Option<u16>), String> {
    let stored = stored_data_file(name, bytes)?;
    let channels = if stored.is_recording() {
        Some(crate::simulation::table_route::recording(stored.bytes())?.channels)
    } else {
        // The engine's own loader, reading the bytes a run would read.
        if let Some(reason) = crate::simulation::table_route::stored_table_refusal(&stored) {
            return Err(reason);
        }
        None
    };
    let reference =
        crate::properties::tabbed_dialog::keep_data_file(data_root, name, stored.bytes())?;
    Ok((stored.under(&reference), channels))
}

/// Put what the import of `import` read into its stimulus as one step, or
/// say why it was not.
///
/// A stimulus deleted since is left alone, as a pick for a stimulus no longer
/// on screen is; one whose type changed since is refused, saying so.
fn take_in(
    import: &StimulusImport,
    outcome: JobOutcome<Imported>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let imported = match outcome {
        JobOutcome::Done(imported) => imported,
        JobOutcome::Failed(reason) => return refuse(model, wb, reason),
        JobOutcome::Cancelled => return,
    };
    let Some(family) = model
        .workspace
        .content
        .stimulus_library
        .get(import.stimulus)
        .map(|held| held.family())
    else {
        return;
    };
    if !import.into.takes(family) {
        let refusal = wb.messages().format(
            MessageId::StimulusImportTypeChanged,
            &[("name", &import.name)],
        );
        return refuse(model, wb, refusal);
    }
    match imported {
        Imported::Refused(reason) => {
            let refusal = format!("'{}' was not imported: {reason}", import.name);
            refuse(model, wb, refusal);
        }
        Imported::Points(table) => edit_field(import.stimulus, model, wb, POINTS_FIELD, &table),
        Imported::File { stored, channels } => {
            edit_stimulus(
                model,
                wb,
                import.stimulus,
                "import a data file into",
                |held| {
                    let family = if channels.is_some() {
                        StimulusFamily::WaveFile
                    } else {
                        StimulusFamily::PwlFile
                    };
                    *held = held.with_family(family);
                    // A channel the new recording does not have falls back to its first.
                    if let Some(channels) = channels {
                        let channel = read_field(held, WAVE_CHANNEL);
                        if channel
                            .trim()
                            .parse::<u16>()
                            .map_or(true, |channel| channel >= channels)
                        {
                            write_field(held, WAVE_CHANNEL, "0");
                        }
                    }
                    write_field(held, "file", stored.reference());
                    held.data_file = Some(stored);
                    Ok(())
                },
            );
        }
    }
}

/// Say `refusal` in the status line and keep it in the log.
fn refuse(model: &mut Model, wb: &mut WorkbenchSession, refusal: String) {
    model.record(LogSeverity::Warning, LogSource::Studio, refusal.clone());
    wb.prompt(refusal);
}

#[cfg(test)]
mod tests {
    use super::{ImportInto, StimulusFamily};

    /// A file picked for one type is not taken by a stimulus whose type was
    /// changed while the picker was open.
    #[test]
    fn a_file_picked_for_one_type_is_not_taken_by_another() {
        assert!(ImportInto::Points.takes(StimulusFamily::Pwl));
        assert!(!ImportInto::Points.takes(StimulusFamily::Sin));
        assert!(!ImportInto::Points.takes(StimulusFamily::PwlFile));
        assert!(ImportInto::File.takes(StimulusFamily::PwlFile));
        assert!(ImportInto::File.takes(StimulusFamily::WaveFile));
        assert!(!ImportInto::File.takes(StimulusFamily::Pwl));
        assert!(!ImportInto::File.takes(StimulusFamily::Sin));
    }
}
