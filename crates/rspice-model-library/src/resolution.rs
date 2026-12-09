//! Ordered model-library bindings a simulation plan reads.

use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Serialize};

/// One ordered model-library binding owned by a simulation plan.
///
/// The name is the project-catalog identity, the digest prevents a refreshed
/// or replaced source from being accepted under an old plan, and the optional
/// corner is the plan's nominal section override. Vector order is executable
/// precedence; it is never reconstructed from the manager's hash map. An
/// unticked binding stays in the list, in its place, and the run leaves it
/// out: [`crate::ModelCatalog::resolve_simulation_plan_bindings`] resolves
/// only the ticked ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationPlanModelBinding {
    pub library_name: String,
    pub source_digest: ContentDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_corner: Option<String>,
    /// Whether the run reads this library. Written only when unticked.
    #[serde(default = "ticked", skip_serializing_if = "is_ticked")]
    pub enabled: bool,
}

const fn ticked() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_ticked(enabled: &bool) -> bool {
    *enabled
}

impl SimulationPlanModelBinding {
    pub fn validate(&self) -> Result<(), String> {
        for (field, value) in [("library name", self.library_name.as_str())]
            .into_iter()
            .chain(
                self.selected_corner
                    .as_deref()
                    .map(|value| ("corner section", value)),
            )
        {
            if value.is_empty() || value != value.trim() || value.chars().any(char::is_control) {
                return Err(format!(
                    "Simulation-plan model {field} must be nonempty, trimmed, and control-free"
                ));
            }
        }
        Ok(())
    }
}
