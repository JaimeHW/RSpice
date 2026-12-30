//! The live session's panel, under its button in the title bar: starting a
//! session or joining one, who is there and what they are at, and what the
//! host and a guest can do about it.
//!
//! The panel is not the session, and not a dialog: people work on while it is
//! open, and closing it leaves the session as it is.

use egui::{Align, Color32, Id, Layout, Rect, Response, Sense, Stroke, Ui, WidgetInfo, WidgetType};
use egui::{pos2, vec2};
use rspice_cloud_live::{RunState, Seat, Uuid};

use super::presence::{session_button, spaced, standing};
use crate::services::cloud_account::{
    CloudAccountService, CloudSessionPhase, LIVE_COLLABORATION_FEATURE,
};
use crate::services::live_sessions::{Ask, Choices, Facts, Phase, Side};
use crate::state::SimulationRunLifecycle;
use crate::time_compat::local_date_time;
use crate::ui::icons::Icon;
use crate::ui::panels::elide_text;
use crate::ui::people::{PersonColor, Standing, paint_initials};
use crate::ui::theme::{self, FontWeight, mix};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::notice::offer_link;
use crate::ui::widgets::{
    Button, IconButton, Problem, SegmentedWidth, busy_mark, menu_popup, menu_separator,
    menu_was_open, name_control, segmented, text_field,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::PlatformState;
use crate::workbench::app_state::run_preflight::PreflightDialogState;
use crate::workbench::framework::feature::HostsResult;
use crate::workbench::framework::requests::CloseForHostsProject;
use crate::workbench::live_session::{Live, Member, hosts_results};
use crate::workbench::state::WorkbenchSession;

const WIDTH: f32 = 348.0;
/// A window narrower than this gives the panel all of its width.
const NARROW: f32 = 700.0;
/// What the panel leaves clear of the window's edges.
const MARGIN: f32 = 8.0;
/// From the title bar to the panel.
const DROP: f32 = 3.0;
const INSET: f32 = 12.0;
const HEAD: f32 = 40.0;
const ROW: f32 = 42.0;
const AVATAR: f32 = 24.0;
const RUN_ROW: f32 = 32.0;
const CONTROL: f32 = 26.0;
const FOLLOW: f32 = 24.0;
const TOUCH_CONTROL: f32 = 40.0;
const MENU_ROW: f32 = 27.0;
const MENU_WIDTH: f32 = 132.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Page {
    #[default]
    People,
    /// Inviting others, and what they can do.
    Settings,
}

/// What the reader has open and filled in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LivePanelState {
    open: bool,
    page: Page,
    /// The code of the session to join.
    code: String,
    /// What a new session is started with.
    start_with: Choices,
    /// What the host chose during the session, until the server has it.
    chosen: Option<Choices>,
    /// The server was asked again what the plan of this person includes,
    /// since the panel opened.
    plan_asked: bool,
    /// The last press was in the panel or opened it.
    at_hand: bool,
}

impl LivePanelState {
    pub fn show(&mut self) {
        *self = Self {
            open: true,
            at_hand: true,
            start_with: self.start_with,
            ..Self::default()
        };
    }

    fn close(&mut self) {
        self.open = false;
        self.code.clear();
    }

    /// Whether Escape closes the panel. Somebody who has gone back to their
    /// work first lets go of what they hold there, which `holds` says.
    pub const fn takes_escape(&self, holds: bool) -> bool {
        self.open && (self.at_hand || !holds)
    }
}

/// What the panel reads and writes.
pub(in crate::workbench) struct LivePanelParts<'a> {
    pub panel: &'a mut LivePanelState,
    pub account: &'a mut CloudAccountService,
    pub live: &'a mut Live,
    pub model: &'a Model,
    pub platform: &'a PlatformState,
    pub preflight: &'a mut PreflightDialogState,
    pub workbench: &'a mut WorkbenchSession,
}

/// The session as the panel draws it. The session itself goes on beside it.
struct Shown {
    phase: Phase,
    connected: bool,
    facts: Option<Facts>,
    notice: Option<String>,
    /// Who asks the host to run the simulation.
    run_asks: Vec<Seat>,
    run: Option<RunState>,
    guest: Option<GuestShown>,
}

/// What only a guest's panel draws.
struct GuestShown {
    host_connected: bool,
    opens: bool,
    open: bool,
    asked_to_run: bool,
    problem: Option<String>,
    /// The newest result that is not here.
    result: Option<HostsResult>,
    /// What the newest result is called.
    newest: Option<String>,
    /// What the run is called that [`Shown::run`] is about.
    run: Option<String>,
    /// The Console line that says why that run did not finish.
    why: Option<u64>,
}

/// What a press in the panel asks for, done once it is drawn.
enum Press {
    Copy(String),
    Ask(Ask),
    AnswerRun(Seat, bool),
    AskToRun,
    /// Show the Console line that says why the run did not finish.
    Why(u64),
    /// Show what somebody looks at from now on, or no longer.
    Follow(Option<Uuid>),
    Get(String),
    Turn(Page),
    Join,
    Start,
    Finish,
    OpenProject,
    SignIn,
    OpenSignInPage,
    Close,
}

