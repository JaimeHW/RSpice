//! The canvas viewport.
//!
//! Pan offset, zoom factor, and the visible world rectangle they imply.

use egui::{Pos2, Rect, Vec2};

use rspice_design_model::Point;

/// Viewport transformation helper
pub struct Viewport {
    pub offset: Pos2,
    pub zoom: f32,
    pub bounds: Rect,
}

impl Viewport {
    /// Convert schematic coordinates to screen coordinates
    pub fn schematic_to_screen(&self, point: Point) -> Pos2 {
        Pos2::new(
            self.bounds.min.x + self.offset.x + (point.x as f32) * self.zoom,
            self.bounds.min.y + self.offset.y + (point.y as f32) * self.zoom,
        )
    }

    /// The view in which what stands on the sheet is seen `by` further on.
    pub fn carried(&self, by: Point) -> Self {
        Self {
            offset: self.offset + Vec2::new(by.x as f32, by.y as f32) * self.zoom,
            ..*self
        }
    }

    /// The visible region in schematic coordinates, expanded by `margin`
    /// world units on every side (labels and symbol bodies overhang their
    /// anchor points). Used for viewport culling.
    pub fn visible_world_rect(&self, margin: f32) -> (f32, f32, f32, f32) {
        let inv = 1.0 / self.zoom.max(f32::EPSILON);
        let x0 = -self.offset.x * inv;
        let y0 = -self.offset.y * inv;
        let x1 = (self.bounds.width() - self.offset.x) * inv;
        let y1 = (self.bounds.height() - self.offset.y) * inv;
        (x0 - margin, y0 - margin, x1 + margin, y1 + margin)
    }
}
