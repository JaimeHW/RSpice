//! Every window RSpice opens outside its own: the desktop's file dialogs and
//! message boxes, and a folder or a document handed to the desktop to show.
//!
//! Each of these puts something on the screen beside RSpice's window, and a
//! dialog waits there for an answer. Every such call in the application goes
//! through this module, and `rfd` is named nowhere else.
//!
//! The dialogs are built as `rfd`'s are, with the builder methods the
//! application uses, and shown by `pick_file`, `pick_files`, `pick_folder`,
//! `save_file` or `show`. The browser's file chooser is named here too; a page
//! asks the browser for it, which opens nothing on the desktop.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

/// The browser's file chooser, and the file it hands back.
#[cfg(target_arch = "wasm32")]
pub use rfd::{AsyncFileDialog, FileHandle};

/// A message box's level, its buttons, and the button the reader pressed.
#[cfg(not(target_arch = "wasm32"))]
pub use rfd::{MessageButtons, MessageDialogResult, MessageLevel};

/// A desktop file dialog.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
#[must_use]
pub struct FileDialog {
    dialog: rfd::FileDialog,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileDialog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Offer the files with `extensions` under `name`.
    pub fn add_filter(mut self, name: impl Into<String>, extensions: &[impl ToString]) -> Self {
        self.dialog = self.dialog.add_filter(name, extensions);
        self
    }

    pub fn set_title(mut self, title: impl Into<String>) -> Self {
        self.dialog = self.dialog.set_title(title);
        self
    }

    /// Open the dialog in `directory`.
    pub fn set_directory(mut self, directory: impl AsRef<Path>) -> Self {
        self.dialog = self.dialog.set_directory(directory);
        self
    }

    /// Offer `file_name` as the name to save under.
    pub fn set_file_name(mut self, file_name: impl Into<String>) -> Self {
        self.dialog = self.dialog.set_file_name(file_name);
        self
    }

    /// The file the reader picks; `None` when they close the dialog.
    pub fn pick_file(self) -> Option<PathBuf> {
        self.dialog.pick_file()
    }

    /// The files the reader picks; `None` when they close the dialog.
    pub fn pick_files(self) -> Option<Vec<PathBuf>> {
        self.dialog.pick_files()
    }

    /// The folder the reader picks; `None` when they close the dialog.
    pub fn pick_folder(self) -> Option<PathBuf> {
        self.dialog.pick_folder()
    }

    /// Where the reader chooses to save; `None` when they close the dialog.
    pub fn save_file(self) -> Option<PathBuf> {
        self.dialog.save_file()
    }
}

/// A desktop message box.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
#[must_use]
pub struct MessageDialog {
    dialog: rfd::MessageDialog,
}

#[cfg(not(target_arch = "wasm32"))]
impl MessageDialog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_level(mut self, level: MessageLevel) -> Self {
        self.dialog = self.dialog.set_level(level);
        self
    }

    pub fn set_title(mut self, title: impl Into<String>) -> Self {
        self.dialog = self.dialog.set_title(title);
        self
    }

    pub fn set_description(mut self, description: impl Into<String>) -> Self {
        self.dialog = self.dialog.set_description(description);
        self
    }

    pub fn set_buttons(mut self, buttons: MessageButtons) -> Self {
        self.dialog = self.dialog.set_buttons(buttons);
        self
    }

    /// The button the reader pressed.
    pub fn show(self) -> MessageDialogResult {
        self.dialog.show()
    }
}

/// Show `directory` in the desktop's file manager, without waiting for it.
#[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
pub fn reveal_directory(directory: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("explorer.exe")
        .arg(directory)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Windows Explorer could not be started: {error}"))
}

/// Show `directory` in the desktop's file manager, without waiting for it.
#[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
pub fn reveal_directory(directory: &Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(directory)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Finder could not be started: {error}"))
}

/// Show `directory` in the desktop's file manager, without waiting for it.
#[cfg(all(not(target_arch = "wasm32"), target_os = "linux"))]
pub fn reveal_directory(directory: &Path) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(directory)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("The desktop file manager could not be started: {error}"))
}

/// Open `document` with the application the desktop registers for it, and
/// wait for the desktop's launcher to say whether it took the document.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn open_document(document: &Path) -> std::io::Result<std::process::ExitStatus> {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "linux")]
    let mut command = std::process::Command::new("xdg-open");
    command
        .arg(document)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
}
