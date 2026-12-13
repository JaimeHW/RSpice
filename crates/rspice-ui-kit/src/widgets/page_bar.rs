//! The one bar a page opens with.
//!
//! Controls stand left to right from the bar's inset: the bar's title and
//! its count where it has them, the page's filter right beside them, then
//! its kind select and its actions, each one control tall. The bar lays the
//! title, the count and the filter itself, so a filter is never off at the
//! far end, where a reader misses it. The filter gives up width first,
//! down to its least: a control after it that would otherwise shorten its
//! words keeps them whole while the filter can narrow for it. What the page
//! reports (a
//! count, a state) stands at the right end in neutral dim words, behind a
//! problem's mark when it is one. The report gives way first: it drops its
//! leading facts, then elides at a word, into whatever the controls leave,
//! its whole text on hover, and a control is never shortened for it. A fact
//! given as forms, from the longest to the shortest, is never cut: the
//! first that fits stands whole, or none does. A 1-pt rule closes
//! the bar on a pixel row of its own, under the padding, so every control and
//! the report stand centred on one line with equal gaps above and below. The
//! rule is in the border colour a table head and a section band are ruled
//! in, and a head or a band right under the bar draws its rule on that same
//! row: the two are one line, never a second one beside it.
//!
//! Controls the page keeps at the bar's right end stand there right to
//! left, and the controls from the left stop short of them. The page's
//! actions after its controls (see [`bar_actions`]) stand on the bar while
//! it has room for them and fold, the last first, into one More menu when
//! it does not, so no control stands under another or past the bar's end.

mod actions;

pub use actions::{ActionPlace, bar_actions, bar_actions_least, bar_button, bar_menu};

use std::hash::Hash;

use egui::{Align, Id, Layout, Rect, Response, RichText, Sense, Stroke, Ui, pos2, vec2};

use crate::panels::{PANEL_INSET, elide_at_words};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};
use crate::widgets::{
    PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, compact_height, paint_problem_mark,
    search_field, select, select_width,
};

/// The gap between two controls, and between the last control and the report.
pub const PAGE_BAR_GAP: f32 = 8.0;
/// A filter's width when the bar has room for it.
const FILTER_WIDTH: f32 = 200.0;
/// The most of the room after the title and the count a filter takes.
const FILTER_SHARE: f32 = 0.4;
/// The least a filter is made, whatever the bar leaves it.
const FILTER_MIN_WIDTH: f32 = 120.0;

/// The rule that closes a bar, on its own pixel row under the padding.
const RULE: f32 = 1.0;

/// A page bar's height: a control with a bar's padding above and below it,
/// as every bar in the app keeps, then the rule's own row, so its controls
/// stand clear of the tabs over it and of the rule by the same gap, under a
/// finger too.
#[must_use]
pub fn page_bar_height(ui: &Ui) -> f32 {
    let t = Tokens::get(ui.ctx());
    t.metrics.ctl_h + 2.0 * t.metrics.bar_pad + RULE
}

/// A compact page bar's height: one row of the design's row height, its last
/// point the rule, as a dock's toolbar is, so the compact controls on it keep
/// an equal gap above and below. A touch shell gives nothing up: there it is
/// a page bar's height.
#[must_use]
pub fn compact_page_bar_height(ui: &Ui) -> f32 {
    let t = Tokens::get(ui.ctx());
    if t.metrics.is_touch() {
        page_bar_height(ui)
    } else {
        t.metrics.row_h
    }
}

/// A page's bar: its title, its filter and its controls, and what it
/// reports at the right end.
#[derive(Debug, Default)]
pub struct PageBar<'a> {
    title: Option<String>,
    count: Option<String>,
    filter: Option<(PageBarFilter<'a>, &'a mut String)>,
    report: Option<(String, Option<Problem>)>,
    /// The report's shorter forms, when it is a fact that stands whole or
    /// not at all.
    shorter: Option<Vec<String>>,
    /// The bar stands one row tall, its controls at the compact height.
    compact: bool,
    /// The height the page gives the bar in place of its own.
    height: Option<f32>,
}