fn shown(live: &Live) -> Option<Shown> {
    let session = live.session()?;
    let state = session.state();
    let guest = live.guests().map(|project| {
        let mut titles: Vec<&str> = Vec::new();
        let mut host_connected = false;
        if let Some(Side::Guest(guest)) = &state.side {
            host_connected = guest.host_connected();
            titles = (guest.documents())
                .filter(|entry| entry.kind == rspice_cloud_live::DocumentKind::Result)
                .map(|entry| entry.title.as_str())
                .collect();
        }
        titles.sort_by_key(|title| number(title));
        let mut results = hosts_results(&state);
        results.sort_by_key(|result| number(&result.title));
        GuestShown {
            host_connected,
            opens: project.opens(),
            open: project.is_open(),
            asked_to_run: project.asked_to_run,
            problem: project.problem.clone(),
            result: results.pop(),
            newest: titles.pop().map(|title| format!("Run {}", number(title))),
            run: project.run_name.clone(),
            why: project.run_line,
        }
    });
    Some(Shown {
        phase: state.phase.clone(),
        connected: state.side.as_ref().is_some_and(Side::connected),
        facts: state.facts.clone(),
        notice: state.notice.clone(),
        run_asks: match &state.side {
            Some(Side::Host(host)) => host.run_asks().to_vec(),
            _ => Vec::new(),
        },
        run: live.run().cloned(),
        guest,
    })
}

/// The number in "Run 41".
fn number(title: &str) -> u64 {
    let number = title.strip_prefix("Run ").unwrap_or_default();
    let digits = number.split(' ').next().unwrap_or_default();
    digits.parse().unwrap_or_default()
}

/// Draw the session's button, and under it the panel while it is open.
pub(in crate::workbench) fn show(ui: &mut Ui, parts: &mut LivePanelParts<'_>, large_target: bool) {
    // The panel keeps its place whether or not the button is there.
    let right = ui.available_rect_before_wrap().right();
    let top = ui.max_rect().bottom() + DROP;
    let button = session_button(ui, parts.live, parts.panel.open, large_target);
    if button.as_ref().is_some_and(Response::clicked) {
        if parts.panel.open {
            close(parts.panel, parts.live);
        } else {
            parts.panel.show();
        }
    }
    if parts.panel.open {
        panel(ui.ctx(), parts, pos2(right, top));
    }
}

fn panel_id() -> Id {
    Id::new("live-session.panel")
}

/// Where the panel is while it is open.
pub(super) fn place(ctx: &egui::Context) -> Option<Rect> {
    let layer = egui::LayerId::new(egui::Order::Middle, panel_id());
    ctx.memory(|memory| {
        let shown = memory.areas().is_visible(&layer);
        memory.area_rect(panel_id()).filter(|_| shown)
    })
}

fn panel(ctx: &egui::Context, parts: &mut LivePanelParts<'_>, corner: egui::Pos2) {
    let window = ctx.content_rect();
    let narrow = window.width() < NARROW;
    let (width, left) = if narrow {
        (window.width() - 2.0 * MARGIN, window.left() + MARGIN)
    } else {
        (WIDTH, (corner.x - WIDTH).max(window.left() + MARGIN))
    };
    let t = Tokens::get(ctx);
    let area = egui::Area::new(panel_id())
        .order(egui::Order::Middle)
        .sense(Sense::click())
        .fixed_pos(pos2(left, corner.y));
    ctx.move_to_top(area.layer());
    let room = window.bottom() - MARGIN - corner.y;
    let drawn = area.show(ctx, |ui| {
        // The panel grows with what it holds, not with what it held.
        ui.set_max_height(room);
        egui::Frame::NONE
            .fill(t.color.bg_panel)
            .stroke(Stroke::new(1.0, t.color.border_strong))
            .corner_radius(t.radius_lg)
            .shadow(t.shadow())
            .show(ui, |ui| {
                ui.set_width(width - 2.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.spacing_mut().interact_size.y = if narrow { TOUCH_CONTROL } else { CONTROL };
                contents(ui, parts, room)
            })
            .inner
    });
    let (pressed, on) =
        ctx.input(|input| (input.pointer.any_pressed(), input.pointer.interact_pos()));
    if pressed && let Some(on) = on {
        let over = ctx.layer_id_at(on);
        parts.panel.at_hand = over == Some(drawn.response.layer_id) || menu_was_open(ctx);
    }
    if let Some(press) = drawn.inner {
        act(parts, ctx, press);
    }
}

/// Close the panel. The session goes on; the end of the last one has been
/// read.
pub(in crate::workbench) fn close(panel: &mut LivePanelState, live: &mut Live) {
    panel.close();
    live.forget_ended();
}

fn act(parts: &mut LivePanelParts<'_>, ctx: &egui::Context, press: Press) {
    match press {
        Press::Copy(code) => ctx.copy_text(code),
        Press::Ask(ask) => {
            if let Ask::Choose(choices) = &ask {
                parts.panel.chosen = Some(*choices);
            }
            parts.live.ask(ask);
        }
        Press::AnswerRun(seat, yes) => {
            parts.live.answer_run(seat, yes, parts.model);
            if yes {
                parts.preflight.request_run_and_queue();
            }
        }
        Press::AskToRun => parts.live.ask_to_run(),
        Press::Why(line) => parts.workbench.show_log_line(&parts.model.log_buffer, line),
        Press::Follow(Some(account)) => parts.live.follow(account),
        Press::Follow(None) => parts.live.stop_following(),
        Press::Get(document) => parts.live.get(&document),
        Press::Turn(page) => parts.panel.page = page,
        Press::Join => {
            let code = parts.panel.code.trim().to_owned();
            parts.live.join(parts.account, code);
        }
        Press::Start => {
            (parts.live).start(parts.account, parts.panel.start_with, parts.model);
            parts.panel.code.clear();
        }
        Press::Finish => parts.live.finish(),
        // What this person has open goes first, with the questions that
        // closing it always asks.
        Press::OpenProject => parts.workbench.outbox.push(CloseForHostsProject),
        Press::SignIn => parts.account.sign_in(),
        Press::OpenSignInPage => parts.account.reopen_sign_in_page(),
        Press::Close => close(parts.panel, parts.live),
    }
    // What was asked for is taken up with the next frame.
    ctx.request_repaint();
}

/// The head, what scrolls when the window is short, and the foot.
fn contents(ui: &mut Ui, parts: &mut LivePanelParts<'_>, room: f32) -> Option<Press> {
    let mut press = None;
    let shown = shown(parts.live);
    if shown
        .as_ref()
        .is_none_or(|shown| shown.phase != Phase::Open)
    {
        parts.panel.page = Page::People;
    }
    let settings = parts.panel.page == Page::Settings;
    let foot_height = control(ui) + 2.0 * 10.0;
    let body = |ui: &mut Ui, foot: f32, add: &mut dyn FnMut(&mut Ui)| {
        egui::ScrollArea::vertical()
            .id_salt("live-session.panel.body")
            .max_height((room - HEAD - foot - 2.0).max(ROW))
            .min_scrolled_height(ROW)
            .auto_shrink([false, true])
            .show(ui, |ui| add(ui));
    };
    match &shown {
        Some(shown) if settings && let Some(facts) = &shown.facts => {
            settings_head(ui, &mut press);
            body(ui, 0.0, &mut |ui| {
                settings_page(ui, parts.panel, facts, shown, &mut press);
            });
        }
        Some(shown)
            if shown.phase == Phase::Open
                && let Some(facts) = &shown.facts =>
        {
            let people = parts.live.people();
            head(ui, &mut press, |ui, press| {
                session_facts(ui, facts, people, press)
            });
            // The run stays in sight however many people there are.
            body(ui, RUN_ROW + foot_height, &mut |ui| {
                session(ui, parts.live, shown, facts, &mut press);
            });
            let top = ui.cursor().top();
            let edge = Stroke::new(1.0, Tokens::get(ui.ctx()).color.border);
            ui.painter().hline(ui.max_rect().x_range(), top - 0.5, edge);
            run_line(ui, parts.model, shown, facts, &mut press);
            session_foot(ui, shown, &mut press);
        }
        Some(shown) => {
            head(ui, &mut press, |_, _| {});
            body(ui, foot_height, &mut |ui| waits(ui, shown));
            foot(
                ui,
                |_| {},
                |ui| {
                    if Button::new("Cancel").show(ui).clicked() {
                        press = Some(Press::Finish);
                    }
                },
            );
        }
        None => {
            head(ui, &mut press, |_, _| {});
            body(ui, 0.0, &mut |ui| before(ui, parts, &mut press));
        }
    }
    press
}

/// How tall a button is here.
fn control(ui: &Ui) -> f32 {
    ui.spacing().interact_size.y
}

// The parts of the panel.

/// A line across the panel, `height` tall with the rule under it, on `ground`.
fn line<R>(
    ui: &mut Ui,
    height: f32,
    ground: Option<Color32>,
    rule: bool,
    add: impl FnOnce(&mut Ui, Rect) -> R,
) -> R {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    if let Some(ground) = ground {
        ui.painter().rect_filled(rect, 0.0, ground);
    }
    if rule {
        let color = Tokens::get(ui.ctx()).color.border;
        ui.painter()
            .hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, color));
    }
    let inner = rect.shrink2(vec2(INSET, 0.0));
    from_right(ui, inner, |ui| add(ui, inner))
}

