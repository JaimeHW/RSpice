//! File > Versions in the cloud: every version of a project, and what can be
//! done with each. Open from cloud shows the same of a project of its list.

use egui::{Context, Ui};
use rspice_cloud_client::contract::{Project, ProjectVersion};
use rspice_cloud_live::Uuid;

use super::super::facts::free_in;
use super::super::{
    Account, Ask, AskedFor, EachSave, Facts, InCloud, Known, NotSent, Sending, Versions, title,
};
use super::preview::{self, Seen};
use super::{
    Desk, Windows, download, keep_below, question, selected, show_not_read, storage_row,
    table_height,
};
use crate::time_compat::Instant;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, RowKey, TableState, Tone, fitted_standard_width,
};
use crate::ui::widgets::{
    DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize, FormRows,
};
use crate::workbench::publish::words;
use crate::workbench::window_parts::{QUIET, WITH_PREVIEW, note, sentence, small};

const ABOUT: &str = "The versions of a project in the cloud, the newest first.";
const EACH_SAVE: [EachSave; 3] = [
    EachSave::WithResults,
    EachSave::WithoutResults,
    EachSave::StaysHere,
];
/// The key of the row of a Save that is not in the cloud. No version has it.
const UNSENT: RowKey = RowKey::Number(0);
/// Why the newest version has no Delete.
const NEWEST_STAYS: &str = "The newest version can only be deleted together with the project.";
/// The widest that the name of a computer may make its column.
const WIDEST_COMPUTER: f32 = 170.0;

/// What the window keeps while it is open.
#[derive(Default)]
pub(super) struct VersionList {
    /// The project and its name. `None` only before the window was open.
    of: Option<(Uuid, String)>,
    /// It was opened from the list of projects, which comes back after it.
    is_listed: bool,
    /// Since when the server has been asked for the versions.
    asked_at: Option<Instant>,
    table: TableState,
    deleting: Option<Deleting>,
    /// The person goes back to a version, which is the newest one then.
    goes_back: bool,
    /// A copy was asked for, and the window closes once it is open.
    opens: bool,
    /// How tall what stands under the list is.
    below: f32,
}

struct Deleting {
    version: ProjectVersion,
    is_sent: bool,
}

impl VersionList {
    pub(super) fn of_the_open_project(cloud: &InCloud) -> Self {
        Self {
            of: Some((cloud.id, cloud.name.clone())),
            ..Self::default()
        }
    }

    /// The versions of a project of the list, which have been asked for.
    pub(super) fn of_a_listed_project(project: &Project) -> Self {
        Self {
            of: Some((project.id, project.name.clone())),
            is_listed: true,
            asked_at: Some(Instant::now()),
            ..Self::default()
        }
    }

    /// Whether the server said the versions of `project`, or why it did not.
    pub(super) fn is_read(desk: &Desk<'_>, project: Uuid) -> bool {
        !desk.asks.contains(&Ask::ReadVersions(project))
            && match &desk.facts.versions {
                Known::Is(versions) => versions.project.id == project,
                Known::Failed(_) => true,
                Known::NotAsked | Known::Asking => false,
            }
    }
}

