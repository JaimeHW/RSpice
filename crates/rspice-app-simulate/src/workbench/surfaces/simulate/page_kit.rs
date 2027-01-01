//! Shared pieces for the Simulation Studio setup pages.
//!
//! Every setup page is a kit table, or a form over kit tables, flush to the
//! surface under Simulate's bar. What the pages and their forms still share
//! lives here: the tone a status or a cell's words take, a line of prose in
//! the studio's own type, the empty line a table shows, the list of commands a
//! control pops up and the switch a form row holds.

use egui::{Color32, Rect, Response, Sense, Ui, vec2};

use rspice_ui_kit::input::{CommandKeys, command_keys_claimed};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{MenuRowReason as _, Problem, context_menu_popup, paint_problem_mark};

use super::super::super::design_system::elide_text;

/// Horizontal padding inside a card.
pub(super) const CARD_PAD_X: f32 = 10.0;

/// What a card's status, or a single ledger cell, says beyond its words.
///
/// Text is neutral. The ink is one of the neutral ramp; a problem the reader
/// has to notice puts its mark in front of neutral text, and the mark is the
/// only colour. There is no success tone: success is the absence of a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The metadata register.
    Neutral,
    /// Secondary text: a label, a caption, prose beside a control. One step
    /// above [`Self::Neutral`], which is the metadata register.
    Dim,
    /// Primary text: the name a row exists to show.
    Text,
    /// Something to look at before relying on the result: a warning mark in
    /// front of neutral text.
    Warn,
    /// Something that stops the work: a failure mark in front of neutral text.
    Error,
    /// A failing verdict in a verdict column, painted in the error colour with
    /// no mark. Only the Specifications page's Result column is one.
    Fail,
}

/// Side of a problem mark set in front of a status or a cell, and the advance
/// from the mark's left edge to the text after it: read from the kit's own
/// row metrics.
use crate::ui::widgets::{PROBLEM_MARK_ADVANCE as MARK_ADVANCE, PROBLEM_MARK_SIDE as MARK_SIDE};

impl Tone {
    /// The colour the words are painted in.
    pub(super) fn color(self, ui: &Ui) -> Color32 {
        let c = Tokens::get(ui.ctx()).color;
        match self {
            Self::Neutral => c.text_faint,
            Self::Dim | Self::Warn | Self::Error => c.text_dim,
            Self::Text => c.text,
            Self::Fail => c.err,
        }
    }

    /// The mark in front of the words, when they state a problem.
    pub(super) fn problem(self) -> Option<Problem> {
        match self {
            Self::Warn => Some(Problem::Warning),
            Self::Error => Some(Problem::Failure),
            Self::Neutral | Self::Dim | Self::Text | Self::Fail => None,
        }
    }
}

/// One line of studio prose, in the studio's own type.
///
/// `ui.label` with a bare string or an unfonted `RichText` paints in egui's
/// default text style: 13 px of a family the theme assigns no weight to, which
/// is a step and a half above every caption beside it and a register the token
/// scale does not name, so a line drawn that way sits slightly larger than the
/// text beside it for no reason a reader could find.
///
/// Wrapped rather than elided: these are sentences, and half of one says less
/// than none. A problem sets its mark on the first line, in front of the words.
pub(crate) fn note_line(ui: &mut Ui, text: &str, tone: Tone) -> egui::Response {
    note_line_sensing(ui, text, tone, None)
}

/// The face and size a [`note_line`] is set in.
pub(super) fn note_font() -> egui::FontId {
    theme::sans(tokens::FS_0, FontWeight::Regular)
}

fn note_line_sensing(ui: &mut Ui, text: &str, tone: Tone, sense: Option<Sense>) -> egui::Response {
    let font = note_font();
    let color = tone.color(ui);
    let mut label =
        egui::Label::new(egui::RichText::new(text).font(font.clone()).color(color)).wrap();
    if let Some(sense) = sense {
        label = label.sense(sense);
    }
    let response = match tone.problem() {
        None => ui.add(label),
        Some(problem) => {
            let line_height = ui
                .painter()
                .layout_no_wrap("M".to_owned(), font, color)
                .size()
                .y;
            let response = ui
                .horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = MARK_ADVANCE - MARK_SIDE;
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(MARK_SIDE, line_height), Sense::hover());
                    paint_problem_mark(
                        ui.painter(),
                        Rect::from_center_size(rect.center(), vec2(MARK_SIDE, MARK_SIDE)),
                        problem,
                    );
                    ui.add(label)
                })
                .inner;
            let announced = problem.announce(text);
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
            });
            response
        }
    };
    // A line that takes a press is reached by Tab as well, so it shows where
    // the keyboard is the way the page's other controls do. A press never
    // frames it, only focus that Tab moved here.
    if sense.is_some() && theme::focus_is_visible(ui.ctx(), &response) {
        theme::paint_focus_ring(ui, &response, response.rect);
    }
    response
}

