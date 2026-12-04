//! Parts the author left out of simulation.
//!
//! A per-part flag, as simulators keep it: QSPICE's Do Not Stuff, SIMetrix's
//! Disable, KiCad's Exclude from simulation, Virtuoso's `nlAction=ignore`
//! and ADS's Deactivate. The part stays on the sheet, drawn dimmed, and is
//! saved with the drawing; the projection every run, check and netlist view
//! reads drops it and its connections. The nets it touched stay, so a net it
//! alone held up is reported as any open net is. Like QSPICE and KiCad, the
//! netlist states nothing for it: no card and no comment.

use super::Component;
use crate::schematic::document::SchematicDocument;

impl Component {
    /// Whether the author left this part out of simulation.
    pub const fn is_excluded_from_simulation(&self) -> bool {
        self.excluded_from_simulation
    }

    /// Leave this part out of simulation, or put it back. Says whether that
    /// changed anything.
    pub fn set_excluded_from_simulation(&mut self, excluded: bool) -> bool {
        let changed = self.excluded_from_simulation != excluded;
        self.excluded_from_simulation = excluded;
        changed
    }
}

impl SchematicDocument {
    /// Drop every part left out of simulation, with the connections that
    /// attach it, from this execution copy of a drawing, and hand the parts
    /// back. Wires, labels and the nets they make stay.
    pub fn drop_parts_excluded_from_simulation(&mut self) -> Vec<Component> {
        if !self
            .components
            .iter()
            .any(Component::is_excluded_from_simulation)
        {
            return Vec::new();
        }
        let (left_out, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.components)
            .into_iter()
            .partition(Component::is_excluded_from_simulation);
        self.components = kept;
        let ids = left_out
            .iter()
            .map(|component| component.id)
            .collect::<std::collections::HashSet<_>>();
        self.connections
            .retain(|connection| !ids.contains(&connection.component_id));
        left_out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::wire::{Wire, WireConnection};
    use rspice_design_model::Point;

    fn drawing() -> SchematicDocument {
        let mut document = SchematicDocument::default();
        document.components = vec![
            Component::new(1, ComponentType::Resistor, Point::new(0, 0))
                .with_name_value("R1", "1k"),
            Component::new(2, ComponentType::Resistor, Point::new(100, 0))
                .with_name_value("R2", "2k"),
        ];
        document
            .wires
            .push(Wire::new(10, vec![Point::new(40, 0), Point::new(80, 0)]));
        document.connections = vec![
            WireConnection::new(10, 0, 1, "-"),
            WireConnection::new(10, 1, 2, "+"),
        ];
        document
    }

    #[test]
    fn an_excluded_part_and_its_connections_leave_the_execution_copy_and_the_wire_stays() {
        let mut document = drawing();
        assert!(document.drop_parts_excluded_from_simulation().is_empty());
        assert_eq!(document.components, drawing().components);
        assert_eq!(document.connections, drawing().connections);

        document.components[1].set_excluded_from_simulation(true);
        let left_out = document.drop_parts_excluded_from_simulation();
        assert_eq!(
            left_out
                .iter()
                .map(|component| component.name.as_str())
                .collect::<Vec<_>>(),
            ["R2"]
        );
        assert_eq!(
            document
                .components
                .iter()
                .map(|component| component.name.as_str())
                .collect::<Vec<_>>(),
            ["R1"]
        );
        assert_eq!(document.connections, [WireConnection::new(10, 0, 1, "-")]);
        assert_eq!(document.wires, drawing().wires);
    }

    #[test]
    fn a_drawing_saved_without_the_flag_loads_unchanged() {
        let saved = serde_json::to_value(drawing()).expect("the drawing serializes");
        assert!(
            !saved.to_string().contains("excluded_from_simulation"),
            "a part in the run writes no flag: {saved}"
        );
        let loaded: SchematicDocument =
            serde_json::from_value(saved.clone()).expect("the drawing loads");
        assert!(
            loaded
                .components
                .iter()
                .all(|component| !component.is_excluded_from_simulation())
        );
        assert_eq!(loaded.components, drawing().components);
        assert_eq!(serde_json::to_value(&loaded).unwrap(), saved);
    }

    #[test]
    fn the_flag_round_trips_through_save() {
        let mut document = drawing();
        document.components[0].set_excluded_from_simulation(true);
        let saved = serde_json::to_string(&document).expect("the drawing serializes");
        assert_eq!(
            saved.matches("\"excluded_from_simulation\":true").count(),
            1
        );
        let loaded: SchematicDocument = serde_json::from_str(&saved).expect("the drawing loads");
        assert_eq!(loaded.components, document.components);
        assert!(loaded.components[0].is_excluded_from_simulation());
        assert!(!loaded.components[1].is_excluded_from_simulation());
    }
}
