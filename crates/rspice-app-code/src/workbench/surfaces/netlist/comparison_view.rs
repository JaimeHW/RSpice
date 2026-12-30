//! The comparison tab's body: the lines of two texts as one list, each
//! marked as both texts' line, the first's only (−) or the second's only
//! (+), with its number in each text it is in. A quiet row stands for the
//! lines between two changed regions that neither shows. The tab and the
//! inspector name the two texts; where the comparison is of several files, a
//! heading names each above its lines.

use egui::{Align2, Color32, Rect, Sense, Stroke, Ui, vec2};
use rspice_ui_kit::arranged::Noted as _;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::workbench::documents::netlist_document::{DiffLine, diff_lines};
use crate::workbench::text_editor::editor_font;

/// The rows of the comparison `diff`, each with the one-based line of it the
/// row was read from: the line the outline's changed regions go to. A
/// region's start is a row, the lines left out before it, only after another
/// region of the same file.
pub(crate) fn diff_rows(diff: &str) -> Vec<(usize, DiffLine<'_>)> {
    let mut after_a_region = false;
    diff_lines(diff)
        .filter(|(_, line)| match line {
            DiffLine::Region => std::mem::replace(&mut after_a_region, true),
            DiffLine::File(_) => {
                after_a_region = false;
                true
            }
            _ => true,
        })
        .collect()
}

/// Draw the comparison `diff` in the rest of `ui`, and bring the row read
/// from diff line `reveal` into view when the outline asked for one.
pub(crate) fn show(ui: &mut Ui, diff: &str, reveal: Option<usize>) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let rows = diff_rows(diff);
    let size = editor_font::text_size(ui.ctx());
    let font = theme::mono(size, FontWeight::Regular);
    let row_height = editor_font::line_height(size);
    let char_width = ui
        .painter()
        .layout_no_wrap("0".to_owned(), font.clone(), Color32::PLACEHOLDER)
        .size()
        .x
        .max(1.0);
    let highest = rows
        .iter()
        .map(|(_, row)| match *row {
            DiffLine::Both { left, right, .. } => left.max(right),
            DiffLine::Removed { left, .. } => left,
            DiffLine::Added { right, .. } => right,
            DiffLine::File(_) | DiffLine::Region | DiffLine::Said(_) => 0,
        })
        .max()
        .unwrap_or(1);
    let digits = highest.to_string().len().max(3) as f32;
    let number_column = digits * char_width + 2.0 * NUMBER_PADDING;
    let gutter = 2.0 * number_column + MARK_COLUMN;
    let widest = rows
        .iter()
        .map(|(_, row)| match row {
            DiffLine::Both { text, .. }
            | DiffLine::Removed { text, .. }
            | DiffLine::Added { text, .. }
            | DiffLine::Said(text) => text.chars().count(),
            DiffLine::File(_) | DiffLine::Region => 0,
        })
        .max()
        .unwrap_or(0) as f32;
    let content_width = gutter + CODE_PADDING + widest * char_width + CODE_PADDING;

    let mut area = egui::ScrollArea::both()
        .id_salt("workbench.netlist.comparison")
        .auto_shrink([false, false]);
    if let Some(line) = reveal
        && let Some(index) = rows.iter().position(|(at, _)| *at >= line)
    {
        area = area.vertical_scroll_offset((index as f32 * row_height - row_height).max(0.0));
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        area.show_rows(ui, row_height, rows.len(), |ui, range| {
            let width = content_width.max(ui.available_width());
            for (_, row) in &rows[range] {
                let (rect, _) = ui.allocate_exact_size(vec2(width, row_height), Sense::hover());
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let painter = ui.painter();
                let gutter_right = rect.left() + gutter;
                // A row between two rules, on the ground of the page's headers.
                let band = |ground| {
                    painter.rect_filled(rect, 0.0, ground);
                    let rule = Stroke::new(1.0, c.border);
                    painter.hline(rect.x_range(), rect.top() + 0.5, rule);
                    painter.hline(rect.x_range(), rect.bottom() - 0.5, rule);
                };
                let mut colour = c.text;
                let (left, right, mark, text, wash, ink) = match *row {
                    DiffLine::Both { left, right, text } => {
                        (Some(left), Some(right), "", text, None, c.text_faint)
                    }
                    DiffLine::Said(text) => {
                        colour = c.text_dim;
                        (None, None, "", text, None, c.text_faint)
                    }
                    DiffLine::Removed { left, text, .. } => (
                        Some(left),
                        None,
                        "\u{2212}",
                        text,
                        Some(c.err.gamma_multiply(WASH)),
                        c.err,
                    ),
                    DiffLine::Added { right, text } => (
                        None,
                        Some(right),
                        "+",
                        text,
                        Some(c.ok.gamma_multiply(WASH)),
                        c.ok,
                    ),
                    DiffLine::File(name) => {
                        band(c.bg_elevated);
                        painter.text(
                            egui::pos2(rect.left() + NUMBER_PADDING, rect.center().y),
                            Align2::LEFT_CENTER,
                            name,
                            theme::sans(crate::ui::tokens::FS_0, FontWeight::SemiBold),
                            c.text,
                        );
                        continue;
                    }
                    DiffLine::Region => {
                        band(c.bg_panel);
                        painter.text(
                            egui::pos2(rect.left() + number_column, rect.center().y),
                            Align2::CENTER_CENTER,
                            "\u{22ef}",
                            font.clone(),
                            c.text_faint,
                        );
                        continue;
                    }
                };
                if let Some(wash) = wash {
                    painter.rect_filled(rect, 0.0, wash);
                }
                for (number, column_right) in [
                    (left, rect.left() + number_column),
                    (right, rect.left() + 2.0 * number_column),
                ] {
                    if let Some(number) = number {
                        painter.text(
                            egui::pos2(column_right - NUMBER_PADDING, rect.center().y),
                            Align2::RIGHT_CENTER,
                            number.to_string(),
                            font.clone(),
                            c.text_faint,
                        );
                    }
                }
                painter.text(
                    egui::pos2(gutter_right - MARK_COLUMN / 2.0, rect.center().y),
                    Align2::CENTER_CENTER,
                    mark,
                    font.clone(),
                    ink,
                );
                painter.vline(gutter_right, rect.y_range(), Stroke::new(1.0, c.border));
                painter
                    .with_clip_rect(Rect::from_min_max(
                        egui::pos2(gutter_right + 1.0, rect.top()),
                        rect.right_bottom(),
                    ))
                    .text(
                        egui::pos2(gutter_right + CODE_PADDING, rect.center().y),
                        Align2::LEFT_CENTER,
                        text,
                        font.clone(),
                        colour,
                    );
            }
        })
        .noted(ui.ctx());
    });
}

