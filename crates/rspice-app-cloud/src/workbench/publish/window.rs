//! The Publish window, in each of its states.

use egui::{Context, Id, Ui};
use rspice_app_publish::{BuildError, EntryKind};

use super::form::{Form, NoteOn, OpeningView};
use super::preview;
#[cfg(target_arch = "wasm32")]
use super::sign_in;
use super::{Known, Step, Trouble, Work, can_publish, is_signed_in, open_project, words};
use crate::services::cloud_account::{CloudAccountService, CloudSessionPhase};
use crate::services::publishing::{Failure, Sending, Sent, Stage};
use crate::state::command_catalog::CommandKey;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize, FormRows, SelectGroup,
    searchable_select, text_field,
};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::cloud::commands::CloudCommand;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;

/// How wide the window with the form is, and the small ones.
pub(super) const WIDE: f32 = 640.0;
pub(super) const SMALL: f32 = 460.0;
/// How long a project is read before the window says so.
const QUIET: std::time::Duration = std::time::Duration::from_millis(300);
/// How many lines of the note show at once, and how tall one is.
const NOTE_LINES: usize = 3;
const NOTE_LINE: f32 = 17.0;
/// The most views that the page can open with and that need no search.
const FEW_VIEWS: usize = 12;

/// What a button at the foot does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    Publish,
    /// Publish after the version that the author was just told of.
    PublishAfter(u32),
    SignIn,
    CancelSignIn,
    OpenPage(String),
    RunAgain,
    /// Take the tick off this entry of the list.
    LeaveOut(String),
    Preview,
    Report,
    Pages,
}

/// What stands at the foot of the form: why it cannot be published as it is,
/// and what to do about it.
struct Foot {
    words: Option<(String, DialogHintTone)>,
    secondary: Option<(String, Act)>,
    primary: (String, Act),
    enabled: bool,
}

/// Draw the window for the open project.
pub(crate) fn show(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if !cx.state.windows.publish {
        return;
    }
    let id = open_project(cx);
    let own = &mut *cx.own;
    let Some(work) = own.publishing.works.get_mut(&id) else {
        cx.state.windows.publish = false;
        return;
    };
    let mut act = None;
    let mut close = false;
    match &work.step {
        Step::Closed => close = true,
        Step::Reading {
            progress, since, ..
        } => {
            if since.elapsed() < QUIET {
                ctx.request_repaint_after(QUIET);
                return;
            }
            let bar = Bar {
                title: "Publish",
                words: "Reading the project".to_owned(),
                share: progress.fraction(),
                button: "Cancel",
            };
            if bar.show(ctx, true) != DialogChoice::None {
                progress.cancel();
                close = true;
            }
        }
        Step::Nothing(why) => {
            let choice = Dialog::new("Publish", "Close")
                .description(why.clone())
                .size(DialogSize::Confirmation)
                .width_from_content(SMALL)
                .show(ctx, |ui| sentence(ui, why));
            close = choice != DialogChoice::None;
        }
        Step::Making { progress, .. } => {
            let bar = Bar {
                title: "Publish",
                words: "Making the page".to_owned(),
                share: progress.fraction(),
                button: "Stop",
            };
            match bar.show(ctx, true) {
                DialogChoice::Primary => progress.cancel(),
                DialogChoice::Cancelled => cx.state.windows.publish = false,
                _ => {}
            }
        }
        Step::Made => {
            let bar = Bar {
                title: "Publish",
                words: "Looking at the page as it is now".to_owned(),
                share: 1.0,
                button: "Stop",
            };
            match bar.show(ctx, true) {
                DialogChoice::Primary => work.step = Step::Form,
                DialogChoice::Cancelled => cx.state.windows.publish = false,
                _ => {}
            }
        }
        Step::Previewing(_) => {
            let chosen = show_preview(ctx, work, &own.account);
            if chosen != preview::Chosen::Nothing {
                work.step = Step::Form;
            }
            act = (chosen == preview::Chosen::Publish).then_some(Act::Publish);
        }
        Step::Sending => {
            let sending = work.sending.clone();
            if show_sending(ctx, sending.as_ref()) {
                cx.state.windows.publish = false;
            }
        }
        Step::Published(sent) => close = show_published(ctx, sent),
        Step::Form => (act, close) = show_form(ctx, work, &own.account),
    }
    if close {
        work.close();
        cx.state.windows.publish = false;
    }
    if let Some(act) = act {
        carry_out(cx, ctx, &id, act);
    }
}

