//! The Verify navigator's flow rows: one view or run a row, on one line —
//! the mark of what it found, its name, and the result right-aligned.

use super::verify::{FlowMark, VerificationFlowPresentation};
use super::*;
use egui::Ui;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    Outcome, PROBLEM_MARK_SIDE, paint_busy_mark, paint_outcome_mark, paint_problem_mark,
};

/// The centre of the lead mark, in from the row's left edge.
const MARK_CENTRE: f32 = 17.5;
/// The least room between the name and the result.
const RESULT_GAP: f32 = 12.0;

pub(super) fn flow_row(
    ui: &mut Ui,
    flow: &VerificationFlowPresentation,
    selected: bool,
) -> egui::Response {
    let VerificationFlowPresentation {
        label,
        result,
        nothing,
        sentence,
        mark,
    } = flow;
    let t = Tokens::get(ui.ctx());
    let height = if t.metrics.is_touch() {
        t.metrics.touch_target()
    } else {
        t.metrics.row_h
    };
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        let spoken = format!("{label}. {result}");
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            match mark {
                FlowMark::Problem(problem) => problem.announce(&spoken),
                _ => spoken,
            },
        )
    });
    if selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if selected {
                t.color.accent_dim
            } else {
                t.color.bg_hover
            },
        );
    }
    if selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + 2.0, rect.bottom())),
            0.0,
            t.color.accent,
        );
    }
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        egui::Stroke::new(1.0, t.color.border),
    );
    // The lead mark says what the view or run found; there is no tinted disc
    // behind it.
    let lead = egui::Rect::from_center_size(
        egui::pos2(rect.left() + MARK_CENTRE, rect.center().y),
        egui::Vec2::splat(PROBLEM_MARK_SIDE),
    );
    match *mark {
        FlowMark::Problem(problem) => paint_problem_mark(ui.painter(), lead, problem),
        FlowMark::Passed => paint_outcome_mark(ui.painter(), lead, Outcome::Passed),
        FlowMark::Nothing => paint_outcome_mark(ui.painter(), lead, Outcome::NotRun),
        FlowMark::Busy => paint_busy_mark(ui.painter(), lead),
    }
    // The name never gives way; the result gives up its left end first.
    let name = ui.painter().layout_no_wrap(
        label.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Medium),
        t.color.text,
    );
    let text_left = rect.left() + FLOW_TEXT_LEFT;
    let text_right = rect.right() - crate::ui::panels::panel_inset(ui);
    let clip = egui::Rect::from_x_y_ranges(text_left..=text_right, rect.y_range());
    let painter = ui.painter().with_clip_rect(clip);
    let name_right = text_left + name.size().x;
    painter.galley(
        egui::pos2(text_left, rect.center().y - name.size().y * 0.5),
        name,
        t.color.text,
    );
    let ink = if *nothing {
        t.color.text_faint
    } else {
        t.color.text_dim
    };
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let room = text_right - (name_right + RESULT_GAP);
    let shown = elide_front(ui, result, &font, room);
    if !shown.is_empty() {
        let galley = ui.painter().layout_no_wrap(shown, font, ink);
        painter.galley(
            egui::pos2(
                text_right - galley.size().x,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            ink,
        );
    }
    theme::paint_focus_ring(ui, &response, rect);
    if sentence.is_empty() {
        response
    } else {
        response.on_hover_text(sentence)
    }
}

/// `text`, or as much of its end as fits `room` after an ellipsis.
fn elide_front(ui: &Ui, text: &str, font: &egui::FontId, room: f32) -> String {
    let width = |words: &str| {
        ui.painter()
            .layout_no_wrap(words.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    if room <= 0.0 {
        return String::new();
    }
    if width(text) <= room {
        return text.to_owned();
    }
    let starts = text.char_indices().map(|(at, _)| at).skip(1);
    starts
        .map(|at| format!("\u{2026}{}", text[at..].trim_start()))
        .find(|tail| width(tail) <= room)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
