//! Toast notifications: transient notices stacked in the window's
//! bottom-right corner.

use std::sync::Arc;
use std::time::Duration;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align2, Area, Context, Frame, Galley, Id, Margin, Order, Rect, Sense, Stroke, Ui, Vec2, pos2,
    vec2,
};

use crate::accessibility::without_system_codes;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

use super::notice;

/// Visual severity of a toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastKind {
    /// A completed action, confirmed by a neutral check glyph.
    Success,
    /// An informational notice, under a neutral info glyph.
    #[default]
    Info,
    /// A warning, marked by a triangle in the warning colour.
    Warn,
    /// An error, marked by an octagon in the error colour.
    Error,
}

impl ToastKind {
    /// The severity's name: the title of a notice that has none of its own,
    /// and what a screen reader hears first.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Success => "Success",
            Self::Info => "Information",
            Self::Warn => "Warning",
            Self::Error => "Error",
        }
    }
}

/// Where a notice offers to take the reader.
///
/// The widget stores the offer, draws it, and reports it back when it is
/// taken; performing it belongs to the shell. The destination is therefore
/// named in product terms rather than as a workbench command, which this
/// layer cannot see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationAction {
    /// Activate the retained dataset of the run with this display sequence.
    OpenRunInResults { run_sequence: u64 },
    /// Open Verify on the run with this display sequence and the test it is
    /// of, at the first specification the run does not meet.
    OpenRunInVerify { run_sequence: u64 },
    /// Show the plot pane beside the drawing on the run with this display
    /// sequence, for a run that ended while the reader had the pane closed.
    ShowPlot { run_sequence: u64 },
    /// Open the Console on the line this notice was lifted from, by the log
    /// entry's id, among the lines around it. A warning is one sentence here
    /// and a paragraph there, and the paragraph is usually what explains it.
    ShowInConsole { log_id: u64 },
    /// Ask where the first of the project's model files that is not where
    /// the project links it is now, as Locate… on the file's row does. The
    /// file is the one missing when the offer is taken, not when it was
    /// made.
    LocateModelFile,
    /// Save the project, as the Save command does.
    Save,
    /// Open the page that was published as the `page`th of this session.
    OpenPublishedPage { page: usize },
    /// Open the Publish window, where a page that was not published says why.
    ShowPublishing,
    /// Open Problems, with nothing filtered away, on what the notice says.
    ShowInProblems,
}

impl NotificationAction {
    /// The affordance's own text. Short enough for a 350px toast.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenRunInResults { .. } => "Open in Results",
            Self::OpenRunInVerify { .. } => "Show in Verify",
            Self::ShowPlot { .. } => "Show plot",
            Self::ShowInConsole { .. } => "Show in Console",
            Self::LocateModelFile => "Locate\u{2026}",
            Self::Save => "Save",
            Self::OpenPublishedPage { .. } => "Open page",
            Self::ShowPublishing => "Publish\u{2026}",
            Self::ShowInProblems => "Show in Problems",
        }
    }
}

/// One queued toast.
#[derive(Debug, Clone)]
pub struct Toast {
    id: u64,
    title: String,
    message: String,
    kind: ToastKind,
    /// Where this notice offers to go, when it offers anywhere.
    action: Option<NotificationAction>,
    /// What it is about, where a later outcome of the same thing answers it.
    subject: Option<Id>,
    /// Absolute time (egui clock) at which the toast was created.
    created: f64,
    /// Absolute time at which it leaves, or `None` for a notice that stays
    /// until it is answered. Separate from `created` because a notice under
    /// the pointer is being read, and its clock starts over when the pointer
    /// moves away; and because a held clock pushes it back.
    expires: Option<f64>,
    /// How long it shows once its clock starts, or `None` for a notice that
    /// stays until it is answered.
    lifetime: Option<f64>,
    /// Whether one of its controls had the keyboard on the last pass. A
    /// reader tabbing to "Show in Console" is reading the notice, and it must
    /// not leave from under the focus.
    focus_held: bool,
}

impl Toast {
    /// How much of its lifetime is left, from one down to zero. `None` for a
    /// notice with no deadline, which has no clock to draw.
    fn remaining(&self, now: f64) -> Option<f32> {
        let lifetime = self.lifetime?;
        let expires = self.expires?;
        Some(((expires - now) / lifetime).clamp(0.0, 1.0) as f32)
    }

    /// Its heading and the detail under it. A notice that is one text has its
    /// first sentence for a heading, so a long one is not a bold paragraph.
    fn said(&self) -> (&str, &str) {
        if !self.message.is_empty() {
            return (&self.title, &self.message);
        }
        let ends = self.title.match_indices(". ").find(|(end, _)| {
            let next = self.title[end + 2..].chars().next();
            next.is_some_and(|next| !next.is_lowercase())
        });
        ends.map_or((self.title.as_str(), ""), |(end, _)| {
            (&self.title[..end], &self.title[end + 2..])
        })
    }
}

/// What a test reads of a queued notice.
#[cfg(any(test, feature = "test-support"))]
impl Toast {
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub const fn kind(&self) -> ToastKind {
        self.kind
    }

    /// Where this notice offers to go, if anywhere.
    pub const fn action(&self) -> Option<NotificationAction> {
        self.action
    }
}

/// Lifetime of a success or information toast in seconds (matches the
/// reviewed workbench mockup).
const TOAST_LIFETIME: f64 = 5.2;
/// Lifetime of a warning. A warning usually asks for a second look, and five
/// seconds is a glance.
const TOAST_WARN_LIFETIME: f64 = 10.0;