/// Whether a paste on this page is its table's: no text field, window or
/// other part that takes a paste itself has the keyboard. A table without a
/// row cannot hold it, and after a press in the list of pages that list does.
pub(super) fn paste_is_the_pages(ui: &Ui) -> bool {
    let ctx = ui.ctx();
    let taken = match command_keys_claimed(ctx) {
        Some(CommandKeys::Only(keys)) => keys.contains(&egui::Key::V),
        Some(CommandKeys::All) => true,
        None => false,
    };
    !taken
        && !ctx.text_edit_focused()
        && ctx.memory(|memory| memory.allows_interaction(ui.layer_id()))
}

/// The menu of the page below the last row of `table`, just drawn, and so of
/// all of it where the table has no row: Paste, greyed for `refusal`. Whether
/// the reader chose it.
pub(super) fn paste_menu_below(ui: &Ui, table: &str, refusal: Option<&str>) -> bool {
    let below = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    if !below.is_positive() {
        return false;
    }
    // Tab does not stop here: the keyboard has Ctrl+V.
    let place = ui.interact(below, ui.id().with((table, "below")), Sense::CLICK);
    let mut chosen = false;
    context_menu_popup(&place).show(|ui| {
        let paste = egui::Button::new("Paste").shortcut_text("Ctrl+V");
        let paste = ui.add_enabled(refusal.is_none(), paste);
        chosen = paste.clicked();
        if let Some(refusal) = refusal {
            paste.menu_row_reason(refusal);
        }
    });
    chosen
}

/// A table's empty state: one line where its rows would be, saying why there
/// are none. Returns its response, so the line can carry the rest on hover.
pub(super) fn card_empty(ui: &mut Ui, text: &str) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: CARD_PAD_X as i8,
            right: CARD_PAD_X as i8,
            top: 8,
            bottom: 9,
        })
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(text)
                        .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                        .color(t.color.text_faint),
                )
                .truncate(),
            )
        })
        .inner
}

/// Paint text clipped to a rect, eliding rather than overflowing its cell.
pub(super) fn paint_text(ui: &Ui, rect: Rect, text: &str, font: egui::FontId, color: Color32) {
    if !ui.is_rect_visible(rect) || rect.width() <= 0.0 {
        return;
    }
    let shown = elide_text(ui, text, &font, rect.width());
    ui.painter().text(
        egui::pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        font,
        color,
    );
}

/// A bare on/off control for a cell whose row already names it.
///
/// The two tables that carry a boolean per row — the resolved point table's
/// include column and the variable importer's accept column — state the
/// subject in the cells beside the control, so a switch with a label of its
/// own would repeat what the row has already said. The same holds for a form
/// field, where the caption is painted above the cell the control fills.
///
/// It still has to *announce* one. A self-painted control publishes only what
/// it is given, and a column of controls that publish nothing is a column a
/// reader cannot tell apart — which is what twenty-seven nameless tick boxes
/// in the point table were. `name` is that announcement and there is no
/// spelling of this that omits it.
///
/// Returns the response so a caller can hang the row's own tooltip on it;
/// [`egui::Response::changed`] is set exactly when the reader moved the value.
pub(super) fn switch_cell(ui: &mut Ui, name: &str, value: &mut bool) -> Response {
    use super::ANALYSIS_SWITCH_WIDTH as SWITCH_W;

    let t = Tokens::get(ui.ctx());
    let (rect, mut response) =
        ui.allocate_exact_size(vec2(SWITCH_W, t.metrics.ctl_h), Sense::click());
    // The enabled bit is read once and carried into the paint, the toggle and
    // the announcement alike: a self-painted control gets none of egui's
    // disabled styling, and its response still reports clicks inside a
    // disabled `Ui`.
    let enabled = ui.is_enabled();
    if enabled && response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    super::paint_switch(
        ui,
        rect.center(),
        *value,
        enabled && response.hovered(),
        rect,
    );
    let announced = *value;
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, announced, name)
    });
    theme::paint_focus_ring(ui, &response, rect);
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}