/// A row of the list.
#[derive(Clone, Copy)]
enum Row<'a> {
    /// A Save that is on its way, or did not go.
    Unsent(&'a Sending),
    Version(&'a ProjectVersion),
}

pub(super) fn show(ctx: &Context, desk: &mut Desk<'_>, windows: &mut Windows) {
    let window = &mut windows.versions;
    let facts = desk.facts;
    let Some((of, name)) = window.of.clone() else {
        desk.open.versions = false;
        return;
    };
    let front = (facts.here.as_ref())
        .and_then(|here| here.cloud.as_ref())
        .filter(|cloud| cloud.id == of);
    if (window.opens && desk.is_done()) || (front.is_none() && !window.is_listed) {
        desk.open.versions = false;
        return;
    }
    let title = format!("Versions of “{name}”");
    let mut stays = true;
    if desk.is_signed_out() {
        window.asked_at = None;
        let says = "Sign in to see the versions in the cloud.";
        stays = super::show_signed_out(ctx, desk, &title, says);
    } else {
        if desk.is_forgotten(&facts.versions) {
            window.asked_at = None;
        }
        let asked_at = *window.asked_at.get_or_insert_with(|| {
            desk.asks.push(Ask::ReadVersions(of));
            Instant::now()
        });
        match &facts.versions {
            Known::Is(versions) if VersionList::is_read(desk, of) => {
                follow_changes(desk, window);
                stays = show_list(ctx, desk, window, &title, front, versions);
                show_deleting(ctx, desk, window);
            }
            Known::Failed(why) if VersionList::is_read(desk, of) => {
                let again;
                (stays, again) = show_not_read(ctx, &title, why);
                if again {
                    window.asked_at = None;
                }
            }
            _ => {
                let wait = QUIET.saturating_sub(asked_at.elapsed());
                if wait.is_zero() {
                    let says = "Asking the server for the versions";
                    let choice = small(&title, "Close", says).show(ctx, |ui| sentence(ui, says));
                    stays = choice == DialogChoice::None;
                } else {
                    ctx.request_repaint_after(wait);
                }
            }
        }
    }
    if !stays {
        desk.open.versions = false;
        desk.open.open_from_cloud = window.is_listed;
    }
    if desk.open.question {
        windows.question = question::Questions::default();
    }
}

/// Let go of the changes that are done.
fn follow_changes(desk: &mut Desk<'_>, window: &mut VersionList) {
    if desk.is_busy() {
        return;
    }
    let failed = desk.failed().is_some();
    if std::mem::take(&mut window.goes_back) && !failed {
        window.table.select(0, None);
    }
    if let Some(deleting) = &mut window.deleting
        && std::mem::take(&mut deleting.is_sent)
        && !failed
    {
        window.deleting = None;
    }
}

/// What the buttons beside Close do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    OpenAsCopy,
    GoBack,
    SendAgain(EachSave),
    /// Ask again what RSpice asked about the project.
    Decide,
}

