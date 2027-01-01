//! What RSpice asks by itself about the project in front: another computer
//! saved it, or somebody deleted it from the cloud.

use egui::{Context, Ui};
use rspice_cloud_client::contract::ProjectVersion;

use super::super::{Ask, AskedFor, Facts, LocalVersion, Question};
use super::{Desk, Windows, download, versions};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{CELL_PAD, Cell, Column, DataTable, fitted_standard_width};
use crate::ui::widgets::{DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize};
use crate::workbench::publish::words;
use crate::workbench::window_parts::{WIDE, note, sentence, small};

const ABOUT: &str = "The version in the cloud and the one on this computer.";

/// The most letters of a computer's name on a button.
const SHORT_NAME: usize = 24;

/// What the window keeps between the questions.
#[derive(Default)]
pub(super) struct Questions {
    /// The question that the person closed without an answer. It comes again
    /// when it is about another version, and when they press the title bar.
    closed: Option<About>,
}

/// What a question is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum About {
    Newer(u32),
    SavedElsewhere(u32),
    Deleted,
}

fn about(question: &Question) -> About {
    match question {
        Question::Newer { cloud, .. } => About::Newer(cloud.number),
        Question::SavedElsewhere { cloud, .. } => About::SavedElsewhere(cloud.number),
        Question::Deleted => About::Deleted,
    }
}

/// Whether there is a question that the person did not close.
pub(super) fn has_to_ask(facts: &Facts, questions: &mut Questions) -> bool {
    let now = facts.question.as_ref().map(about);
    if questions.closed != now {
        questions.closed = None;
    }
    now.is_some() && questions.closed.is_none()
}

pub(super) fn show(ctx: &Context, desk: &mut Desk<'_>, windows: &mut Windows) {
    let facts = desk.facts;
    let Some(question) = &facts.question else {
        desk.open.question = false;
        return;
    };
    let closes = match question {
        Question::Newer {
            cloud,
            here,
            download_bytes,
        } => {
            if let Some(answer) = show_newer(ctx, desk, cloud, here, *download_bytes) {
                desk.ask(answer);
            }
            false
        }
        Question::SavedElsewhere { cloud, here } => {
            let mut shows_versions = false;
            let closes = show_saved_elsewhere(ctx, desk, cloud, here, &mut shows_versions);
            let in_cloud = facts.here.as_ref().and_then(|here| here.cloud.as_ref());
            if let Some(in_cloud) = in_cloud.filter(|_| shows_versions) {
                // The question comes back when the versions are closed.
                windows.versions = versions::VersionList::of_the_open_project(in_cloud);
                desk.open.versions = true;
                desk.open.question = false;
            }
            closes
        }
        Question::Deleted => show_deleted(ctx, desk),
    };
    if closes {
        windows.question.closed = Some(about(question));
        desk.open.question = false;
    }
}

/// Why the answer was not carried out.
fn failed<'a>(desk: &Desk<'a>) -> Option<&'a str> {
    let asked = desk.facts.asked.as_ref()?;
    asked
        .failed
        .as_deref()
        .filter(|_| asked.what == AskedFor::Choice)
}

/// Draw the question for the newer version. Returns the answer.
fn show_newer(
    ctx: &Context,
    desk: &mut Desk<'_>,
    cloud: &ProjectVersion,
    here: &LocalVersion,
    download_bytes: Option<u64>,
) -> Option<Ask> {
    const TITLE: &str = "The cloud has a newer version";
    let facts = desk.facts;
    let can = !desk.is_busy();
    let mut dialog = match &facts.download {
        Some(loading) => download::buttons(loading, TITLE.to_owned(), ABOUT, false),
        None => Dialog::new(TITLE, "Take the newer one")
            .description(ABOUT)
            .secondary("Open mine")
            .secondary_enabled(can)
            .primary_enabled(can)
            .primary_on_enter(false),
    };
    if let Some(bytes) = download_bytes.filter(|bytes| *bytes > 0 && facts.download.is_none()) {
        dialog = dialog.footer_note(format!("{} to download", words::size(bytes)));
    }
    let choice = wide(dialog).show(ctx, |ui| {
        draw_both(ui, cloud, here);
        what_happens(ui, desk);
    });
    if let Some(loading) = &facts.download {
        download::answer(desk, loading, choice, None);
        return None;
    }
    match choice {
        DialogChoice::Primary => Some(Ask::TakeFromCloud),
        DialogChoice::None => None,
        // Closed without an answer, the project stays as it is.
        _ => can.then_some(Ask::OpenMine),
    }
}

