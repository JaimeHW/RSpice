//! The first-use hint on an empty drawing: what starts one, with its keys.

use egui::{Painter, Rect, pos2, vec2};
use rspice_ui_kit::theme::{self, FontWeight};

const HEADING: &str = "Empty schematic";
/// From the heading to the first command.
const HEADING_GAP: f32 = 10.0;
const ROW_HEIGHT: f32 = 20.0;
/// From the middle to a command's name on its left and to its key on its
/// right.
const GUTTER: f32 = 8.0;
/// The least paper left round the hint.
const MARGIN: f32 = 16.0;

/// A command the hint names and the key bound to it now, empty when the
/// reader has bound none.
pub struct HintCommand<'a> {
    pub name: &'a str,
    pub key: String,
}

/// Draw the hint in the middle of `paper`, the drawing area on screen, so it
/// sits on the drawing and moves with it as the view pans and zooms. Each
/// command's name stands right-aligned left of the middle and its key
/// left-aligned right of it. Paper too small to hold the hint shows none,
/// rather than a hint hanging off its edge.
pub fn draw_empty_hint(painter: &Painter, paper: Rect, commands: &[HintCommand<'_>]) {
    let palette = rspice_ui_kit::tokens::Tokens::get(painter.ctx()).color;
    let heading = painter.layout_no_wrap(
        HEADING.to_owned(),
        theme::sans(15.0, FontWeight::Medium),
        palette.text_dim,
    );
    let names = commands
        .iter()
        .map(|command| {
            painter.layout_no_wrap(
                command.name.to_owned(),
                theme::sans(12.0, FontWeight::Regular),
                palette.text_faint,
            )
        })
        .collect::<Vec<_>>();
    let keys = commands
        .iter()
        .map(|command| {
            painter.layout_no_wrap(
                command.key.clone(),
                theme::sans(12.0, FontWeight::Medium),
                palette.text_dim,
            )
        })
        .collect::<Vec<_>>();
    let half = names
        .iter()
        .chain(&keys)
        .map(|galley| galley.size().x + GUTTER)
        .fold(heading.size().x * 0.5, f32::max);
    let size = vec2(
        2.0 * half,
        heading.size().y + HEADING_GAP + ROW_HEIGHT * commands.len() as f32,
    );
    if paper.width() < size.x + 2.0 * MARGIN || paper.height() < size.y + 2.0 * MARGIN {
        return;
    }
    let middle = paper.center().x;
    let top = paper.center().y - size.y * 0.5;
    painter.galley(
        pos2(middle - heading.size().x * 0.5, top),
        heading,
        palette.text_dim,
    );
    let mut row = top + size.y - ROW_HEIGHT * commands.len() as f32;
    for (name, key) in names.into_iter().zip(keys) {
        let centre = row + ROW_HEIGHT * 0.5;
        painter.galley(
            pos2(
                middle - GUTTER - name.size().x,
                centre - name.size().y * 0.5,
            ),
            name,
            palette.text_faint,
        );
        painter.galley(
            pos2(middle + GUTTER, centre - key.size().y * 0.5),
            key,
            palette.text_dim,
        );
        row += ROW_HEIGHT;
    }
}