type Button = (&'static str, Act, bool);

/// The buttons that go with a row: what is done with a version, or what helps
/// a Save that did not go.
fn buttons(
    desk: &Desk<'_>,
    row: Row<'_>,
    is_newest: bool,
    front: Option<&InCloud>,
) -> [Option<Button>; 2] {
    let can = !desk.is_busy();
    let each_save = front.map_or(EachSave::WithResults, |front| front.each_save);
    let again = Some(("Try again", Act::SendAgain(each_save), can));
    let copy = |can| Some(("Open as a copy", Act::OpenAsCopy, can));
    let go_back = |can| Some(("Go back to this version", Act::GoBack, can));
    match row {
        Row::Version(_) => {
            let has_plan = desk.facts.account != Account::NoPlan;
            [copy(can), go_back(can && has_plan && !is_newest)]
        }
        Row::Unsent(Sending::NotSent { why, .. }) => match why {
            NotSent::StorageFull { .. } if may_go_without_results(desk.facts, each_save) => {
                let without = Act::SendAgain(EachSave::WithoutResults);
                [again, Some(("Save without results", without, can))]
            }
            NotSent::SavedElsewhere(_) | NotSent::Deleted => {
                let asks = desk.facts.question.is_some();
                [None, Some(("Decide…", Act::Decide, asks))]
            }
            NotSent::NoPlan => [copy(false), go_back(false)],
            NotSent::StorageFull { .. } | NotSent::SignedOut | NotSent::Failed(_) => [None, again],
        },
        Row::Unsent(_) => [copy(false), go_back(false)],
    }
}

/// Whether a version that the cloud has no room for can go there without its
/// results, as far as it is known.
fn may_go_without_results(facts: &Facts, each_save: EachSave) -> bool {
    let sizes = facts.here.as_ref().and_then(|here| here.sizes);
    each_save == EachSave::WithResults
        && sizes.is_none_or(|sizes| sizes.too_much_without_results == 0)
}

/// What is in the way of the next Save, or why the last change did not
/// happen.
fn note_words(facts: &Facts, front: Option<&InCloud>) -> Option<String> {
    let failed = (facts.asked.as_ref())
        .filter(|asked| matches!(asked.what, AskedFor::GoBack { .. }))
        .and_then(|asked| asked.failed.clone());
    if failed.is_some() {
        return failed;
    }
    if facts.account == Account::NoPlan {
        return Some(
            "Your plan does not include saving in the cloud. New versions stay on this computer."
                .to_owned(),
        );
    }
    let Sending::NotSent { why, .. } = &front?.sending else {
        return None;
    };
    match why {
        NotSent::StorageFull { needs, free } => {
            let whole = facts.storage.map_or(*needs, |storage| storage.limit_bytes);
            let free = facts.storage.map_or(*free, free_in);
            let (needs, free) = words::needs_and_free(*needs, free, whole);
            let help = match may_go_without_results(facts, front?.each_save) {
                true => "Delete older ones, or save without results.",
                false => "Delete older ones.",
            };
            Some(format!(
                "This version needs {needs}, and {free} is free. {help}"
            ))
        }
        NotSent::Failed(why) => Some(why.clone()),
        _ => None,
    }
}

/// Draw the list. Returns whether the window stays open.
fn show_list(
    ctx: &Context,
    desk: &mut Desk<'_>,
    window: &mut VersionList,
    title: &str,
    front: Option<&InCloud>,
    versions: &Versions,
) -> bool {
    let facts = desk.facts;
    let unsent = front.map(|front| &front.sending).filter(|sending| {
        matches!(
            sending,
            Sending::UnderWay { .. } | Sending::Waits { .. } | Sending::NotSent { .. }
        )
    });
    let row = |index: usize| match (unsent, index) {
        (Some(sending), 0) => Row::Unsent(sending),
        _ => Row::Version(&versions.versions[index - usize::from(unsent.is_some())]),
    };
    let keys: Vec<RowKey> = (unsent.iter().map(|_| UNSENT))
        .chain((versions.versions.iter()).map(|version| RowKey::Number(version.number.into())))
        .collect();
    let chosen = selected(&mut window.table, &keys).map(row);
    let version = match chosen {
        Some(Row::Version(version)) => Some(version),
        _ => None,
    };
    // Only the newest version frees nothing by itself.
    let is_newest = version.is_some_and(|version| version.frees_bytes.is_none());
    let [ghost, secondary] = match chosen {
        Some(chosen) => buttons(desk, chosen, is_newest, front),
        None => [None, None],
    };
    let mut deletes = false;
    let mut dialog = match &facts.download {
        Some(loading) => download::buttons(loading, title.to_owned(), ABOUT, false),
        None => {
            let mut dialog = Dialog::new(title, "Close")
                .description(ABOUT)
                .leading_enabled(
                    "Delete…",
                    version.is_some() && !desk.is_busy(),
                    &mut deletes,
                )
                .leading_unavailable(is_newest.then_some(NEWEST_STAYS))
                .primary_on_enter(false);
            if let Some((label, _, can)) = ghost {
                dialog = dialog.ghost(label).ghost_enabled(can);
            }
            if let Some((label, _, can)) = secondary {
                dialog = dialog.secondary(label).secondary_enabled(can);
            }
            dialog
        }
    };
    dialog = dialog
        .size(DialogSize::WideWorkflow)
        .width_from_content(WITH_PREVIEW)
        .flush_body()
        .overlay_scrollbar()
        .interaction_enabled(window.deleting.is_none());
    let mut each_save = None;
    let mut deletes_by_key = false;
    let seen = version.map_or(Seen::Nothing, |version| {
        Seen::Version(version.preview.as_ref())
    });
    let choice = dialog.show(ctx, |ui| {
        preview::beside(ui, &[], desk.previews, seen, |ui, least| {
            ui.add_enabled_ui(facts.download.is_none(), |ui| {
                each_save = head(ui, facts, front, &versions.project);
                deletes_by_key = draw_table(ui, facts, window, &keys, row, versions, least);
            });
        });
        let table_end = ui.min_rect().bottom();
        if let Some(loading) = &facts.download {
            download::show(ui, loading);
        } else if let Some(words) = note_words(facts, front) {
            note(ui, &words);
        }
        keep_below(ui, table_end, &mut window.below);
    });
    if let Some(loading) = &facts.download {
        if download::answer(desk, loading, choice, None) {
            window.opens = false;
        }
        return true;
    }
    if let Some(each_save) = each_save {
        desk.ask(Ask::EachSave(each_save));
    }
    let act = match choice {
        DialogChoice::Ghost => ghost,
        DialogChoice::Secondary => secondary,
        DialogChoice::None => None,
        DialogChoice::Primary | DialogChoice::Cancelled => return false,
    };
    let project = versions.project.id;
    match (act.map(|(_, act, _)| act), version) {
        (Some(Act::OpenAsCopy), Some(version)) => {
            desk.ask(Ask::OpenAsCopy {
                project,
                number: version.number,
            });
            window.opens = true;
        }
        (Some(Act::GoBack), Some(version)) => {
            desk.ask(Ask::GoBack {
                project,
                number: version.number,
            });
            window.goes_back = true;
        }
        (Some(Act::SendAgain(each_save)), _) => desk.ask(Ask::SendAgain(each_save)),
        (Some(Act::Decide), _) => {
            desk.open.question = true;
            return false;
        }
        _ => {}
    }
    if (deletes || deletes_by_key)
        && !is_newest
        && let Some(version) = version
    {
        if desk.failed().is_some() {
            desk.ask(Ask::Forget);
        }
        window.deleting = Some(Deleting {
            version: version.clone(),
            is_sent: false,
        });
    }
    true
}

/// What each Save does, and what the versions take. Returns what was chosen
/// for each Save.
fn head(
    ui: &mut Ui,
    facts: &Facts,
    front: Option<&InCloud>,
    project: &Project,
) -> Option<EachSave> {
    egui::Frame::NONE
        .inner_margin(DIALOG_BODY_INSET)
        .show(ui, |ui| {
            let mut chosen = None;
            let mut rows = FormRows::in_ui(ui);
            if let Some(front) = front {
                let has_plan = facts.account != Account::NoPlan;
                let now = match has_plan {
                    true => front.each_save,
                    false => EachSave::StaysHere,
                };
                let choices = EACH_SAVE.map(|each_save| each_save_words(each_save).to_owned());
                rows.group_enabled(has_plan, |rows| {
                    let id = "rspice.versions.each_save";
                    let picked = rows.select("Each Save", id, each_save_words(now), &choices);
                    chosen = picked
                        .map(|picked| EACH_SAVE[picked])
                        .filter(|to| *to != now);
                });
            }
            let takes = project.stored_bytes;
            let said = format!("{} for this project", words::size(takes));
            match facts.storage {
                Some(storage) => {
                    let (used, limit) = (storage.used_bytes, storage.limit_bytes);
                    let said = format!("{said}, {} in all", words::part_of(used, limit));
                    let others = used.saturating_sub(takes);
                    storage_row(&mut rows, [others, takes], limit, &said);
                }
                None => storage_row(&mut rows, [0, 0], 0, &said),
            }
            chosen
        })
        .inner
}

fn each_save_words(each_save: EachSave) -> &'static str {
    match each_save {
        EachSave::WithResults => "Goes to the cloud with its results",
        EachSave::WithoutResults => "Goes to the cloud without its results",
        EachSave::StaysHere => "Stays on this computer",
    }
}

