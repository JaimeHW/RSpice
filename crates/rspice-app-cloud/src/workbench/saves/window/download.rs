//! A version on its way to this computer: how far it is, or why it stopped,
//! under the list that it was chosen in.

use egui::Ui;

use super::super::{Ask, Download, DownloadTrouble};
use super::Desk;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{DIALOG_BODY_INSET, Dialog, DialogChoice};
use crate::workbench::publish::words;
use crate::workbench::window_parts::{bar, note};

/// The most letters of a project's name in a line that says more.
const SHORT_NAME: usize = 48;

/// The dialog `title`, for what `description` says, with the buttons that go
/// with a download.
pub(super) fn buttons(
    download: &Download,
    title: String,
    description: &'static str,
    has_folder: bool,
) -> Dialog<'static> {
    let dialog = |primary| {
        Dialog::new(title, primary)
            .description(description)
            .primary_on_enter(false)
    };
    match &download.trouble {
        None => dialog("Cancel").plain_primary(),
        Some(trouble) => dialog(way_on(trouble, has_folder)).ghost("Cancel"),
    }
}

fn way_on(trouble: &DownloadTrouble, has_folder: bool) -> &'static str {
    match trouble {
        DownloadTrouble::NoConnection => "Go on",
        DownloadTrouble::DiskFull { .. } if has_folder => "Choose another folder…",
        DownloadTrouble::DiskFull { .. } | DownloadTrouble::Failed(_) => "Try again",
    }
}

/// Carry out what was chosen beside a download. Returns whether it was given
/// up.
pub(super) fn answer(
    desk: &mut Desk<'_>,
    download: &Download,
    choice: DialogChoice,
    folder: Option<&mut Option<std::path::PathBuf>>,
) -> bool {
    match (choice, &download.trouble) {
        (DialogChoice::None, _) => return false,
        (DialogChoice::Primary, Some(DownloadTrouble::DiskFull { .. })) if folder.is_some() => {
            if let Some(folder) = folder
                && choose_folder(folder)
            {
                let folder = folder.clone();
                desk.ask(Ask::GoOn { folder });
            }
            return false;
        }
        (DialogChoice::Primary, Some(_)) => {
            desk.ask(Ask::GoOn { folder: None });
            return false;
        }
        _ => {}
    }
    desk.ask(Ask::StopDownload);
    true
}

/// Let the person choose where projects from the cloud are put. Returns
/// whether they did.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn choose_folder(folder: &mut Option<std::path::PathBuf>) -> bool {
    let mut picker = crate::io::native_window::FileDialog::new().set_title("Save in");
    if let Some(folder) = folder.as_ref().filter(|folder| folder.is_dir()) {
        picker = picker.set_directory(folder);
    }
    let picked = picker.pick_folder();
    let has_picked = picked.is_some();
    if has_picked {
        *folder = picked;
    }
    has_picked
}

/// A browser has no folders.
#[cfg(target_arch = "wasm32")]
pub(super) fn choose_folder(_folder: &mut Option<std::path::PathBuf>) -> bool {
    false
}

/// Draw how far the download is, or why it stopped, across a body that runs to
/// the window's edges.
pub(super) fn show(ui: &mut Ui, download: &Download) {
    if let Some(trouble) = &download.trouble {
        note(ui, &trouble_words(download, trouble));
        return;
    }
    let mut name = download.name.clone();
    if name.chars().count() > SHORT_NAME {
        name = name.chars().take(SHORT_NAME).collect::<String>() + "…";
    }
    let (words, share) = match download.of {
        0 => (format!("Downloading “{name}”"), 0.0),
        of => (
            format!(
                "Downloading “{name}”, {}",
                words::part_of(download.done, of)
            ),
            (download.done as f64 / of as f64) as f32,
        ),
    };
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(DIALOG_BODY_INSET as i8, 10))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let color = Tokens::get(ui.ctx()).color.text;
            let font = theme::sans(tokens::FS_1, FontWeight::Regular);
            let words = egui::RichText::new(words).font(font).color(color);
            ui.add(egui::Label::new(words).wrap());
            bar(ui, share);
        });
}

fn trouble_words(download: &Download, trouble: &DownloadTrouble) -> String {
    match trouble {
        DownloadTrouble::NoConnection if download.of == 0 => "The connection was lost.".to_owned(),
        DownloadTrouble::NoConnection => format!(
            "The connection was lost at {}.",
            words::part_of(download.done, download.of)
        ),
        DownloadTrouble::DiskFull { free } => {
            let (needs, free) = words::needs_and_free(download.of, *free, *free);
            format!("This disk has {free} free, and the project needs {needs}.")
        }
        DownloadTrouble::Failed(why) => why.clone(),
    }
}