/// Fill `rect` from its right end.
fn from_right<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut inside = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    add(&mut inside)
}

/// A row of buttons that ends at the right edge.
fn buttons<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let size = vec2(ui.available_width(), control(ui));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    from_right(ui, rect, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        add(ui)
    })
}

fn head(ui: &mut Ui, press: &mut Option<Press>, right: impl FnOnce(&mut Ui, &mut Option<Press>)) {
    let t = Tokens::get(ui.ctx());
    line(ui, HEAD, None, true, |ui, _| {
        close_button(ui, press);
        right(ui, press);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let title = egui::RichText::new("Live session")
                .font(theme::sans(tokens::FS_2, FontWeight::SemiBold))
                .color(t.color.text);
            ui.add(egui::Label::new(title).selectable(false).truncate());
        });
    });
}

fn close_button(ui: &mut Ui, press: &mut Option<Press>) {
    let close = IconButton::new(Icon::Close).side(24.0).tooltip("Close");
    // The cross itself ends where the rows under it end.
    ui.add_space(-7.0);
    if close.show(ui).clicked() {
        *press = Some(Press::Close);
    }
    ui.add_space(4.0);
}

fn settings_head(ui: &mut Ui, press: &mut Option<Press>) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = line(ui, HEAD, None, true, |ui, inner| {
        close_button(ui, press);
        let rect = Rect::from_min_max(
            pos2(inner.left() - INSET, inner.top()),
            pos2(ui.cursor().right(), inner.bottom()),
        );
        (
            rect,
            ui.interact(rect, ui.id().with("back"), Sense::click()),
        )
    });
    response.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Button,
            true,
            "Back to the people in the session",
        )
    });
    let ink = if response.hovered() {
        t.color.text
    } else {
        t.color.text_dim
    };
    let mark = Rect::from_center_size(
        pos2(rect.left() + INSET + 5.0, rect.center().y),
        vec2(13.0, 13.0),
    );
    Icon::ChevronLeft.paint(ui.painter(), mark, ink);
    ui.painter().text(
        pos2(rect.left() + INSET + 22.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "Invite and settings",
        theme::sans(tokens::FS_2, FontWeight::SemiBold),
        t.color.text,
    );
    theme::paint_focus_ring(ui, &response, rect.shrink(2.0));
    if response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        *press = Some(Press::Turn(Page::People));
    }
}