impl<'a> PageBar<'a> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            title: None,
            count: None,
            filter: None,
            report: None,
            shorter: None,
            compact: false,
            height: None,
        }
    }

    /// Stand the bar one row of the design's row height tall, every control
    /// on it at the compact height, as a dock's toolbar stands: for a page
    /// whose bars and bands keep that one height.
    #[must_use]
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// Stand the bar `height` tall, its controls as a compact bar's are: for
    /// a page's top bar, which ends on the line the dock headers beside it
    /// end on.
    #[must_use]
    pub fn height(mut self, height: f32) -> Self {
        self.compact = true;
        self.height = Some(height);
        self
    }

    /// The bar's title, first at its left: what the band over a table
    /// names, as "Points" does.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// How many rows the title names, in dim words right after it: "4 of 4
    /// on".
    #[must_use]
    pub fn count(mut self, count: impl Into<String>) -> Self {
        self.count = Some(count.into());
        self
    }

    /// The page's filter, keeping `query`: it stands right after the title
    /// and its count, before every other control.
    #[must_use]
    pub fn filter(mut self, filter: PageBarFilter<'a>, query: &'a mut String) -> Self {
        self.filter = Some((filter, query));
        self
    }

    /// What the page reports at the bar's right end: neutral words, behind
    /// `problem`'s mark when the state is one.
    #[must_use]
    pub fn report(mut self, text: impl Into<String>, problem: Option<Problem>) -> Self {
        self.report = Some((text.into(), problem));
        self.shorter = None;
        self
    }

    /// What the page reports at the bar's right end as one fact that is
    /// never cut, in `forms` from the longest to the shortest: the first
    /// that fits stands whole, the first one on hover when a shorter one
    /// stands, and nothing stands when none fits. A count cut short reads
    /// as another count: "1 of 48" must never read "1 of 4".
    #[must_use]
    pub fn fact(mut self, forms: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut forms = forms.into_iter().map(Into::into);
        self.report = forms.next().map(|first| (first, None));
        self.shorter = Some(forms.collect());
        self
    }

    /// Lay the bar across the visible width, its title, count and filter
    /// first and `controls` after them, left to right, then the report into
    /// what they leave. Returns what `controls` returned.
    pub fn show<R>(self, ui: &mut Ui, controls: impl FnOnce(&mut Ui) -> R) -> R {
        self.lay(ui, controls, None::<fn(&mut Ui)>)
    }

    /// As [`Self::show`], with `end` at the bar's right end, right to left.
    /// `controls` stand in what `end` leaves them, so none reaches under it.
    pub fn show_with_end<R>(
        self,
        ui: &mut Ui,
        controls: impl FnOnce(&mut Ui) -> R,
        end: impl FnOnce(&mut Ui),
    ) -> R {
        self.lay(ui, controls, Some(end))
    }

    fn lay<R>(
        self,
        ui: &mut Ui,
        controls: impl FnOnce(&mut Ui) -> R,
        end: Option<impl FnOnce(&mut Ui)>,
    ) -> R {
        let t = Tokens::get(ui.ctx());
        let bar = ui.next_auto_id().with("page-bar");
        // The end's width as it was last drawn, which the controls stand
        // clear of.
        let held = ui
            .ctx()
            .data(|data| data.get_temp::<f32>(end_width_id(bar)));
        // The visible width, not the content's: a bar inside a wider scroll
        // still ends at the pane's edge, its report in sight.
        let width = ui
            .available_rect_before_wrap()
            .intersect(ui.clip_rect())
            .width()
            .max(1.0);
        let height = if let Some(height) = self.height {
            height
        } else if self.compact {
            compact_page_bar_height(ui)
        } else {
            page_bar_height(ui)
        };
        // The height every control on a compact bar stands at: a standard
        // kit control takes its height from the row it stands in.
        let control = self.compact.then(|| compact_height(&t.metrics));
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - RULE * 0.5,
            Stroke::new(RULE, t.color.border),
        );
        // Above the rule's row: a left-to-right child centres each control
        // in its whole height, whatever the control's own height, where a
        // `horizontal` row would centre it in one control's height and hang
        // a taller one off its middle.
        let inner = Rect::from_min_max(
            pos2(rect.left() + PANEL_INSET, rect.top()),
            pos2(rect.right() - PANEL_INSET, rect.bottom() - RULE),
        );
        let mut end = end;
        // An end not measured yet is laid first, so the controls know the
        // room it leaves them; once measured it comes after them, as it
        // reads.
        let end_width = match (held, end.is_some()) {
            (Some(held), true) => held,
            (None, true) => end
                .take()
                .map_or(0.0, |end| lay_end(ui, bar, inner, control, end)),
            (_, false) => 0.0,
        };
        let controls_end = if end_width > 0.0 {
            (inner.right() - end_width - PAGE_BAR_GAP).max(inner.left())
        } else {
            inner.right()
        };
        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .id(bar.with("controls"))
                .max_rect(Rect::from_x_y_ranges(
                    inner.left()..=controls_end,
                    inner.y_range(),
                ))
                .layout(Layout::left_to_right(Align::Center)),
        );
        row.set_clip_rect(inner.intersect(ui.clip_rect()));
        row.spacing_mut().item_spacing.x = PAGE_BAR_GAP;
        if let Some(control) = control {
            row.spacing_mut().interact_size.y = control;
        }
        let Self {
            title,
            count,
            filter,
            report,
            shorter,
            compact: _,
            height: _,
        } = self;
        if let Some(title) = title {
            row.label(
                RichText::new(title)
                    .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
                    .color(t.color.text),
            );
        }
        if let Some(count) = count {
            row.label(
                RichText::new(count)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_dim),
            );
        }
        let filtered = filter.is_some();
        if let Some((filter, query)) = filter {
            let wanted = ui
                .ctx()
                .data(|data| data.get_temp::<f32>(controls_width_id(bar)));
            filter.show_beside(&mut row, query, wanted);
        }
        let controls_left = row.cursor().left();
        ui.ctx()
            .data_mut(|data| data.insert_temp(short_id(), 0.0_f32));
        let shown = controls(&mut row);
        let short = ui
            .ctx()
            .data_mut(|data| data.remove_temp::<f32>(short_id()))
            .unwrap_or(0.0);
        if filtered {
            keep_controls_width(ui, bar, row.min_rect().right() - controls_left, short);
        }
        if let Some(end) = end {
            let drawn = lay_end(ui, bar, inner, control, end);
            if (drawn - end_width).abs() > 0.5 {
                // The end changed width since it was measured: where the
                // controls reached under it, the bar is laid out again
                // before it is shown, and otherwise on the next frame.
                if row.min_rect().right() > inner.right() - drawn - PAGE_BAR_GAP + 0.5 {
                    ui.ctx()
                        .request_discard("a page bar's controls reached under its end");
                } else {
                    ui.ctx().request_repaint();
                }
            }
        }
        if let Some((text, problem)) = &report {
            let used = row.min_rect();
            let left = if used.width() > 0.0 {
                used.right() + PAGE_BAR_GAP
            } else {
                inner.left()
            };
            let line = Rect::from_x_y_ranges(left..=controls_end.max(left), inner.y_range());
            paint_report(ui, line, (text, shorter.as_deref()), *problem);
        }
        shown
    }
}