/// How long a toast of this severity stays unattended. An error has no
/// deadline: it is what the reader has to act on, so it leaves when it is
/// dismissed or followed, and never while they are looking elsewhere.
const fn toast_lifetime(kind: ToastKind) -> Option<f64> {
    match kind {
        ToastKind::Success | ToastKind::Info => Some(TOAST_LIFETIME),
        ToastKind::Warn => Some(TOAST_WARN_LIFETIME),
        ToastKind::Error => None,
    }
}
/// Mockup entrance animation duration.
const TOAST_ENTER: f64 = 0.18;
/// The mockup shows at most three transient notices at once.
const MAX_VISIBLE_TOASTS: usize = 3;
const TOAST_DESKTOP_WIDTH: f32 = 350.0;
const TOAST_DESKTOP_INSET: f32 = 14.0;
const TOAST_PHONE_INSET: f32 = 8.0;
const TOAST_PHONE_BREAKPOINT: f32 = 560.0;
const TOAST_GAP: f32 = 7.0;
const TOAST_MIN_HEIGHT: f32 = 49.0;
const TOAST_RADIUS: u8 = 8;
/// The drain bar: the lifetime, drawn. It empties as the notice runs out.
const TOAST_DRAIN_HEIGHT: f32 = 2.0;
/// How often the drain bar is redrawn. It moves about two points a step at
/// this rate, which reads as motion without repainting the workbench at the
/// display's full rate for five seconds per notice.
const TOAST_DRAIN_STEP: Duration = Duration::from_millis(33);
const TOAST_COLUMN_GAP: f32 = 10.0;
/// The most lines a toast's message takes before it is cut. One written as a
/// list takes two for each of its lines.
const TOAST_MESSAGE_MAX_ROWS: usize = 4;

/// Where the stack stands: the window's bottom-right corner, its margins
/// fixed, stacked up from the chrome along the window's bottom edge (the
/// status bar, or a phone's navigation bar). Every notice lands in that one
/// place, whatever the page shows; it may cover a dock there, and never the
/// middle of the window, where a page draws its data.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ToastLayout {
    bottom: f32,
    right: f32,
    width: f32,
}

impl ToastLayout {
    fn resolve(viewport_width: f32, bottom_chrome_height: f32) -> Self {
        let inset = if viewport_width <= TOAST_PHONE_BREAKPOINT {
            TOAST_PHONE_INSET
        } else {
            TOAST_DESKTOP_INSET
        };
        let room = (viewport_width - inset * 2.0).max(0.0);
        Self {
            bottom: bottom_chrome_height + inset,
            right: inset,
            width: if viewport_width <= TOAST_PHONE_BREAKPOINT {
                room
            } else {
                TOAST_DESKTOP_WIDTH.min(room)
            },
        }
    }
}

/// The application toast queue. Hold one instance in UI session state and call
/// [`Toasts::show`] once per frame.
#[derive(Debug, Clone, Default)]
pub struct Toasts {
    queue: Vec<Toast>,
    next_id: u64,
    /// When the stack was last drawn, and whether the window it was drawn in
    /// had lost focus to another application then. The time since is charged
    /// to that state: a run that finishes while the reader is in another
    /// application is announced when they come back, not to nobody.
    last_pass: Option<(f64, bool)>,
}

impl Toasts {
    /// Queue a successful action confirmation with the mockup's title/detail
    /// hierarchy.
    pub fn success(&mut self, ctx: &Context, title: impl Into<String>, message: impl Into<String>) {
        self.notify_with_title(ctx, ToastKind::Success, title, message);
    }

    /// Queue an informational toast.
    pub fn info(&mut self, ctx: &Context, message: impl Into<String>) {
        self.notify(ctx, ToastKind::Info, message);
    }

    /// Queue a warning toast.
    #[cfg(test)]
    pub fn warn(&mut self, ctx: &Context, message: impl Into<String>) {
        self.notify(ctx, ToastKind::Warn, message);
    }

    /// Queue a titled warning toast.
    pub fn warn_with_title(
        &mut self,
        ctx: &Context,
        title: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.notify_with_title(ctx, ToastKind::Warn, title, message);
    }

    /// Queue a titled error toast.
    pub fn error_with_title(
        &mut self,
        ctx: &Context,
        title: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.notify_with_title(ctx, ToastKind::Error, title, message);
    }

    /// Queue a transient notice titled by its severity.
    pub fn notify(&mut self, ctx: &Context, kind: ToastKind, message: impl Into<String>) {
        let message = message.into();
        self.enqueue(ctx, kind, kind.label(), message, None, None, false);
    }

    /// Queue a titled transient notice. A repeated tone and title replaces
    /// its visible toast.
    pub fn notify_with_title(
        &mut self,
        ctx: &Context,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.enqueue(ctx, kind, title, message, None, None, true);
    }

    /// Queue a notice that is one text, the answer to what the reader just
    /// did. An earlier one that says the same, alone or with more, leaves for
    /// it, so a sentence stands once on the stack.
    pub fn answer(&mut self, ctx: &Context, kind: ToastKind, text: impl Into<String>) {
        let text = text.into();
        self.queue.retain(|toast| {
            !toast.message.is_empty()
                || !(text.contains(&toast.title) || toast.title.contains(&text))
        });
        self.notify_with_title(ctx, kind, text, "");
    }

