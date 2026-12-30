//! App integration for the canvas geometry the editor derives from a drawing.

use super::state::SchematicState;
use rspice_schematic_editor::session::canvas_cache::CanvasCache;

impl SchematicState {
    /// Rebuild the canvas cache if the drawing changed since it was last
    /// built. Call once per frame before painting or hover hit-tests.
    pub fn ensure_canvas_cache(&mut self) {
        let stamp = self.content_stamp();
        self.session
            .editor
            .ensure_canvas_cache(self.design.document(), stamp);
    }

    /// The canvas cache if it was built for the drawing as it stands.
    pub fn canvas_cache(&self) -> Option<&CanvasCache> {
        self.session.editor.canvas_cache(self.content_stamp())
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::SchematicState;
    use super::super::wire::Wire;
    use rspice_design_model::Point;

    /// The cache records each wire's bounds, and every edit of the drawing
    /// leaves it behind, whether or not the edit counts as one of topology.
    #[test]
    fn cache_records_wire_bounds_and_follows_every_edit() {
        let mut state = SchematicState::default();
        state
            .design
            .document_mut_for_test()
            .wires
            .push(Wire::new(1, vec![Point::new(0, 0), Point::new(40, 0)]));
        state
            .design
            .document_mut_for_test()
            .wires
            .push(Wire::new(2, vec![Point::new(40, 0), Point::new(40, 40)]));

        assert!(state.canvas_cache().is_none());
        state.ensure_canvas_cache();
        let cache = state.canvas_cache().expect("cache fresh");
        assert_eq!(
            cache.wire_bounds()[1],
            (Point::new(40, 0), Point::new(40, 40))
        );

        state.design.document_mut_for_test().wires[0].points[0] = Point::new(-20, 0);
        assert!(state.canvas_cache().is_none());
        state.ensure_canvas_cache();
        let cache = state.canvas_cache().expect("cache rebuilt");
        assert_eq!(
            cache.wire_bounds()[0],
            (Point::new(-20, 0), Point::new(40, 0))
        );
    }

    #[test]
    fn large_schematic_viewport_query_stays_spatial_and_keeps_long_wires() {
        let mut state = SchematicState::default();
        state.design.document_mut_for_test().wires = (0_u64..10_000)
            .map(|index| {
                let x = i32::try_from(index).expect("bounded fixture") * 512;
                Wire::new(index + 1, vec![Point::new(x, 0), Point::new(x, 40)])
            })
            .collect();
        state.design.document_mut_for_test().wires.push(Wire::new(
            20_000,
            vec![Point::new(-2_000_000, 20), Point::new(7_000_000, 20)],
        ));
        state.ensure_canvas_cache();

        let cache = state.canvas_cache().expect("cache fresh");
        let indices = cache.wire_indices_in_world_rect(5_100.0, -20.0, 5_250.0, 80.0);
        assert!(
            indices.contains(&10),
            "the nearby short wire is a candidate"
        );
        assert!(
            indices.contains(&10_000),
            "an oversized conductor remains a candidate without unbounded bin replication"
        );
        assert!(
            indices.len() <= 4,
            "a small viewport must not degrade to a 10,001-wire scan"
        );
    }
}
