//! The one check box and the one radio mark every surface paints.
//!
//! A mark is the text's own colour on the field well, never the selection
//! colour, so a form's or a table's only colour stays its primary. A form's
//! checks, a table's check cells and the box over a check column, and a
//! menu's check and radio rows all paint these, so a box reads the same
//! wherever it stands. The one exception is the run chip's popover, whose
//! boxes are amber while ticked ([`paint_accent_check_box`]) and whose
//! chosen radio mark is amber ([`paint_accent_radio_mark`]).

use egui::{Painter, Rect, Stroke, pos2};

use crate::tokens::Tokens;

/// Side of a check box or radio mark, on the 14-unit grid the tick is drawn
/// on.
pub const CHECK_BOX_SIDE: f32 = 14.0;

/// What a check box shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Off,
    On,
    /// Some of what the box stands for is on and some is off: the box over
    /// a column whose rows differ.
    Mixed,
}

impl CheckState {
    /// The state of a box standing for `of` things of which `on` are on.
    #[must_use]
    pub const fn of(on: usize, of: usize) -> Self {
        if on == 0 {
            Self::Off
        } else if on >= of {
            Self::On
        } else {
            Self::Mixed
        }
    }

    /// What a press sets: a box that is not wholly on turns everything on,
    /// and a box that is wholly on turns everything off.
    #[must_use]
    pub const fn pressed(self) -> bool {
        !matches!(self, Self::On)
    }
}

impl From<bool> for CheckState {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

/// The edge, the well and the ink of a mark: a stronger edge under the
/// pointer, and a disabled mark fainter in all three so it reads as there but
/// not to be pressed.
fn mark_colours(
    painter: &Painter,
    enabled: bool,
    hovered: bool,
) -> (egui::Color32, egui::Color32, egui::Color32) {
    let t = Tokens::get(painter.ctx());
    if !enabled {
        return (
            t.color.border.gamma_multiply(0.6),
            t.color.bg_inset.gamma_multiply(0.5),
            t.color.text_faint,
        );
    }
    let edge = if hovered {
        t.color.border_strong
    } else {
        t.color.border
    };
    (edge, t.color.bg_inset, t.color.text)
}

/// Paint the check box in `rect`, a [`CHECK_BOX_SIDE`] square: a tick while
/// on, a bar while mixed, empty while off.
pub fn paint_check_box(
    painter: &Painter,
    rect: Rect,
    state: CheckState,
    enabled: bool,
    hovered: bool,
) {
    let (edge, well, ink) = mark_colours(painter, enabled, hovered);
    painter.rect(
        rect,
        3.0,
        well,
        Stroke::new(1.0, edge),
        egui::StrokeKind::Inside,
    );
    let scale = rect.width().min(rect.height()) / CHECK_BOX_SIDE;
    let at = |x: f32, y: f32| pos2(rect.left() + x * scale, rect.top() + y * scale);
    let stroke = Stroke::new(1.6, ink);
    match state {
        // Down to the base, then up and out.
        CheckState::On => {
            painter.add(egui::Shape::line(
                vec![at(3.5, 7.2), at(6.0, 9.8), at(10.6, 4.4)],
                stroke,
            ));
        }
        CheckState::Mixed => {
            painter.line_segment([at(4.0, 7.0), at(10.0, 7.0)], stroke);
        }
        CheckState::Off => {}
    }
}

/// Paint the check box of a popover's rows in `rect`, a [`CHECK_BOX_SIDE`]
/// square: amber with the dark tick while on, an outline while off. The run
/// chip's popover alone ticks its rows so, the amber being its one colour;
/// every other box is [`paint_check_box`]'s.
pub fn paint_accent_check_box(painter: &Painter, rect: Rect, on: bool, hovered: bool) {
    let t = Tokens::get(painter.ctx());
    if on {
        painter.rect(
            rect,
            3.0,
            t.color.accent,
            Stroke::new(1.0, t.color.accent),
            egui::StrokeKind::Inside,
        );
        let scale = rect.width().min(rect.height()) / CHECK_BOX_SIDE;
        let at = |x: f32, y: f32| pos2(rect.left() + x * scale, rect.top() + y * scale);
        painter.add(egui::Shape::line(
            vec![at(3.5, 7.2), at(6.0, 9.8), at(10.6, 4.4)],
            Stroke::new(1.6, t.color.accent_ink),
        ));
    } else {
        let edge = if hovered {
            t.color.text_faint
        } else {
            t.color.border_strong
        };
        painter.rect_stroke(rect, 3.0, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    }
}

/// Paint the radio mark of a popover's pick-one rows in `rect`, a
/// [`CHECK_BOX_SIDE`] square: an amber ring filled amber at its centre while
/// chosen, an outlined ring while not, in the tones of
/// [`paint_accent_check_box`] beside it.
pub fn paint_accent_radio_mark(painter: &Painter, rect: Rect, on: bool, hovered: bool) {
    let t = Tokens::get(painter.ctx());
    let radius = rect.width().min(rect.height()) * 0.5 - 0.5;
    if on {
        painter.circle_stroke(rect.center(), radius, Stroke::new(1.0, t.color.accent));
        painter.circle_filled(rect.center(), radius * (3.5 / 6.5), t.color.accent);
    } else {
        let edge = if hovered {
            t.color.text_faint
        } else {
            t.color.border_strong
        };
        painter.circle_stroke(rect.center(), radius, Stroke::new(1.0, edge));
    }
}

/// Paint the radio mark in `rect`: a ring on the field well, filled at its
/// centre while chosen.
pub fn paint_radio_mark(painter: &Painter, rect: Rect, on: bool, enabled: bool, hovered: bool) {
    let (edge, well, ink) = mark_colours(painter, enabled, hovered);
    let radius = rect.width().min(rect.height()) * 0.5 - 0.5;
    painter.circle(rect.center(), radius, well, Stroke::new(1.0, edge));
    if on {
        painter.circle_filled(rect.center(), radius * (3.5 / 6.5), ink);
    }
}
