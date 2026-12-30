//! The live session's window: starting one or joining one with a code, and
//! what the host and a guest do about it while it lasts.
//!
//! The window is not the session. Closing it leaves the session as it is.

use egui::{Align, Context, Id, Layout, Ui, vec2};
use rspice_cloud_live::{RunState, Seat, Uuid};

use crate::services::cloud_account::{
    CloudAccountService, CloudSessionPhase, LIVE_COLLABORATION_FEATURE,
};
use crate::services::live_sessions::{Ask, Choices, Facts, Phase, Side};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    Button, Dialog, DialogChoice, DialogSize, FormRows, Problem, busy_mark, text_field,
};
use crate::workbench::app::dialogs::review_primitives::problem_note;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::PlatformState;
use crate::workbench::app_state::run_preflight::PreflightDialogState;
use crate::workbench::framework::feature::HostsResult;
use crate::workbench::framework::requests::{CloseForHostsProject, Outbox};
use crate::workbench::live_session::{Live, Seen, describe_run, hosts_results};

const TITLE: &str = "Live session";
/// Air between two parts of the window.
const PART_GAP: f32 = 16.0;

/// What the reader has filled in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveSessionDialogState {
    pub open: bool,
    /// The code of the session to join.
    pub code: String,
    /// What a new session is started with.
    pub start_with: Choices,
    /// What the host chose during the session, until the server has it.
    chosen: Option<Choices>,
    /// The server was asked again what the plan of this person includes,
    /// since the window opened.
    plan_asked: bool,
}

impl LiveSessionDialogState {
    pub(crate) fn show(&mut self) {
        *self = Self {
            open: true,
            start_with: self.start_with,
            ..Self::default()
        };
    }
}

/// What the window reads and writes.
pub(crate) struct LiveSessionParts<'a> {
    pub dialog: &'a mut LiveSessionDialogState,
    pub account: &'a mut CloudAccountService,
    pub live: &'a mut Live,
    pub model: &'a Model,
    pub platform: &'a PlatformState,
    pub preflight: &'a mut PreflightDialogState,
    pub outbox: &'a mut Outbox,
}

/// The session as the window draws it. The session itself goes on beside it.
struct Shown {
    phase: Phase,
    hosting: bool,
    connected: bool,
    facts: Option<Facts>,
    notice: Option<String>,
    /// Who asks the host to run the simulation.
    run_asks: Vec<Seat>,
    seen: Vec<Seen>,
    guest: Option<GuestShown>,
}

/// What only a guest's window draws.
struct GuestShown {
    host_connected: bool,
    may_edit: bool,
    opens: bool,
    open: bool,
    run: Option<RunState>,
    asked_to_run: bool,
    problem: Option<String>,
    results: Vec<HostsResult>,
}

/// What a press in the body asks for, done once the window is drawn.
enum Press {
    CopyCode(String),
    Ask(Ask),
    AnswerRun(Seat, bool),
    AskToRun,
    Get(String),
}

fn shown(live: &Live) -> Option<Shown> {
    let session = live.session()?;
    let seen = live.seen();
    let state = session.state();
    let guest = live.guests().map(|project| {
        let (host_connected, may_edit) = match &state.side {
            Some(Side::Guest(guest)) => (
                guest.host_connected(),
                guest.role() == rspice_cloud_live::LiveRole::Edits,
            ),
            _ => (false, false),
        };
        GuestShown {
            host_connected,
            may_edit,
            opens: project.opens(),
            open: project.is_open(),
            run: project.run.clone(),
            asked_to_run: project.asked_to_run,
            problem: project.problem.clone(),
            results: hosts_results(&state),
        }
    });
    Some(Shown {
        phase: state.phase.clone(),
        hosting: state.hosting,
        connected: state.side.as_ref().is_some_and(Side::connected),
        facts: state.facts.clone(),
        notice: state.notice.clone(),
        run_asks: match &state.side {
            Some(Side::Host(host)) => host.run_asks().to_vec(),
            _ => Vec::new(),
        },
        seen,
        guest,
    })
}

