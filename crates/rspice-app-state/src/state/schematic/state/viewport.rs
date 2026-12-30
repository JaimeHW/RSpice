//! Persisted view state.
//!
//! The pan, zoom, and grid a schematic reopens at.

use super::*;
use rspice_schematic_editor::view::navigation::{
    SCHEMATIC_ZOOM_MAX, ZoomRequest, apply_zoom_request, zoom_floor,
};

impl SchematicState {
    // =========================================================================
    // Viewport Management
    // =========================================================================

    /// The lowest zoom this canvas offers for the sheet `paper` frames: 25 %,
    /// or the zoom that fits the whole sheet when that is lower.
    pub fn zoom_floor_for_sheet(
        paper: (f64, f64, f64, f64),
        viewport_width: f64,
        viewport_height: f64,
        screen_inset: f64,
    ) -> f64 {
        let (zoom, _) = world_rect_framing(paper, viewport_width, viewport_height, screen_inset);
        zoom_floor(zoom)
    }

    /// Carry out a zoom a command left for the canvas, now that the canvas
    /// rectangle is known. A step or a set zoom pivots on `pivot`, the
    /// pointer over the canvas, else on the middle of the canvas; a frame
    /// fits its rectangle with `screen_inset` to spare.
    pub fn apply_zoom_request(
        &mut self,
        request: ZoomRequest,
        viewport_width: f64,
        viewport_height: f64,
        pivot: Option<(f64, f64)>,
        screen_inset: f64,
        min_zoom: f64,
    ) {
        match request {
            ZoomRequest::Frame(bounds) => self.zoom_to_fit_world_rect(
                bounds,
                viewport_width,
                viewport_height,
                screen_inset,
                min_zoom,
            ),
            ZoomRequest::By(_) | ZoomRequest::To(_) => {
                let editor = &mut self.session.editor;
                apply_zoom_request(
                    &mut editor.zoom,
                    &mut editor.pan,
                    (viewport_width, viewport_height),
                    pivot,
                    request,
                    min_zoom,
                );
            }
        }
    }

    pub fn zoom_to_fit_bounds(
        &mut self,
        (min_x, min_y, max_x, max_y): (i32, i32, i32, i32),
        viewport_width: f64,
        viewport_height: f64,
        min_zoom: f64,
    ) {
        // content_bounds returns schematic pixel coordinates, not grid cell indices
        // So we use them directly without multiplying by grid_size
        let min_px = min_x as f64;
        let min_py = min_y as f64;
        let max_px = max_x as f64;
        let max_py = max_y as f64;

        // Content size in schematic pixels
        let content_width = (max_px - min_px).max(1.0);
        let content_height = (max_py - min_py).max(1.0);

        // Add margin (10% of content size, minimum 50 pixels) for a comfortable fit
        let margin = (content_width.max(content_height) * 0.10).max(50.0);

        let total_width = content_width + margin * 2.0;
        let total_height = content_height + margin * 2.0;

        // Calculate zoom to fit (use the smaller scale to ensure everything fits)
        let zoom_x = viewport_width / total_width;
        let zoom_y = viewport_height / total_height;
        let fit_zoom = zoom_x.min(zoom_y);

        // Use the same range as direct canvas zoom. Keeping one range avoids
        // a fit operation silently producing a scale that the wheel and
        // toolbar cannot subsequently reach.
        self.session.editor.zoom =
            fit_zoom.clamp(min_zoom.min(SCHEMATIC_ZOOM_MAX), SCHEMATIC_ZOOM_MAX);

        // Calculate pan to center the content in the viewport
        // Screen position formula: screen = bounds.min + pan + schematic * zoom
        // We want the center of content to appear at center of viewport:
        // viewport_width/2 = pan + center_schematic * zoom
        // pan = viewport_width/2 - center_schematic * zoom
        let center_schematic_x = (min_px + max_px) / 2.0;
        let center_schematic_y = (min_py + max_py) / 2.0;

        self.session.editor.pan = (
            viewport_width / 2.0 - center_schematic_x * self.session.editor.zoom,
            viewport_height / 2.0 - center_schematic_y * self.session.editor.zoom,
        );

        log::debug!(
            "zoom_to_fit: content=[{:.0},{:.0}]-[{:.0},{:.0}], viewport={:.0}x{:.0}, zoom={:.2}, pan=({:.0},{:.0})",
            min_px,
            min_py,
            max_px,
            max_py,
            viewport_width,
            viewport_height,
            self.session.editor.zoom,
            self.session.editor.pan.0,
            self.session.editor.pan.1
        );
    }

