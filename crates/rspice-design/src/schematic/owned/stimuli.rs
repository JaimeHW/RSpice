//! Replacing a source whose drive changes its component type.
use super::super::component::Component;
use super::super::document::SchematicDocument;
use super::Schematic;

/// The texts of a drawing that can name a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum FileText {
    /// The value of a part.
    Value,
    /// The parameters of a part.
    Params,
    /// The text of a note.
    Note,
}

impl FileText {
    /// What the object `id` of `drawing` says there.
    #[must_use]
    pub fn read(self, drawing: &SchematicDocument, id: u64) -> Option<&str> {
        let part = || drawing.components.iter().find(|part| part.id == id);
        match self {
            Self::Value => part().map(|part| part.value.as_str()),
            Self::Params => part().map(|part| part.params.as_str()),
            Self::Note => (drawing.design_notes.iter())
                .find(|note| note.id == id)
                .map(|note| note.text.as_str()),
        }
    }
}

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

    /// Draw every source that follows `stimulus` as `kind`, the stimulus's
    /// type, and count those that changed.
    ///
    /// Outside the drawing's history, as a cell rename rebinds placements:
    /// the change belongs to the stimulus's edit, not to this drawing's, and
    /// the line a follower writes already reads its type from the stimulus.
    /// This keeps the symbol it is drawn with the stimulus's.
    pub fn retype_followers(
        &mut self,
        stimulus: crate::stimulus_library::definition::StimulusId,
        kind: crate::schematic::component_type::ComponentType,
    ) -> usize {
        let mut retyped = 0;
        for component in &mut self.document.unstamped_mut().components {
            if component.follows == Some(stimulus) && component.kind != kind {
                component.kind = kind;
                retyped += 1;
            }
        }
        if retyped > 0 {
            self.document.touch();
            self.invalidate_topology();
        }
        retyped
    }

    /// Write what a stimulus library step sets on the source `id`: its type,
    /// its line fields and the stimulus it follows. False when the drawing
    /// holds no such source.
    ///
    /// Outside the drawing's history, as [`Self::retype_followers`] is: the
    /// change is one step of the library's, which the project history takes
    /// back with the library itself.
    pub fn set_source_drive(
        &mut self,
        id: u64,
        kind: crate::schematic::component_type::ComponentType,
        value: &str,
        params: &str,
        follows: Option<crate::stimulus_library::definition::StimulusId>,
    ) -> bool {
        let Some(component) = self
            .document
            .unstamped_mut()
            .components
            .iter_mut()
            .find(|component| component.id == id)
        else {
            return false;
        };
        value.clone_into(&mut component.value);
        params.clone_into(&mut component.params);
        component.kind = kind;
        component.follows = follows;
        self.document.touch();
        self.invalidate_topology();
        true
    }

    /// Have the object `id` say `text` in the text `of` it. False when the
    /// drawing holds no such object.
    ///
    /// Outside the drawing's history, as [`Self::set_source_drive`] is: the
    /// files that several drawings name move in one step of the project.
    pub fn set_file_text(&mut self, id: u64, of: FileText, text: &str) -> bool {
        let document = self.document.unstamped_mut();
        let held = match of {
            FileText::Value | FileText::Params => (document.components.iter_mut())
                .find(|part| part.id == id)
                .map(|part| match of {
                    FileText::Value => &mut part.value,
                    _ => &mut part.params,
                }),
            FileText::Note => (document.design_notes.iter_mut())
                .find(|note| note.id == id)
                .map(|note| &mut note.text),
        };
        let Some(held) = held else {
            return false;
        };
        text.clone_into(held);
        self.document.touch();
        self.invalidate_topology();
        true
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
