//! File > Open from cloud: the projects in the cloud, and what can be done
//! with each.

use egui::{Context, Id, Ui};
use rspice_cloud_client::contract::MAX_PROJECT_NAME;
use rspice_cloud_live::Uuid;

use super::super::{Ask, AskedFor, CloudProject, Known};
use super::preview::{self, Seen};
use super::{Desk, Windows, download, keep_below, selected, show_not_read, table_height, versions};
use crate::time_compat::Instant;
use crate::ui::theme;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, LineHeights, RowKey, SortKey,
    TableState, fitted_standard_width,
};
use crate::ui::widgets::{
    DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize, FormRows, dialog_band,
    name_control, text_field,
};
use crate::workbench::publish::words;
use crate::workbench::window_parts::{
    QUIET, WITH_PREVIEW, faint, keep_within, note, second_sentence, sentence, small,
};

const TITLE: &str = "Open from cloud";
const ABOUT: &str = "Your projects in the cloud.";
const NAME: usize = 0;

/// What the window keeps while it is open.
#[derive(Default)]
pub(super) struct OpenFromCloud {
    /// Since when the server has been asked for the projects.
    asked_at: Option<Instant>,
    table: TableState,
    /// Where a project is put that is not on this computer.
    folder: Option<std::path::PathBuf>,
    renaming: Option<Renaming>,
    deleting: Option<Deleting>,
    /// The project whose versions take the place of the list once they are
    /// read.
    versions: Option<Uuid>,
    /// A project was chosen, and the window closes once it is open.
    opens: bool,
    /// How tall what stands under the list is.
    below: f32,
}

struct Renaming {
    project: Uuid,
    name: String,
    /// The field has to take the keyboard.
    is_new: bool,
    /// The name is on its way to the server.
    is_sent: bool,
}

struct Deleting {
    project: Uuid,
    is_sent: bool,
}

impl OpenFromCloud {
    pub(super) fn new(folder: Option<std::path::PathBuf>) -> Self {
        Self {
            folder,
            ..Self::default()
        }
    }
}

pub(super) fn show(ctx: &Context, desk: &mut Desk<'_>, windows: &mut Windows) {
    let window = &mut windows.open_from_cloud;
    if window.opens && desk.is_done() {
        desk.open.open_from_cloud = false;
        return;
    }
    if desk.is_signed_out() {
        window.asked_at = None;
        let says = "Sign in to see your projects in the cloud.";
        desk.open.open_from_cloud = super::show_signed_out(ctx, desk, TITLE, says);
        return;
    }
    if desk.is_forgotten(&desk.facts.projects) {
        window.asked_at = None;
    }
    let asked_at = *window.asked_at.get_or_insert_with(|| {
        desk.asks.push(Ask::ReadProjects);
        Instant::now()
    });
    let facts = desk.facts;
    let projects = match &facts.projects {
        Known::Is(projects) if !desk.asks.contains(&Ask::ReadProjects) => projects,
        Known::Failed(why) if !desk.asks.contains(&Ask::ReadProjects) => {
            let (stays, again) = show_not_read(ctx, TITLE, why);
            desk.open.open_from_cloud = stays;
            if again {
                window.asked_at = None;
            }
            return;
        }
        _ => {
            let wait = QUIET.saturating_sub(asked_at.elapsed());
            if wait.is_zero() {
                let says = "Asking the server for your projects";
                let choice = small(TITLE, "Close", says).show(ctx, |ui| sentence(ui, says));
                desk.open.open_from_cloud = choice == DialogChoice::None;
            } else {
                ctx.request_repaint_after(wait);
            }
            return;
        }
    };
    if projects.is_empty() {
        let says = "You have no projects in the cloud.";
        let choice = small(TITLE, "Close", says).show(ctx, |ui| {
            sentence(ui, says);
            second_sentence(
                ui,
                "To put one there, open it and choose “Save to cloud” in the File menu.",
            );
        });
        desk.open.open_from_cloud = choice == DialogChoice::None;
        return;
    }
    if let Some(of) = window.versions {
        let project = projects.iter().find(|project| project.project.id == of);
        let Some(project) = project else {
            window.versions = None;
            return;
        };
        if versions::VersionList::is_read(desk, of) {
            window.versions = None;
            windows.versions = versions::VersionList::of_a_listed_project(&project.project);
            desk.open.versions = true;
            desk.open.open_from_cloud = false;
            ctx.request_discard("the versions take the place of the projects");
            return;
        }
    }
    follow_changes(desk, window);
    show_list(ctx, desk, window, projects);
    show_deleting(ctx, desk, window, projects);
}