fn carry_out(cx: &mut Cx<'_, CloudFeature>, ctx: &Context, id: &str, act: Act) {
    let own = &mut *cx.own;
    let Some(work) = own.publishing.works.get_mut(id) else {
        return;
    };
    let mut leave = |work: &mut Work| {
        work.close();
        cx.state.windows.publish = false;
    };
    match act {
        Act::Publish => work.publish(ctx),
        Act::Preview => work.preview(ctx, &own.account),
        Act::PublishAfter(version) => {
            if let Some(form) = &mut work.form {
                form.seen = version;
            }
            work.publish(ctx);
        }
        Act::SignIn => {
            #[cfg(target_arch = "wasm32")]
            if let Some(form) = &work.form {
                sign_in::keep(id, &form.choices);
            }
            own.account.sign_in();
        }
        Act::CancelSignIn => own.account.cancel_sign_in(),
        Act::OpenPage(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
        Act::LeaveOut(entry) => {
            if let (Some(form), Some(contents)) = (&mut work.form, &work.contents) {
                let parts = format!("{entry}/");
                (form.choices.ticked).retain(|id| *id != entry && !id.starts_with(&parts));
                form.refresh(contents);
            }
            work.changed();
        }
        Act::RunAgain => {
            leave(work);
            cx.execute(ids::RUN_SIMULATION);
        }
        Act::Report => {
            leave(work);
            cx.execute(CommandKey::new("system-diagnostics"));
        }
        Act::Pages => {
            leave(work);
            cx.execute(CloudCommand::PublishedPages.key());
        }
    }
}

/// A sentence in a small window.
pub(super) fn sentence(ui: &mut Ui, words: &str) {
    let color = Tokens::get(ui.ctx()).color.text;
    ui.add(egui::Label::new(plain(words).color(color)).wrap());
}

pub(super) fn plain(words: &str) -> egui::RichText {
    egui::RichText::new(words).font(theme::sans(tokens::FS_2, FontWeight::Regular))
}

/// A small window that shows how far something is.
pub(super) struct Bar {
    pub title: &'static str,
    pub words: String,
    pub share: f32,
    pub button: &'static str,
}

impl Bar {
    pub(super) fn show(&self, ctx: &Context, can_stop: bool) -> DialogChoice {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        Dialog::new(self.title, self.button)
            .description(self.words.clone())
            .size(DialogSize::Confirmation)
            .width_from_content(SMALL)
            .plain_primary()
            .primary_enabled(can_stop)
            .primary_on_enter(false)
            .show(ctx, |ui| {
                sentence(ui, &self.words);
                ui.add_space(8.0);
                bar(ui, self.share);
            })
    }
}

fn bar(ui: &mut Ui, share: f32) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::hover());
    let share = share.clamp(0.0, 1.0);
    ui.painter().rect_filled(rect, 2.0, t.color.border);
    let done = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * share, 4.0));
    ui.painter().rect_filled(done, 2.0, t.color.accent);
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::new(egui::WidgetType::ProgressIndicator);
        info.value = Some(f64::from(share) * 100.0);
        info
    });
}