/// Lay a bar's `end` at the right of `inner`, right to left, its controls
/// at `control`'s height where the bar is compact, and keep its width for the
/// frames after. Returns that width.
fn lay_end(
    ui: &mut Ui,
    bar: Id,
    inner: Rect,
    control: Option<f32>,
    end: impl FnOnce(&mut Ui),
) -> f32 {
    let mut tail = ui.new_child(
        egui::UiBuilder::new()
            .id(bar.with("end"))
            .max_rect(inner)
            .layout(Layout::right_to_left(Align::Center)),
    );
    tail.set_clip_rect(inner.intersect(ui.clip_rect()));
    tail.spacing_mut().item_spacing.x = PAGE_BAR_GAP;
    if let Some(control) = control {
        tail.spacing_mut().interact_size.y = control;
    }
    end(&mut tail);
    let drawn = tail.min_rect().width();
    ui.ctx()
        .data_mut(|data| data.insert_temp(end_width_id(bar), drawn));
    drawn
}

/// Where a bar keeps its end's width.
fn end_width_id(bar: Id) -> Id {
    bar.with("end width")
}

/// Where a bar keeps the width its controls want, which its filter leaves
/// them on the next layout.
fn controls_width_id(bar: Id) -> Id {
    bar.with("controls width")
}

/// Where the bar being laid out adds up how much narrower than their
/// content its controls stand.
fn short_id() -> Id {
    Id::new("page-bar.controls short")
}

