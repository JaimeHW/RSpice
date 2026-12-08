//! The stimulus an armed independent-source placement follows.

use rspice_design::schematic::component_type::ComponentType;
use rspice_design::stimulus_library::definition::{StimulusDefinition, StimulusId};
use serde::{Deserialize, Serialize};

/// One stimulus armed on the placement cursor.
///
/// Runtime interaction state, like every other `pending_*` payload: it is
/// retired when another tool is armed and it is never written to a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingStimulusPlacement {
    /// The exact placement tool this stimulus belongs to, so re-arming any
    /// other tool retires it — the rule [`super::placement::PendingPartModel`]
    /// keeps for the same reason.
    pub component_type: ComponentType,
    /// The stimulus the placed source is born following.
    pub stimulus: StimulusId,
    /// The stimulus's name when it was armed, as the console line spells it.
    pub name: String,
}

impl PendingStimulusPlacement {
    /// Arm this stimulus.
    #[must_use]
    pub fn of(definition: &StimulusDefinition) -> Self {
        Self {
            component_type: definition.component_type(),
            stimulus: definition.id(),
            name: definition.name().to_owned(),
        }
    }

    /// The stimulus's name, as the console line and the shelf row spell it.
    #[must_use]
    pub fn definition(&self) -> &str {
        &self.name
    }
}
