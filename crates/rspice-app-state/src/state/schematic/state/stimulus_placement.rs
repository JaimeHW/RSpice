//! Placing a source that follows a stimulus from the moment it exists.
//!
//! A stimulus is a placeable part, exactly as a library part is: the reader
//! picks it, the cursor carries it, and the instance it becomes already
//! follows it. Anything else would make placement a two-step ritual — place a
//! default source, then use the stimulus on it — with an intermediate instance
//! in the undo history that nobody authored.

use super::super::component::Component;
use super::super::component_type::ComponentType;
use super::SchematicState;
use crate::state::stimulus_library::definition::StimulusDefinition;
use rspice_design_model::Point;

pub use rspice_schematic_editor::session::stimulus_placement::PendingStimulusPlacement;

impl SchematicState {
    /// Place one `kind` at `pos` the way the armed tool means it: as a
    /// follower of the armed stimulus when one is armed for exactly this type,
    /// and as a default instance otherwise.
    ///
    /// The choice lives here rather than at the click that asks for it,
    /// because the payload is this document's runtime state and the rule for
    /// when it applies is the same one [`Self::arm_tool`] retires it by.
    pub fn add_armed_component(&mut self, kind: ComponentType, pos: Point) -> u64 {
        match self
            .session
            .editor
            .pending_stimulus
            .clone()
            .filter(|armed| armed.component_type == kind)
        {
            Some(armed) => self.add_stimulus_component(&armed, pos),
            None => self.add_component(kind, pos),
        }
    }

    /// Place one source that follows `placement`'s stimulus.
    ///
    /// The link is written inside the same call that creates the instance, so
    /// a caller wrapping this in one `with_undo` group gets one undo entry that
    /// removes a follower rather than two that step through a default source
    /// nobody placed.
    pub fn add_stimulus_component(
        &mut self,
        placement: &PendingStimulusPlacement,
        pos: Point,
    ) -> u64 {
        let id = self.add_component(placement.component_type, pos);
        self.design.set_placed_follows(id, placement.stimulus);
        id
    }
}

/// A source with a stimulus used on it; callers may preview it or commit it
/// once.
pub struct PreparedStimulusUse {
    candidate: Component,
}

impl PreparedStimulusUse {
    pub fn component(&self) -> &Component {
        &self.candidate
    }

    pub fn into_component(self) -> Component {
        self.candidate
    }

    /// Put the follower in place of the source it was prepared from, as one
    /// undoable edit.
    pub fn commit(self, schematic: &mut SchematicState, description: String) -> bool {
        if schematic.session.read_only {
            return false;
        }
        let committed = schematic
            .design
            .replace_stimulus_family(self.candidate, description);
        schematic.finish_document_edit(committed);
        committed
    }
}