/// Draw the question for two versions that both changed. Returns whether it
/// was closed without an answer.
fn show_saved_elsewhere(
    ctx: &Context,
    desk: &mut Desk<'_>,
    cloud: &ProjectVersion,
    here: &LocalVersion,
    shows_versions: &mut bool,
) -> bool {
    let facts = desk.facts;
    let can = !desk.is_busy();
    let title = format!("{} saved this project too", cloud.computer);
    let take = match cloud.computer.chars().count() {
        ..=SHORT_NAME => format!("Take the one from {}", cloud.computer),
        _ => "Take the other one".to_owned(),
    };
    let dialog = match &facts.download {
        Some(loading) => download::buttons(loading, title, ABOUT, false),
        None => Dialog::new(title, "Keep mine")
            .description(ABOUT)
            .leading_enabled("Versions…", can, shows_versions)
            .secondary(take)
            .secondary_enabled(can)
            .primary_enabled(can)
            .primary_on_enter(false),
    };
    let choice = wide(dialog).show(ctx, |ui| {
        draw_both(ui, cloud, here);
        if facts.download.is_none() {
            line(ui, "The one you do not take stays in the list of versions.");
        }
        what_happens(ui, desk);
    });
    if let Some(loading) = &facts.download {
        download::answer(desk, loading, choice, None);
        return false;
    }
    match choice {
        DialogChoice::Primary => desk.ask(Ask::KeepMine),
        DialogChoice::Secondary => desk.ask(Ask::TakeFromCloud),
        DialogChoice::None => {}
        _ => return can,
    }
    false
}

/// Draw the question for a project that is not in the cloud any more. Returns
/// whether it was closed without an answer.
fn show_deleted(ctx: &Context, desk: &mut Desk<'_>) -> bool {
    let says = "This project was deleted from the cloud. Your file is still here.";
    let can = !desk.is_busy();
    let mut dialog = small("Save to cloud", "Save to cloud again", says)
        .secondary("Keep it only here")
        .secondary_enabled(can)
        .primary_enabled(can)
        .primary_on_enter(false);
    if let Some(failed) = failed(desk) {
        dialog = dialog.hint(failed).hint_tone(DialogHintTone::Warn);
    }
    match dialog.show(ctx, |ui| sentence(ui, says)) {
        DialogChoice::Primary => desk.ask(Ask::SaveToCloudAgain),
        DialogChoice::Secondary => desk.ask(Ask::KeepOnlyHere),
        DialogChoice::None => {}
        _ => return can,
    }
    false
}

fn wide(dialog: Dialog<'_>) -> Dialog<'_> {
    dialog
        .size(DialogSize::Transaction)
        .width_from_content(WIDE)
        .flush_body()
        .overlay_scrollbar()
}

/// How far the version is that is taken, or why it was not.
fn what_happens(ui: &mut Ui, desk: &Desk<'_>) {
    if let Some(loading) = &desk.facts.download {
        download::show(ui, loading);
    } else if let Some(failed) = failed(desk) {
        note(ui, failed);
    }
}

/// A sentence across a body that runs to the window's edges.
fn line(ui: &mut Ui, words: &str) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(DIALOG_BODY_INSET as i8, 10))
        .show(ui, |ui| {
            let color = Tokens::get(ui.ctx()).color.text;
            let font = theme::sans(tokens::FS_1, FontWeight::Regular);
            let words = egui::RichText::new(words).font(font).color(color);
            ui.add(egui::Label::new(words).wrap());
        });
}

/// The two versions, one under the other.
fn draw_both(ui: &mut Ui, cloud: &ProjectVersion, here: &LocalVersion) {
    let row = |place: &str, saved_at: &str, computer: &str, size: u64| {
        [
            Cell::text(place),
            Cell::text(words::moment(saved_at)).secondary(),
            Cell::text(computer).secondary(),
            Cell::text(words::size(size)),
        ]
    };
    let cells = [
        row(
            "In the cloud",
            &cloud.saved_at,
            &cloud.computer,
            cloud.size_bytes,
        ),
        row(
            "On this computer",
            &here.saved_at,
            &here.computer,
            here.size_bytes,
        ),
    ];
    let fitted = |ui: &Ui, head: &str, index: usize| {
        fitted_standard_width(ui, head, cells.iter().map(|row| &row[index]))
    };
    let edge = DIALOG_BODY_INSET - CELL_PAD;
    let columns = [
        Column::words("Where", fitted(ui, "Where", 0) + edge).unsortable(),
        Column::words("Saved", fitted(ui, "Saved", 1)).unsortable(),
        Column::reading("Computer", 100.0).unsortable(),
        Column::number("Size", fitted(ui, "Size", 3) + edge).unsortable(),
    ];
    DataTable::new("rspice.two-versions", &columns, cells.len())
        .standard_rows()
        .edge_inset(DIALOG_BODY_INSET)
        .ends_on_rule()
        .show(ui, |row| cells[row].to_vec());
}
