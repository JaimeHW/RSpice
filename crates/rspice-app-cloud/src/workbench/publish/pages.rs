//! The Published pages window: a person's pages and their versions, and what
//! can be done with each.

use std::collections::BTreeSet;

use egui::{Context, Id, Ui};
use rspice_cloud_client::contract::MAX_REMOVAL_ANSWER;

use super::form::keep_within;
use super::window::{SMALL, removal_words, sentence};
use super::{can_publish, is_signed_in, words};
use crate::services::cloud_account::{CloudAccountService, CloudSessionPhase};
use crate::services::publishing::{Answer, Failure, Page, Server};
use crate::ui::icons::Icon;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, LineHeights, RowKey, TableState, Tone, fitted_standard_width,
};
use crate::ui::widgets::{
    DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize, FormRows, MenuRow,
    menu_popup_at, menu_radio_rows,
};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;

const WIDE: f32 = 640.0;
/// The most rows that show at once where nothing says how tall the window may
/// be.
const MOST_ROWS: f32 = 16.0;
const WHO: usize = 1;
const WHO_CAN_FIND: [&str; 2] = ["Anyone with the link", "Search engines too"];

/// What the window keeps while it is open.
#[derive(Default)]
pub struct Pages {
    listing: Listing,
    table: TableState,
    /// The pages whose versions show.
    unfolded: BTreeSet<String>,
    /// The page whose readers are being chosen, and where.
    choosing: Option<(String, egui::Rect)>,
    question: Option<Question>,
    asked: Option<Asked>,
    /// Why the last change failed that no window asked about.
    failed: Option<String>,
}

#[derive(Default)]
enum Listing {
    #[default]
    NotAsked,
    Asking(Answer<Result<Vec<Page>, Failure>>),
    Known(Vec<Page>),
    Failed(Failure),
}

/// The small window in front of the list.
struct Question {
    about: About,
    failed: bool,
}

enum About {
    RemoveVersion {
        slug: String,
        number: u32,
    },
    Unpublish {
        slug: String,
    },
    /// RSpice removed the page.
    Removed {
        slug: String,
    },
    Answer {
        slug: String,
        text: String,
    },
}

impl About {
    fn slug(&self) -> &str {
        match self {
            Self::RemoveVersion { slug, .. }
            | Self::Unpublish { slug }
            | Self::Removed { slug }
            | Self::Answer { slug, .. } => slug,
        }
    }
}

/// A change on its way to the server.
struct Asked(Answer<Result<Change, Failure>>);

/// What the server did.
enum Change {
    /// The page is this now.
    Page(Page),
    Unpublished(String),
    VersionRemoved(String, u32),
}

/// A row of the list: a page, or one of its versions.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Row {
    page: usize,
    version: Option<usize>,
}

/// Open the window, and ask for the pages again.
pub(crate) fn open(cx: &mut Cx<'_, CloudFeature>) {
    cx.state.windows.pages = true;
    cx.own.account.read_account();
    cx.own.publishing.pages = Pages::default();
}

impl Pages {
    fn pages(&self) -> &[Page] {
        match &self.listing {
            Listing::Known(pages) => pages,
            _ => &[],
        }
    }

    fn page(&self, slug: &str) -> Option<&Page> {
        self.pages().iter().find(|page| page.slug == slug)
    }

