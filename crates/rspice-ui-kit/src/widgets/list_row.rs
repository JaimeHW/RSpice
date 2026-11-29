//! A compact list row: one line naming one thing in a list a page or a
//! navigator reads down, such as a test, a page or a catalogue item.
//!
//! The row the reader has open takes the subtle amber a selected table row
//! takes, across the list's full width, and its name stands in full ink and
//! semibold, every other name dim; no outline or chip marks it, and any other
//! row takes only the pointer's hover. What leads the name, a check
//! box for whether the thing takes part or a glyph for its kind, stands on
//! the inset; what the row reports, a count or a short state, stands at the
//! right end in faint mono, behind a problem's mark when it is one.

use egui::{Rect, Response, Sense, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2};

use super::{
    CHECK_BOX_SIDE, CheckState, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, paint_check_box,
    paint_problem_mark,
};
use crate::panels::{WorkbenchIcon, elide_text, panel_bleed, panel_inset};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// The side of the lead's slot: a navigator glyph's.
const LEAD_SIDE: f32 = 15.0;
/// From the lead's slot to the name, and from the name to what follows it.
const LEAD_GAP: f32 = 8.0;

/// What stands before a row's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListLead {
    /// A check box, ticked while true: whether the thing takes part. It is a
    /// target of its own.
    Check(bool),
    /// A glyph for the thing's kind.
    Glyph(WorkbenchIcon),
}

/// What a [`ListRow`] reported this frame.
pub struct ListRowResponse {
    /// The row's own response: a click opens what it names.
    pub response: Response,
    /// The state the reader asked the lead's check box for, when they
    /// pressed it.
    pub checked: Option<bool>,
}

/// One compact row of a list.
#[derive(Debug, Clone, Copy)]
pub struct ListRow<'a> {
    label: &'a str,
    lead: Option<ListLead>,
    meta: Option<&'a str>,
    problem: Option<Problem>,
    open: bool,
}

impl<'a> ListRow<'a> {
    /// A row naming `label`.
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            lead: None,
            meta: None,
            problem: None,
            open: false,
        }
    }

    /// A check box before the name, ticked while `on`.
    #[must_use]
    pub const fn check(mut self, on: bool) -> Self {
        self.lead = Some(ListLead::Check(on));
        self
    }

    /// `glyph` before the name: what kind of thing the row names.
    #[must_use]
    pub const fn glyph(mut self, glyph: WorkbenchIcon) -> Self {
        self.lead = Some(ListLead::Glyph(glyph));
        self
    }

    /// What the row reports at its right end: a count, a short state.
    #[must_use]
    pub const fn meta(mut self, meta: &'a str) -> Self {
        self.meta = Some(meta);
        self
    }

    /// A problem's mark before the report, or alone at the right end; the
    /// report says what the problem is.
    #[must_use]
    pub const fn problem(mut self, problem: Option<Problem>) -> Self {
        self.problem = problem;
        self
    }

    /// The row names what the page has open.
    #[must_use]
    pub const fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Lay the row across the available width.
    pub fn show(self, ui: &mut Ui) -> ListRowResponse {
        let t = Tokens::get(ui.ctx());
        let inset = panel_inset(ui);
        let height = if t.metrics.is_touch() {
            t.metrics.touch_target()
        } else {
            t.metrics.row_h
        };
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(1.0), height), Sense::click());
        let spoken = {
            let words = self.meta.map_or_else(
                || self.label.to_owned(),
                |meta| format!("{}, {meta}", self.label),
            );
            match self.problem {
                Some(problem) => problem.announce(&words),
                None => words,
            }
        };
        response.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::SelectableLabel,
                ui.is_enabled(),
                self.open,
                &spoken,
            )
        });
        let mut checked = None;
        if ui.is_rect_visible(rect) {
            if self.open {
                ui.painter()
                    .rect_filled(panel_bleed(ui, rect), 0.0, t.color.accent_dim);
            } else if response.contains_pointer() {
                ui.painter()
                    .rect_filled(panel_bleed(ui, rect), 0.0, t.color.bg_hover);
            }
            let ink = if self.open {
                t.color.text
            } else {
                t.color.text_dim
            };
            let mut left = rect.left() + inset;
            if let Some(lead) = self.lead {
                let slot = Rect::from_min_size(
                    pos2(left, rect.center().y - LEAD_SIDE * 0.5),
                    Vec2::splat(LEAD_SIDE),
                );
                match lead {
                    ListLead::Check(on) => {
                        checked = lead_check(ui, response.id, (rect, slot), on, self.label);
                    }
                    ListLead::Glyph(glyph) => glyph.paint(ui.painter(), slot, ink),
                }
                left = slot.right() + LEAD_GAP;
            }
            let mut right = rect.right() - inset;
            if let Some(meta) = self.meta {
                let galley = ui.painter().layout_no_wrap(
                    meta.to_owned(),
                    theme::mono(tokens::FS_0, FontWeight::Regular),
                    t.color.text_faint,
                );
                right -= galley.size().x;
                ui.painter().galley(
                    pos2(right, rect.center().y - galley.size().y * 0.5),
                    galley,
                    t.color.text_faint,
                );
            }
            if let Some(problem) = self.problem {
                let gap = if self.meta.is_some() {
                    PROBLEM_MARK_ADVANCE - PROBLEM_MARK_SIDE
                } else {
                    0.0
                };
                right -= gap + PROBLEM_MARK_SIDE;
                paint_problem_mark(
                    ui.painter(),
                    Rect::from_min_size(
                        pos2(right, rect.center().y - PROBLEM_MARK_SIDE * 0.5),
                        Vec2::splat(PROBLEM_MARK_SIDE),
                    ),
                    problem,
                );
            }
            if self.meta.is_some() || self.problem.is_some() {
                right -= LEAD_GAP;
            }
            let weight = if self.open {
                FontWeight::SemiBold
            } else {
                FontWeight::Regular
            };
            let font = theme::sans(tokens::FS_1, weight);
            let shown = elide_text(ui, self.label, &font, (right - left).max(0.0));
            ui.painter().text(
                pos2(left, rect.center().y),
                egui::Align2::LEFT_CENTER,
                shown,
                font,
                ink,
            );
        }
        theme::paint_focus_ring(ui, &response, rect);
        ListRowResponse { response, checked }
    }
}

/// The lead's check box in `slot`: its target the box and the row's inset
/// before it, a press or Space asking for the other state.
fn lead_check(
    ui: &Ui,
    row_id: egui::Id,
    (row, slot): (Rect, Rect),
    on: bool,
    label: &str,
) -> Option<bool> {
    let target = Rect::from_x_y_ranges(row.left()..=slot.right() + LEAD_GAP * 0.5, row.y_range());
    let check = ui.interact(target, row_id.with("check"), Sense::click());
    check.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), on, label));
    paint_check_box(
        ui.painter(),
        Rect::from_center_size(slot.center(), Vec2::splat(CHECK_BOX_SIDE)),
        CheckState::from(on),
        ui.is_enabled(),
        check.hovered(),
    );
    theme::paint_focus_ring(ui, &check, target);
    check.clicked().then_some(!on)
}