    /// Frame an exact world-space rectangle with a stable screen-space inset.
    ///
    /// Drawing-sheet paper uses physical dimensions which are not necessarily
    /// integral schematic units (for example, US Letter is 215.9 mm wide).
    /// Keeping this path in `f64` avoids coercing those edges while preserving
    /// the editor's shared zoom range, whose floor is `min_zoom`.
    pub fn zoom_to_fit_world_rect(
        &mut self,
        bounds: (f64, f64, f64, f64),
        viewport_width: f64,
        viewport_height: f64,
        screen_inset: f64,
        min_zoom: f64,
    ) {
        let (fit_zoom, (center_x, center_y)) =
            world_rect_framing(bounds, viewport_width, viewport_height, screen_inset);
        self.session.editor.zoom =
            fit_zoom.clamp(min_zoom.min(SCHEMATIC_ZOOM_MAX), SCHEMATIC_ZOOM_MAX);
        self.session.editor.pan = (
            viewport_width * 0.5 - center_x * self.session.editor.zoom,
            viewport_height * 0.5 - center_y * self.session.editor.zoom,
        );
    }

    /// Follow a canvas that changed size while it showed the whole of `paper`.
    ///
    /// The paper is framed again where that draws it no smaller. In a canvas
    /// it would shrink in, the zoom is kept as far as the circuit, `content`,
    /// fits at it, and the circuit is brought to the middle: a small one stays
    /// legible beside a plot that opens under it.
    pub fn follow_sheet_fit(
        &mut self,
        paper: (f64, f64, f64, f64),
        content: Option<(i32, i32, i32, i32)>,
        (viewport_width, viewport_height): (f64, f64),
        screen_inset: f64,
        min_zoom: f64,
    ) {
        let shown = self.session.editor.zoom;
        self.zoom_to_fit_world_rect(
            paper,
            viewport_width,
            viewport_height,
            screen_inset,
            min_zoom,
        );
        let Some(bounds) = content.filter(|_| self.session.editor.zoom < shown) else {
            return;
        };
        self.zoom_to_fit_bounds(bounds, viewport_width, viewport_height, min_zoom);
        if self.session.editor.zoom > shown {
            self.session.editor.zoom = shown;
            let (left, top, right, bottom) = bounds;
            let middle = Point::new(left.midpoint(right), top.midpoint(bottom));
            self.center_view_on(middle, viewport_width, viewport_height);
        }
    }

    /// Pan so `target` (schematic pixel coordinates) sits at the viewport
    /// center, keeping the current zoom. Same screen mapping as
    /// `zoom_to_fit_bounds`: screen = bounds.min + pan + schematic * zoom.
    pub fn center_view_on(&mut self, target: Point, viewport_width: f64, viewport_height: f64) {
        self.session.editor.pan = (
            viewport_width / 2.0 - f64::from(target.x) * self.session.editor.zoom,
            viewport_height / 2.0 - f64::from(target.y) * self.session.editor.zoom,
        );
    }

    /// Calculate the bounding box of all schematic content.
    /// Returns (min_x, min_y, max_x, max_y) in schematic pixel coordinates, or None if empty.
    /// Note: These are pixel coordinates snapped to grid, not grid cell indices.
    pub fn content_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        if self.design.document().components.is_empty()
            && self.design.document().wires.is_empty()
            && self.design.document().junctions.is_empty()
            && self.design.document().design_notes.is_empty()
            && self.design.document().documentation_shapes.is_empty()
            && self.design.document().probes.is_empty()
        {
            return None;
        }

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;

        // Include component bounds (with approximate size for the symbol)
        for comp in &self.design.document().components {
            let (comp_min_x, comp_min_y, comp_max_x, comp_max_y) = comp.bounding_box();
            min_x = min_x.min(comp_min_x);
            min_y = min_y.min(comp_min_y);
            max_x = max_x.max(comp_max_x);
            max_y = max_y.max(comp_max_y);
        }