    /// Queue a titled notice that also offers somewhere to go.
    pub fn notify_with_action(
        &mut self,
        ctx: &Context,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
        action: NotificationAction,
    ) {
        self.enqueue(ctx, kind, title, message, Some(action), None, true);
    }

    /// [`Self::notify_with_action`] for a notice about `subject`, which
    /// [`Self::withdraw`] takes back once that is put right.
    pub fn notify_about(
        &mut self,
        ctx: &Context,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
        action: NotificationAction,
        subject: Id,
    ) {
        self.enqueue(ctx, kind, title, message, Some(action), Some(subject), true);
    }

    /// Queue the outcome of a piece of work the reader is not watching: a
    /// clean finish leaves after a few seconds, and a warning or a failure
    /// stays until the reader dismisses it or takes its offer, or until a
    /// later outcome of the same `subject` takes it back.
    pub fn notify_outcome(
        &mut self,
        ctx: &Context,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
        action: Option<NotificationAction>,
        subject: Option<Id>,
    ) {
        self.enqueue(ctx, kind, title, message, action, subject, true);
        if kind != ToastKind::Success
            && let Some(toast) = self.queue.last_mut()
        {
            toast.lifetime = None;
            toast.expires = None;
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn enqueue(
        &mut self,
        ctx: &Context,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
        action: Option<NotificationAction>,
        subject: Option<Id>,
        deduplicate_visible_title: bool,
    ) {
        let title = title.into();
        let message: String = message.into();
        let message = without_system_codes(&message).into_owned();
        let created = ctx.input(|i| i.time);
        // Reaching the end needs more than eighteen quintillion notices; the
        // identities wrap rather than overflow.
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        if deduplicate_visible_title {
            self.queue
                .retain(|toast| toast.kind != kind || toast.title != title);
        }
        self.queue.push(Toast {
            id,
            title,
            message,
            kind,
            action,
            subject,
            created,
            expires: toast_lifetime(kind).map(|lifetime| created + lifetime),
            lifetime: toast_lifetime(kind),
            focus_held: false,
        });
        // Past the visible three, the oldest notice that is not an error makes
        // room. An error is the notice the reader has to act on, and three
        // confirmations arriving behind it must not push it off screen; only
        // a stack of errors gives up its oldest.
        while self.queue.len() > MAX_VISIBLE_TOASTS {
            let oldest = self
                .queue
                .iter()
                .position(|toast| toast.kind != ToastKind::Error)
                .unwrap_or(0);
            self.queue.remove(oldest);
        }
    }

    /// The notices on the stack or waiting for it, oldest first.
    #[cfg(any(test, feature = "test-support"))]
    pub fn queued(&self) -> &[Toast] {
        &self.queue
    }

    /// Take back every offer `retired` matches from the toasts still on
    /// screen. The notices keep their title and message: what happened is
    /// still true, but where they offered to go is no longer there.
    pub fn retire_offers(&mut self, retired: impl Fn(NotificationAction) -> bool) {
        for toast in &mut self.queue {
            if toast.action.is_some_and(&retired) {
                toast.action = None;
            }
        }
    }

    /// Take back the notices about `subject`: what they say has been
    /// answered since.
    pub fn withdraw(&mut self, subject: Id) {
        self.queue.retain(|toast| toast.subject != Some(subject));
    }

    /// Take back every notice that is about something, as the project those
    /// things belong to is closed.
    pub fn withdraw_every_subject(&mut self) {
        self.queue.retain(|toast| toast.subject.is_none());
    }

    /// Render all live toasts and drop expired ones. Chrome metrics are passed
    /// explicitly so this reusable widget does not depend on the workbench
    /// layout module.
    ///
    /// Returns the navigation offer the reader took, if any. Taking one also
    /// dismisses its toast: the notice has been answered, and leaving it on
    /// screen would invite a second click that lands on the same place.
    ///
    /// `bottom_chrome_height` is the height of the chrome along the window's
    /// bottom edge, which the stack stands on. An offer `leads_on` refuses is
    /// not drawn: the page it leads to is the one in front.
    pub fn show(
        &mut self,
        ctx: &Context,
        bottom_chrome_height: f32,
        large_targets: bool,
        leads_on: impl Fn(NotificationAction) -> bool,
    ) -> Option<NotificationAction> {
        let now = ctx.input(|i| i.time);
        // Another application has the keyboard, or the window cannot be
        // seen at all: minimised, or a browser tab in the background, which
        // is all a browser says. Nobody is reading the notices, so their
        // clocks stand still until the reader is back.
        let away = ctx.input(|i| {
            let viewport = i.viewport();
            viewport.focused == Some(false) || viewport.occluded == Some(true)
        });
        if let Some((then, was_away)) = self.last_pass.replace((now, away)) {
            hold_clocks(&mut self.queue, now, then, was_away);
        }
        self.queue
            .retain(|toast| toast.expires.is_none_or(|expires| now < expires));
        if self.queue.is_empty() {
            return None;
        }

        let animate = ctx.global_style().animation_time > 0.0;
        if animate
            && self
                .queue
                .iter()
                .any(|toast| now - toast.created < TOAST_ENTER)
        {
            ctx.request_repaint();
        }

        let t = Tokens::get(ctx);
        let c = t.color;
        let viewport_width = ctx.content_rect().width();
        let layout = ToastLayout::resolve(viewport_width, bottom_chrome_height);
        if layout.width <= 0.0 {
            return None;
        }
        let mut answered = None;
        let mut taken = None;
        let mut hovered = Vec::new();
        let mut focused = Vec::new();

        Area::new(Id::new("rspice.toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-layout.right, -layout.bottom))
            .default_width(layout.width)
            .interactable(true)
            .show(ctx, |ui| {
                ui.set_min_width(layout.width);
                ui.set_max_width(layout.width);
                ui.spacing_mut().item_spacing.y = TOAST_GAP;
                for toast in &self.queue {
                    let mut cut = false;
                    let mut control_hovered = false;
                    let card = ui
                        .scope(|ui| {
                            // One opacity for the whole card, so the entrance
                            // fades the offer and the glyph with the panel
                            // behind them instead of popping them in over it.
                            ui.set_opacity(toast_entry_opacity(now - toast.created, animate));
                            let frame = Frame::NONE
                                .fill(c.bg_elevated)
                                .stroke(Stroke::new(1.0, c.border_strong))
                                .corner_radius(TOAST_RADIUS)
                                .shadow(t.shadow())
                                .inner_margin(Margin {
                                    left: 12,
                                    right: 10,
                                    top: 11,
                                    bottom: 12,
                                })
                                .show(ui, |ui| {
                                    ui.set_min_height(TOAST_MIN_HEIGHT - 23.0 - 2.0);
                                    let action = toast.action.filter(|action| leads_on(*action));
                                    let outcome = toast_contents(ui, toast, action, large_targets);
                                    if outcome.taken.is_some() {
                                        taken = outcome.taken;
                                    }
                                    if outcome.dismissed || outcome.taken.is_some() {
                                        answered = Some(toast.id);
                                    }
                                    if outcome.focused {
                                        focused.push(toast.id);
                                    }
                                    cut = outcome.cut;
                                    control_hovered = outcome.control_hovered;
                                });
                            let card = frame.response.rect;
                            // Only a notice with a deadline has a clock to draw.
                            if animate && let Some(remaining) = toast.remaining(now) {
                                paint_drain_bar(ui, card, remaining);
                            }
                            card
                        })
                        .inner;
                    let toast_response = ui.interact(
                        card,
                        ui.id().with(("toast-status", toast.id)),
                        Sense::hover(),
                    );
                    if toast_response.contains_pointer() {
                        hovered.push(toast.id);
                    }
                    ui.ctx().accesskit_node_builder(toast_response.id, |node| {
                        node.set_role(egui::accesskit::Role::Status);
                        // Read out when it arrives, without taking the
                        // reader's focus: a confirmation waits for a pause,
                        // a warning or a failure interrupts.
                        node.set_live(toast_live(toast.kind));
                        let (title, message) = toast.said();
                        let title = title.trim_end_matches('.');
                        let label = format!("{}: {title}. {message}", toast.kind.label());
                        node.set_label(label.trim_end());
                    });
                    if cut && !control_hovered {
                        // What the card cut short is a hover away, in full.
                        let (title, message) = toast.said();
                        toast_response.on_hover_text(format!("{title}\n{message}"));
                    }
                }
            });

        // A notice under the pointer is being read. Its clock starts over when
        // the pointer leaves rather than resuming, so the drain bar the reader
        // comes back to is a full one and not a sliver about to vanish. One
        // whose control has the keyboard is held until the next pass charges
        // the time to it.
        for toast in &mut self.queue {
            if hovered.contains(&toast.id) {
                toast.expires = toast.lifetime.map(|lifetime| now + lifetime);
            }
            toast.focus_held = focused.contains(&toast.id);
        }
        if let Some(id) = answered {
            self.queue.retain(|toast| toast.id != id);
        }

        // Wake for the soonest clock that is running. A held clock has
        // nothing on it that moves, and whatever releases it (the pointer
        // leaving, the keyboard moving, the window coming back) is an event
        // that wakes the frame on its own; so a window left in the
        // background sleeps rather than redrawing a still bar thirty times a
        // second. A stack of errors has no deadline to wake for at all.
        let soonest_expiry = self
            .queue
            .iter()
            .filter(|toast| !away && !toast.focus_held && !hovered.contains(&toast.id))
            .filter_map(|toast| toast.expires)
            .map(|expires| (expires - now).max(0.0))
            .fold(f64::INFINITY, f64::min);
        if soonest_expiry.is_finite() {
            let expiry = Duration::from_secs_f64(soonest_expiry);
            // The drain bar is the clock made visible, so it has to be seen
            // moving. Reduced motion draws no bar and wakes once, at expiry.
            ctx.request_repaint_after(if animate {
                TOAST_DRAIN_STEP.min(expiry)
            } else {
                expiry
            });
        }
        taken
    }
}

/// Push back the deadline of every notice whose clock was held from the last
/// pass at `then` until `now`: all of them while the window was away, and one
/// whose control had the keyboard. A notice is charged only for the time it
/// was on the stack, so one raised while the reader was away gets its whole
/// lifetime once they are back.
fn hold_clocks(queue: &mut [Toast], now: f64, then: f64, window_away: bool) {
    for toast in queue {
        if let Some(expires) = &mut toast.expires
            && (window_away || toast.focus_held)
        {
            *expires += (now - then.max(toast.created)).max(0.0);
        }
    }
}

/// The drain bar, cut from the card's own rounded shape so it follows the
/// card's corners instead of squaring them off.
///
/// It is a clock, not a severity: the glyph says how serious the notice is,
/// and the bar is drawn in the card's own border tone whatever it says.
fn paint_drain_bar(ui: &Ui, card: Rect, remaining: f32) {
    let inner = card.shrink(1.0);
    let radius = f32::from(TOAST_RADIUS) - 1.0;
    let drain = Rect::from_min_max(
        pos2(inner.left(), inner.bottom() - TOAST_DRAIN_HEIGHT),
        pos2(inner.left() + inner.width() * remaining, inner.bottom()),
    );
    ui.painter()
        .with_clip_rect(drain.intersect(ui.clip_rect()))
        .rect_filled(inner, radius, Tokens::get(ui.ctx()).color.border_strong);
}

/// What one drawn toast reported back.
struct ToastOutcome {
    dismissed: bool,
    taken: Option<NotificationAction>,
    /// One of its controls has the keyboard.
    focused: bool,
    /// Its message ran past the lines a card gives it.
    cut: bool,
    /// The pointer is on one of its controls, which have tooltips of their own.
    control_hovered: bool,
}

/// How a screen reader is told a toast arrived: politely for a
/// confirmation, at once for something that may need the reader.
const fn toast_live(kind: ToastKind) -> egui::accesskit::Live {
    match kind {
        ToastKind::Success | ToastKind::Info => egui::accesskit::Live::Polite,
        ToastKind::Warn | ToastKind::Error => egui::accesskit::Live::Assertive,
    }
}

/// A toast's detail, wrapped to the card and cut at
/// [`TOAST_MESSAGE_MAX_ROWS`] lines with an ellipsis. A console paragraph
/// must not turn one notice into a page.
fn message_galley(ui: &Ui, message: &str, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(
        message.to_owned(),
        TextFormat {
            font_id: theme::sans(tokens::FS_0, FontWeight::Regular),
            color: Tokens::get(ui.ctx()).color.text_dim,
            ..Default::default()
        },
    );
    job.wrap = TextWrapping {
        max_width: width,
        max_rows: TOAST_MESSAGE_MAX_ROWS.max(2 * message.lines().count()),
        break_anywhere: false,
        overflow_character: Some('\u{2026}'),
    };
    ui.painter().layout_job(job)
}

fn toast_entry_opacity(age: f64, animate_entry: bool) -> f32 {
    if animate_entry {
        (age / TOAST_ENTER).clamp(0.0, 1.0) as f32
    } else {
        1.0
    }
}

fn toast_contents(
    ui: &mut Ui,
    toast: &Toast,
    action: Option<NotificationAction>,
    large_targets: bool,
) -> ToastOutcome {
    let t = Tokens::get(ui.ctx());
    let mut dismissed = false;
    let mut taken = None;
    let mut focused = false;
    let mut cut = false;
    let mut control_hovered = false;
    let dismiss_side = if large_targets {
        tokens::TOUCH_TARGET
    } else {
        notice::DISMISS_SIDE
    };
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = TOAST_COLUMN_GAP;
        let (glyph_rect, _) = ui.allocate_exact_size(
            vec2(notice::GLYPH_SIDE, notice::GLYPH_SIDE + 1.0),
            Sense::hover(),
        );
        notice::paint_tone_glyph(
            ui.painter(),
            Rect::from_min_size(
                glyph_rect.left_top() + vec2(0.0, 1.0),
                Vec2::splat(notice::GLYPH_SIDE),
            ),
            toast.kind,
            notice::tone_color(&t, toast.kind),
        );

        let content_width = (ui.available_width() - TOAST_COLUMN_GAP - dismiss_side).max(0.0);
        ui.vertical(|ui| {
            ui.set_min_width(content_width);
            ui.set_max_width(content_width);
            ui.spacing_mut().item_spacing.y = 2.0;
            let (title, message) = toast.said();
            ui.label(
                egui::RichText::new(title)
                    .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
                    .color(t.color.text),
            );
            if !message.is_empty() {
                let message = message_galley(ui, message, content_width);
                cut = message.elided;
                ui.label(message);
            }
            // The offer sits under the detail rather than beside the close
            // mark: it is the notice's one positive action, and putting it in
            // the corner strip would make it a second dismissal.
            if let Some(action) = action {
                ui.add_space(1.0);
                let offer = notice::offer_link(ui, action.label(), &toast.title, large_targets);
                focused |= offer.has_focus();
                control_hovered |= offer.contains_pointer();
                if offer.clicked() {
                    taken = Some(action);
                }
            }
        });

        let (close_rect, _) = ui.allocate_exact_size(Vec2::splat(dismiss_side), Sense::hover());
        let dismiss = notice::dismiss_button(
            ui,
            close_rect.translate(vec2(0.0, -2.0)),
            ui.id().with(("toast-dismiss", toast.id)),
            &format!("Dismiss {}", toast.title),
        );
        focused |= dismiss.has_focus();
        control_hovered |= dismiss.contains_pointer();
        dismissed = dismiss.clicked();
    });
    ToastOutcome {
        dismissed,
        taken,
        focused,
        cut,
        control_hovered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;

    #[test]
    fn titled_toasts_replace_only_the_matching_visible_tone_and_title() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        toasts.success(&ctx, "Project saved", "Revision 12 is durable.");
        toasts.success(&ctx, "Project saved", "Revision 13 is durable.");
        toasts.warn_with_title(&ctx, "Project saved", "Remote sync is pending.");

        assert_eq!(toasts.queue.len(), 2);
        assert_eq!(toasts.queue[0].kind, ToastKind::Success);
        assert_eq!(toasts.queue[0].message, "Revision 13 is durable.");
        assert_eq!(toasts.queue[1].kind, ToastKind::Warn);
    }

    /// A click and the save after it are refused for one field: the sentence
    /// stands once, in the later answer. A notice of something else stays.
    #[test]
    fn an_answer_said_again_with_more_stands_once() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        toasts.warn_with_title(&ctx, "Results not written", "The disk is full.");
        toasts.answer(&ctx, ToastKind::Warn, "Trials must be a whole number.");
        let saved = "Saved amp. Trials must be a whole number.";
        toasts.answer(&ctx, ToastKind::Warn, saved);

        let titles = |toasts: &Toasts| -> Vec<String> {
            toasts
                .queue
                .iter()
                .map(|toast| toast.title.clone())
                .collect()
        };
        assert_eq!(titles(&toasts), ["Results not written", saved]);
        toasts.answer(&ctx, ToastKind::Warn, "Trials must be a whole number.");
        assert_eq!(
            titles(&toasts),
            ["Results not written", "Trials must be a whole number."]
        );
    }

    /// An outcome the reader was not watching stays until it is answered
    /// when it warns or fails, under the pointer or not; a clean finish
    /// leaves on its clock.
    #[test]
    fn a_warning_or_failed_outcome_stays_until_dismissed() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        for (kind, title) in [
            (ToastKind::Success, "Run 1 complete"),
            (ToastKind::Warn, "Run 2 complete with 2 warnings"),
            (ToastKind::Error, "Run 3 failed"),
        ] {
            toasts.notify_outcome(&ctx, kind, title, "1 analysis saved", None, None);
        }
        let focused = egui::ViewportInfo {
            focused: Some(true),
            ..Default::default()
        };
        frame_in(&ctx, &mut toasts, 0.0, focused.clone(), Vec::new());
        frame_in(&ctx, &mut toasts, 600.0, focused, Vec::new());
        let left: Vec<&str> = toasts
            .queue
            .iter()
            .map(|toast| toast.title.as_str())
            .collect();
        assert_eq!(left, ["Run 2 complete with 2 warnings", "Run 3 failed"]);
    }