/// The code, how to copy it, and how many people are here.
fn session_facts(ui: &mut Ui, facts: &Facts, people: &[Member], press: &mut Option<Press>) {
    let t = Tokens::get(ui.ctx());
    let mono = |text: &str, color| {
        egui::Label::new(
            egui::RichText::new(text)
                .font(theme::mono(tokens::FS_1, FontWeight::Medium))
                .color(color),
        )
    };
    let here = people.iter().filter(|person| person.here).count();
    let code = facts.code.as_ref();
    if here > 0 {
        let dot = if code.is_some() { "\u{b7} " } else { "" };
        ui.add(mono(&format!("{dot}{here} here"), t.color.text_dim).selectable(false));
    }
    if let Some(code) = code {
        ui.add_space(5.0);
        let copy = IconButton::new(Icon::Copy)
            .side(22.0)
            .tooltip("Copy the code");
        if copy.show(ui).clicked() {
            *press = Some(Press::Copy(code.clone()));
        }
        ui.add_space(2.0);
        ui.add(mono(code, t.color.text).selectable(true));
    }
}

fn foot(ui: &mut Ui, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    let height = control(ui) + 2.0 * 10.0;
    line(ui, height, None, false, |ui, _| {
        ui.spacing_mut().item_spacing.x = 8.0;
        right(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), left);
    });
}

/// Something the reader should know of now, across the panel.
fn notice(ui: &mut Ui, problem: Problem, words: &str) {
    const MARK: f32 = 14.0;
    let c = Tokens::get(ui.ctx()).color;
    let tone = problem.color(&c);
    let ink = mix(tone, c.text, 0.35);
    let width = ui.available_width() - 2.0 * INSET - MARK - 8.0;
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let galley = ui.painter().layout(words.to_owned(), font, ink, width);
    let size = vec2(
        ui.available_width(),
        galley.size().y.max(MARK) + 2.0 * 10.0 + 1.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, words));
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, mix(c.bg_inset, tone, 0.14));
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, c.border),
    );
    let text = pos2(
        rect.left() + INSET + MARK + 8.0,
        rect.center().y - galley.size().y * 0.5,
    );
    let mark = Rect::from_center_size(
        pos2(rect.left() + INSET + MARK * 0.5, rect.center().y - 0.5),
        vec2(MARK, MARK),
    );
    crate::ui::widgets::paint_problem_mark(painter, mark, problem);
    painter.galley(text, galley, ink);
}

/// A paragraph inside the panel.
fn words(ui: &mut Ui, text: &str, color: Color32) {
    let text = egui::RichText::new(text)
        .font(theme::sans(tokens::FS_1, FontWeight::Regular))
        .color(color);
    ui.add(egui::Label::new(text).wrap());
}

/// What stands inside the panel's inset, one under the other.
fn inset<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(INSET as i8, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 14.0;
            add(ui)
        })
        .inner
}

/// A row with a person's initials, their name and a line under it. What can
/// be done about them stands at its end.
fn person(
    ui: &mut Ui,
    (initials, look): (&str, Standing),
    name: &str,
    under: &str,
    controls: impl FnOnce(&mut Ui),
) {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let asks = look == Standing::Waits;
    let away = matches!(look, Standing::Away | Standing::HostAway);
    let height = ROW.max(control(ui) + 6.0);
    let ground = asks.then(|| mix(c.bg_inset, c.accent, 0.115));
    line(ui, height, ground, true, |ui, inner| {
        ui.spacing_mut().item_spacing.x = 10.0;
        controls(ui);
        let room = Rect::from_min_max(inner.min, pos2(ui.cursor().right(), inner.bottom()));
        let response = ui.interact(room, ui.id().with("person"), Sense::hover());
        response.widget_info(|| {
            WidgetInfo::labeled(WidgetType::Label, true, format!("{name}, {under}"))
        });
        let center = pos2(room.left() + AVATAR * 0.5, room.center().y);
        paint_initials(ui, center, AVATAR, initials, look);
        let left = room.left() + AVATAR + 10.0;
        let sans = theme::sans(tokens::FS_2, FontWeight::Medium);
        let mono = theme::mono(tokens::FS_0, FontWeight::Regular);
        let middle = room.center().y;
        let shown_name = elide_text(ui, name, &sans, room.right() - left);
        let shown_under = elide_text(ui, under, &mono, room.right() - left);
        let cut = shown_under != under || shown_name != name;
        let name_ink = if away { c.text_dim } else { c.text };
        let under_ink = if asks {
            mix(c.text_dim, c.accent, 0.5)
        } else {
            c.text_dim
        };
        let align = egui::Align2::LEFT_CENTER;
        ui.painter()
            .text(pos2(left, middle - 7.5), align, shown_name, sans, name_ink);
        ui.painter().text(
            pos2(left, middle + 8.0),
            align,
            shown_under,
            mono,
            under_ink,
        );
        if cut {
            response.on_hover_text(format!("{name}\n{under}"));
        }
    });
}

