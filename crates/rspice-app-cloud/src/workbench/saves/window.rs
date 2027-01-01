//! The windows about projects in the cloud, and what they have in common.
//!
//! Each draws [`Facts`] and hands back an [`Ask`]. Who the person is comes
//! from the account service, which also signs them in.

mod download;
mod open_from_cloud;
mod other_files;
mod preview;
mod question;
mod save_to_cloud;
#[cfg(test)]
mod tests;
mod versions;

use egui::{Context, Ui};
use rspice_app_services::services::recent_files::project_folder;

use super::previews::Previews;
use super::title;
use super::{Account, Ask, AskedFor, Facts, Known};
use crate::services::cloud_account::{CloudAccountService, CloudSessionPhase};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{LineHeights, RowKey, TableState};
use crate::ui::widgets::{Dialog, DialogChoice, FormRows};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::cloud::commands::CloudCommand;
use crate::workbench::framework::feature::Cx;
use crate::workbench::window_parts::{BAR_HEIGHT, faint, parted_bar, sentence, small};

/// Which of the windows are open.
#[derive(Debug, Clone, Default)]
pub struct OpenWindows {
    pub save_to_cloud: bool,
    pub open_from_cloud: bool,
    pub versions: bool,
    /// What RSpice asks by itself about the project in front.
    pub question: bool,
    /// What becomes of the files that the project in front reads from other
    /// folders.
    pub other_files: bool,
}

/// What the windows keep while they are open.
#[derive(Default)]
pub(super) struct Windows {
    save_to_cloud: save_to_cloud::SaveToCloud,
    open_from_cloud: open_from_cloud::OpenFromCloud,
    versions: versions::VersionList,
    question: question::Questions,
    other_files: other_files::FilesElsewhere,
}

/// What a window draws from, and where it puts what was asked for.
struct Desk<'a> {
    facts: &'a Facts,
    asks: &'a mut Vec<Ask>,
    previews: &'a mut Previews,
    open: &'a mut OpenWindows,
    account: &'a mut CloudAccountService,
    /// The command to go on with once the window is drawn.
    then: Option<CloudCommand>,
}

impl Desk<'_> {
    fn ask(&mut self, ask: Ask) {
        self.asks.push(ask);
    }

    /// Whether what was asked for was taken up, and is not going on any more.
    fn is_done(&self) -> bool {
        self.asks.is_empty() && self.facts.asked.is_none() && self.facts.download.is_none()
    }

    /// Whether a change is on its way that the next one has to wait for.
    fn is_busy(&self) -> bool {
        let asked = self.facts.asked.as_ref();
        !self.asks.is_empty() || asked.is_some_and(|asked| asked.failed.is_none())
    }

    /// Whether nobody asks the server for `list`: another person signed in
    /// since a window asked for it.
    fn is_forgotten<T>(&self, list: &Known<T>) -> bool {
        self.asks.is_empty() && matches!(list, Known::NotAsked)
    }

    /// Why the last change did not happen.
    fn failed(&self) -> Option<&str> {
        self.facts.asked.as_ref()?.failed.as_deref()
    }

    /// Whether files of other folders are being copied into the project.
    fn is_copying(&self) -> bool {
        let asked = self.facts.asked.as_ref();
        asked.is_some_and(|asked| asked.what == AskedFor::Copies && asked.failed.is_none())
    }

    /// Why nothing was copied from other folders.
    fn not_copied(&self) -> Option<&str> {
        let asked = self.facts.asked.as_ref()?;
        (asked.failed.as_deref()).filter(|_| asked.what == AskedFor::Copies)
    }

    /// Whether the browser shows the sign-in page.
    fn signs_in(&self) -> bool {
        matches!(
            self.account.snapshot().phase,
            CloudSessionPhase::WaitingForBrowser | CloudSessionPhase::ExchangingTokens
        )
    }

    fn is_signed_out(&self) -> bool {
        self.facts.account == Account::SignedOut || self.signs_in()
    }
}