    /// A retired offer leaves the toast on screen, and the notice itself
    /// stays; an offer the predicate spares stays too.
    #[test]
    fn retiring_an_offer_keeps_the_notice_and_takes_the_offer() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        let run = NotificationAction::OpenRunInResults { run_sequence: 3 };
        let console = NotificationAction::ShowInConsole { log_id: 9 };
        toasts.notify_with_action(
            &ctx,
            ToastKind::Success,
            "Run 3 complete",
            "2 analyses saved with this run.",
            run,
        );
        toasts.notify_with_action(
            &ctx,
            ToastKind::Warn,
            "Library reloaded",
            "1 model changed.",
            console,
        );

        toasts.retire_offers(|action| action == run);

        let offers = toasts
            .queue
            .iter()
            .map(|toast| toast.action)
            .collect::<Vec<_>>();
        assert_eq!(offers, [None, Some(console)]);
        assert_eq!(toasts.queue[0].title, "Run 3 complete");
        assert_eq!(toasts.queue[0].message, "2 analyses saved with this run.");
    }

    /// A notice leaves at its deadline, and the deadline is its own field so a
    /// notice being read can have it moved without rewriting when it arrived.
    #[test]
    fn a_toast_lives_until_its_deadline() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        toasts.info(&ctx, "first");
        assert_eq!(
            toasts.queue[0].expires,
            Some(toasts.queue[0].created + TOAST_LIFETIME)
        );

        pass(&ctx, &mut toasts, TOAST_LIFETIME - 0.1);
        assert_eq!(toasts.queue.len(), 1);
        pass(&ctx, &mut toasts, TOAST_LIFETIME + 0.1);
        assert!(toasts.queue.is_empty());
    }

    /// One frame of the toast stack at `time` on the egui clock.
    fn pass(ctx: &Context, toasts: &mut Toasts, time: f64) {
        let _ = frame(ctx, toasts, time, None, Vec::new());
    }

    /// One frame at `time`, in a window that does or does not have the
    /// keyboard (`None`: a platform that does not say).
    fn frame(
        ctx: &Context,
        toasts: &mut Toasts,
        time: f64,
        focused: Option<bool>,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let viewport = egui::ViewportInfo {
            focused,
            ..Default::default()
        };
        frame_in(ctx, toasts, time, viewport, events)
    }

    /// One frame at `time` in a window the platform describes as `viewport`.
    fn frame_in(
        ctx: &Context,
        toasts: &mut Toasts,
        time: f64,
        viewport: egui::ViewportInfo,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let mut input = egui::RawInput {
            time: Some(time),
            events,
            ..Default::default()
        };
        input.viewports.insert(egui::ViewportId::ROOT, viewport);
        ctx.run_headless(input, |ui| {
            let _ = toasts.show(ui.ctx(), 24.0, false, |_| true);
        })
    }

    /// A browser never says whether its window has the keyboard, only
    /// whether its tab can be seen. A run that finishes in a tab in the
    /// background is announced when the reader comes back to it.
    #[test]
    fn a_window_that_cannot_be_seen_holds_every_clock() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        toasts.info(&ctx, "Run 4 complete");
        let tab = |hidden: bool| egui::ViewportInfo {
            occluded: Some(hidden),
            ..Default::default()
        };

        let _ = frame_in(&ctx, &mut toasts, 0.0, tab(true), Vec::new());
        let _ = frame_in(&ctx, &mut toasts, 600.0, tab(true), Vec::new());
        assert_eq!(toasts.queue.len(), 1, "nobody could see it");

        let _ = frame_in(&ctx, &mut toasts, 601.0, tab(false), Vec::new());
        let back = 601.0 + TOAST_LIFETIME;
        let _ = frame_in(&ctx, &mut toasts, back - 0.1, tab(false), Vec::new());
        assert_eq!(toasts.queue.len(), 1, "it runs its lifetime once seen");
        let _ = frame_in(&ctx, &mut toasts, back + 0.1, tab(false), Vec::new());
        assert!(toasts.queue.is_empty());
    }

    /// A run that finishes while the reader is in another application is
    /// announced when they come back, for its whole lifetime: the clock stands
    /// still while the window is in the background.
    #[test]
    fn a_window_in_the_background_holds_every_clock() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        toasts.info(&ctx, "Run 4 complete");

        let _ = frame(&ctx, &mut toasts, 0.0, Some(false), Vec::new());
        let _ = frame(&ctx, &mut toasts, 600.0, Some(false), Vec::new());
        assert_eq!(toasts.queue.len(), 1, "nobody was there to read it");

        let _ = frame(&ctx, &mut toasts, 601.0, Some(true), Vec::new());
        let _ = frame(
            &ctx,
            &mut toasts,
            601.0 + TOAST_LIFETIME - 0.1,
            Some(true),
            Vec::new(),
        );
        assert_eq!(
            toasts.queue.len(),
            1,
            "it runs its lifetime once they are back"
        );
        let _ = frame(
            &ctx,
            &mut toasts,
            601.0 + TOAST_LIFETIME + 0.1,
            Some(true),
            Vec::new(),
        );
        assert!(toasts.queue.is_empty());
    }

    /// A held clock has nothing on it that moves, so a window in the
    /// background does not redraw its toasts thirty times a second.
    #[test]
    fn a_window_in_the_background_does_not_redraw_a_still_drain_bar() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        toasts.info(&ctx, "Run 4 complete");
        let wake = |output: &egui::FullOutput| {
            output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
        };

        for time in [0.0, 0.5] {
            let _ = frame(&ctx, &mut toasts, time, Some(true), Vec::new());
        }
        let running = frame(&ctx, &mut toasts, 1.0, Some(true), Vec::new());
        assert!(
            wake(&running) <= TOAST_DRAIN_STEP,
            "a running clock is drawn moving: {:?}",
            wake(&running)
        );

        let _ = frame(&ctx, &mut toasts, 1.5, Some(false), Vec::new());
        let held = frame(&ctx, &mut toasts, 2.0, Some(false), Vec::new());
        assert!(
            wake(&held) > Duration::from_secs(60),
            "a held clock asks for no frames: {:?}",
            wake(&held)
        );
    }

    /// A reader who tabbed to a toast's control is reading it, and it does
    /// not leave from under the keyboard; it resumes when the keyboard moves on.
    #[test]
    fn a_toast_whose_control_has_the_keyboard_holds_its_clock() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        toasts.notify_with_action(
            &ctx,
            ToastKind::Info,
            "Run 4 complete",
            "2 analyses saved with this run.",
            NotificationAction::OpenRunInResults { run_sequence: 4 },
        );
        let tab = egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };

        // The stack measures itself first; then Tab, and a pass at the same
        // instant for the focus to settle.
        for events in [Vec::new(), Vec::new(), vec![tab], Vec::new()] {
            let _ = frame(&ctx, &mut toasts, 0.0, Some(true), events);
        }
        assert!(
            ctx.memory(|memory| memory.focused()).is_some(),
            "Tab reaches the toast's controls"
        );
        let _ = frame(&ctx, &mut toasts, 20.0, Some(true), Vec::new());
        assert_eq!(toasts.queue.len(), 1, "the focused notice is held");

        ctx.memory_mut(|memory| {
            if let Some(focused) = memory.focused() {
                memory.surrender_focus(focused);
            }
        });
        // Held through 21 s, so it leaves at 21 s plus its whole lifetime.
        let _ = frame(&ctx, &mut toasts, 21.0, Some(true), Vec::new());
        let _ = frame(
            &ctx,
            &mut toasts,
            21.0 + TOAST_LIFETIME - 0.1,
            Some(true),
            Vec::new(),
        );
        assert_eq!(toasts.queue.len(), 1, "the clock resumed where it stood");
        let _ = frame(
            &ctx,
            &mut toasts,
            21.0 + TOAST_LIFETIME + 0.1,
            Some(true),
            Vec::new(),
        );
        assert!(toasts.queue.is_empty());
    }

    /// A confirmation is a glance, a warning a second look, and an error
    /// stays until the reader answers it.
    #[test]
    fn a_toast_lives_as_long_as_its_severity_asks() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        toasts.success(&ctx, "Project saved", "");
        toasts.warn(&ctx, "2 models were skipped");
        toasts.error_with_title(&ctx, "Export failed", "The folder is read-only.");
        let kinds = |toasts: &Toasts| {
            toasts
                .queue
                .iter()
                .map(|toast| toast.kind)
                .collect::<Vec<_>>()
        };

        pass(&ctx, &mut toasts, TOAST_LIFETIME + 0.1);
        assert_eq!(kinds(&toasts), [ToastKind::Warn, ToastKind::Error]);
        pass(&ctx, &mut toasts, TOAST_WARN_LIFETIME - 0.1);
        assert_eq!(kinds(&toasts), [ToastKind::Warn, ToastKind::Error]);
        pass(&ctx, &mut toasts, TOAST_WARN_LIFETIME + 0.1);
        assert_eq!(kinds(&toasts), [ToastKind::Error]);
        pass(&ctx, &mut toasts, 3_600.0);
        assert_eq!(
            kinds(&toasts),
            [ToastKind::Error],
            "an error leaves when it is answered, not when time passes"
        );
        assert_eq!(
            toasts.queue[0].remaining(3_600.0),
            None,
            "so it draws no clock"
        );
    }

    /// Three confirmations arriving behind an error push confirmations off
    /// the stack, never the error; only a stack of errors gives up its oldest.
    #[test]
    fn a_full_stack_drops_its_oldest_notice_that_is_not_an_error() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        toasts.error_with_title(&ctx, "Save failed", "The disk is full.");
        for index in 0..3 {
            toasts.info(&ctx, format!("plotted {index}"));
        }
        let shown = |toasts: &Toasts| {
            toasts
                .queue
                .iter()
                .map(|toast| toast.message.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shown(&toasts),
            ["The disk is full.", "plotted 1", "plotted 2"],
            "the error stays on screen"
        );

        for index in 0..3 {
            toasts.error_with_title(&ctx, format!("Export {index} failed"), "");
        }
        assert_eq!(
            toasts
                .queue
                .iter()
                .map(|toast| toast.title.as_str())
                .collect::<Vec<_>>(),
            ["Export 0 failed", "Export 1 failed", "Export 2 failed"],
            "three errors make room by the oldest error"
        );
    }

    /// A screen reader hears a toast arrive, politely for a confirmation and
    /// at once for a warning or failure, and the reader's focus stays where
    /// it was.
    #[test]
    fn a_toast_is_announced_by_severity_without_taking_focus() {
        for (kind, live) in [
            (ToastKind::Success, egui::accesskit::Live::Polite),
            (ToastKind::Info, egui::accesskit::Live::Polite),
            (ToastKind::Warn, egui::accesskit::Live::Assertive),
            (ToastKind::Error, egui::accesskit::Live::Assertive),
        ] {
            let ctx = Context::default();
            crate::Theme::default().apply(&ctx);
            ctx.enable_accesskit();
            let mut toasts = Toasts::default();
            toasts.notify_with_action(
                &ctx,
                kind,
                "Run 4",
                "Finished.",
                NotificationAction::OpenRunInResults { run_sequence: 4 },
            );
            let mut output = None;
            for _ in 0..3 {
                output = Some(frame(&ctx, &mut toasts, 0.0, Some(true), Vec::new()));
            }
            let update = output
                .and_then(|output| output.platform_output.accesskit_update)
                .expect("accesskit is on");
            let statuses: Vec<_> = update
                .nodes
                .iter()
                .filter(|(_, node)| node.role() == egui::accesskit::Role::Status)
                .map(|(_, node)| (node.label().map(str::to_owned), node.live()))
                .collect();
            assert_eq!(
                statuses,
                [(
                    Some(format!("{}: Run 4. Finished.", kind.label())),
                    Some(live)
                )],
                "{kind:?}"
            );
            assert_eq!(
                ctx.memory(|memory| memory.focused()),
                None,
                "a {kind:?} toast never takes the keyboard"
            );
        }
    }

    /// A console paragraph is one card, not a page: the message stops at four
    /// lines with an ellipsis, and the whole of it is under the pointer.
    #[test]
    fn a_long_message_is_cut_to_four_lines_and_given_in_full_on_hover() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut toasts = Toasts::default();
        let message = "Could not write amplifier.rsp: the folder is read-only. ".repeat(8);
        toasts.error_with_title(&ctx, "Save failed", message.clone());
        let texts = |output: &egui::FullOutput| {
            fn walk(shape: &egui::Shape, out: &mut Vec<Arc<Galley>>) {
                match shape {
                    egui::Shape::Text(text) => out.push(text.galley.clone()),
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for clipped in &output.shapes {
                walk(&clipped.shape, &mut out);
            }
            out
        };

        // Past the entrance fade, which paints nothing at its first instant.
        let _ = frame(&ctx, &mut toasts, 0.0, Some(true), Vec::new());
        let painted = texts(&frame(&ctx, &mut toasts, 0.5, Some(true), Vec::new()));
        let detail = painted
            .iter()
            .find(|galley| galley.text().starts_with("Could not write"))
            .expect("the message is painted");
        assert_eq!(detail.rows.len(), TOAST_MESSAGE_MAX_ROWS);
        assert!(detail.elided, "and says it was cut");

        // Rest the pointer on the card, clear of its controls, until the
        // tooltip is due.
        let card = ctx
            .memory(|memory| memory.area_rect(Id::new("rspice.toasts")))
            .expect("the stack is laid out");
        let pointer = card.left_top() + vec2(60.0, 40.0);
        let _ = frame(
            &ctx,
            &mut toasts,
            0.6,
            Some(true),
            vec![egui::Event::PointerMoved(pointer)],
        );
        let mut hovered = Vec::new();
        for time in [1.4, 2.2, 3.0] {
            hovered = texts(&frame(&ctx, &mut toasts, time, Some(true), Vec::new()));
        }
        let full = format!("Save failed\n{message}");
        assert!(
            hovered.iter().any(|galley| galley.text() == full),
            "the hover gives the title and the whole message"
        );
    }
}