/// What somebody may do, in capitals. The host presses it to change that.
fn capability(ui: &mut Ui, says: &str, opens: bool) -> Response {
    const CHEVRON: f32 = 10.0;
    let c = Tokens::get(ui.ctx()).color;
    let sense = if opens {
        Sense::click()
    } else {
        Sense::hover()
    };
    let galley = ui
        .painter()
        .layout_job(spaced(says, 10.5, 0.8, Color32::PLACEHOLDER));
    let (before, after) = if opens {
        (6.0, 6.0 + 4.0 + CHEVRON)
    } else {
        (0.0, 0.0)
    };
    let size = vec2(before + galley.size().x + after, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let kind = if opens {
        WidgetType::Button
    } else {
        WidgetType::Label
    };
    response.widget_info(|| WidgetInfo::labeled(kind, true, says));
    let open =
        opens && egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    let lit = open || opens && response.hovered();
    if lit {
        ui.painter().rect_filled(rect, 3.0, c.bg_active);
    }
    let ink = if lit { c.text } else { c.text_dim };
    let text = pos2(
        rect.left() + before,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(text, galley, ink);
    if opens {
        let mark = Rect::from_center_size(
            pos2(rect.right() - 6.0 - CHEVRON * 0.5, rect.center().y),
            vec2(CHEVRON, CHEVRON),
        );
        Icon::ChevronDown.paint(ui.painter(), mark, ink);
        theme::paint_focus_ring_outset(ui, &response, rect);
        return response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    response
}

/// A row of one person's menu, ticked while it is what holds.
fn menu_row(ui: &mut Ui, label: &str, ticked: Option<bool>) -> bool {
    let c = Tokens::get(ui.ctx()).color;
    let height = MENU_ROW.max(control(ui));
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    response.widget_info(|| match ticked {
        Some(on) => WidgetInfo::selected(WidgetType::RadioButton, true, on, label),
        None => WidgetInfo::labeled(WidgetType::Button, true, label),
    });
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 3.0, c.bg_hover);
    }
    ui.painter().text(
        pos2(rect.left() + 9.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::sans(tokens::FS_1, FontWeight::Regular),
        c.text,
    );
    if ticked == Some(true) {
        let mark =
            Rect::from_center_size(pos2(rect.right() - 13.0, rect.center().y), vec2(13.0, 13.0));
        Icon::Check.paint(ui.painter(), mark, c.accent);
    }
    let pressed = response.clicked();
    if pressed {
        ui.close();
    }
    pressed
}

// The states of the panel.

/// The session is being opened, or the host has to let this person in.
fn waits(ui: &mut Ui, shown: &Shown) {
    let says = match (&shown.phase, &shown.guest) {
        (Phase::Opening, None) => "Starting the session\u{2026}".to_owned(),
        (Phase::Opening, Some(_)) => "Joining the session\u{2026}".to_owned(),
        _ => {
            let host = shown.facts.as_ref().map_or("The host", Facts::host);
            format!("{host} has to let you in.")
        }
    };
    inset(ui, |ui| busy(ui, &says));
}

/// Without a session: what is missing for one, or the code and the start.
fn before(ui: &mut Ui, parts: &mut LivePanelParts<'_>, press: &mut Option<Press>) {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let account = parts.account.snapshot().clone();
    if !account.signed_in() {
        return sign_in(ui, &account.phase, press);
    }
    // Without an answer about the account, its plan is not known either.
    let offline = account.phase == CloudSessionPhase::Offline || account.principal.is_none();
    if account.principal.is_some() && !account.cloud_feature_enabled(LIVE_COLLABORATION_FEATURE) {
        // The plan may have changed since the account was last read.
        if !std::mem::replace(&mut parts.panel.plan_asked, true) {
            parts.account.refresh();
        }
        inset(ui, |ui| {
            words(ui, "Your plan does not include live sessions.", c.text);
            ui.add_space(-8.0);
            words(
                ui,
                "Everybody in a session needs a plan that does. You can still send somebody your \
                 project file.",
                c.text_dim,
            );
        });
        return;
    }
    if offline {
        notice(
            ui,
            Problem::Warning,
            "The server cannot be reached. Trying again\u{2026}",
        );
    } else if let Some(ended) = parts.live.ended() {
        notice(ui, Problem::Warning, ended);
    }
    inset(ui, |ui| {
        code_row(ui, &mut parts.panel.code, !offline, press)
    });
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top() - 0.5,
        Stroke::new(1.0, c.border),
    );
    let project = (parts.platform.project_lifecycle.is_open())
        .then(|| parts.model.workspace.content.project.name());
    inset(ui, |ui| {
        let title = project.map_or_else(
            || "Share a project".to_owned(),
            |name| format!("Share {name}"),
        );
        let title = egui::RichText::new(title)
            .font(theme::sans(tokens::FS_2, FontWeight::SemiBold))
            .color(c.text);
        ui.add(egui::Label::new(title).selectable(false).truncate());
        if project.is_none() {
            ui.add_space(-6.0);
            words(
                ui,
                "Open the project that you want to share first.",
                c.text_dim,
            );
            return;
        }
        choices(ui, &mut parts.panel.start_with);
        buttons(ui, |ui| {
            let start = Button::new("Start session").accent().enabled(!offline);
            if start.show(ui).clicked() {
                *press = Some(Press::Start);
            }
        });
    });
}

/// The field for the code, and the button that joins with it.
fn code_row(ui: &mut Ui, code: &mut String, enabled: bool, press: &mut Option<Press>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let join = |code: &str| Button::new("Join").enabled(enabled && !code.trim().is_empty());
        let width = (ui.available_width() - join(code).measured_width(ui) - 8.0).max(1.0);
        let field = text_field(
            ui,
            egui::TextEdit::singleline(code)
                .id(Id::new("live-session.code"))
                .font(theme::field_mono())
                .hint_text("Code")
                .margin(egui::Margin::symmetric(8, 4)),
            width,
        )
        .on_hover_text("The person who shares the project has the code.");
        name_control(ui, &field, "Code");
        let entered = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let pressed = join(code).show(ui).clicked();
        if pressed || entered && enabled && !code.trim().is_empty() {
            *press = Some(Press::Join);
        }
    });
}

