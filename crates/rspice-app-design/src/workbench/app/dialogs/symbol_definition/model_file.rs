//! The model file an LTspice symbol names, when the project does not have it.
//!
//! LTspice looks for it beside the symbol, and so does the form: a file of
//! that name in the symbol's folder is read, off the interface thread, and
//! offered with a tick. Where there is none, or it does not define the
//! subcircuit, the reader chooses the file. It joins the project with the
//! symbol, as one step of Undo.

use std::path::PathBuf;

use egui::Context;

use super::SymbolImportDialogState;
use super::import_workflow::{BROWSE, NamedSubcircuit};
use crate::state::model_library::file_reading::{ModelFileRead, ModelFileReading};
use crate::state::model_library::{MODEL_SOURCE_EXTENSIONS, ModelLibrary};
use crate::ui::widgets::FormRows;
use crate::workbench::app::dialogs::subcircuit_symbol::SubcircuitChoice;
use crate::workbench::app_state::Model;

const LABEL: &str = "Model file";

/// Where the form is with the model file of the symbol chosen.
#[derive(Debug, Clone, Default)]
pub enum SymbolModelFile {
    /// The project has the subcircuit, or no symbol is chosen.
    #[default]
    NotNeeded,
    /// The project does not have it, and no file of the name the symbol
    /// gives lies beside the symbol.
    NotFound,
    /// The file called this is being read.
    Reading(String, ModelFileReading),
    /// The file called this is not the one, and why.
    Refused(String, String),
    /// The file called this defines the subcircuit; it is added when ticked.
    Read {
        name: String,
        library: Box<ModelLibrary>,
        add: bool,
    },
}

impl SymbolModelFile {
    /// What the project takes in of the file.
    #[must_use]
    pub fn added(&self) -> Option<&ModelLibrary> {
        match self {
            Self::Read { library, add, .. } if *add => Some(library),
            _ => None,
        }
    }

    /// What the form says while the file is read.
    pub(super) fn reading(&self) -> Option<String> {
        match self {
            Self::Reading(name, _) => Some(format!("Reading {name}\u{2026}")),
            _ => None,
        }
    }

    /// The file's row, once the symbol needs one; whether the reader asked to
    /// choose it.
    pub(super) fn show(&mut self, rows: &mut FormRows<'_>) -> bool {
        match self {
            Self::NotNeeded => false,
            Self::NotFound => rows.value_action(LABEL, "None chosen", BROWSE),
            Self::Reading(name, _) => {
                rows.value(LABEL, name);
                false
            }
            Self::Refused(name, _) => rows.value_action(LABEL, name, BROWSE),
            Self::Read { name, library, add } => {
                let kept = match &library.root_path {
                    Some(path) if !library.source_authority.is_project_owned() => {
                        format!("The project reads it where it is: {}.", path.display())
                    }
                    _ => "The project keeps a copy of it.".to_owned(),
                };
                rows.check_with_hint(LABEL, &format!("Add {name} to the project"), add, &kept);
                false
            }
        }
    }

    /// Stop reading, for a form that closes or takes another symbol.
    pub(super) fn cancel(&self) {
        if let Self::Reading(_, reading) = self {
            reading.cancel();
        }
    }

    /// The first of the files `read` that defines the subcircuit `wanted`.
    fn of(name: String, read: Vec<ModelFileRead>, wanted: &NamedSubcircuit, model: &Model) -> Self {
        let mut why = None;
        for file in read {
            let name = file
                .path
                .file_name()
                .map_or_else(|| name.clone(), |name| name.to_string_lossy().into_owned());
            match file.outcome {
                Ok(read) => {
                    if let Some(library) = read.library
                        && wanted.in_library(&library, model).is_some()
                    {
                        return Self::Read {
                            name,
                            library: Box::new(library),
                            add: true,
                        };
                    }
                }
                Err(error) => {
                    why.get_or_insert_with(|| format!("{name} was not read: {error}"));
                }
            }
        }
        let why = why.unwrap_or_else(|| {
            format!(
                "{name} does not define the subcircuit {}. Choose the file that does.",
                wanted.name
            )
        });
        Self::Refused(name, why)
    }
}

impl NamedSubcircuit {
    /// The subcircuit as the model file `library` defines it.
    pub(super) fn in_library(
        &self,
        library: &ModelLibrary,
        model: &Model,
    ) -> Option<SubcircuitChoice> {
        library
            .subcircuit_named(&self.name, &model.sections_read(library))
            .and_then(|interface| SubcircuitChoice::of(library, interface))
    }

