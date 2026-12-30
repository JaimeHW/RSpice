//! Specific changes to the persisted identities carried by placed instances.

use crate::state::{LibraryCellInstance, SchematicState};

impl SchematicState {
    pub fn rename_library_bindings(&mut self, library: &str, new_name: &str) -> usize {
        self.design.rename_library_bindings(library, new_name)
    }

    pub fn rename_cell_bindings(&mut self, library: &str, cell: &str, new_name: &str) -> usize {
        self.design.rename_cell_bindings(library, cell, new_name)
    }

    /// Bind every placement of the cell `from` names to the cell `to` names,
    /// each keeping its view.
    pub fn rebind_cell_bindings(&mut self, from: (&str, &str), to: (&str, &str)) -> usize {
        self.design.rebind_cell_bindings(from, to)
    }

    pub fn rename_view_bindings(
        &mut self,
        library: &str,
        cell: &str,
        view: &str,
        new_name: &str,
    ) -> usize {
        self.design
            .rename_view_bindings(library, cell, view, new_name)
    }

    pub(crate) fn restore_placement_binding(
        &mut self,
        object: u64,
        expected: &LibraryCellInstance,
    ) {
        self.design.restore_placement_binding(object, expected)
    }
}

impl SchematicState {
    pub fn remove_master_placements(&mut self, library: &str, cell: &str, view: Option<&str>) {
        let repaired = self.design.remove_master_placements(library, cell, view);
        self.remove_stale_runtime_references(&repaired);
        self.session.is_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use crate::state::{ComponentType, LibraryCellInstance, Point, SchematicState};

    /// A part shows the name of the cell it places, so it takes the cell's
    /// new name, also in the drawing an undo of an earlier edit restores; a
    /// value typed over the name stays.
    #[test]
    fn a_part_shows_its_cells_new_name_and_keeps_a_value_typed_over_it() {
        let mut drawing = SchematicState::default();
        for x in [10, 200] {
            drawing.add_library_cell_component(
                Point::new(x, 10),
                LibraryCellInstance::new("parts", "amp", "schematic"),
            );
        }
        drawing.design.document_mut_for_test().components[1].value = "input stage".to_owned();
        drawing.init_undo_history();
        drawing.with_undo("Add resistor", |drawing| {
            drawing.add_component(ComponentType::Resistor, Point::new(400, 10));
        });

        assert_eq!(drawing.rename_cell_bindings("parts", "amp", "buffer"), 2);
        let shown = |drawing: &SchematicState| {
            let parts = drawing.document().components.iter();
            parts
                .filter_map(|part| {
                    let binding = part.library_cell.as_ref()?;
                    Some((binding.cell.clone(), part.value.clone()))
                })
                .collect::<Vec<_>>()
        };
        let renamed = [("buffer", "buffer"), ("buffer", "input stage")]
            .map(|(cell, value)| (cell.to_owned(), value.to_owned()));
        assert_eq!(shown(&drawing), renamed);

        assert!(drawing.undo());
        assert_eq!(drawing.document().components.len(), 2, "the resistor went");
        assert_eq!(shown(&drawing), renamed, "and the cell kept its new name");
        assert!(drawing.redo());
        assert_eq!(shown(&drawing), renamed);
    }

    /// A rename rewrites only the drawings that place what it renames; any
    /// other keeps its stamp, so nothing derived from its content is read
    /// again.
    #[test]
    fn a_rename_leaves_a_drawing_that_places_none_of_it_on_its_stamp() {
        let mut drawing = SchematicState::default();
        drawing.add_library_cell_component(
            Point::new(10, 10),
            LibraryCellInstance::new("parts", "amp", "schematic"),
        );
        let stamp = drawing.content_stamp();

        assert_eq!(drawing.rename_cell_bindings("parts", "leaf", "twig"), 0);
        assert_eq!(drawing.rename_library_bindings("scratch", "notes"), 0);
        assert_eq!(
            drawing.rebind_cell_bindings(("parts", "leaf"), ("blocks", "leaf")),
            0
        );
        assert_eq!(
            drawing.rename_view_bindings("parts", "amp", "symbol", "icon"),
            0
        );
        assert_eq!(
            drawing.content_stamp(),
            stamp,
            "nothing renamed, nothing written"
        );

        assert_eq!(drawing.rename_cell_bindings("parts", "amp", "buffer"), 1);
        assert_ne!(
            drawing.content_stamp(),
            stamp,
            "the renamed placement is a new content"
        );
        assert_eq!(
            drawing.document().components[0]
                .library_cell
                .as_ref()
                .map(|binding| binding.cell.as_str()),
            Some("buffer")
        );
    }
}