fn sign_in(ui: &mut Ui, phase: &CloudSessionPhase, press: &mut Option<Press>) {
    let c = Tokens::get(ui.ctx()).color;
    let button = |ui: &mut Ui, button: Button<'_>| buttons(ui, |ui| button.show(ui).clicked());
    match phase {
        CloudSessionPhase::SignedOut { last_error } => {
            if let Some(problem) = last_error {
                notice(ui, Problem::Failure, problem);
            }
            inset(ui, |ui| {
                words(
                    ui,
                    "Sign in to share a project live, or to join somebody.",
                    c.text,
                );
                if button(ui, Button::new("Sign in\u{2026}").accent()) {
                    *press = Some(Press::SignIn);
                }
            });
        }
        CloudSessionPhase::WaitingForBrowser => inset(ui, |ui| {
            busy(ui, "Finish signing in, in your browser.");
            if button(ui, Button::new("Open the page again")) {
                *press = Some(Press::OpenSignInPage);
            }
        }),
        _ => inset(ui, |ui| busy(ui, "Signing in\u{2026}")),
    }
}

/// Something that is under way.
fn busy(ui: &mut Ui, says: &str) {
    let ink = Tokens::get(ui.ctx()).color.text;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        busy_mark(ui, 14.0);
        words(ui, says, ink);
    });
}

/// What is wrong now, who waits for an answer, who is there, and the run.
fn session(ui: &mut Ui, live: &Live, shown: &Shown, facts: &Facts, press: &mut Option<Press>) {
    let people = live.people();
    let hosting = shown.guest.is_none();
    if !shown.connected {
        notice(
            ui,
            Problem::Warning,
            "Connection lost. Connecting again\u{2026}",
        );
    } else if shown
        .guest
        .as_ref()
        .is_some_and(|guest| !guest.host_connected)
    {
        let host = facts.host();
        notice(
            ui,
            Problem::Warning,
            &format!("{host} is not connected. Waiting for them to come back."),
        );
    }
    let problem = shown
        .guest
        .as_ref()
        .and_then(|guest| guest.problem.as_ref());
    for problem in shown.notice.iter().chain(problem) {
        notice(ui, Problem::Failure, problem);
    }
    if hosting {
        for who in people.iter().filter(|person| person.waits) {
            let look = (who.initials.as_str(), Standing::Waits);
            person(ui, look, &who.name, "wants to join", |ui| {
                match answers(ui, "Let in", "Refuse") {
                    Some(true) => *press = Some(Press::Ask(Ask::LetIn(who.account))),
                    Some(false) => *press = Some(Press::Ask(Ask::Remove(who.account))),
                    None => {}
                }
            });
        }
        for seat in &shown.run_asks {
            let who = people.iter().find(|person| person.account == seat.account);
            let (initials, name) = who.map_or(("", "Somebody"), |who| {
                (who.initials.as_str(), who.name.as_str())
            });
            person(
                ui,
                (initials, Standing::Waits),
                name,
                "asks for a run",
                |ui| {
                    if let Some(yes) = answers(ui, "Run", "No") {
                        *press = Some(Press::AnswerRun(*seat, yes));
                    }
                },
            );
        }
    }
    let open = shown.guest.as_ref().is_none_or(|guest| guest.open);
    let followed = live.followed().map(|(member, _)| member.account);
    for (at, who) in people.iter().filter(|person| !person.waits).enumerate() {
        let can = Can {
            manage: hosting && !who.host,
            follow: (open && who.here && !who.me).then_some(followed == Some(who.account)),
        };
        ui.push_id(at, |ui| member(ui, who, shown.connected, &can, press));
    }
}

fn answers(ui: &mut Ui, yes: &str, no: &str) -> Option<bool> {
    let refused = Button::new(no).show(ui).clicked();
    let agreed = Button::new(yes).show(ui).clicked();
    (refused || agreed).then_some(agreed)
}

/// What the person here can do about somebody in the session.
struct Can {
    /// Change what they may do, or remove them.
    manage: bool,
    /// Follow them, and whether this window does already.
    follow: Option<bool>,
}

/// The button that follows somebody. While it does, it is in their colour.
fn follow_button(ui: &mut Ui, color: PersonColor, on: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let font = theme::sans(tokens::FS_1, FontWeight::Medium);
    let painter = ui.painter();
    let galley = painter.layout_no_wrap("Follow".to_owned(), font, Color32::PLACEHOLDER);
    let size = vec2(
        galley.size().x + 2.0 * 9.0,
        FOLLOW.max(control(ui) - CONTROL + FOLLOW),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, on, "Follow"));
    let (fill, edge, ink) = if on {
        (color.fill(), Stroke::NONE, color.ink())
    } else {
        let fill = if response.hovered() {
            c.bg_hover
        } else {
            c.bg_elevated
        };
        (fill, Stroke::new(1.0, c.border), c.info)
    };
    ui.painter()
        .rect(rect, t.radius, fill, edge, egui::StrokeKind::Inside);
    let text = egui::Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size());
    ui.painter().galley(text.min, galley, ink);
    theme::paint_focus_ring_outset(ui, &response, rect);
    let hint = if on {
        "Stop following"
    } else {
        "Show here what they look at"
    };
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
        .clicked()
}

