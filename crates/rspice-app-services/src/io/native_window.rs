//! Every window RSpice opens outside its own: the desktop's file dialogs and
//! message boxes, and a folder or a document handed to the desktop to show.
//!
//! Each of these puts something on the screen beside RSpice's window, and a
//! dialog waits there for an answer. Every such call in the application goes
//! through this module, so a test build has one place to refuse them (see
//! [`never_in_a_test`]), and `rfd` is named nowhere else.
//!
//! The dialogs are built as `rfd`'s are, with the builder methods the
//! application uses, and shown by `pick_file`, `pick_files`, `pick_folder`,
//! `save_file` or `show`. The browser's file chooser is named here too; a page
//! asks the browser for it, which opens nothing on the desktop, so a test
//! build has nothing there to refuse.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

/// The browser's file chooser, and the file it hands back.
#[cfg(target_arch = "wasm32")]
pub use rfd::{AsyncFileDialog, FileHandle};

/// A message box's level, its buttons, and the button the reader pressed.
#[cfg(not(target_arch = "wasm32"))]
pub use rfd::{MessageButtons, MessageDialogResult, MessageLevel};

/// Stop a test build before it shows a native `kind` of window, naming what
/// it would have shown; in any other build, nothing.
///
/// A window a test opens appears on the desktop of whoever runs the tests,
/// and a dialog holds the test until they close it. A test that gets here
/// gives the code a path of its own instead (a project saved into a folder of
/// the test's own), calls the function that takes the path, or answers
/// through a stand-in such as the file exchange's scripted choices.
#[cfg(any(test, feature = "test-support"))]
#[track_caller]
pub fn never_in_a_test(kind: &str, shown: impl FnOnce() -> String) {
    panic!("a test reached the native {kind}: {}", shown());
}

/// See the test build's [`never_in_a_test`]: outside a test, every window
/// opens.
#[cfg(not(any(test, feature = "test-support")))]
#[inline]
pub fn never_in_a_test(_kind: &str, _shown: impl FnOnce() -> String) {}

/// The dialogs as the desktop shows them, for a [`DialogOwner`] to name
/// their window.
#[cfg(not(target_arch = "wasm32"))]
pub use rfd::{FileDialog as SystemFileDialog, MessageDialog as SystemMessageDialog};

/// Names the window in front as the one a dialog belongs to. The desktop
/// then keeps the dialog before that window, which waits for its answer and
/// would otherwise cover it and look hung.
#[cfg(not(target_arch = "wasm32"))]
pub trait DialogOwner {
    fn own_file_dialog(&self, dialog: SystemFileDialog) -> SystemFileDialog;
    fn own_message_dialog(&self, dialog: SystemMessageDialog) -> SystemMessageDialog;
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// The owner of the dialogs this thread opens, which is the thread the
    /// windows are on.
    static OWNER: std::cell::RefCell<Option<std::rc::Rc<dyn DialogOwner>>> =
        const { std::cell::RefCell::new(None) };
}

/// Let `owner` name the window of every dialog this thread opens from now on.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_dialog_owner(owner: std::rc::Rc<dyn DialogOwner>) {
    OWNER.set(Some(owner));
}

#[cfg(not(target_arch = "wasm32"))]
fn dialog_owner() -> Option<std::rc::Rc<dyn DialogOwner>> {
    OWNER.with_borrow(Clone::clone)
}

/// A desktop file dialog.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
#[must_use]
pub struct FileDialog {
    dialog: rfd::FileDialog,
    title: Option<String>,
    first_filter: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileDialog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Offer the files with `extensions` under `name`.
    pub fn add_filter(mut self, name: impl Into<String>, extensions: &[impl ToString]) -> Self {
        let name = name.into();
        if self.first_filter.is_none() {
            self.first_filter = Some(name.clone());
        }
        self.dialog = self.dialog.add_filter(name, extensions);
        self
    }