/// Let go of the changes that are done.
fn follow_changes(desk: &Desk<'_>, window: &mut OpenFromCloud) {
    let is_over = !desk.is_busy();
    if (window.renaming.as_ref()).is_some_and(|renaming| renaming.is_sent && is_over) {
        window.renaming = None;
    }
    if let Some(deleting) = &mut window.deleting
        && deleting.is_sent
        && is_over
    {
        // The question stays, to try again.
        deleting.is_sent = false;
        if desk.failed().is_none() {
            window.deleting = None;
        }
    }
}

/// What was done in the list this frame.
#[derive(Default)]
struct Done {
    opens: bool,
    renames: bool,
    deletes: bool,
    edited: Option<EditOutcome>,
    browses: bool,
}

fn show_list(
    ctx: &Context,
    desk: &mut Desk<'_>,
    window: &mut OpenFromCloud,
    projects: &[CloudProject],
) {
    let facts = desk.facts;
    let keys: Vec<RowKey> = (projects.iter())
        .map(|project| RowKey::Text(project.project.id.to_string()))
        .collect();
    let cells: Vec<Vec<Cell>> = (projects.iter())
        .map(|project| cells(project, window.renaming.as_ref()))
        .collect();
    let found = choose_found(&mut window.table, &keys, &cells);
    let project = found.map(|row| &projects[row]);
    let file = project.and_then(|project| project.file.as_deref());
    let is_busy = desk.is_busy() || window.versions.is_some();
    let is_renaming = window.renaming.is_some();
    let can_change = project.is_some() && !is_busy && !is_renaming;
    let has_place = file.is_some() || window.folder.is_some() || cfg!(target_arch = "wasm32");
    let (mut versions, mut renames, mut deletes) = (false, false, false);
    let mut dialog = match &facts.download {
        Some(loading) => download::buttons(
            loading,
            TITLE.to_owned(),
            ABOUT,
            cfg!(not(target_arch = "wasm32")),
        ),
        None => Dialog::new(TITLE, "Open")
            .description(ABOUT)
            .leading_enabled("Versions…", can_change, &mut versions)
            .leading_enabled("Rename…", can_change, &mut renames)
            .leading_enabled("Delete…", can_change, &mut deletes)
            .ghost("Cancel")
            .primary_enabled(can_change && has_place)
            .primary_on_enter(!is_renaming),
    };
    dialog = dialog
        .size(DialogSize::WideWorkflow)
        .width_from_content(WITH_PREVIEW)
        .flush_body()
        .overlay_scrollbar()
        .interaction_enabled(window.deleting.is_none());
    if cfg!(target_arch = "wasm32") && facts.download.is_none() {
        dialog = dialog.footer_note("The project is kept in this browser.");
    }
    let failed = (facts.asked.as_ref())
        .filter(|asked| matches!(asked.what, AskedFor::Rename { .. }))
        .and_then(|asked| asked.failed.as_deref());
    let mut done = Done::default();
    let (computer, count, seen) = match project.map(|project| &project.project) {
        Some(project) => (
            project.newest.computer.as_str(),
            project.versions.to_string(),
            Seen::Version(project.newest.preview.as_ref()),
        ),
        None => ("", String::new(), Seen::Nothing),
    };
    let about = [("Saved on", computer), ("Versions", count.as_str())];
    let choice = dialog.show(ctx, |ui| {
        preview::beside(ui, &about, desk.previews, seen, |ui, least| {
            find_field(ui, &mut window.table.filter, facts.download.is_none());
            ui.add_enabled_ui(facts.download.is_none(), |ui| {
                draw_table(ui, window, &keys, &cells, found.is_some(), least, &mut done);
            });
        });
        let table_end = ui.min_rect().bottom();
        if let Some(loading) = &facts.download {
            download::show(ui, loading);
        } else {
            if cfg!(not(target_arch = "wasm32")) {
                place(ui, file, window.folder.as_deref(), &mut done.browses);
            }
            if let Some(failed) = failed {
                note(ui, failed);
            }
        }
        keep_below(ui, table_end, &mut window.below);
    });
    if let Some(loading) = &facts.download {
        if download::answer(desk, loading, choice, Some(&mut window.folder)) {
            window.opens = false;
        }
        return;
    }
    if done.browses {
        download::choose_folder(&mut window.folder);
    }
    if let Some(outcome) = done.edited {
        end_renaming(desk, window, projects, outcome);
    }
    match choice {
        DialogChoice::Ghost => desk.open.open_from_cloud = false,
        // Escape in the field of a name leaves the field.
        DialogChoice::Cancelled if !is_renaming => desk.open.open_from_cloud = false,
        _ => {}
    }
    let Some(project) = project.filter(|_| can_change) else {
        return;
    };
    let id = project.project.id;
    if (choice == DialogChoice::Primary || done.opens) && has_place {
        let folder = window.folder.clone().filter(|_| file.is_none());
        desk.ask(Ask::Open {
            project: id,
            folder,
        });
        window.opens = true;
    } else if versions {
        desk.ask(Ask::ReadVersions(id));
        window.versions = Some(id);
    } else if renames || done.renames {
        forget(desk);
        window.renaming = Some(Renaming {
            project: id,
            name: project.project.name.clone(),
            is_new: true,
            is_sent: false,
        });
    } else if deletes || done.deletes {
        forget(desk);
        window.deleting = Some(Deleting {
            project: id,
            is_sent: false,
        });
    }
}