/// Somebody in the session. The host can change what they may do.
fn member(ui: &mut Ui, who: &Member, connected: bool, can: &Can, press: &mut Option<Press>) {
    let look = standing(who, who.here);
    let under = match &who.at {
        _ if connected && !who.here => "not connected",
        Some(at) => at.as_str(),
        None => "has not opened the project",
    };
    person(ui, (&who.initials, look), &who.name, under, |ui| {
        let may = match (who.host, who.may_edit, who.me) {
            (true, _, true) => "HOST \u{b7} YOU",
            (true, _, false) => "HOST",
            (false, true, true) => "EDIT \u{b7} YOU",
            (false, true, false) => "EDIT",
            (false, false, true) => "VIEW \u{b7} YOU",
            (false, false, false) => "VIEW",
        };
        if let Some(on) = can.follow {
            if follow_button(ui, who.color, on) {
                *press = Some(Press::Follow((!on).then_some(who.account)));
            }
        }
        if can.manage {
            ui.add_space(-6.0);
        }
        let label = capability(ui, may, can.manage);
        if !can.manage {
            return;
        }
        menu_popup(&label).width(MENU_WIDTH).show(|ui| {
            ui.set_width(MENU_WIDTH);
            for (label, edits) in [("View", false), ("Edit", true)] {
                if menu_row(ui, label, Some(who.may_edit == edits)) && who.may_edit != edits {
                    *press = Some(Press::Ask(Ask::MayEdit(who.account, edits)));
                }
            }
            menu_separator(ui);
            if menu_row(ui, "Remove", None) {
                *press = Some(Press::Ask(Ask::Remove(who.account)));
            }
        });
    });
}

/// How the run stands, in a few words, and how far it is.
fn run_words(model: &Model, shown: &Shown) -> (String, Option<f32>) {
    let guest = shown.guest.as_ref();
    if guest.is_some_and(|guest| guest.asked_to_run) {
        return ("You asked for a run".to_owned(), None);
    }
    let newest = model.simulation.retained.runs.first();
    let name = match guest {
        // A run that failed may have left no result to be named after.
        Some(guest) => (guest.run.clone()).or_else(|| {
            let finished = matches!(shown.run, None | Some(RunState::Finished));
            guest.newest.clone().filter(|_| finished)
        }),
        None => newest.map(|run| format!("Run {}", run.id)),
    };
    let ended = |how: &str| match &name {
        Some(name) => format!("{name} \u{b7} {how}"),
        None => format!("The run {how}"),
    };
    let says = match &shown.run {
        Some(RunState::Checking) => "Checking before the run".to_owned(),
        Some(RunState::Held) if guest.is_none() => "The run waits for your answer".to_owned(),
        Some(RunState::Held) => "The run waits for the host".to_owned(),
        Some(RunState::NotStarted { .. }) => "The run did not start".to_owned(),
        Some(RunState::Running { fraction, doing }) => {
            // "Run 42 · Transient t = 5.2 ns of 10 ns · 52%" is too long here.
            let mut parts = doing.split(" \u{b7} ");
            let stage = |part: &str| {
                let part = part.split(" t = ").next().unwrap_or(part).to_owned();
                match part.strip_prefix("Transient") {
                    Some(rest) => format!("transient{rest}"),
                    None => part,
                }
            };
            let run = parts.next().unwrap_or_default();
            let stage = parts.next().map(stage);
            let percent = format!("{:.0} %", fraction * 100.0);
            let says: Vec<_> = [run]
                .into_iter()
                .chain(stage.as_deref())
                .chain([percent.as_str()])
                .filter(|part| !part.is_empty())
                .collect();
            return (says.join(" \u{b7} "), Some(*fraction as f32));
        }
        Some(RunState::Finished) => ended("finished"),
        Some(RunState::Stopped) => ended("stopped"),
        Some(RunState::Failed { .. }) => ended("failed"),
        None => match (guest, newest) {
            (None, Some(run)) if run.lifecycle == SimulationRunLifecycle::Completed => {
                ended("finished")
            }
            (Some(_), _) if name.is_some() => ended("finished"),
            _ => "No run yet".to_owned(),
        },
    };
    (says, None)
}

/// The Console line that says why the last run did not finish.
fn why_it_did_not_finish(model: &Model, shown: &Shown) -> Option<u64> {
    let line = match (&shown.run, &shown.guest) {
        (Some(RunState::Failed { .. } | RunState::NotStarted { .. }), Some(guest)) => {
            guest.why.filter(|_| !guest.asked_to_run)
        }
        (Some(RunState::Failed { .. }), None) => (model.simulation.retained.runs.first())
            .and_then(|run| model.log_buffer.end_of_run(run.id)),
        _ => None,
    };
    line.filter(|line| model.log_buffer.entry(*line).is_some())
}