/// Draw the window while it is open, and do what was chosen in it.
pub(crate) fn render_live_session_dialog(parts: &mut LiveSessionParts<'_>, ctx: &Context) {
    if !parts.dialog.open {
        return;
    }
    let Some(shown) = shown(parts.live) else {
        before(parts, ctx);
        return;
    };
    let host = shown
        .facts
        .as_ref()
        .map_or("the host", Facts::host)
        .to_owned();
    match shown.phase {
        Phase::Open if shown.hosting => hosting(parts, ctx, &shown),
        Phase::Open => joined(parts, ctx, &shown, &host),
        Phase::Opening if shown.hosting => waits(parts, ctx, "Starting the session\u{2026}", ""),
        Phase::Opening => waits(parts, ctx, "Joining the session\u{2026}", ""),
        Phase::WaitsForHost => waits(
            parts,
            ctx,
            &format!("{host} has to let you in."),
            "You can close this window meanwhile.",
        ),
        // The session is put away with the next frame.
        Phase::Over(_) => {}
    }
}

/// Without a session: what is missing for one, or the start and the code.
fn before(parts: &mut LiveSessionParts<'_>, ctx: &Context) {
    let account = parts.account.snapshot().clone();
    if !account.signed_in() {
        return sign_in(parts, ctx);
    }
    // Without an answer about the account, its plan is not known either.
    let offline = account.phase == CloudSessionPhase::Offline || account.principal.is_none();
    if account.principal.is_some() && !account.cloud_feature_enabled(LIVE_COLLABORATION_FEATURE) {
        // The plan may have changed since the account was last read.
        if !std::mem::replace(&mut parts.dialog.plan_asked, true) {
            parts.account.refresh();
        }
        let choice = Dialog::new(TITLE, "Close")
            .size(DialogSize::Confirmation)
            .show(ctx, |ui| {
                words(
                    ui,
                    "Your plan does not include live sessions. Everybody in a session, the host \
                     and the guests, needs a plan that does.",
                );
                ui.add_space(8.0);
                quiet(
                    ui,
                    "Without such a plan you can still send somebody your project file.",
                );
            });
        if choice != DialogChoice::None {
            parts.dialog.open = false;
            parts.dialog.plan_asked = false;
        }
        return;
    }

    let project = (parts.platform.project_lifecycle.is_open())
        .then(|| parts.model.workspace.content.project.id());
    let ended = parts.live.ended().map(str::to_owned);
    let dialog = &mut *parts.dialog;
    let mut join = false;
    let choice = Dialog::new(TITLE, "Start session")
        .size(DialogSize::Transaction)
        .ghost("Close")
        .primary_enabled(project.is_some() && !offline)
        .primary_on_enter(false)
        .show(ctx, |ui| {
            if offline {
                problem_note(
                    ui,
                    Problem::Warning,
                    "The server cannot be reached. Check the connection to the internet. RSpice \
                     tries again by itself.",
                );
                ui.add_space(PART_GAP);
            } else if let Some(ended) = &ended {
                problem_note(ui, Problem::Warning, ended);
                ui.add_space(PART_GAP);
            }
            let side_by_side = ui.available_width() > 560.0;
            let mut start = |ui: &mut Ui| {
                let mut rows = FormRows::in_ui(ui);
                rows.section("Start a session");
                choices(&mut rows, &mut dialog.start_with, "Guests may");
                ui.add_space(8.0);
                quiet(
                    ui,
                    if project.is_some() {
                        "Guests see the open project and its results in their own RSpice, as you \
                         work on it."
                    } else {
                        "Open a project first. It is what the others will see."
                    },
                );
            };
            let mut code = |ui: &mut Ui| {
                FormRows::in_ui(ui).section("Join a session");
                ui.add_space(8.0);
                join |= code_row(ui, &mut dialog.code, !offline);
                ui.add_space(8.0);
                quiet(ui, "The person who started the session has the code.");
            };
            if side_by_side {
                ui.columns(2, |columns| {
                    columns[0].set_max_width(columns[0].available_width() - 8.0);
                    columns[0].vertical(start);
                    columns[1].vertical(code);
                });
            } else {
                start(ui);
                ui.add_space(PART_GAP);
                code(ui);
            }
        });
    if join {
        parts
            .live
            .join(parts.account, parts.dialog.code.trim().to_owned());
    } else if choice == DialogChoice::Primary
        && let Some(project) = project
    {
        (parts.live).start(parts.account, parts.dialog.start_with, project);
    } else if matches!(choice, DialogChoice::Ghost | DialogChoice::Cancelled) {
        parts.dialog.open = false;
        parts.live.forget_ended();
    }
}