    fn poll(&mut self, account: &CloudAccountService) {
        match &self.listing {
            Listing::NotAsked => {
                if let Some(server) = account
                    .server()
                    .filter(|_| is_signed_in(account.snapshot()))
                {
                    self.listing =
                        Listing::Asking(server.beside(async |server| server.pages().await));
                }
            }
            Listing::Asking(answer) => match answer.take() {
                Some(Ok(pages)) => {
                    // The versions of the newest page show from the start.
                    let first = pages.iter().find(|page| page.versions.len() > 1);
                    self.unfolded.extend(first.map(|page| page.slug.clone()));
                    self.listing = Listing::Known(pages);
                    self.table.select(0, None);
                }
                Some(Err(failure)) => self.listing = Listing::Failed(failure),
                None => {}
            },
            Listing::Known(_) | Listing::Failed(_) => {}
        }
        let Some(done) = self.asked.as_ref().and_then(|asked| asked.0.take()) else {
            return;
        };
        self.asked = None;
        match done {
            Ok(change) => {
                self.question = None;
                self.apply(change);
            }
            Err(_) if self.question.is_some() => {
                if let Some(question) = &mut self.question {
                    question.failed = true;
                }
            }
            Err(_) => {
                self.failed = Some("The page was not changed. Try again.".to_owned());
            }
        }
    }

    fn apply(&mut self, change: Change) {
        let Listing::Known(pages) = &mut self.listing else {
            return;
        };
        match change {
            Change::Page(changed) => {
                if let Some(page) = pages.iter_mut().find(|page| page.slug == changed.slug) {
                    *page = changed;
                }
            }
            Change::Unpublished(slug) => {
                pages.retain(|page| page.slug != slug);
                self.table.select(0, None);
            }
            Change::VersionRemoved(slug, number) => {
                if let Some(page) = pages.iter_mut().find(|page| page.slug == slug) {
                    page.versions.retain(|version| version.number != number);
                }
                // What was selected is gone. The page it was of takes its place.
                let mut rows = self.rows().into_iter();
                let page = rows
                    .position(|row| row.version.is_none() && self.pages()[row.page].slug == slug);
                self.table.select(page.unwrap_or(0), None);
            }
        }
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (index, page) in self.pages().iter().enumerate() {
            rows.push(Row {
                page: index,
                version: None,
            });
            if page.versions.len() > 1 && self.unfolded.contains(&page.slug) {
                rows.extend((0..page.versions.len()).map(|version| Row {
                    page: index,
                    version: Some(version),
                }));
            }
        }
        rows
    }

    fn ask<F>(
        &mut self,
        account: &CloudAccountService,
        what: impl FnOnce(Server) -> F + Send + 'static,
    ) where
        F: Future<Output = Result<Change, Failure>> + 'static,
    {
        self.failed = None;
        if let Some(server) = account.server() {
            self.asked = Some(Asked(server.beside(what)));
        }
    }
}

/// Draw the window, and the question in front of it.
pub(crate) fn show(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if !cx.state.windows.pages {
        return;
    }
    let own = &mut *cx.own;
    let (pages, account) = (&mut own.publishing.pages, &mut own.account);
    pages.poll(account);
    if !show_list(ctx, pages, account) {
        cx.state.windows.pages = false;
        *pages = Pages::default();
        return;
    }
    show_question(ctx, pages, account);
}