/// Draw what goes with a preview.
fn show_preview(ctx: &Context, work: &mut Work, account: &CloudAccountService) -> preview::Chosen {
    let Some(form) = work.form.take() else {
        return preview::Chosen::Back;
    };
    let foot = foot(work, &form, account);
    // Anything that has to be answered first is asked in the form.
    let can_send = foot.enabled && foot.primary.1 == Act::Publish && foot.secondary.is_none();
    let button = publish_words(work);
    let leaves_out = work
        .built
        .as_ref()
        .and_then(|built| built.leaves_out.as_ref());
    let Step::Previewing(shown) = &mut work.step else {
        work.form = Some(form);
        return preview::Chosen::Back;
    };
    let chosen = preview::show(ctx, shown, leaves_out, (&button, can_send));
    work.form = Some(form);
    if chosen == preview::Chosen::Publish
        && let Some(built) = &mut work.built
    {
        built.leaves_out = None;
    }
    chosen
}

/// Draw the page on its way. Returns whether the window was closed. The page
/// goes on without it.
fn show_sending(ctx: &Context, sending: Option<&Sending>) -> bool {
    let Some(sending) = sending else {
        return true;
    };
    let stage = sending.stage();
    let (words, share) = match &stage {
        Stage::Uploading {
            sent,
            total,
            waiting,
        } => (
            match waiting {
                true => "The connection is lost. RSpice is trying again.".to_owned(),
                false => format!("Uploading, {}", words::part_of(*sent, *total)),
            },
            super::share(*sent, *total),
        ),
        _ => ("Publishing the page".to_owned(), 1.0),
    };
    let bar = Bar {
        title: "Publish",
        words,
        share,
        button: "Stop",
    };
    // The last request cannot be called back.
    match bar.show(ctx, matches!(stage, Stage::Uploading { .. })) {
        DialogChoice::Primary => {
            sending.stop();
            false
        }
        choice => choice == DialogChoice::Cancelled,
    }
}

/// Draw the link. Returns whether the window was closed.
fn show_published(ctx: &Context, sent: &Sent) -> bool {
    let copied_id = Id::new("rspice.publish.copied");
    let copied = ctx.data(|data| data.get_temp::<bool>(copied_id).unwrap_or(false));
    let mut link = sent.url.clone();
    let choice = Dialog::new("Published", if copied { "Copied" } else { "Copy link" })
        .description("The link to the page you published.")
        .step_of("Publish")
        .size(DialogSize::Confirmation)
        .width_from_content(SMALL)
        .primary_width_of(&["Copy link", "Copied"])
        .ghost("Close")
        .secondary("Open page")
        .show(ctx, |ui| {
            let width = ui.available_width();
            let field = text_field(
                ui,
                egui::TextEdit::singleline(&mut link)
                    .id(Id::new("rspice.publish.link"))
                    .font(theme::field_mono())
                    .text_color(Tokens::get(ui.ctx()).color.text)
                    .margin(egui::Margin::symmetric(8, 4)),
                width,
            );
            crate::ui::widgets::name_control(ui, &field, "Link");
        });
    match choice {
        DialogChoice::None => false,
        DialogChoice::Primary => {
            ctx.copy_text(sent.url.clone());
            ctx.data_mut(|data| data.insert_temp(copied_id, true));
            false
        }
        DialogChoice::Secondary => {
            ctx.open_url(egui::OpenUrl::new_tab(&sent.url));
            false
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            ctx.data_mut(|data| data.remove::<bool>(copied_id));
            true
        }
    }
}

