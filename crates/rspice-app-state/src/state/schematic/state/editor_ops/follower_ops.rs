//! What a step of the project writes on a sheet outside its own history.

use crate::state::SchematicState;
use crate::state::stimulus_library::definition::StimulusId;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::owned::FileText;

impl SchematicState {
    /// Draw every source on this sheet that follows `stimulus` as `kind`,
    /// and count those that changed.
    pub fn retype_followers(&mut self, stimulus: StimulusId, kind: ComponentType) -> usize {
        self.design.retype_followers(stimulus, kind)
    }

    /// Write what a stimulus library step sets on the source `id`, outside
    /// this drawing's history; false when the drawing holds no such source.
    pub fn set_source_drive(
        &mut self,
        id: u64,
        kind: ComponentType,
        value: &str,
        params: &str,
        follows: Option<StimulusId>,
    ) -> bool {
        let written = self
            .design
            .set_source_drive(id, kind, value, params, follows);
        if written {
            self.session.is_dirty = true;
        }
        written
    }

    /// Have the object `id` say `text` where it can name a file, outside this
    /// drawing's history; false when the drawing holds no such object.
    pub fn set_file_text(&mut self, id: u64, of: FileText, text: &str) -> bool {
        let written = self.design.set_file_text(id, of, text);
        self.session.is_dirty |= written;
        written
    }
}