/// Draw the list. Returns whether the window stays open.
fn show_list(ctx: &Context, pages: &mut Pages, account: &mut CloudAccountService) -> bool {
    let snapshot = account.snapshot();
    if !is_signed_in(snapshot) {
        let waits = matches!(
            snapshot.phase,
            CloudSessionPhase::WaitingForBrowser | CloudSessionPhase::ExchangingTokens
        );
        return show_signed_out(ctx, account, waits);
    }
    if let Listing::Failed(failure) = &pages.listing {
        let why = match failure {
            Failure::SignedOut => "Your sign-in ended. Sign in again in the Account window.",
            _ => "RSpice could not reach the server.",
        };
        let choice = small("Published pages", "Try again", why)
            .ghost("Close")
            .show(ctx, |ui| sentence(ui, why));
        if choice == DialogChoice::Primary {
            pages.listing = Listing::NotAsked;
        }
        return matches!(choice, DialogChoice::None | DialogChoice::Primary);
    }
    if pages.pages().is_empty() {
        let words = match &pages.listing {
            Listing::Known(_) => "You have not published a page yet.",
            _ => "Asking the server for your pages",
        };
        let choice = small("Published pages", "Close", words).show(ctx, |ui| sentence(ui, words));
        return choice == DialogChoice::None;
    }

    let rows = pages.rows();
    let at = (pages.table.selected_row()).and_then(|row| rows.get(row).copied());
    let selected = at.and_then(|row| Some((row, pages.pages().get(row.page)?.clone())));
    let version = selected.as_ref().and_then(|(row, page)| {
        let version = page.versions.get(row.version?)?;
        Some(version.number)
    });
    let is_open = selected.as_ref().is_some_and(|(_, page)| page.is_open());
    let can_remove = version.is_some() && is_open;
    let is_removed = selected
        .as_ref()
        .is_some_and(|(_, page)| page.removal.is_some());
    let (mut removes, mut unpublishes, mut explains) = (false, false, false);
    let remove = match version {
        Some(number) => format!("Remove version {number}…"),
        None => "Remove version…".to_owned(),
    };
    let mut dialog = Dialog::new("Published pages", "Close")
        .description("The pages you published, their versions, and who can find them.")
        .size(DialogSize::Transaction)
        .width_from_content(WIDE)
        .flush_body()
        .overlay_scrollbar()
        .interaction_enabled(pages.question.is_none())
        .ghost("Open page")
        .ghost_enabled(is_open)
        .secondary("Copy link")
        .secondary_enabled(is_open);
    dialog = match is_removed {
        true => dialog.leading_enabled("Why it was removed…", true, &mut explains),
        false => dialog
            .leading_enabled(remove, can_remove, &mut removes)
            .leading_enabled("Unpublish…", is_open, &mut unpublishes),
    };
    if let Some(failed) = &pages.failed {
        dialog = dialog.hint(failed.clone()).hint_tone(DialogHintTone::Error);
    } else if !can_publish(snapshot) {
        dialog = dialog
            .hint(
                "Your plan does not include publishing now. Your pages stay open, and you can \
                 still unpublish them.",
            )
            .hint_tone(DialogHintTone::Warn);
    }
    let mut listed = None;
    let mut asks_why = None;
    let choice = dialog.show(ctx, |ui| {
        (listed, asks_why) = draw_rows(ui, pages, &rows);
    });
    if let Some((slug, listed)) = listed {
        pages.ask(account, move |server| async move {
            server.list_page(&slug, listed).await.map(Change::Page)
        });
    }
    if let Some(slug) = asks_why {
        pages.question = Some(Question {
            about: About::Removed { slug },
            failed: false,
        });
    }
    if let Some((_, page)) = selected {
        let link = match version {
            Some(number) => page.version_url(number),
            None => page.url.clone(),
        };
        match choice {
            DialogChoice::Ghost => ctx.open_url(egui::OpenUrl::new_tab(&link)),
            DialogChoice::Secondary => ctx.copy_text(link),
            _ => {}
        }
        let about = match version {
            Some(number) if removes => Some(About::RemoveVersion {
                slug: page.slug,
                number,
            }),
            _ if explains => Some(About::Removed { slug: page.slug }),
            _ => unpublishes.then_some(About::Unpublish { slug: page.slug }),
        };
        if let Some(about) = about {
            pages.question = Some(Question {
                about,
                failed: false,
            });
        }
    }
    !matches!(choice, DialogChoice::Primary | DialogChoice::Cancelled)
}

fn small(title: &str, primary: &str, says: &str) -> Dialog<'static> {
    Dialog::new(title, primary)
        .description(says)
        .size(DialogSize::Confirmation)
        .width_from_content(SMALL)
}

fn show_signed_out(ctx: &Context, account: &mut CloudAccountService, waits: bool) -> bool {
    let (words, primary) = match waits {
        true => ("Finish signing in in your browser.", "Cancel sign-in"),
        false => ("Sign in to see the pages you published.", "Sign in…"),
    };
    let choice = small("Published pages", primary, words)
        .ghost("Close")
        .show(ctx, |ui| sentence(ui, words));
    if choice == DialogChoice::Primary {
        match waits {
            true => account.cancel_sign_in(),
            false => account.sign_in(),
        }
    }
    matches!(choice, DialogChoice::None | DialogChoice::Primary)
}