/// What went wrong, for the window and for a notice.
pub(super) fn trouble_words(trouble: &Trouble) -> String {
    match trouble {
        Trouble::Build(error) => error.to_string(),
        Trouble::LeavesOut { page, project } => {
            let mut said: Vec<String> = Vec::new();
            for (name, why) in page {
                said.push(format!("{name} is not on the page: {why}"));
            }
            for (name, why) in project {
                said.push(format!("{name} is not in the project file: {why}"));
            }
            for words in &mut said {
                let length = words.trim_end_matches('.').len();
                words.truncate(length);
                words.push('.');
            }
            said.join(" ")
        }
        Trouble::NotReached(Failure::SignedOut) | Trouble::Failed(Failure::SignedOut) => {
            "Your sign-in ended. Nothing was published.".to_owned()
        }
        Trouble::Preview(why) => why.clone(),
        Trouble::NotReached(_) => {
            "RSpice could not reach the server. Nothing was published.".to_owned()
        }
        Trouble::Outcome => "The connection was lost at the last step. RSpice could not check \
                             whether the page was published."
            .to_owned(),
        Trouble::Failed(failure) => failure_words(failure),
    }
}

fn failure_words(failure: &Failure) -> String {
    match failure {
        Failure::NoConnection => {
            "The connection was lost during the upload. Nothing was published.".to_owned()
        }
        Failure::SignedOut => "Your sign-in ended. Nothing was published.".to_owned(),
        Failure::NoPlan => "Your plan does not include publishing.".to_owned(),
        Failure::NewerVersion { number, published } => newer_words(*number, published),
        Failure::StorageFull { .. } => {
            "Your account has no room for this page. Unpublish a page or \
                                 remove old versions first."
                .to_owned()
        }
        Failure::TooManyVersions => {
            "This page has too many versions from today. Publish the next one tomorrow.".to_owned()
        }
        Failure::NotFound => {
            "The page is not there any more. If you publish now, it gets a new link.".to_owned()
        }
        Failure::Refused(why) => format!(
            "The server did not take the page: {}. Nothing was published.",
            why.trim_end_matches('.')
        ),
        Failure::FilesGone | Failure::LastVersion | Failure::NewerSave(_) | Failure::Server => {
            "The server could not make the page from this project. Nothing was published."
                .to_owned()
        }
    }
}

fn newer_words(number: u32, published: &str) -> String {
    format!(
        "Version {number} was published from another computer {}.",
        words::when(published)
    )
}

/// What the button says that publishes.
fn publish_words(work: &Work) -> String {
    match work.published_after() {
        0 => "Publish".to_owned(),
        after => format!("Publish version {}", after + 1),
    }
}