/// Draw one of the windows, and go on with the command it ends in.
fn draw(
    cx: &mut Cx<'_, CloudFeature>,
    ctx: &Context,
    show: impl FnOnce(&Context, &mut Desk<'_>, &mut Windows),
) {
    let own = &mut *cx.own;
    let mut desk = Desk {
        facts: &own.saves.facts,
        asks: &mut own.saves.asks,
        previews: &mut own.saves.previews,
        open: &mut cx.state.saves,
        account: &mut own.account,
        then: None,
    };
    show(ctx, &mut desk, &mut own.saves.windows);
    if let Some(command) = desk.then {
        cx.execute(command.key());
    }
}

pub(crate) fn show_save_to_cloud(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if cx.state.saves.save_to_cloud {
        draw(cx, ctx, |ctx, desk, windows| {
            save_to_cloud::show(ctx, desk, &mut windows.save_to_cloud);
        });
    }
}

pub(crate) fn show_open_from_cloud(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if cx.state.saves.open_from_cloud {
        draw(cx, ctx, |ctx, desk, windows| {
            open_from_cloud::show(ctx, desk, windows);
        });
    }
}

pub(crate) fn show_versions(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if cx.state.saves.versions {
        draw(cx, ctx, |ctx, desk, windows| {
            versions::show(ctx, desk, windows);
        });
    }
}

pub(crate) fn show_question(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if cx.state.saves.question {
        draw(cx, ctx, |ctx, desk, windows| {
            question::show(ctx, desk, windows);
        });
    }
}

pub(crate) fn show_other_files(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if cx.state.saves.other_files {
        draw(cx, ctx, |ctx, desk, windows| {
            other_files::show(ctx, desk, &mut windows.other_files);
        });
    }
}

/// File > Save to cloud.
pub(crate) fn open_save_to_cloud(cx: &mut Cx<'_, CloudFeature>) {
    cx.own.account.read_account();
    cx.own.saves.windows.save_to_cloud = save_to_cloud::SaveToCloud::default();
    // The storage comes with the projects.
    cx.own.saves.ask(Ask::ReadProjects);
    cx.state.saves.save_to_cloud = true;
}

/// File > Open from cloud.
pub(crate) fn open_projects(cx: &mut Cx<'_, CloudFeature>) {
    cx.own.account.read_account();
    let folder = project_folder(&cx.platform.recent_files);
    cx.own.saves.windows.open_from_cloud = open_from_cloud::OpenFromCloud::new(folder);
    cx.state.saves.open_from_cloud = true;
}

/// File > Versions in the cloud.
pub(crate) fn open_versions(cx: &mut Cx<'_, CloudFeature>) {
    cx.own.account.read_account();
    let saves = &mut cx.own.saves;
    if let Some(cloud) = saves.in_cloud() {
        saves.windows.versions = versions::VersionList::of_the_open_project(cloud);
        cx.state.saves.versions = true;
    }
}

/// Open what solves the problem that the title bar tells of, or the versions
/// when there is none.
pub(crate) fn open_from_title(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    let asks = saves.facts.question.is_some();
    if asks && (saves.in_cloud()).is_some_and(|cloud| title::is_a_question(&cloud.sending)) {
        saves.windows.question = question::Questions::default();
        cx.state.saves.question = true;
    } else if let Some(cloud) = saves.in_cloud().filter(|cloud| title::went_without(cloud)) {
        saves.windows.other_files = other_files::FilesElsewhere::of(cloud);
        cx.state.saves.other_files = true;
    } else {
        open_versions(cx);
    }
}

/// Ask what RSpice has to ask about the project in front, once no other
/// window is open. Runs every frame.
pub(crate) fn ask_when_free(cx: &mut Cx<'_, CloudFeature>, is_free: bool) {
    let saves = &mut cx.own.saves;
    let asks = question::has_to_ask(&saves.facts, &mut saves.windows.question);
    cx.state.saves.question = asks && (is_free || cx.state.saves.question);
}

/// Draw what stands in for a window until the person has signed in. Returns
/// whether it stays open.
fn show_signed_out(ctx: &Context, desk: &mut Desk<'_>, title: &str, says: &str) -> bool {
    let waits = desk.signs_in();
    let (words, primary) = match waits {
        true => ("Finish signing in in your browser.", "Cancel sign-in"),
        false => (says, "Sign in…"),
    };
    let choice = small(title, primary, words)
        .ghost("Close")
        .show(ctx, |ui| sentence(ui, words));
    if choice == DialogChoice::Primary {
        match waits {
            true => desk.account.cancel_sign_in(),
            false => desk.account.sign_in(),
        }
    }
    matches!(choice, DialogChoice::None | DialogChoice::Primary)
}

/// Draw why the server did not say what a window shows. Returns whether the
/// window stays open, and whether to ask the server again.
fn show_not_read(ctx: &Context, title: &str, why: &str) -> (bool, bool) {
    let choice = small(title, "Try again", why)
        .ghost("Close")
        .show(ctx, |ui| sentence(ui, why));
    let again = choice == DialogChoice::Primary;
    (again || choice == DialogChoice::None, again)
}

/// The row of `keys` that is selected. The first one is when none is, or when
/// the one that was is gone.
fn selected(table: &mut TableState, keys: &[RowKey]) -> Option<usize> {
    let kept = (table.selected_key()).and_then(|key| keys.iter().position(|other| other == key));
    if kept.is_none() {
        table.select(0, keys.first().cloned());
    }
    kept.or((!keys.is_empty()).then_some(0))
}

/// The storage of the account as a bar with `said` close under it: what is
/// taken by other things, then what the project takes, in bytes of `limit`.
fn storage_row(rows: &mut FormRows<'_>, [others, project]: [u64; 2], limit: u64, said: &str) {
    let share = |bytes: u64| (bytes as f64 / limit.max(1) as f64) as f32;
    rows.content("Storage", |ui, _| {
        // The bar is level with its label.
        let height = Tokens::get(ui.ctx()).metrics.ctl_h;
        ui.add_space((height - BAR_HEIGHT) * 0.5);
        parted_bar(ui, share(others), share(project));
        ui.add_space(6.0);
        ui.add(faint(ui, said).wrap());
    });
}

/// How tall a table of `rows` rows is that leaves `below` for what stands
/// under it, and how much room it takes to end at `least` or further down. It
/// ends with a whole row.
fn table_height(ui: &Ui, rows: usize, below: f32, least: f32) -> (f32, f32) {
    /// The most rows where nothing says how tall the window may be.
    const MOST_ROWS: f32 = 16.0;
    /// The fewest, so that a list never closes altogether.
    const FEWEST_ROWS: f32 = 1.0;
    let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
    let top = ui.cursor().top();
    let end = Dialog::body_ceiling(ui).map(|end| end - below);
    let fit = end.map_or(MOST_ROWS, |end| {
        ((end - top - lines.head) / lines.row).floor()
    });
    let height = lines.head + (rows as f32).min(fit.max(FEWEST_ROWS)) * lines.row;
    let least = end.map_or(least, |end| end.min(least));
    (height, height.max(least - top))
}

/// Draw the rule between a table and what stands under it, and remember how
/// tall that is for the next time that the table is drawn.
fn keep_below(ui: &Ui, table_end: f32, below: &mut f32) {
    let now = ui.min_rect().bottom() - table_end;
    if now > 0.5 {
        let rule = egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.border);
        let across = ui.max_rect().x_range();
        ui.painter().hline(across, table_end - 0.5, rule);
    }
    if (now - *below).abs() > 0.5 {
        *below = now;
        ui.ctx()
            .request_discard("what stands under the list changed height");
    }
}