/// Draw the table. Returns the page whose readers were chosen, and the
/// removed page the author asks about.
fn draw_rows(
    ui: &mut Ui,
    pages: &mut Pages,
    rows: &[Row],
) -> (Option<(String, bool)>, Option<String>) {
    let cells: Vec<Vec<Cell>> = rows.iter().map(|row| cells(pages, *row)).collect();
    let column = |index: usize| cells.iter().map(move |row| &row[index]);
    let columns = [
        Column::reading("Title", 200.0).unsortable(),
        Column::words(
            "Who can find it",
            fitted_standard_width(ui, "Who can find it", column(WHO)),
        )
        .unsortable(),
        Column::words("Version", fitted_standard_width(ui, "Version", column(2))).unsortable(),
        Column::words(
            "Published",
            fitted_standard_width(ui, "Published", column(3)) + DIALOG_BODY_INSET - CELL_PAD,
        )
        .unsortable(),
    ];
    // Whole rows, so no strip of one is left over the buttons.
    let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
    let fit = Dialog::body_ceiling(ui).map_or(MOST_ROWS, |end| {
        ((end - ui.cursor().top() - lines.head) / lines.row).floor()
    });
    let shown = (rows.len() as f32).min(fit.max(1.0));
    let size = egui::vec2(ui.available_width(), lines.head + shown * lines.row);
    let keys: Vec<RowKey> = rows
        .iter()
        .map(|row| {
            let page = &pages.pages()[row.page];
            match row.version.map(|version| page.versions[version].number) {
                Some(number) => RowKey::Text(format!("{}/v{number}", page.slug)),
                None => RowKey::Text(page.slug.clone()),
            }
        })
        .collect();
    let table = &mut pages.table;
    let top_down = egui::Layout::top_down(egui::Align::Min);
    let response = (ui.allocate_ui_with_layout(size, top_down, |ui| {
        ui.set_min_size(size);
        DataTable::new("rspice.published-pages", &columns, rows.len())
            .state(table)
            .keys(&keys)
            .standard_rows()
            .edge_inset(DIALOG_BODY_INSET)
            .ends_on_rule()
            .max_height(size.y)
            .show(ui, |row| cells[row].clone())
    }))
    .inner;
    let page_of = |pages: &Pages, row: usize| pages.pages()[rows[row].page].slug.clone();
    if let Some((row, unfold)) = response.expand {
        let slug = page_of(pages, row);
        if unfold {
            pages.unfolded.insert(slug);
        } else {
            pages.unfolded.remove(&slug);
        }
    }
    let list = Id::new("rspice.published-pages.who");
    if let Some((row, WHO)) = response.edit {
        let cell = response.edit_rect.unwrap_or_else(|| ui.min_rect());
        pages.choosing = Some((page_of(pages, row), cell));
        egui::Popup::open_id(ui.ctx(), list);
    }
    let asks_why = (response.activate)
        .filter(|row| pages.pages()[rows[*row].page].removal.is_some())
        .map(|row| page_of(pages, row));
    (choose_readers(ui, pages, list), asks_why)
}

/// Draw the choice of who can find a page, under its cell.
fn choose_readers(ui: &Ui, pages: &mut Pages, list: Id) -> Option<(String, bool)> {
    let (slug, cell) = pages.choosing.clone()?;
    if !egui::Popup::is_id_open(ui.ctx(), list) {
        pages.choosing = None;
        return None;
    }
    let listed = pages.page(&slug)?.listed;
    let anchor = egui::PopupAnchor::Position(cell.left_bottom());
    let width = WHO_CAN_FIND
        .iter()
        .map(|option| MenuRow::radio(option, false).width(ui))
        .fold(cell.width(), f32::max);
    let picked = menu_popup_at(list, ui.ctx().clone(), anchor, ui.layer_id())
        .open_memory(None)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .width(width)
        .show(|ui| menu_radio_rows(ui, &WHO_CAN_FIND, usize::from(listed), false))
        .and_then(|shown| shown.inner)?;
    pages.choosing = None;
    let picked = picked == 1;
    (picked != listed).then_some((slug, picked))
}