/// The air either side of a line number in its column.
const NUMBER_PADDING: f32 = 6.0;
/// The column the + and − marks stand in.
const MARK_COLUMN: f32 = 16.0;
/// The air between the gutter and the text.
const CODE_PADDING: f32 = 8.0;
/// How strongly a line only one text has is washed with its mark's colour.
const WASH: f32 = 0.12;

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "--- amp.cir on disk\n+++ amp.cir in RSpice\n@@ -1,3 +1,3 @@\n * amp\n-R1 in out 10k\n+R1 in out 22k\n C1 out 0 1n\n@@ -10,2 +10,3 @@\n .tran 1u 5m\n+.probe v(out)\n .end\n\\ No newline at end of file\n";

    /// The lines naming the two texts are not rows; each line is numbered
    /// in the texts it is in; and the second region is set off from the
    /// first by a gap, its numbers starting where its header says.
    #[test]
    fn a_comparison_numbers_each_line_in_both_texts_and_drops_the_headers() {
        let rows = diff_rows(DIFF)
            .into_iter()
            .map(|(_, row)| row)
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                DiffLine::Both {
                    left: 1,
                    right: 1,
                    text: "* amp"
                },
                DiffLine::Removed {
                    left: 2,
                    right: 2,
                    text: "R1 in out 10k"
                },
                DiffLine::Added {
                    right: 2,
                    text: "R1 in out 22k"
                },
                DiffLine::Both {
                    left: 3,
                    right: 3,
                    text: "C1 out 0 1n"
                },
                DiffLine::Region,
                DiffLine::Both {
                    left: 10,
                    right: 10,
                    text: ".tran 1u 5m"
                },
                DiffLine::Added {
                    right: 11,
                    text: ".probe v(out)"
                },
                DiffLine::Both {
                    left: 11,
                    right: 12,
                    text: ".end"
                },
            ]
        );
    }

    /// A row remembers the diff line it was read from, which is where the
    /// outline's changed regions go.
    #[test]
    fn each_row_keeps_the_line_of_the_diff_it_was_read_from() {
        let lines = diff_rows(DIFF)
            .into_iter()
            .map(|(at, _)| at)
            .collect::<Vec<_>>();
        assert_eq!(lines, [4, 5, 6, 7, 8, 9, 10, 11]);
    }
}