/// The run: how it stands, and a result that is too large to come by itself.
/// Beside it, where there is room, since when the session lasts.
fn run_line(ui: &mut Ui, model: &Model, shown: &Shown, facts: &Facts, press: &mut Option<Press>) {
    let c = Tokens::get(ui.ctx()).color;
    let (mut says, mut done) = run_words(model, shown);
    let result = shown.guest.as_ref().and_then(|guest| guest.result.as_ref());
    if let Some(HostsResult {
        title,
        arrives: Some((here, all)),
        ..
    }) = result
        && done.is_none()
    {
        let part = *here as f64 / (*all).max(1) as f64;
        says = format!("{title} \u{b7} arriving \u{b7} {:.0} %", part * 100.0);
        done = Some(part as f32);
    }
    let why = why_it_did_not_finish(model, shown).filter(|_| done.is_none());
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    line(ui, RUN_ROW, None, true, |ui, inner| {
        if let Some(HostsResult {
            document,
            size,
            arrives: None,
            ..
        }) = result
        {
            let size = rspice_simulation_contract::run_set::format_bytes(*size);
            ui.spacing_mut().interact_size.y = 22.0;
            if Button::new(&format!("Get it ({size})")).show(ui).clicked() {
                *press = Some(Press::Get(document.clone()));
            }
        } else if let Some(since) = facts.since.and_then(local_date_time) {
            let since = format!("live since {:02}:{:02}", since.hour(), since.minute());
            let width = |text: &str| {
                let text = (ui.painter()).layout_no_wrap(text.to_owned(), font.clone(), c.text_dim);
                text.size().x
            };
            if width(&says) + 10.0 + width(&since) <= inner.width() {
                let text = egui::RichText::new(since)
                    .font(font.clone())
                    .color(c.text_dim);
                ui.add(egui::Label::new(text).selectable(false));
            }
        }
        let room = Rect::from_min_max(inner.min, pos2(ui.cursor().right() - 10.0, inner.bottom()));
        if let Some(why) = why {
            let layout = Layout::left_to_right(Align::Center);
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(layout));
            let link = offer_link(&mut ui, &says, "Show in Console", false);
            if link.on_hover_text("Show in Console").clicked() {
                *press = Some(Press::Why(why));
            }
            return;
        }
        let response = ui.interact(room, ui.id().with("run"), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, &says));
        let text = elide_text(ui, &says, &font, room.width());
        let cut = text != says;
        let align = egui::Align2::LEFT_CENTER;
        ui.painter().text(
            pos2(room.left(), room.center().y),
            align,
            text,
            font,
            c.text_dim,
        );
        if cut {
            response.on_hover_text(&says);
        }
        if let Some(done) = done {
            let whole = inner.expand2(vec2(INSET, 0.0));
            let mut bar = whole.with_min_y(whole.bottom() - 2.0);
            bar.set_width(whole.width() * done.clamp(0.0, 1.0));
            ui.painter()
                .with_clip_rect(whole)
                .rect_filled(bar, 0.0, c.accent);
        }
    });
}

fn session_foot(ui: &mut Ui, shown: &Shown, press: &mut Option<Press>) {
    let guest = shown.guest.as_ref();
    let mut left = None;
    let mut right = None;
    foot(
        ui,
        |ui| match guest {
            None => {
                if Button::new("Invite and settings\u{2026}")
                    .show(ui)
                    .clicked()
                {
                    left = Some(Press::Turn(Page::Settings));
                }
            }
            Some(guest) if !guest.open => {
                let says = if guest.opens {
                    "Opening the project\u{2026}"
                } else {
                    "Open the project"
                };
                if Button::new(says)
                    .accent()
                    .enabled(!guest.opens)
                    .show(ui)
                    .clicked()
                {
                    left = Some(Press::OpenProject);
                }
            }
            Some(_) if !shown.connected => {}
            Some(guest) => {
                let runs = shown.run.as_ref().is_some_and(|run| !run.is_over());
                let free = guest.host_connected && !guest.asked_to_run && !runs;
                if Button::new("Ask for a run")
                    .enabled(free)
                    .show(ui)
                    .clicked()
                {
                    left = Some(Press::AskToRun);
                }
            }
        },
        |ui| {
            let says = if guest.is_some() {
                "Leave"
            } else {
                "End session"
            };
            if Button::new(says).show(ui).clicked() {
                right = Some(Press::Finish);
            }
        },
    );
    if left.is_some() || right.is_some() {
        *press = left.or(right);
    }
}

/// Inviting others, and what they can do.
fn settings_page(
    ui: &mut Ui,
    panel: &mut LivePanelState,
    facts: &Facts,
    shown: &Shown,
    press: &mut Option<Press>,
) {
    let c = Tokens::get(ui.ctx()).color;
    if panel.chosen == Some(facts.choices) || shown.notice.is_some() {
        panel.chosen = None;
    }
    if let Some(problem) = &shown.notice {
        notice(ui, Problem::Failure, problem);
    }
    inset(ui, |ui| {
        if let Some(code) = &facts.code {
            buttons(ui, |ui| {
                let new = Button::new("New code").show(ui);
                if new
                    .on_hover_text("The old code stops working. The people in the session stay.")
                    .clicked()
                {
                    *press = Some(Press::Ask(Ask::NewCode));
                }
                if Button::new("Copy").show(ui).clicked() {
                    *press = Some(Press::Copy(code.clone()));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let code = egui::RichText::new(code)
                        .font(theme::mono(20.0, FontWeight::Medium))
                        .color(c.text);
                    ui.add(egui::Label::new(code).selectable(true));
                });
            });
        }
        let mut chosen = panel.chosen.unwrap_or(facts.choices);
        if choices(ui, &mut chosen) {
            *press = Some(Press::Ask(Ask::Choose(chosen)));
        }
    });
}

/// Who can join, what they can do, and what stays with them. Whether any of it
/// was changed.
fn choices(ui: &mut Ui, choices: &mut Choices) -> bool {
    let mut changed = false;
    let mut choice = |id, label: &str, hint: &str, options: [&str; 2], on: &mut bool| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            ui.spacing_mut().interact_size.y = control(ui).max(28.0);
            let c = Tokens::get(ui.ctx()).color;
            let text = egui::RichText::new(label)
                .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                .color(c.text_dim);
            let label = ui.add(egui::Label::new(text).selectable(false));
            if !hint.is_empty() {
                label.on_hover_text(hint);
            }
            let mut at = usize::from(*on);
            changed |= segmented(ui, id, &options, &mut at, SegmentedWidth::Equal);
            *on = at == 1;
        });
    };
    choice(
        "live-session.joins",
        "Who can join",
        "",
        ["Anyone with the code", "People I let in"],
        &mut choices.host_lets_in,
    );
    choice(
        "live-session.guests-can",
        "Guests can",
        "What everybody can do who joins from now on. The list of people changes it for one person.",
        ["View", "Edit"],
        &mut choices.guests_edit,
    );
    choice(
        "live-session.ends",
        "When it ends",
        "",
        ["Closes for guests", "Guests keep a copy"],
        &mut choices.guests_keep_copy,
    );
    changed
}