fn cells(pages: &Pages, row: Row) -> Vec<Cell> {
    let page = &pages.pages()[row.page];
    if let Some(version) = row.version {
        let version = &page.versions[version];
        let name = match version
            .what_changed
            .as_deref()
            .filter(|words| !words.is_empty())
        {
            Some(changed) => format!("Version {}, {changed}", version.number),
            None => format!("Version {}", version.number),
        };
        return vec![
            Cell::text(name).secondary().indent(1).leaf(),
            Cell::empty(),
            Cell::empty(),
            Cell::text(words::short_date(&version.published_at)).secondary(),
        ];
    }
    let title = Cell::text(page.title());
    let title = match page.versions.len() > 1 {
        true => title.twist(pages.unfolded.contains(&page.slug)),
        false => title.leaf(),
    };
    let who = match page.removal {
        Some(_) => Cell::text("Removed by RSpice").toned(Tone::Caution),
        None => Cell::text(WHO_CAN_FIND[usize::from(page.listed)])
            .trailing(Icon::ChevronDown)
            .editable(),
    };
    let newest = page.newest();
    let version =
        Cell::text(newest.map_or_else(String::new, |newest| format!("Version {}", newest.number)));
    // Nobody can open a removed page.
    let (title, version) = match page.removal {
        Some(_) => (title.secondary(), version.secondary()),
        None => (title, version),
    };
    vec![
        title,
        who,
        version,
        Cell::text(newest.map_or_else(String::new, |newest| {
            words::short_date(&newest.published_at)
        }))
        .secondary(),
    ]
}

/// Draw the question in front of the list, if there is one.
fn show_question(ctx: &Context, pages: &mut Pages, account: &CloudAccountService) {
    let Some(mut question) = pages.question.take() else {
        return;
    };
    let Some(page) = pages.page(question.about.slug()).cloned() else {
        return;
    };
    let is_asked = pages.asked.is_some();
    let choice = match &mut question.about {
        About::RemoveVersion { number, .. } => {
            ask_removal(ctx, &page, *number, question.failed, is_asked)
        }
        About::Unpublish { .. } => ask_unpublish(ctx, &page, question.failed, is_asked),
        About::Removed { .. } => show_removed(ctx, &page),
        About::Answer { text, .. } => ask_answer(ctx, text, question.failed, is_asked),
    };
    match (choice, &question.about) {
        (DialogChoice::Ghost | DialogChoice::Cancelled, _) => return,
        // The list stays; the answer is written in a window of its own.
        (DialogChoice::Primary, About::Removed { .. }) => return,
        (DialogChoice::Secondary, About::Removed { slug }) => {
            question.about = About::Answer {
                slug: slug.clone(),
                text: String::new(),
            };
        }
        (DialogChoice::Primary, About::RemoveVersion { slug, number }) => {
            let (slug, number) = (slug.clone(), *number);
            pages.ask(account, move |server| async move {
                server.remove_version(&slug, number).await?;
                Ok(Change::VersionRemoved(slug, number))
            });
        }
        (DialogChoice::Primary, About::Unpublish { slug }) => {
            let slug = slug.clone();
            pages.ask(account, move |server| async move {
                server.unpublish(&slug).await?;
                Ok(Change::Unpublished(slug))
            });
        }
        (DialogChoice::Primary, About::Answer { slug, text }) => {
            let (slug, text) = (slug.clone(), text.trim().to_owned());
            pages.ask(account, move |server| async move {
                server.answer(&slug, &text).await.map(Change::Page)
            });
        }
        _ => {}
    }
    pages.question = Some(question);
}