/// Let go of what is said of the last change.
fn forget(desk: &mut Desk<'_>) {
    if desk.failed().is_some() {
        desk.ask(Ask::Forget);
    }
}

fn end_renaming(
    desk: &mut Desk<'_>,
    window: &mut OpenFromCloud,
    projects: &[CloudProject],
    outcome: EditOutcome,
) {
    let Some(mut renaming) = window.renaming.take() else {
        return;
    };
    let name = renaming.name.trim().to_owned();
    let was = projects
        .iter()
        .find(|project| project.project.id == renaming.project);
    let is_changed = was.is_some_and(|was| was.project.name != name);
    if outcome != EditOutcome::Cancel && !name.is_empty() && is_changed {
        desk.ask(Ask::Rename {
            project: renaming.project,
            name: name.clone(),
        });
        renaming.name = name;
        renaming.is_sent = true;
        window.renaming = Some(renaming);
    }
}

/// The field that narrows the list.
fn find_field(ui: &mut Ui, find: &mut String, is_enabled: bool) {
    const FIND: &str = "Find a project";
    dialog_band(ui, |ui| {
        let width = ui.available_width();
        ui.add_enabled_ui(is_enabled, |ui| {
            let field = text_field(
                ui,
                egui::TextEdit::singleline(find)
                    .id(Id::new("rspice.open_from_cloud.find"))
                    .hint_text(FIND)
                    .font(theme::field_sans())
                    .text_color(Tokens::get(ui.ctx()).color.text)
                    .margin(egui::Margin::symmetric(8, 4)),
                width,
            );
            name_control(ui, &field, FIND);
        });
    });
}

/// Where the project is, or where it is put.
fn place(ui: &mut Ui, file: Option<&str>, folder: Option<&std::path::Path>, browses: &mut bool) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(DIALOG_BODY_INSET as i8, 10))
        .show(ui, |ui| {
            let mut rows = FormRows::in_ui(ui);
            *browses = match file {
                Some(file) => rows.path_action("Opens", file, None),
                None => {
                    let folder = folder.map(|folder| folder.display().to_string());
                    rows.path_action("Save in", &folder.unwrap_or_default(), Some("Browse…"))
                }
            };
        });
}

/// The row that the buttons act on: the selected one, or the first that is
/// found when the search hides that.
fn choose_found(table: &mut TableState, keys: &[RowKey], cells: &[Vec<Cell>]) -> Option<usize> {
    let row = selected(table, keys)?;
    let needle = table.filter.trim().to_lowercase();
    let is_found =
        |row: usize| needle.is_empty() || cells[row].iter().any(|cell| cell.contains(&needle));
    if is_found(row) {
        return Some(row);
    }
    let found = (0..cells.len()).filter(|row| is_found(*row));
    let first = match table.sort {
        Some(sort) => found.min_by(|left, right| {
            let key = |row: &usize| cells[*row][sort.column].sort_key();
            key(left).order(&key(right), sort.direction)
        }),
        None => found.min(),
    }?;
    table.select(first, keys.get(first).cloned());
    Some(first)
}

fn cells(project: &CloudProject, renaming: Option<&Renaming>) -> Vec<Cell> {
    let CloudProject { project, .. } = project;
    let newest = &project.newest;
    let name = renaming
        .filter(|renaming| renaming.is_sent && renaming.project == project.id)
        .map_or(&project.name, |renaming| &renaming.name);
    vec![
        Cell::text(name),
        Cell::text(words::recent_moment(&newest.saved_at))
            .secondary()
            .sort_by(SortKey::Number(words::seconds(&newest.saved_at))),
        Cell::text(words::size(newest.size_bytes))
            .sort_by(SortKey::Number(newest.size_bytes as f64)),
    ]
}