/// The field for the code, and the button that joins with it.
fn code_row(ui: &mut Ui, code: &mut String, enabled: bool) -> bool {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let button = Button::new("Join").enabled(enabled && !code.trim().is_empty());
        let width = (ui.available_width() - button.measured_width(ui) - 8.0).max(1.0);
        let field = text_field(
            ui,
            egui::TextEdit::singleline(code)
                .id(Id::new("live-session.code"))
                .font(theme::field_mono())
                .hint_text("Code")
                .margin(egui::Margin::symmetric(8, 4)),
            width,
        );
        crate::ui::widgets::name_control(ui, &field, "Code");
        let entered = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let pressed = Button::new("Join")
            .enabled(enabled && !code.trim().is_empty())
            .show(ui)
            .clicked();
        pressed || (entered && enabled && !code.trim().is_empty())
    })
    .inner
}

fn sign_in(parts: &mut LiveSessionParts<'_>, ctx: &Context) {
    let (waits, problem) = match &parts.account.snapshot().phase {
        CloudSessionPhase::SignedOut { last_error } => (false, last_error.clone()),
        _ => (true, None),
    };
    let choice = Dialog::new(
        TITLE,
        if waits {
            "Open the page again"
        } else {
            "Sign in\u{2026}"
        },
    )
    .size(DialogSize::Confirmation)
    .ghost("Close")
    .show(ctx, |ui| {
        if waits {
            words(ui, "Finish signing in, in the browser that RSpice opened.");
        } else {
            words(
                ui,
                "Sign in to start or join a live session. Everybody in a session needs an \
                     account whose plan includes live sessions.",
            );
        }
        if let Some(problem) = &problem {
            ui.add_space(8.0);
            problem_note(ui, Problem::Failure, problem);
        }
    });
    match choice {
        DialogChoice::Primary if waits => parts.account.reopen_sign_in_page(),
        DialogChoice::Primary => parts.account.sign_in(),
        DialogChoice::None => {}
        _ => parts.dialog.open = false,
    }
}

/// The session is being opened, or the host has to let this person in.
fn waits(parts: &mut LiveSessionParts<'_>, ctx: &Context, what: &str, more: &str) {
    let mut cancel = false;
    let choice = Dialog::new(TITLE, "Close")
        .size(DialogSize::Confirmation)
        .leading("Cancel", &mut cancel)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                busy_mark(ui, 14.0);
                words(ui, what);
            });
            if !more.is_empty() {
                ui.add_space(8.0);
                quiet(ui, more);
            }
        });
    if cancel {
        parts.live.finish();
    } else if choice != DialogChoice::None {
        parts.dialog.open = false;
    }
}