/// Draw the table. Returns whether the selected version is to be deleted.
fn draw_table<'a>(
    ui: &mut Ui,
    facts: &Facts,
    window: &mut VersionList,
    keys: &[RowKey],
    row: impl Fn(usize) -> Row<'a>,
    versions: &Versions,
    least: f32,
) -> bool {
    // The columns are as wide as the longest date and size there can be, so
    // that a long list is read only where it shows.
    let longest = |words: &str| [Cell::text(words)];
    let dates = longest("30 Nov 2026, 00:00");
    let sizes = longest("999 MB");
    let mut computers: Vec<&str> = (versions.versions.iter())
        .map(|version| version.computer.as_str())
        .chain([facts.computer.as_str()])
        .collect();
    computers.sort_unstable();
    computers.dedup();
    let computers: Vec<Cell> = computers.into_iter().map(Cell::text).collect();
    let computer = fitted_standard_width(ui, "Computer", &computers).min(WIDEST_COMPUTER);
    let edge = DIALOG_BODY_INSET - CELL_PAD;
    let saved = fitted_standard_width(ui, "Saved", &dates) + edge;
    let size = fitted_standard_width(ui, "Size", &sizes) + edge;
    let columns = [
        Column::words("Saved", saved).unsortable(),
        Column::words("Computer", computer).unsortable(),
        Column::reading("Contents", 120.0).unsortable(),
        Column::number("Size", size).unsortable(),
    ];
    let (height, room) = table_height(ui, keys.len(), window.below, least);
    let size = egui::vec2(ui.available_width(), room);
    let table = &mut window.table;
    let top_down = egui::Layout::top_down(egui::Align::Min);
    let response = (ui.allocate_ui_with_layout(size, top_down, |ui| {
        ui.set_min_size(size);
        let mut list = DataTable::new("rspice.versions", &columns, keys.len())
            .state(table)
            .keys(keys)
            .standard_rows()
            .edge_inset(DIALOG_BODY_INSET)
            .max_height(height);
        // Beside a taller preview, nothing that draws a rule follows.
        if height >= room {
            list = list.ends_on_rule();
        }
        list.show(ui, |index| cells(facts, row(index)))
    }))
    .inner;
    response.delete
}