fn draw_table(
    ui: &mut Ui,
    window: &mut OpenFromCloud,
    keys: &[RowKey],
    cells: &[Vec<Cell>],
    is_any_found: bool,
    least: f32,
    done: &mut Done,
) {
    let top = ui.cursor().top();
    let fitted = |ui: &Ui, head: &str, index: usize| {
        fitted_standard_width(ui, head, cells.iter().map(|row| &row[index]))
    };
    let columns = [
        Column::reading("Name", 110.0),
        Column::words("Last saved", fitted(ui, "Last saved", 1)),
        Column::number("Size", fitted(ui, "Size", 2) + DIALOG_BODY_INSET - CELL_PAD),
    ];
    let (height, room) = table_height(ui, cells.len(), window.below, least);
    let size = egui::vec2(ui.available_width(), room);
    let editor = (window.renaming.as_mut())
        .filter(|renaming| !renaming.is_sent)
        .and_then(|renaming| {
            let key = RowKey::Text(renaming.project.to_string());
            Some(CellEditor {
                row: keys.iter().position(|other| *other == key)?,
                column: NAME,
                focus: std::mem::take(&mut renaming.is_new),
                text: &mut renaming.name,
            })
        });
    let is_renaming = editor.is_some();
    let table = &mut window.table;
    let top_down = egui::Layout::top_down(egui::Align::Min);
    let response = (ui.allocate_ui_with_layout(size, top_down, |ui| {
        // The window keeps its height while the search hides rows.
        ui.set_min_size(size);
        let mut list = DataTable::new("rspice.open-from-cloud", &columns, cells.len())
            .state(table)
            .keys(keys)
            .standard_rows()
            .edge_inset(DIALOG_BODY_INSET)
            .max_height(height)
            .editing(editor)
            .edits_as_read();
        // Beside a taller preview, nothing that draws a rule follows.
        if height >= room {
            list = list.ends_on_rule();
        }
        list.show(ui, |row| cells[row].clone())
    }))
    .inner;
    if !is_any_found {
        let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
        let first = egui::Rect::from_min_size(
            egui::pos2(ui.min_rect().left() + DIALOG_BODY_INSET, top + lines.head),
            egui::vec2(size.x - 2.0 * DIALOG_BODY_INSET, lines.row),
        );
        let find = table.filter.trim();
        let said = faint(ui, &format!("No project matches “{find}”."));
        let middle = egui::Layout::left_to_right(egui::Align::Center);
        let place = egui::UiBuilder::new().max_rect(first).layout(middle);
        ui.new_child(place).add(said.truncate());
    }
    if let Some(renaming) = &mut window.renaming {
        keep_within(&mut renaming.name, MAX_PROJECT_NAME);
    }
    done.edited = response.edited;
    if !is_renaming {
        done.opens = response.activate.is_some();
        done.renames = response.rename.is_some();
        done.deletes = response.delete;
    }
}

/// Draw the question before a project is deleted.
fn show_deleting(
    ctx: &Context,
    desk: &mut Desk<'_>,
    window: &mut OpenFromCloud,
    projects: &[CloudProject],
) {
    let Some(deleting) = &mut window.deleting else {
        return;
    };
    let id = deleting.project;
    let Some(project) = projects.iter().find(|project| project.project.id == id) else {
        window.deleting = None;
        return;
    };
    let has_copy = project.file.is_some();
    let project = &project.project;
    let title = format!("Delete “{}” from the cloud?", project.name);
    let frees = words::size(project.frees_bytes);
    let says = match project.versions {
        0 | 1 => format!("Its version is deleted for good. This frees {frees}."),
        versions => format!("Its {versions} versions are deleted for good. This frees {frees}."),
    };
    let failed = desk.failed();
    let button = if failed.is_some() {
        "Try again"
    } else {
        "Delete"
    };
    let mut dialog = small(&title, button, &says)
        .ghost("Cancel")
        .destructive()
        .primary_enabled(!deleting.is_sent)
        .primary_on_enter(false);
    let (no_copy, copy_stays) = match cfg!(target_arch = "wasm32") {
        true => (
            "This browser has no copy of it.",
            "The project in this browser stays.",
        ),
        false => (
            "This computer has no copy of it.",
            "The file on this computer stays.",
        ),
    };
    let warning = failed.or((!has_copy).then_some(no_copy));
    if let Some(warning) = warning {
        dialog = dialog.hint(warning).hint_tone(DialogHintTone::Warn);
    }
    let choice = dialog.show(ctx, |ui| {
        sentence(ui, &says);
        if has_copy {
            second_sentence(ui, copy_stays);
        }
    });
    match choice {
        DialogChoice::None => {}
        DialogChoice::Primary => {
            deleting.is_sent = true;
            desk.ask(Ask::DeleteProject { project: id });
        }
        _ => {
            window.deleting = None;
            forget(desk);
        }
    }
}