fn hosting(parts: &mut LiveSessionParts<'_>, ctx: &Context, shown: &Shown) {
    let Some(facts) = &shown.facts else {
        return;
    };
    let mut press = None;
    let dialog = &mut *parts.dialog;
    if dialog.chosen == Some(facts.choices) || shown.notice.is_some() {
        dialog.chosen = None;
    }
    let mut chosen = dialog.chosen.unwrap_or(facts.choices);
    let mut end = false;
    let choice = Dialog::new(TITLE, "Close")
        .size(DialogSize::AccountManager)
        .leading("End session", &mut end)
        .show(ctx, |ui| {
            troubles(ui, shown, None);
            if let Some(code) = &facts.code {
                code_line(ui, code, &mut press);
                ui.add_space(4.0);
                quiet(ui, "Give this code to the people who should join.");
                ui.add_space(PART_GAP);
            }
            asks(ui, shown, facts, &mut press);
            FormRows::in_ui(ui).section("People");
            ui.add_space(4.0);
            for person in facts.people.iter().filter(|person| !person.waits) {
                let looks = looks_at(person.account, person.me, &shown.seen);
                person_line(ui, &person.name, person.me, &looks, |ui, may| match may {
                    May::Say if person.host => quiet(ui, "Host"),
                    May::Say => {
                        let options = ["Look".to_owned(), "Look and edit".to_owned()];
                        let picked = crate::ui::widgets::select(
                            ui,
                            &format!("live-may-{}", person.account),
                            &format!("What {} may do", person.name),
                            &options[usize::from(person.may_edit)],
                            &options,
                            MAY_WIDTH,
                        );
                        if let Some(picked) = picked
                            && (picked == 1) != person.may_edit
                        {
                            press = Some(Press::Ask(Ask::MayEdit(person.account, picked == 1)));
                        }
                    }
                    May::Act if !person.host => {
                        if Button::new("Remove").show(ui).clicked() {
                            press = Some(Press::Ask(Ask::Remove(person.account)));
                        }
                    }
                    May::Act => {}
                });
            }
            if facts
                .people
                .iter()
                .all(|person| person.host || person.waits)
            {
                ui.add_space(4.0);
                quiet(ui, "Nobody has joined yet.");
            }
            ui.add_space(PART_GAP);
            let mut rows = FormRows::in_ui(ui);
            rows.section("Settings");
            if choices(&mut rows, &mut chosen, "New guests may") {
                press = Some(Press::Ask(Ask::Choose(chosen)));
            }
        });
    if let Some(Press::Ask(Ask::Choose(choices))) = &press {
        parts.dialog.chosen = Some(*choices);
    }
    act(parts, ctx, press);
    if end {
        parts.live.finish();
    } else if choice != DialogChoice::None {
        parts.dialog.open = false;
    }
}

fn joined(parts: &mut LiveSessionParts<'_>, ctx: &Context, shown: &Shown, host: &str) {
    let (Some(facts), Some(guest)) = (&shown.facts, &shown.guest) else {
        return;
    };
    let mut press = None;
    let dialog = if guest.open {
        Dialog::new(TITLE, "Close")
    } else {
        Dialog::new(TITLE, "Open the project")
            .ghost("Close")
            .primary_enabled(!guest.opens)
    };
    let mut leave = false;
    let choice = dialog
        .size(DialogSize::AccountManager)
        .leading("Leave", &mut leave)
        .show(ctx, |ui| {
            troubles(ui, shown, Some((guest, host)));
            words(ui, &format!("This is {host}\u{2019}s project."));
            ui.add_space(4.0);
            quiet(
                ui,
                match (guest.may_edit, facts.choices.guests_keep_copy) {
                    (true, true) => {
                        "You may look at it and edit it. When the session ends, it stays open here \
                         as a copy of your own."
                    }
                    (true, false) => {
                        "You may look at it and edit it. When the session ends, it closes here."
                    }
                    (false, true) => {
                        "You may look at it. When the session ends, it stays open here as a copy \
                         of your own."
                    }
                    (false, false) => "You may look at it. When the session ends, it closes here.",
                },
            );
            if guest.opens {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    busy_mark(ui, 14.0);
                    words(ui, "The project opens as soon as all of it is here.");
                });
            }
            ui.add_space(PART_GAP);
            FormRows::in_ui(ui).section("Simulation");
            ui.add_space(4.0);
            let says = match (&guest.run, guest.asked_to_run) {
                (_, true) => format!("You asked {host} to run the simulation."),
                (Some(run), _) => describe_run(run, host),
                (None, _) => format!("Simulations run on {host}\u{2019}s computer."),
            };
            let runs = guest.run.as_ref().is_some_and(|run| !run.is_over());
            let free = guest.host_connected && !guest.asked_to_run && !runs;
            if answer_line(ui, &says, &[("Ask the host to run", free)]).is_some() {
                press = Some(Press::AskToRun);
            }
            if let Some(
                RunState::Failed { reason }
                | RunState::NotStarted {
                    reason: Some(reason),
                },
            ) = guest.run.as_ref().filter(|_| !guest.asked_to_run)
            {
                quiet(ui, reason);
                ui.add_space(8.0);
            }
            for result in &guest.results {
                let get = [("Get it", true)];
                let buttons = if result.arrives.is_none() {
                    &get[..]
                } else {
                    &[]
                };
                if answer_line(ui, &result.says(), buttons).is_some() {
                    press = Some(Press::Get(result.document.clone()));
                }
            }
            ui.add_space(PART_GAP);
            FormRows::in_ui(ui).section("People");
            ui.add_space(4.0);
            for person in facts.people.iter().filter(|person| !person.waits) {
                let looks = looks_at(person.account, person.me, &shown.seen);
                person_line(ui, &person.name, person.me, &looks, |ui, may| {
                    if matches!(may, May::Say) {
                        quiet(
                            ui,
                            match (person.host, person.may_edit) {
                                (true, _) => "Host",
                                (_, true) => "Looks and edits",
                                (_, false) => "Looks",
                            },
                        );
                    }
                });
            }
        });
    act(parts, ctx, press);
    match choice {
        _ if leave => parts.live.finish(),
        DialogChoice::Primary if !guest.open => {
            // What this person has open goes first, with the questions that
            // closing it always asks.
            parts.outbox.push(CloseForHostsProject);
            parts.dialog.open = false;
        }
        DialogChoice::None => {}
        _ => parts.dialog.open = false,
    }
}