/// What stands at the foot now, the most pressing first.
fn foot(work: &Work, form: &Form, account: &CloudAccountService) -> Foot {
    let snapshot = account.snapshot();
    let publish = publish_words(work);
    let ready = form.missing().is_none();
    let warn = |words: String, secondary, primary, enabled| Foot {
        words: Some((words, DialogHintTone::Warn)),
        secondary,
        primary,
        enabled,
    };
    let again = || ("Try again".to_owned(), Act::Publish);
    // Who the author is comes before everything, so that nothing is filled in
    // for nothing.
    match &snapshot.phase {
        CloudSessionPhase::WaitingForBrowser | CloudSessionPhase::ExchangingTokens => {
            return warn(
                "Finish signing in in your browser.".to_owned(),
                None,
                ("Cancel sign-in".to_owned(), Act::CancelSignIn),
                true,
            );
        }
        _ if !is_signed_in(snapshot) => {
            return warn(
                "Sign in to publish. Preview works without an account.".to_owned(),
                None,
                ("Sign in…".to_owned(), Act::SignIn),
                true,
            );
        }
        _ if !can_publish(snapshot) => {
            return warn(
                "Your plan does not include publishing.".to_owned(),
                None,
                (publish, Act::Publish),
                false,
            );
        }
        _ => {}
    }
    if let Some(trouble) = &work.trouble {
        let said = trouble_words(trouble);
        return match trouble {
            Trouble::Build(BuildError::TooLarge { largest, .. }) => match largest {
                Some(largest) => warn(
                    said,
                    None,
                    ("Leave it out".to_owned(), Act::LeaveOut(largest.id.clone())),
                    true,
                ),
                None => warn(said, None, (publish, Act::Publish), false),
            },
            Trouble::Build(BuildError::ProjectTooLarge { largest }) => {
                let project =
                    (form.outline.entries.iter()).find(|entry| entry.kind == EntryKind::Project);
                let without = |id: &str| Act::LeaveOut(id.to_owned());
                warn(
                    said,
                    (largest.as_ref())
                        .map(|largest| ("Leave the result out".to_owned(), without(&largest.id))),
                    (
                        "Leave the project file out".to_owned(),
                        without(project.map_or("", |project| project.id.as_str())),
                    ),
                    project.is_some(),
                )
            }
            Trouble::Build(_) => warn(said, None, again(), ready),
            Trouble::Preview(_) => warn(said, None, (publish, Act::Publish), ready),
            Trouble::LeavesOut { .. } => warn(
                said,
                None,
                ("Publish anyway".to_owned(), Act::Publish),
                ready,
            ),
            Trouble::Outcome => warn(said, None, ("Check again".to_owned(), Act::Publish), true),
            Trouble::Failed(Failure::NewerVersion { number, published }) => warn(
                newer_words(*number, published),
                page_of_version(work, *number),
                (
                    format!("Publish version {}", number + 1),
                    Act::PublishAfter(*number),
                ),
                ready,
            ),
            Trouble::Failed(Failure::StorageFull { .. }) => warn(
                said,
                Some(("Published pages…".to_owned(), Act::Pages)),
                again(),
                ready,
            ),
            Trouble::Failed(Failure::Server | Failure::FilesGone | Failure::LastVersion) => warn(
                said,
                Some(("Report a problem…".to_owned(), Act::Report)),
                again(),
                ready,
            ),
            Trouble::Failed(Failure::NotFound) => {
                warn(said, None, ("Publish".to_owned(), Act::Publish), ready)
            }
            Trouble::Failed(Failure::Refused(_) | Failure::TooManyVersions | Failure::NoPlan) => {
                warn(said, None, (publish, Act::Publish), false)
            }
            Trouble::Failed(_) | Trouble::NotReached(_) => warn(said, None, again(), ready),
        };
    }
    if let Known::Open(page) = &work.page
        && !form.is_new_page
        && let Some(version) = page.newest().filter(|version| version.number > form.seen)
    {
        return warn(
            newer_words(version.number, &version.published_at),
            page_of_version(work, version.number),
            (publish, Act::PublishAfter(version.number)),
            ready,
        );
    }
    match form.older_graphs() {
        0 => Foot {
            words: None,
            secondary: None,
            primary: (publish, Act::Publish),
            enabled: ready,
        },
        older => warn(
            format!(
                "The schematic changed after the last run. If you publish now, {} marked as \
                 older than the schematic.",
                match older {
                    1 => "1 graph is".to_owned(),
                    older => format!("{older} graphs are"),
                }
            ),
            Some(("Publish anyway".to_owned(), Act::Publish)),
            ("Run again".to_owned(), Act::RunAgain),
            true,
        ),
    }
}

fn page_of_version(work: &Work, number: u32) -> Option<(String, Act)> {
    let Known::Open(page) = &work.page else {
        return None;
    };
    Some((
        format!("Open version {number}"),
        Act::OpenPage(page.version_url(number)),
    ))
}