/// Keep the width the controls of `bar` want: the `drawn` width and what
/// they stood `short` of. When that changed while a control stood short,
/// the bar is laid out again before it is shown, its filter narrower.
fn keep_controls_width(ui: &Ui, bar: Id, drawn: f32, short: f32) {
    let wanted = drawn.max(0.0) + short;
    let held = ui.ctx().data_mut(|data| {
        let held = data.get_temp::<f32>(controls_width_id(bar));
        data.insert_temp(controls_width_id(bar), wanted);
        held
    });
    if held.is_none_or(|held| (held - wanted).abs() > 0.5) {
        if short > 0.5 {
            ui.ctx()
                .request_discard("a page bar's filter gives up width to a control after it");
        } else {
            ui.ctx().request_repaint();
        }
    }
}

/// Tell the page bar being laid out that a control on it stands `points`
/// narrower than its content, so the bar's filter gives up that much width
/// to it, down to the filter's least.
pub(crate) fn page_bar_short_by(ui: &Ui, points: f32) {
    if points <= 0.0 {
        return;
    }
    ui.ctx().data_mut(|data| {
        if let Some(short) = data.get_temp::<f32>(short_id()) {
            data.insert_temp(short_id(), short + points);
        }
    });
}

fn report_font() -> egui::FontId {
    theme::mono(tokens::FS_0, FontWeight::Regular)
}

/// What joins a report's facts.
const JOIN: &str = " \u{b7} ";

/// What of a report fits in `room`. A report is facts joined by " · ", the
/// one that matters most last ("9 dependencies · 1 problem"): it gives way a
/// whole fact at a time from the front, so no word is cut while a shorter
/// report would fit, and only a last fact too wide alone is elided, at a
/// word: a figure is never cut, so "1 of 48" never reads as "1 of 4".
fn fitted_report(ui: &Ui, text: &str, font: &egui::FontId, room: f32) -> String {
    let width = |words: &str| {
        ui.painter()
            .layout_no_wrap(words.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    let mut rest = text;
    loop {
        if width(rest) <= room {
            return rest.to_owned();
        }
        match rest.split_once(JOIN) {
            Some((_, later)) => rest = later,
            None => return elide_at_words(ui, rest, font, room),
        }
    }
}

/// The first of `text` and its `shorter` forms that fits whole in `room`,
/// or none.
fn whole_form<'f>(
    ui: &Ui,
    text: &'f str,
    shorter: &'f [String],
    font: &egui::FontId,
    room: f32,
) -> Option<&'f str> {
    std::iter::once(text)
        .chain(shorter.iter().map(String::as_str))
        .find(|form| {
            ui.painter()
                .layout_no_wrap((*form).to_owned(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
                <= room
        })
}

/// The report, right-aligned on `line`, fitted to what is left with the
/// whole text on hover: a fact with `shorter` forms in the first that fits
/// whole, or not at all. A problem's mark stands before the last fact, the
/// one that matters and the one a cut report keeps, not before the whole:
/// "used for runs · ✕ 1 of 6 instances unbound" does not read as "not used
/// for runs".
fn paint_report(
    ui: &mut Ui,
    line: Rect,
    (text, shorter): (&str, Option<&[String]>),
    problem: Option<Problem>,
) {
    let t = Tokens::get(ui.ctx());
    let font = report_font();
    let mark = if problem.is_some() {
        PROBLEM_MARK_ADVANCE
    } else {
        0.0
    };
    let room = (line.width() - mark).max(0.0);
    let words = match shorter {
        Some(shorter) => whole_form(ui, text, shorter, &font, room)
            .map(str::to_owned)
            .unwrap_or_default(),
        None => fitted_report(ui, text, &font, room),
    };
    if words.is_empty() {
        return;
    }
    let elided = words != text;
    let (before, last) = match words.rsplit_once(JOIN) {
        Some((before, last)) => (format!("{before}{JOIN}"), last.to_owned()),
        None => (String::new(), words),
    };
    let before = ui
        .painter()
        .layout_no_wrap(before, font.clone(), t.color.text_dim);
    let last = ui.painter().layout_no_wrap(last, font, t.color.text_dim);
    let width = before.size().x + mark + last.size().x;
    let place = Rect::from_x_y_ranges((line.right() - width)..=line.right(), line.y_range());
    let response = ui.interact(place, ui.id().with("page-bar.report"), Sense::hover());
    let announcement = problem.map_or_else(|| text.to_owned(), |problem| problem.announce(text));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announcement)
    });
    if elided {
        let _ = response.on_hover_text(text);
    }
    let mark_left = place.left() + before.size().x;
    if let Some(problem) = problem {
        paint_problem_mark(
            ui.painter(),
            Rect::from_center_size(
                pos2(mark_left + PROBLEM_MARK_SIDE * 0.5, place.center().y),
                vec2(PROBLEM_MARK_SIDE, PROBLEM_MARK_SIDE),
            ),
            problem,
        );
    }
    let top = |galley: &egui::Galley| place.center().y - galley.size().y * 0.5;
    let before_at = pos2(place.left(), top(&before));
    let last_at = pos2(mark_left + mark, top(&last));
    ui.painter().galley(before_at, before, t.color.text_dim);
    ui.painter().galley(last_at, last, t.color.text_dim);
}