fn cells(facts: &Facts, row: Row<'_>) -> Vec<Cell> {
    let version = match row {
        Row::Version(version) => version,
        Row::Unsent(sending) => return unsent_cells(facts, sending),
    };
    let contents = match (&version.same_as, version.with_results) {
        (Some(saved_at), _) => words::same_as(saved_at),
        (None, true) => "With results".to_owned(),
        (None, false) => "Without results".to_owned(),
    };
    vec![
        Cell::text(words::moment(&version.saved_at)),
        Cell::text(&version.computer).secondary(),
        Cell::text(contents).secondary(),
        Cell::text(words::size(version.size_bytes)),
    ]
}

fn unsent_cells(facts: &Facts, sending: &Sending) -> Vec<Cell> {
    let (Sending::UnderWay { saved_at, size, .. }
    | Sending::Waits { saved_at, size }
    | Sending::NotSent { saved_at, size, .. }) = sending
    else {
        return Vec::new();
    };
    let said = title::said(sending);
    let warns = said.as_ref().is_some_and(|said| said.warns);
    let contents = Cell::text(said.map_or_else(String::new, |said| said.words));
    vec![
        Cell::text(words::moment(saved_at)),
        Cell::text(&facts.computer).secondary(),
        match warns {
            true => contents.toned(Tone::Caution),
            false => contents,
        },
        Cell::text(words::size(*size)),
    ]
}

/// Draw the question before a version is deleted.
fn show_deleting(ctx: &Context, desk: &mut Desk<'_>, window: &mut VersionList) {
    let (Some(deleting), Some((project, _))) = (&mut window.deleting, &window.of) else {
        return;
    };
    let version = &deleting.version;
    let title = format!(
        "Delete the version of {}?",
        words::long_moment(&version.saved_at)
    );
    let frees = words::size(version.frees_bytes.unwrap_or_default());
    let says = format!("This frees {frees}. It cannot be undone.");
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
    if let Some(failed) = failed {
        dialog = dialog.hint(failed).hint_tone(DialogHintTone::Warn);
    }
    match dialog.show(ctx, |ui| sentence(ui, &says)) {
        DialogChoice::None => {}
        DialogChoice::Primary => {
            deleting.is_sent = true;
            let number = version.number;
            desk.ask(Ask::DeleteVersion {
                project: *project,
                number,
            });
        }
        _ => {
            window.deleting = None;
            if desk.failed().is_some() {
                desk.ask(Ask::Forget);
            }
        }
    }
}
