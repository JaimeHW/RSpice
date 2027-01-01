//! What the windows of the cloud have in common: their widths, their
//! sentences and the bar that shows how far something is.

use egui::{Context, Ui};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE,
    Problem, paint_problem_mark,
};

/// How wide a window with a form or a list is, one with a preview beside its
/// list, and a small one.
pub(crate) const WIDE: f32 = 640.0;
pub(crate) const WITH_PREVIEW: f32 = 960.0;
pub(crate) const SMALL: f32 = 460.0;

/// How long something is read before a window says so.
pub(crate) const QUIET: std::time::Duration = std::time::Duration::from_millis(300);

pub(crate) const BAR_HEIGHT: f32 = 4.0;

/// A small window about `says`.
pub(crate) fn small(title: &str, primary: &str, says: &str) -> Dialog<'static> {
    Dialog::new(title, primary)
        .description(says)
        .size(DialogSize::Confirmation)
        .width_from_content(SMALL)
}

/// A sentence in a small window.
pub(crate) fn sentence(ui: &mut Ui, words: &str) {
    let color = Tokens::get(ui.ctx()).color.text;
    ui.add(egui::Label::new(plain(words).color(color)).wrap());
}

/// A sentence under the first, which matters less.
pub(crate) fn second_sentence(ui: &mut Ui, words: &str) {
    ui.add_space(8.0);
    let color = Tokens::get(ui.ctx()).color.text_dim;
    ui.add(egui::Label::new(plain(words).color(color)).wrap());
}

pub(crate) fn plain(words: &str) -> egui::RichText {
    egui::RichText::new(words).font(theme::sans(tokens::FS_2, FontWeight::Regular))
}

/// What is in the way of what a window is for, across a body that runs to the
/// window's edges.
pub(crate) fn note(ui: &mut Ui, words: &str) {
    const AIR: f32 = 10.0;
    let t = Tokens::get(ui.ctx());
    let left = DIALOG_BODY_INSET + PROBLEM_MARK_ADVANCE;
    let galley = ui.painter().layout(
        words.to_owned(),
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text,
        (ui.available_width() - left - DIALOG_BODY_INSET).max(1.0),
    );
    let size = egui::vec2(ui.available_width(), galley.size().y + 2.0 * AIR);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let first_line = galley.rows.first().map_or(0.0, |row| row.rect().center().y);
    let mark = egui::Rect::from_center_size(
        rect.min
            + egui::vec2(
                DIALOG_BODY_INSET + PROBLEM_MARK_SIDE * 0.5,
                AIR + first_line,
            ),
        egui::Vec2::splat(PROBLEM_MARK_SIDE),
    );
    paint_problem_mark(ui.painter(), mark, Problem::Warning);
    let at = rect.min + egui::vec2(left, AIR);
    ui.painter().galley(at, galley, t.color.text);
    let said = Problem::Warning.announce(words);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &said));
}

/// Words beside or above a field that say what it is for.
pub(crate) fn faint(ui: &Ui, words: &str) -> egui::Label {
    let color = Tokens::get(ui.ctx()).color.text_faint;
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    egui::Label::new(egui::RichText::new(words).font(font).color(color))
}

/// Cut `text` after `most` characters.
pub(crate) fn keep_within(text: &mut String, most: usize) {
    if let Some((end, _)) = text.char_indices().nth(most) {
        text.truncate(end);
    }
}

/// A small window that shows how far something is.
pub(crate) struct Bar {
    pub title: &'static str,
    pub words: String,
    pub share: f32,
    pub button: &'static str,
}

impl Bar {
    pub(crate) fn show(&self, ctx: &Context, can_stop: bool) -> DialogChoice {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        small(self.title, self.button, &self.words)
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

/// How much of something is done, across the whole width.
pub(crate) fn bar(ui: &mut Ui, share: f32) {
    let response = parted_bar(ui, 0.0, share);
    let share = f64::from(share.clamp(0.0, 1.0));
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::new(egui::WidgetType::ProgressIndicator);
        info.value = Some(share * 100.0);
        info
    });
}

/// A bar whose first part is taken already. `added` comes on top of it.
pub(crate) fn parted_bar(ui: &mut Ui, taken: f32, added: f32) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let size = egui::vec2(ui.available_width(), BAR_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let part = |from: f32, to: f32| {
        let at = |share: f32| rect.left() + rect.width() * share.clamp(0.0, 1.0);
        egui::Rect::from_x_y_ranges(at(from)..=at(to), rect.y_range())
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, t.color.border);
    painter.rect_filled(part(0.0, taken + added), 2.0, t.color.accent);
    painter.rect_filled(part(0.0, taken), 2.0, t.color.text_faint);
    response
}