/// A page bar's filter: the kit's [`search_field`], keeping only the rows
/// whose words hold what it holds. Its mark, or Escape, empties it.
#[derive(Debug, Clone, Copy)]
pub struct PageBarFilter<'a> {
    id: Id,
    name: &'a str,
    hint: &'a str,
}

impl<'a> PageBarFilter<'a> {
    /// A filter that assistive technology calls `name`, hinting "Filter…".
    #[must_use]
    pub fn new(id_salt: impl Hash + std::fmt::Debug, name: &'a str) -> Self {
        Self {
            id: Id::new(("page-bar.filter", id_salt)),
            name,
            hint: "Filter\u{2026}",
        }
    }

    /// The faint words the empty field shows in place of "Filter…".
    #[must_use]
    pub const fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }

    pub fn show(self, ui: &mut Ui, query: &mut String) -> Response {
        self.show_beside(ui, query, None)
    }

    /// As [`Self::show`], leaving the controls after it the `controls` width
    /// they want, as far as the filter's least allows.
    fn show_beside(self, ui: &mut Ui, query: &mut String, controls: Option<f32>) -> Response {
        let room = ui.available_width();
        let least = FILTER_MIN_WIDTH.min(room);
        let mut width = FILTER_WIDTH.min(room * FILTER_SHARE).max(least);
        if let Some(controls) = controls {
            width = width.min((room - PAGE_BAR_GAP - controls).max(least));
        }
        search_field(ui, self.id, self.name, self.hint, width.max(1.0), query)
    }
}

/// How wide a page bar stands with its `title`, its `count`, its filter
/// where it has one at the width it takes when the bar has room for it, and
/// `controls` wide of controls after them, each whole: a page that sizes a
/// pane to what it holds measures the pane's bar with it.
#[must_use]
pub fn page_bar_width(
    ui: &Ui,
    title: Option<&str>,
    count: Option<&str>,
    filter: bool,
    controls: f32,
) -> f32 {
    let words = |text: &str, font| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    let mut lead = Vec::new();
    if let Some(title) = title {
        lead.push(words(
            title,
            theme::sans(tokens::FS_1, FontWeight::SemiBold),
        ));
    }
    if let Some(count) = count {
        lead.push(words(count, theme::sans(tokens::FS_0, FontWeight::Regular)));
    }
    let lead = lead.iter().map(|width| width + PAGE_BAR_GAP).sum::<f32>();
    // The filter takes its width only from a room it takes no more than its
    // share of.
    let rest = if filter {
        let after = if controls > 0.0 {
            PAGE_BAR_GAP + controls
        } else {
            0.0
        };
        (FILTER_WIDTH + after).max(FILTER_WIDTH / FILTER_SHARE)
    } else {
        controls
    };
    2.0 * PANEL_INSET + lead + rest
}

/// Give the filter a page bar draws under `id_salt` the keyboard, with what it
/// holds selected, so the next word typed starts a new filter.
pub fn focus_page_bar_filter(ctx: &egui::Context, id_salt: impl Hash + std::fmt::Debug) {
    let id = Id::new(("page-bar.filter", id_salt));
    ctx.memory_mut(|memory| memory.request_focus(id));
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(usize::MAX),
        )));
    egui::TextEdit::store_state(ctx, id, state);
}

/// A page bar's kind select: the page's "any" choice first, then each kind,
/// wide enough to say its longest choice whole. Returns the index picked.
pub fn page_bar_kind(
    ui: &mut Ui,
    id_salt: &str,
    name: &str,
    choices: &[String],
    selected: usize,
) -> Option<usize> {
    let shown = choices.get(selected).map_or("", String::as_str);
    let width = select_width(ui, choices);
    select(ui, id_salt, name, shown, choices, width)
}

#[cfg(test)]
mod tests;