    pub fn set_title(mut self, title: impl Into<String>) -> Self {
        let title = title.into();
        self.title = Some(title.clone());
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
    #[track_caller]
    pub fn pick_file(self) -> Option<PathBuf> {
        self.owned().pick_file()
    }

    /// The files the reader picks; `None` when they close the dialog.
    #[track_caller]
    pub fn pick_files(self) -> Option<Vec<PathBuf>> {
        self.owned().pick_files()
    }

    /// The folder the reader picks; `None` when they close the dialog.
    #[track_caller]
    pub fn pick_folder(self) -> Option<PathBuf> {
        self.owned().pick_folder()
    }

    /// Where the reader chooses to save a file whose name ends in one of
    /// `extensions`; `None` when they close the dialog, or keep the file that
    /// is already under the name once the first of them was added to it.
    #[track_caller]
    pub fn save_file(self, extensions: &[&str]) -> Option<PathBuf> {
        let chosen = self.owned().save_file()?;
        super::file_exchange::agreed_destination(chosen, extensions, replaces)
    }

    /// The dialog, belonging to the window in front. A test never shows it;
    /// it is named there by its title, else by the first kind of file it
    /// offers.
    #[track_caller]
    fn owned(self) -> SystemFileDialog {
        never_in_a_test("file dialog", || {
            self.title
                .clone()
                .or_else(|| self.first_filter.clone())
                .unwrap_or_else(|| "untitled".to_owned())
        });
        match dialog_owner() {
            Some(owner) => owner.own_file_dialog(self.dialog),
            None => self.dialog,
        }
    }
}

/// Whether the reader replaces the file at `path`, which the save dialog did
/// not ask about.
#[cfg(not(target_arch = "wasm32"))]
fn replaces(path: &Path) -> bool {
    let replace = "Replace";
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    match MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title("Replace the file?")
        .set_description(format!(
            "\u{201c}{name}\u{201d} already exists in this folder. RSpice added the file \
             extension to the name you typed. Do you want to replace the file?"
        ))
        .set_buttons(MessageButtons::OkCancelCustom(
            replace.to_owned(),
            "Cancel".to_owned(),
        ))
        .show()
    {
        MessageDialogResult::Ok => true,
        MessageDialogResult::Custom(label) => label == replace,
        _ => false,
    }
}

/// A desktop message box.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
#[must_use]
pub struct MessageDialog {
    dialog: rfd::MessageDialog,
    title: String,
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
        let title = title.into();
        self.title = title.clone();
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
    #[track_caller]
    pub fn show(self) -> MessageDialogResult {
        never_in_a_test("message dialog", || self.title.clone());
        match dialog_owner() {
            Some(owner) => owner.own_message_dialog(self.dialog),
            None => self.dialog,
        }
        .show()
    }
}

/// Show `directory` in the desktop's file manager, without waiting for it.
#[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
#[track_caller]
pub fn reveal_directory(directory: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;

    never_in_a_test("file manager", || directory.display().to_string());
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
#[track_caller]
pub fn reveal_directory(directory: &Path) -> Result<(), String> {
    never_in_a_test("file manager", || directory.display().to_string());
    std::process::Command::new("open")
        .arg(directory)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Finder could not be started: {error}"))
}

/// Show `directory` in the desktop's file manager, without waiting for it.
#[cfg(all(not(target_arch = "wasm32"), target_os = "linux"))]
#[track_caller]
pub fn reveal_directory(directory: &Path) -> Result<(), String> {
    never_in_a_test("file manager", || directory.display().to_string());
    std::process::Command::new("xdg-open")
        .arg(directory)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("The desktop file manager could not be started: {error}"))
}

/// Open `document` with the application the desktop registers for it, and
/// wait for the desktop's launcher to say whether it took the document.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[track_caller]
pub fn open_document(document: &Path) -> std::io::Result<std::process::ExitStatus> {
    never_in_a_test("document launcher", || document.display().to_string());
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// A file dialog a test reaches stops the test, named by its title.
    #[test]
    #[should_panic(expected = "a test reached the native file dialog: Save RSpice Project")]
    fn a_test_build_never_opens_a_file_dialog() {
        let _ = FileDialog::new()
            .add_filter("RSpice Project", &["rspiceproj"])
            .set_title("Save RSpice Project")
            .set_file_name("untitled.rspiceproj")
            .save_file(&["rspiceproj"]);
    }

    /// A dialog with no title is named by the first kind of file it offers.
    #[test]
    #[should_panic(expected = "a test reached the native file dialog: Waveform data")]
    fn an_untitled_file_dialog_is_named_by_its_first_filter() {
        let _ = FileDialog::new()
            .add_filter("Waveform data", &["csv", "wav"])
            .add_filter("All files", &["*"])
            .pick_file();
    }

    #[test]
    #[should_panic(expected = "a test reached the native file dialog: untitled")]
    fn a_folder_dialog_with_neither_is_still_refused() {
        let _ = FileDialog::new().pick_folder();
    }

    #[test]
    #[should_panic(expected = "a test reached the native message dialog: Replace the plan?")]
    fn a_test_build_never_opens_a_message_dialog() {
        let _ = MessageDialog::new()
            .set_level(MessageLevel::Info)
            .set_title("Replace the plan?")
            .set_buttons(MessageButtons::OkCancel)
            .show();
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    #[test]
    #[should_panic(expected = "a test reached the native file manager: ")]
    fn a_test_build_never_opens_the_file_manager() {
        let _ = reveal_directory(&std::env::temp_dir());
    }
}
