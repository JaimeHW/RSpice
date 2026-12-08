//! Drawing the sources that follow a stimulus as the stimulus's type.

use crate::state::SchematicState;
use crate::state::stimulus_library::definition::StimulusId;
use rspice_design::schematic::component_type::ComponentType;

impl SchematicState {
    /// Draw every source on this sheet that follows `stimulus` as `kind`,
    /// and count those that changed.
    pub fn retype_followers(&mut self, stimulus: StimulusId, kind: ComponentType) -> usize {
        self.design.retype_followers(stimulus, kind)
    }
}