        // Include wire endpoints
        for wire in &self.design.document().wires {
            for point in &wire.points {
                min_x = min_x.min(point.x);
                min_y = min_y.min(point.y);
                max_x = max_x.max(point.x);
                max_y = max_y.max(point.y);
            }
        }

        // Include junctions
        for junction in &self.design.document().junctions {
            min_x = min_x.min(junction.pos.x);
            min_y = min_y.min(junction.pos.y);
            max_x = max_x.max(junction.pos.x);
            max_y = max_y.max(junction.pos.y);
        }

        for note in &self.design.document().design_notes {
            let lines = note.text.lines().count().max(1) as i32;
            let columns = note
                .text
                .lines()
                .map(|line| line.chars().count())
                .max()
                .unwrap_or(1)
                .min(i32::MAX as usize) as i32;
            min_x = min_x.min(note.pos.x);
            min_y = min_y.min(note.pos.y);
            max_x = max_x.max(note.pos.x.saturating_add(columns.saturating_mul(8)));
            max_y = max_y.max(note.pos.y.saturating_add(lines.saturating_mul(15)));
        }

        for shape in &self.design.document().documentation_shapes {
            let (min, max) = shape.bounds();
            min_x = min_x.min(min.x);
            min_y = min_y.min(min.y);
            max_x = max_x.max(max.x);
            max_y = max_y.max(max.y);
        }

        for probe in &self.design.document().probes {
            let (min, max) = probe.world_bounds();
            min_x = min_x.min(min.x);
            min_y = min_y.min(min.y);
            max_x = max_x.max(max.x);
            max_y = max_y.max(max.y);
        }

        Some((min_x, min_y, max_x, max_y))
    }
}

/// The zoom that fits a world rectangle in the canvas with `screen_inset`
/// pixels to spare on every side, unclamped, and the rectangle's centre.
fn world_rect_framing(
    bounds: (f64, f64, f64, f64),
    viewport_width: f64,
    viewport_height: f64,
    screen_inset: f64,
) -> (f64, (f64, f64)) {
    let (min_x, min_y, max_x, max_y) = bounds;
    let width = (max_x - min_x).max(f64::EPSILON);
    let height = (max_y - min_y).max(f64::EPSILON);
    let inset_x = screen_inset
        .max(0.0)
        .min((viewport_width - 1.0).max(0.0) * 0.5);
    let inset_y = screen_inset
        .max(0.0)
        .min((viewport_height - 1.0).max(0.0) * 0.5);
    let usable_width = (viewport_width - inset_x * 2.0).max(1.0);
    let usable_height = (viewport_height - inset_y * 2.0).max(1.0);
    (
        (usable_width / width).min(usable_height / height),
        ((min_x + max_x) * 0.5, (min_y + max_y) * 0.5),
    )
}

#[cfg(test)]
mod tests {
    use super::SchematicState;

    #[test]
    fn physical_world_rect_fit_preserves_fractional_edges_and_screen_inset() {
        let mut state = SchematicState::default();
        state.zoom_to_fit_world_rect(
            (-140.0, -40.0, 723.6, 1077.6),
            1200.0,
            800.0,
            24.0,
            rspice_schematic_editor::view::navigation::SCHEMATIC_ZOOM_MIN,
        );

        let left = state.session.editor.pan.0 + -140.0 * state.session.editor.zoom;
        let top = state.session.editor.pan.1 + -40.0 * state.session.editor.zoom;
        let right = state.session.editor.pan.0 + 723.6 * state.session.editor.zoom;
        let bottom = state.session.editor.pan.1 + 1077.6 * state.session.editor.zoom;

        assert!(left >= 24.0 - 1.0e-9);
        assert!(top >= 24.0 - 1.0e-9);
        assert!(right <= 1200.0 - 24.0 + 1.0e-9);
        assert!(bottom <= 800.0 - 24.0 + 1.0e-9);
        assert!(((left + right) * 0.5 - 600.0).abs() < 1.0e-9);
        assert!(((top + bottom) * 0.5 - 400.0).abs() < 1.0e-9);
    }
}