fn act(parts: &mut LiveSessionParts<'_>, ctx: &Context, press: Option<Press>) {
    match press {
        None => {}
        Some(Press::CopyCode(code)) => ctx.copy_text(code),
        Some(Press::Ask(ask)) => parts.live.ask(ask),
        Some(Press::AnswerRun(seat, yes)) => {
            parts.live.answer_run(seat, yes, parts.model);
            if yes {
                parts.preflight.request_run_and_queue();
                // The run is taken up with the next frame.
                ctx.request_repaint();
            }
        }
        Some(Press::AskToRun) => parts.live.ask_to_run(),
        Some(Press::Get(document)) => parts.live.get(&document),
    }
}

/// What is wrong now, and what happens about it.
fn troubles(ui: &mut Ui, shown: &Shown, guest: Option<(&GuestShown, &str)>) {
    let mut say = |problem, text: &str| {
        problem_note(ui, problem, text);
        ui.add_space(8.0);
    };
    if !shown.connected {
        say(
            Problem::Warning,
            "The connection was lost. RSpice connects again by itself, and nothing you do \
             meanwhile is lost.",
        );
    } else if let Some((guest, host)) = guest
        && !guest.host_connected
    {
        say(
            Problem::Warning,
            &format!("{host} is not connected. Waiting for them to come back."),
        );
    }
    if let Some(notice) = &shown.notice {
        say(Problem::Failure, notice);
    }
    if let Some((guest, _)) = guest
        && let Some(problem) = &guest.problem
    {
        say(Problem::Failure, problem);
    }
}

/// People and requests that wait for the host's answer.
fn asks(ui: &mut Ui, shown: &Shown, facts: &Facts, press: &mut Option<Press>) {
    let waiting: Vec<_> = facts.people.iter().filter(|person| person.waits).collect();
    if waiting.is_empty() && shown.run_asks.is_empty() {
        return;
    }
    FormRows::in_ui(ui).section("Waiting for your answer");
    ui.add_space(4.0);
    for person in waiting {
        let says = format!("{} wants to join.", person.name);
        match answer_line(ui, &says, &[("Let in", true), ("Refuse", true)]) {
            Some(0) => *press = Some(Press::Ask(Ask::LetIn(person.account))),
            Some(_) => *press = Some(Press::Ask(Ask::Remove(person.account))),
            None => {}
        }
    }
    for seat in &shown.run_asks {
        let name = facts.name(seat.account).unwrap_or("Somebody");
        let says = format!("{name} asks you to run the simulation.");
        if let Some(at) = answer_line(ui, &says, &[("Run", true), ("Refuse", true)]) {
            *press = Some(Press::AnswerRun(*seat, at == 0));
        }
    }
    ui.add_space(PART_GAP);
}

fn code_line(ui: &mut Ui, code: &str, press: &mut Option<Press>) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add(
            egui::Label::new(
                egui::RichText::new(code)
                    .font(theme::mono(tokens::FS_3, FontWeight::Medium))
                    .color(t.color.text),
            )
            .selectable(true),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let new = Button::new("New code").show(ui);
            if new
                .on_hover_text("The old code stops working. The people in the session stay.")
                .clicked()
            {
                *press = Some(Press::Ask(Ask::NewCode));
            }
            if Button::new("Copy").show(ui).clicked() {
                *press = Some(Press::CopyCode(code.to_owned()));
            }
        });
    });
}