/// Draw the form. Returns what was asked for, and whether the window was
/// closed.
fn show_form(ctx: &Context, work: &mut Work, account: &CloudAccountService) -> (Option<Act>, bool) {
    let Some(mut form) = work.form.take() else {
        return (None, true);
    };
    form.name_author(account.snapshot());
    let foot = foot(work, &form, account);
    let missing = form.missing();
    let mut previews = false;
    let can_preview = (form.outline.entries.iter()).any(|entry| form.is_ticked(entry));
    let mut dialog = Dialog::new("Publish", &foot.primary.0)
        .description("What goes on the page, and who can find it.")
        .leading_enabled("Preview", can_preview, &mut previews)
        .size(DialogSize::Transaction)
        .width_from_content(WIDE)
        .ghost("Cancel")
        .primary_enabled(foot.enabled)
        .primary_on_enter(false);
    if let Some((words, tone)) = &foot.words {
        dialog = dialog.hint(words.clone()).hint_tone(*tone);
    }
    if let Some((label, act)) = &foot.secondary {
        let publishes = matches!(act, Act::Publish);
        dialog = dialog
            .secondary(label.clone())
            .secondary_enabled(!publishes || missing.is_none());
    }
    // Nobody has to fill in the form for nothing before it can be sent.
    if let Some(missing) = missing.filter(|_| can_publish(account.snapshot())) {
        dialog = dialog.footer_problem(missing);
    }
    let asks_outcome = work.trouble == Some(Trouble::Outcome);
    let mut change = Change::default();
    let choice = dialog.show(ctx, |ui| {
        if asks_outcome {
            ui.disable();
        }
        draw(ui, work, &mut form, account, &mut change);
    });
    if change.outline
        && let Some(contents) = &work.contents
    {
        form.refresh(contents);
    }
    work.form = Some(form);
    if change.any || change.outline {
        work.changed();
    }
    match choice {
        DialogChoice::None => (previews.then_some(Act::Preview), false),
        DialogChoice::Primary => (Some(foot.primary.1), false),
        DialogChoice::Secondary => (foot.secondary.map(|(_, act)| act), false),
        DialogChoice::Ghost | DialogChoice::Cancelled => (None, true),
    }
}

/// What was changed in the form this frame.
#[derive(Default)]
struct Change {
    any: bool,
    /// What the list says of the entries may be different.
    outline: bool,
}

fn draw(
    ui: &mut Ui,
    work: &Work,
    form: &mut Form,
    account: &CloudAccountService,
    change: &mut Change,
) {
    let ceiling = Dialog::body_ceiling(ui).map(|end| end - DIALOG_BODY_INSET);
    let id = |field: &str| Id::new("rspice.publish").with(field);
    let mut list_end = 0.0;
    let mut rows = FormRows::in_ui(ui);
    let is_new_version = page_rows(&mut rows, work, form, account, change);
    if is_new_version {
        let field = rows.text_sans("What changed", id("changed"), &mut form.what_changed, "");
        change.any |= field.changed();
    }
    let choices = &mut form.choices;
    change.any |= (rows.text_sans("Title", id("title"), &mut choices.title, "")).changed();
    change.any |= author(&mut rows, id("author"), &mut choices.author);
    change.any |= (rows.text_sans("Summary", id("summary"), &mut choices.summary, "")).changed();
    form.shorten();

    let below = form.below_list;
    rows.content("On the page", |ui, width| {
        let room = ceiling.map_or(f32::INFINITY, |ceiling| ceiling - below - ui.cursor().top());
        change.outline |= (form.list).show(ui, width, room, &form.outline, &mut form.choices);
        list_end = ui.min_rect().bottom();
    });
    let others = form.models_of_others();
    if others.is_empty() {
        form.confirmed = false;
        rows.derived(
            "The project file holds only what is ticked here. It has no folder names from this \
             computer.",
        );
    } else {
        let mut confirmed = form.confirmed;
        rows.checks(
            "",
            &mut [(
                "I confirm I may upload and publish that model source text.",
                &mut confirmed,
            )],
        );
        form.confirmed = confirmed;
        rows.derived(&format!(
            "Leave it out if you are not sure. The page then says that the circuit needs {}.",
            words::joined(&others)
        ));
    }

    change.any |= opens_with(&mut rows, form);
    let on = form.note_on();
    let mut note = form.note(&on).to_owned();
    if note_field(&mut rows, id("note"), &on, &mut note) {
        form.set_note(on, note);
        change.outline = true;
    }
    if rows.stacked_choice(
        "Who can find it",
        &[
            "Anyone with the link",
            "Anyone, and search engines may list it",
        ],
        &mut form.listed,
    ) {
        form.chose_listed();
        change.any = true;
    }
    if let Some(from) = &form.outline.based_on {
        let mut links = !form.choices.hides_based_on;
        let link = format!("Link to “{}” by {}", from.title, from.author);
        if rows.checks("Based on", &mut [(&link, &mut links)]) {
            form.choices.hides_based_on = !links;
            change.any = true;
        }
    }
    let licence = form.choices.licence;
    let names: Vec<String> = (words::LICENCES.iter())
        .map(|licence| licence.name().to_owned())
        .collect();
    if let Some(picked) = rows.select("Licence", "rspice.publish.licence", licence.name(), &names) {
        form.choices.licence = words::LICENCES[picked];
        change.any = true;
    }
    rows.derived(words::licence_words(form.choices.licence));

    // The list gives way to what is under it, which is as tall as it was the
    // last time.
    let below = ui.min_rect().bottom() - list_end;
    if (below - form.below_list).abs() > 0.5 {
        form.below_list = below;
        ui.ctx().request_repaint();
    }
}

