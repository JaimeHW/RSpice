//! Asking a browser for model files: one or several through its file picker,
//! or every file of a folder. What it hands over is held here until the
//! frame that takes it: the picker answers between frames.

use std::sync::{Arc, Mutex};

use rspice_app_state::state::model_library::file_reading::HandedModelFiles;

/// What the browser's picker answered: the files, none when the engineer
/// closed it, or why they could not be read.
pub type PickedModelFiles = Result<Option<HandedModelFiles>, String>;

/// A browser's picker, open until it answers.
#[derive(Debug, Clone)]
pub struct ModelFilePick(Arc<Mutex<Option<PickedModelFiles>>>);

impl ModelFilePick {
    /// Ask for model files, one or several, written under `extensions`.
    #[must_use]
    pub fn files(extensions: &'static [&'static str]) -> Self {
        let pick = Self(Arc::default());
        let answer = pick.clone();
        super::file_import::pick_files("Model file", extensions, move |picked| {
            answer.answer(picked.map(|files| files.map(HandedModelFiles::picked)));
        });
        pick
    }

    /// Ask for a folder of model files.
    #[must_use]
    pub fn folder() -> Self {
        let pick = Self(Arc::default());
        let answer = pick.clone();
        super::folder_upload::pick_folder(move |picked| {
            answer.answer(
                picked.map(|folder| folder.map(|(_, files)| HandedModelFiles::folder(files))),
            );
        });
        pick
    }

    fn answer(&self, picked: PickedModelFiles) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(picked);
        }
    }

    /// What the picker answered, once it has; taken once.
    #[must_use]
    pub fn take(&self) -> Option<PickedModelFiles> {
        self.0.lock().ok().and_then(|mut slot| slot.take())
    }
}