/// Who can join, what they may do and whether they may keep a copy. Whether
/// any of it was changed.
fn choices(rows: &mut FormRows<'_>, choices: &mut Choices, may: &str) -> bool {
    let mut joins = usize::from(choices.host_lets_in);
    let mut edits = usize::from(choices.guests_edit);
    let mut changed = rows.stacked_choice(
        "Who can join",
        &["Anyone with the code", "People I let in"],
        &mut joins,
    );
    changed |= rows.stacked_choice(may, &["Look", "Look and edit"], &mut edits);
    changed |= rows.checks(
        "Afterwards",
        &mut [("Guests may keep a copy", &mut choices.guests_keep_copy)],
    );
    choices.host_lets_in = joins == 1;
    choices.guests_edit = edits == 1;
    changed
}

/// The parts of a person's line that differ from window to window.
#[derive(Clone, Copy)]
enum May {
    /// What they may do.
    Say,
    /// What can be done about them, at the line's end.
    Act,
}

/// The width of the column that says what a person may do.
const MAY_WIDTH: f32 = 128.0;

fn person_line(ui: &mut Ui, name: &str, me: bool, looks: &str, mut part: impl FnMut(&mut Ui, May)) {
    let height = Tokens::get(ui.ctx()).metrics.ctl_h;
    let width = ui.available_width();
    let left = |ui: &mut Ui, width: f32, add: &mut dyn FnMut(&mut Ui)| {
        ui.allocate_ui_with_layout(
            vec2(width, height),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(width);
                add(ui);
            },
        );
    };
    ui.allocate_ui_with_layout(
        vec2(width, height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            left(ui, width * 0.32, &mut |ui| {
                if me {
                    line(ui, &format!("{name} (you)"), true);
                } else {
                    line(ui, name, true);
                }
            });
            left(ui, MAY_WIDTH, &mut |ui| part(ui, May::Say));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                part(ui, May::Act);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    line(ui, looks, false);
                });
            });
        },
    );
    ui.add_space(4.0);
}

/// What a person looks at now, or that they are not here.
fn looks_at(account: Uuid, me: bool, seen: &[Seen]) -> String {
    let mut here = me;
    let mut sheets: Vec<&str> = Vec::new();
    for app in seen.iter().filter(|app| app.seat.account == account) {
        here = true;
        if let Some(sheet) = app.shows.as_deref()
            && !sheets.contains(&sheet)
        {
            sheets.push(sheet);
        }
    }
    match (here, sheets.is_empty()) {
        (false, _) => "Not connected".to_owned(),
        (true, true) => String::new(),
        (true, false) => format!("Looks at {}", sheets.join(", ")),
    }
}

/// A sentence, and at the line's end what can be done about it.
fn answer_line(ui: &mut Ui, says: &str, buttons: &[(&str, bool)]) -> Option<usize> {
    let height = Tokens::get(ui.ctx()).metrics.ctl_h;
    let mut pressed = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let taken: f32 = (buttons.iter())
            .map(|(label, _)| Button::new(label).measured_width(ui) + 8.0)
            .sum();
        let text = vec2((ui.available_width() - taken).max(1.0), height);
        ui.allocate_ui_with_layout(text, Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(text.x);
            line(ui, says, true);
        });
        for (at, (label, enabled)) in buttons.iter().enumerate() {
            if Button::new(label).enabled(*enabled).show(ui).clicked() {
                pressed = Some(at);
            }
        }
    });
    ui.add_space(4.0);
    pressed
}

fn line(ui: &mut Ui, text: &str, strong: bool) {
    let t = Tokens::get(ui.ctx());
    let color = if strong {
        t.color.text
    } else {
        t.color.text_dim
    };
    let text = egui::RichText::new(text)
        .font(theme::sans(tokens::FS_1, FontWeight::Regular))
        .color(color);
    ui.add(egui::Label::new(text).truncate());
}

fn words(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new(text)
            .font(theme::sans(tokens::FS_1, FontWeight::Regular))
            .color(t.color.text),
    );
}

fn quiet(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new(text)
            .font(theme::sans(tokens::FS_1, FontWeight::Regular))
            .color(t.color.text_dim),
    );
}