/// Say which page this is published as. Returns whether it is a new version
/// of one.
fn page_rows(
    rows: &mut FormRows<'_>,
    work: &Work,
    form: &mut Form,
    account: &CloudAccountService,
    change: &mut Change,
) -> bool {
    let address = work.kept.slug.as_ref().zip(account.server());
    let link = address.map(|(slug, server)| server.page_url(slug));
    let from = &form.outline.based_on;
    match (&work.page, link) {
        (Known::Unpublished, _) => {
            rows.value("Page", "A new page");
            rows.derived("You unpublished the earlier page, so this one gets a new link.");
        }
        (Known::Unknown, Some(link)) => {
            rows.value("Page", "A new page");
            rows.derived(&format!("Your account has no page at {link}."));
        }
        (Known::Removed(page), _) => {
            rows.value("Page", "A new page");
            if let Some(removal) = &page.removal {
                rows.derived(&removal_words("the earlier page", removal));
            }
        }
        (Known::Open(_), Some(link)) => return this_page(rows, &link, form, change),
        (
            Known::Asking(_) | Known::AskingOutcome(_) | Known::NotAsked | Known::Unreachable(_),
            Some(link),
        ) if work.kept.version.is_some() => return this_page(rows, &link, form, change),
        _ if from.is_some() => {
            rows.value("Page", "A new page");
            if let Some(from) = from {
                rows.derived(&format!(
                    "You downloaded this project from a page by {}. Publishing does not change \
                     that page.",
                    from.author
                ));
            }
        }
        _ => {}
    }
    false
}

/// Ask whether this is the next version of the project's page.
fn this_page(rows: &mut FormRows<'_>, link: &str, form: &mut Form, change: &mut Change) -> bool {
    let pages = [format!("This page, {link}"), "A new page".to_owned()];
    let shown = &pages[usize::from(form.is_new_page)];
    if let Some(picked) = rows.select("Page", "rspice.publish.page", shown, &pages) {
        form.is_new_page = picked == 1;
        change.outline = true;
    }
    rows.derived(match form.is_new_page {
        true => "The project's earlier page stays as it is. You find it in Published pages.",
        false => "Earlier versions stay open. You can remove one in Published pages.",
    });
    !form.is_new_page
}

/// "RSpice removed this page on 20 November 2026. It includes …"
pub(super) fn removal_words(page: &str, removal: &crate::services::publishing::Removal) -> String {
    let mut reason = removal.reason.trim().to_owned();
    if let Some(first) = reason.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let removed_at = words::long_date(&removal.removed_at);
    format!("RSpice removed {page} on {removed_at}. {reason}")
}

