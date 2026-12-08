//! Replacing a source whose drive changes its component type.
use super::super::component::Component;
use super::Schematic;
impl Schematic {
    /// Replace one source with a candidate of another type, keeping its id,
    /// as one undoable operation.
    pub fn replace_stimulus_family(&mut self, candidate: Component, description: String) -> bool {
        let component_id = candidate.id;
        self.begin_operation(description);
        if let Some(held) = self
            .document
            .components
            .iter_mut()
            .find(|component| component.id == component_id)
        {
            *held = candidate;
        }
        self.invalidate_topology();
        self.end_operation()
    }

    /// Make a just-placed source follow `stimulus`, inside the operation that
    /// placed it: the link is set and the source keeps only its own fields.
    pub fn set_placed_follows(
        &mut self,
        id: u64,
        stimulus: crate::stimulus_library::definition::StimulusId,
    ) {
        if let Some(component) = self
            .document
            .components
            .iter_mut()
            .find(|component| component.id == id)
        {
            let (_, own) = crate::stimulus_library::ownership::split(&component.params);
            component.value.clear();
            component.params = own;
            component.follows = Some(stimulus);
        }
    }
}
