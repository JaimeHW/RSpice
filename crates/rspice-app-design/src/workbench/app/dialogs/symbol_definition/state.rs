//! Import LTspice symbol: the draft.

use std::path::{Path, PathBuf};

use super::model_file::SymbolModelFile;

/// The draft of one import: the `.asy` read, the cell it becomes. The source
/// text is kept until the form closes, so a refusal can be put right without
/// choosing the file again.
#[derive(Debug, Clone, Default)]
pub struct SymbolImportDialogState {
    pub open: bool,
    /// The file chosen, by its name.
    pub source_name: String,
    pub source_text: String,
    /// The folder the symbol was read from, which its model file is looked
    /// for in. A browser names none.
    pub(crate) folder: Option<PathBuf>,
    /// Whether the model file of this symbol was looked for.
    pub(crate) looked: bool,
    pub model_file: SymbolModelFile,
    /// The browser's picker for the model file, until it answers.
    #[cfg(target_arch = "wasm32")]
    pub(crate) picking: Option<rspice_app_services::workbench::browser::model_files::ModelFilePick>,
    pub cell_name: String,
    pub library: String,
    /// The libraries the reader may write, the choices for `library`.
    pub(crate) libraries: Vec<String>,
    pub(crate) source_error: Option<String>,
    pub(crate) validation_error: Option<String>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) picker_token: Option<crate::workbench::browser::file_import::TextImportToken>,
}

impl SymbolImportDialogState {
    pub(crate) fn close_and_discard(&mut self) {
        #[cfg(target_arch = "wasm32")]
        if let Some(token) = self.picker_token.take()
            && crate::workbench::browser::file_import::text_import_is_current(token)
        {
            let _ = crate::workbench::browser::file_import::cancel_active_text_import();
        }
        self.model_file.cancel();
        *self = Self::default();
    }

    /// Take the file `name` read as `text`; the cell is named after it.
    pub fn accept_source(&mut self, name: String, text: String) {
        self.cell_name = cell_name_for(&name);
        self.source_name = name;
        self.source_text = text;
        self.source_error = None;
        self.validation_error = None;
        self.folder = None;
        self.looked = false;
        self.model_file.cancel();
        self.model_file = SymbolModelFile::NotNeeded;
        #[cfg(target_arch = "wasm32")]
        {
            self.picking = None;
        }
    }

    /// Take the file `path` read as `text`, whose model file may lie beside
    /// it.
    pub fn accept_file(&mut self, path: &Path, text: String) {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        self.accept_source(name, text);
        self.folder = path.parent().map(Path::to_path_buf);
    }
}

/// A cell name from the file `name`: its stem, with anything a cell name
/// cannot hold as an underscore.
fn cell_name_for(name: &str) -> String {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let cell = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if cell.starts_with(|character: char| character.is_ascii_alphabetic()) {
        cell
    } else {
        format!("x{cell}")
    }
}

#[cfg(test)]
mod tests {
    use super::cell_name_for;

    #[test]
    fn a_cell_is_named_after_the_file() {
        assert_eq!(cell_name_for("/models/LT1001.asy"), "LT1001");
        assert_eq!(cell_name_for("opa-core.asy"), "opa_core");
        assert_eq!(cell_name_for("741.asy"), "x741");
    }
}