fn author(rows: &mut FormRows<'_>, id: Id, author: &mut String) -> bool {
    rows.content("Author", |ui, width| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let field = text_field(
                ui,
                egui::TextEdit::singleline(author)
                    .id(id)
                    .font(theme::field_sans())
                    .text_color(Tokens::get(ui.ctx()).color.text)
                    .margin(egui::Margin::symmetric(8, 4)),
                (width * 0.58).round(),
            );
            crate::ui::widgets::name_control(ui, &field, "Author");
            ui.add(faint(ui, "Shown on the page"));
            field.changed()
        })
        .inner
    })
}

/// The note on what is selected in the list, and where the page shows it.
fn note_field(rows: &mut FormRows<'_>, id: Id, on: &NoteOn, note: &mut String) -> bool {
    let (id, place) = match on {
        NoteOn::Page => (id, "Shown under Notes".to_owned()),
        NoteOn::Result { result, name, .. } => (id.with(result), format!("Shown beside {name}")),
    };
    // The place stands above the field: it is another one for each row of the
    // list, and the field under it holds that row's note.
    rows.content("Note", |ui, width| {
        let t = Tokens::get(ui.ctx());
        let height = t.metrics.ctl_h + NOTE_LINE * (NOTE_LINES - 1) as f32;
        let line = egui::vec2(width, t.metrics.ctl_h);
        let middle = egui::Layout::left_to_right(egui::Align::Center);
        ui.allocate_ui_with_layout(line, middle, |ui| ui.add(faint(ui, &place).truncate()));
        let field = ui.add_sized(
            egui::vec2(width, height),
            egui::TextEdit::multiline(note)
                .id(id)
                .font(theme::field_sans())
                .text_color(t.color.text)
                .margin(egui::Margin::symmetric(8, 4)),
        );
        crate::ui::widgets::name_control(ui, &field, "Note");
        field.changed()
    })
}

/// Words beside or above a field that say what it is for.
fn faint(ui: &Ui, words: &str) -> egui::Label {
    let color = Tokens::get(ui.ctx()).color.text_faint;
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    egui::Label::new(egui::RichText::new(words).font(font).color(color))
}

/// The view that the page shows first.
fn opens_with(rows: &mut FormRows<'_>, form: &mut Form) -> bool {
    let views = form.opening_views();
    let Some(first) = views.first() else {
        return false;
    };
    let shown = (form.choices.opens.as_ref())
        .and_then(|opens| views.iter().find(|view| view.opens == *opens))
        .unwrap_or(first);
    let name = |view: &OpeningView| {
        let same = views.iter().filter(|other| other.name == view.name);
        match same.count() > 1 && view.group != view.name {
            true => format!("{}, {}", view.group, view.name),
            false => view.name.clone(),
        }
    };
    let shown = name(shown);
    if views.len() <= FEW_VIEWS {
        let names: Vec<String> = views.iter().map(name).collect();
        let picked = rows.select("Opens with", "rspice.publish.opens", &shown, &names);
        if let Some(picked) = picked {
            form.choices.opens = Some(views[picked].opens.clone());
        }
        return picked.is_some();
    }
    let mut lists: Vec<SelectGroup<'_>> = Vec::new();
    for view in &views {
        let option = (view.name.clone(), "");
        match lists.last_mut().filter(|list| list.heading == view.group) {
            Some(list) => list.options.push(option),
            None => lists.push(SelectGroup {
                heading: &view.group,
                options: vec![option],
            }),
        }
    }
    let search = &mut form.opens_search;
    let picked = rows.content("Opens with", |ui, width| {
        searchable_select(
            ui,
            "rspice.publish.opens",
            "Opens with",
            &shown,
            &lists,
            search,
            width,
        )
    });
    let Some((group, option)) = picked else {
        return false;
    };
    let before: usize = lists[..group].iter().map(|list| list.options.len()).sum();
    form.choices.opens = Some(views[before + option].opens.clone());
    true
}