const COPIES_STAY: &str = "Copies that people already downloaded are not affected.";

fn ask_removal(
    ctx: &Context,
    page: &Page,
    number: u32,
    failed: bool,
    is_asked: bool,
) -> DialogChoice {
    let others: Vec<String> = (page.versions.iter().rev())
        .filter(|version| version.number != number)
        .map(|version| version.number.to_string())
        .collect();
    let stay = match others.as_slice() {
        [] => String::new(),
        [only] => format!(" Version {only} stays as it is."),
        [_, _] | [_, _, _] => {
            format!(" Versions {} stay as they are.", words::joined(&others))
        }
        _ => format!(" The other {} versions stay as they are.", others.len()),
    };
    let title = format!("Remove version {number}?");
    let button = format!("Remove version {number}");
    let button = if failed { "Try again" } else { &button };
    let words = format!("Its link stops working for everyone.{stay}");
    question_window(
        ctx,
        small(&title, button, &words),
        (failed, is_asked),
        "The version could not be removed. It is still open to everyone.",
        &words,
    )
}

fn ask_unpublish(ctx: &Context, page: &Page, failed: bool, is_asked: bool) -> DialogChoice {
    let title = page.title();
    let words = match page.versions.len() {
        0 | 1 => format!("“{title}” stops opening for everyone. The link cannot be used again."),
        versions => format!(
            "“{title}” and its {versions} versions stop opening for everyone. The link cannot \
             be used again."
        ),
    };
    let button = if failed { "Try again" } else { "Unpublish" };
    question_window(
        ctx,
        small("Unpublish this page?", button, &words),
        (failed, is_asked),
        "The page could not be taken down. It is still open to everyone.",
        &words,
    )
}

fn question_window(
    ctx: &Context,
    dialog: Dialog<'_>,
    (failed, is_asked): (bool, bool),
    failure: &str,
    words: &str,
) -> DialogChoice {
    let mut dialog = dialog
        .ghost("Cancel")
        .destructive()
        .primary_enabled(!is_asked)
        .primary_on_enter(false);
    if failed {
        dialog = dialog.hint(failure).hint_tone(DialogHintTone::Error);
    }
    dialog.show(ctx, |ui| {
        sentence(ui, words);
        ui.add_space(8.0);
        let dim = Tokens::get(ui.ctx()).color.text_dim;
        ui.add(egui::Label::new(super::window::plain(COPIES_STAY).color(dim)).wrap());
    })
}

fn show_removed(ctx: &Context, page: &Page) -> DialogChoice {
    let Some(removal) = &page.removal else {
        return DialogChoice::Cancelled;
    };
    let why = removal_words("this page", removal);
    let mut dialog = small(page.title(), "Close", &why);
    if !removal.answered {
        dialog = dialog.secondary("Answer…");
    }
    dialog.show(ctx, |ui| {
        sentence(ui, &why);
        ui.add_space(8.0);
        sentence(
            ui,
            match removal.answered {
                true => "You answered this decision. RSpice reads your answer.",
                false => {
                    "Publish the project again without what broke the rules, or answer this \
                     decision."
                }
            },
        );
    })
}

fn ask_answer(ctx: &Context, text: &mut String, failed: bool, is_asked: bool) -> DialogChoice {
    let mut dialog = small(
        "Answer this decision",
        if failed { "Try again" } else { "Send" },
        "What RSpice reads before it decides about this page again.",
    )
    .ghost("Cancel")
    .primary_enabled(!is_asked && !text.trim().is_empty())
    .primary_on_enter(false);
    if failed {
        dialog = dialog
            .hint("Your answer was not sent.")
            .hint_tone(DialogHintTone::Error);
    }
    dialog.show(ctx, |ui| {
        let id = Id::new("rspice.published-pages.answer");
        let mut rows = FormRows::in_ui(ui);
        rows.text_multiline("Answer", id, text, "", 6);
        keep_within(text, MAX_REMOVAL_ANSWER);
    })
}