impl SchematicState {
    /// `component` following `definition`, keeping every field the source
    /// owns, or why the stimulus cannot drive it.
    pub fn prepare_stimulus_use(
        component: &Component,
        definition: &StimulusDefinition,
    ) -> Result<PreparedStimulusUse, String> {
        let mut candidate = component.clone();
        definition.use_on(&mut candidate)?;
        Ok(PreparedStimulusUse { candidate })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{StimulusLibrary, Tool};

    fn library_with_sin() -> (StimulusLibrary, StimulusDefinition) {
        let mut definition = StimulusDefinition::new(
            "sensor_drive",
            ComponentType::VoltageSourceSin,
            crate::state::stimulus_library::now_unix_ms,
        )
        .expect("definition");
        definition.value = "0".to_owned();
        definition.params = "va=3m freq=1k".to_owned();
        let mut library = StimulusLibrary::default();
        library.insert(definition.clone()).expect("insert");
        (library, definition)
    }

    #[test]
    fn a_placed_instance_follows_the_stimulus_it_was_placed_from() {
        let (library, definition) = library_with_sin();
        let placement = PendingStimulusPlacement::of(&definition);
        let mut schematic = SchematicState::default();
        schematic.init_undo_history();

        let id = schematic.add_stimulus_component(&placement, Point::new(10, 20));
        let component = schematic
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("the instance was placed");
        assert_eq!(component.kind, ComponentType::VoltageSourceSin);
        assert_eq!(component.follows, Some(definition.id()));
        // The follower holds none of the drive; it reads it from the stimulus.
        assert_eq!(component.params, "");
        let driven = library.driven(component);
        assert_eq!(driven.value, "0");
        assert_eq!(driven.params, "va=3m freq=1k");
    }

    /// One undo removes the instance, because the link is written inside the
    /// same operation that created it. Driven through `add_armed_component`,
    /// which is the call the canvas click makes.
    #[test]
    fn one_undo_removes_the_whole_follower_placement() {
        let (_, definition) = library_with_sin();
        let mut schematic = SchematicState::default();
        schematic.init_undo_history();
        schematic.session.editor.pending_stimulus = Some(PendingStimulusPlacement::of(&definition));

        schematic.with_undo("place a sine source", |schematic| {
            schematic.add_armed_component(ComponentType::VoltageSourceSin, Point::new(4, 4));
        });
        assert_eq!(schematic.design.document().components.len(), 1);
        assert_eq!(
            schematic.design.document().components[0].follows,
            Some(definition.id()),
            "the armed stimulus is followed by the placed instance"
        );
        assert!(schematic.undo());
        assert!(schematic.design.document().components.is_empty());
    }

    /// A stimulus armed for one type says nothing about another: the same
    /// call places a default instance of any other type.
    #[test]
    fn an_armed_definition_applies_only_to_its_own_type() {
        let (_, definition) = library_with_sin();
        let mut schematic = SchematicState::default();
        schematic.session.editor.pending_stimulus = Some(PendingStimulusPlacement::of(&definition));

        let id = schematic.add_armed_component(ComponentType::VoltageSourcePulse, Point::new(4, 4));
        let placed = schematic
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("placed");
        assert_eq!(placed.kind, ComponentType::VoltageSourcePulse);
        assert!(placed.follows.is_none());
    }

    /// Arming anything retires the armed stimulus, so a resistor can never
    /// be placed carrying a sine card. Arming is the only way to set one, and
    /// the payload is written after the tool, which is what leaves it armed.
    #[test]
    fn arming_another_tool_retires_the_armed_definition() {
        let (_, definition) = library_with_sin();
        let mut schematic = SchematicState::default();
        schematic.arm_tool(Tool::Place(ComponentType::VoltageSourceSin));
        schematic.session.editor.pending_stimulus = Some(PendingStimulusPlacement::of(&definition));
        assert!(schematic.session.editor.pending_stimulus.is_some());

        schematic.arm_tool(Tool::Place(ComponentType::Resistor));
        assert!(schematic.session.editor.pending_stimulus.is_none());
    }

    #[test]
    fn cancelling_the_tool_clears_the_armed_definition() {
        let (_, definition) = library_with_sin();
        let mut schematic = SchematicState::default();
        schematic.arm_tool(Tool::Place(ComponentType::VoltageSourceSin));
        schematic.session.editor.pending_stimulus = Some(PendingStimulusPlacement::of(&definition));

        schematic.cancel_tool();
        assert!(schematic.session.editor.pending_stimulus.is_none());
        assert_eq!(schematic.session.editor.tool, Tool::Select);
    }

    /// Using a stimulus on a placed source keeps everything the source owns
    /// — its parasitics and its model binding — and takes the drive from the
    /// stimulus; a current stimulus cannot drive a voltage source.
    #[test]
    fn using_a_stimulus_keeps_what_the_source_owns() {
        let (library, definition) = library_with_sin();
        let mut source = Component::new(7, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V7", "0");
        source.params =
            "v2=5 tr=1n rs=50 rp=1meg cpar=2p model_library=vendor model_corner=fast".to_owned();

        let follower = SchematicState::prepare_stimulus_use(&source, &definition)
            .expect("a voltage stimulus drives a voltage source")
            .into_component();
        assert_eq!(follower.follows, Some(definition.id()));
        assert_eq!(follower.kind, ComponentType::VoltageSourceSin);
        let driven = library.driven(&follower);
        let params = crate::state::parse_params_string(&driven.params);
        for (field, value) in [
            ("rs", "50"),
            ("rp", "1meg"),
            ("cpar", "2p"),
            ("model_library", "vendor"),
            ("model_corner", "fast"),
            ("va", "3m"),
            ("freq", "1k"),
        ] {
            assert_eq!(
                params.get(field).map(String::as_str),
                Some(value),
                "{field}"
            );
        }
        assert!(!params.contains_key("v2") && !params.contains_key("tr"));

        let current = Component::new(8, ComponentType::CurrentSourcePulse, Point::origin())
            .with_name_value("I8", "0");
        assert!(SchematicState::prepare_stimulus_use(&current, &definition).is_err());
    }
}