    /// Why the symbol `source` cannot be imported while its subcircuit is
    /// not found, for a form at `file` with the model file.
    pub(super) fn missing(&self, source: &str, file: &SymbolModelFile, beside: bool) -> String {
        let name = &self.name;
        match (file, &self.file) {
            (SymbolModelFile::Refused(_, why), _) => why.clone(),
            (SymbolModelFile::NotFound, Some(file)) => {
                let nor = if beside {
                    ", nor beside the symbol"
                } else {
                    ""
                };
                format!(
                    "{source} needs the subcircuit {name} from {file}. That file is not in the \
                     project{nor}: choose it."
                )
            }
            (SymbolModelFile::NotFound, None) => format!(
                "{source} needs the subcircuit {name}, which no model file of the project \
                 defines: choose the file that does."
            ),
            (_, Some(file)) => format!(
                "{source} needs the subcircuit {name} from {file}, which the project does not have."
            ),
            (_, None) => format!(
                "{source} needs the subcircuit {name}, which no model file of the project defines."
            ),
        }
    }
}

impl SymbolImportDialogState {
    /// Look once for the model file of the symbol chosen, and take what was
    /// read of it since the last frame.
    pub(super) fn follow_model_file(&mut self, model: &Model, ctx: &Context) {
        if self.source_text.is_empty() {
            return;
        }
        let first_look = !std::mem::replace(&mut self.looked, true);
        #[cfg(target_arch = "wasm32")]
        self.take_picked_model_file(model, ctx);
        if first_look {
            let Some(wanted) = NamedSubcircuit::not_in_project(self, model) else {
                return;
            };
            let beside = self
                .folder
                .as_deref()
                .zip(wanted.file.as_deref())
                .map(|(folder, file)| folder.join(file))
                .filter(|path| path.is_file());
            match beside {
                Some(path) => self.read_model_file(path, model, ctx),
                None => self.model_file = SymbolModelFile::NotFound,
            }
        }
        if let SymbolModelFile::Reading(name, reading) = &self.model_file
            && let Some(read) = reading.take()
        {
            let name = name.clone();
            self.model_file = NamedSubcircuit::not_in_project(self, model)
                .map_or(SymbolModelFile::NotNeeded, |wanted| {
                    SymbolModelFile::of(name, read, &wanted, model)
                });
        }
    }

    fn read_model_file(&mut self, path: PathBuf, model: &Model, ctx: &Context) {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let ctx = ctx.clone();
        let libraries = model.model_library_manager.clone();
        let started = ModelFileReading::start_as_kept(path, libraries, move || {
            ctx.request_repaint();
        });
        self.model_file = match started {
            Ok(reading) => SymbolModelFile::Reading(name, reading),
            Err(error) => {
                let why = format!("{name} was not read: {error}");
                SymbolModelFile::Refused(name, why)
            }
        };
    }

    /// Ask for the model file.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn choose_model_file(&mut self, model: &Model, ctx: &Context) {
        let kind = crate::io::file_exchange::FileKind {
            label: LABEL,
            extensions: MODEL_SOURCE_EXTENSIONS,
            subject: "The model file",
            fallback_name: "model file",
        };
        if let Some(path) = crate::io::file_exchange::pick_source_path(kind) {
            self.read_model_file(path, model, ctx);
        }
    }

    /// Ask for the model file and those it includes, which a browser hands
    /// over once its picker closes.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn choose_model_file(&mut self, _: &Model, _: &Context) {
        self.picking = Some(
            rspice_app_services::workbench::browser::model_files::ModelFilePick::files(
                MODEL_SOURCE_EXTENSIONS,
            ),
        );
    }

    /// Read what the browser's picker handed over, once it has.
    #[cfg(target_arch = "wasm32")]
    fn take_picked_model_file(&mut self, model: &Model, ctx: &Context) {
        let Some(picked) = self.picking.as_ref().and_then(|pick| pick.take()) else {
            return;
        };
        self.picking = None;
        let handed = match picked {
            Ok(None) => return,
            Ok(Some(handed)) => handed,
            Err(error) => {
                self.model_file = SymbolModelFile::Refused("None chosen".to_owned(), error);
                return;
            }
        };
        let name = handed.names().join(", ");
        let ctx = ctx.clone();
        let libraries = model.model_library_manager.clone();
        let started =
            ModelFileReading::start_handed(handed, libraries, move || ctx.request_repaint());
        self.model_file = match started {
            Ok(reading) => SymbolModelFile::Reading(name, reading),
            Err(error) => SymbolModelFile::Refused(name, error),
        };
    }
}
