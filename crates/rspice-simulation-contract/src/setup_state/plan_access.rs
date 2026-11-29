//! The plan's analyses, read from the setup that holds it.

use super::SimulationSetup;
use crate::analysis_kind::AnalysisKind;
use crate::plan_model::{AnalysisInstance, SimulationPlan};

impl SimulationSetup {
    /// Enabled analysis instances in their authoritative presentation and
    /// execution order; none while the setup holds no plan.
    pub fn enabled_analysis_instances(&self) -> impl Iterator<Item = &AnalysisInstance> {
        self.analysis_plan
            .iter()
            .flat_map(|plan| plan.instances())
            .filter(|instance| instance.enabled())
    }

    /// The analyses Run is for: the enabled analyses that no other enabled
    /// analysis runs as its prerequisite, in plan order; every enabled one
    /// when each is another's prerequisite. An AC sweep's operating point
    /// runs because the sweep needs it, so the sweep leads. The first is the
    /// plan's lead analysis.
    pub fn leading_analysis_instances(&self) -> Vec<&AnalysisInstance> {
        let enabled: Vec<&AnalysisInstance> = self.enabled_analysis_instances().collect();
        let prerequisite = |candidate: &AnalysisInstance| {
            enabled.iter().any(|other| {
                other
                    .dependencies()
                    .iter()
                    .any(|dependency| dependency.target() == candidate.id())
            })
        };
        let leading: Vec<&AnalysisInstance> = enabled
            .iter()
            .copied()
            .filter(|candidate| !prerequisite(candidate))
            .collect();
        if leading.is_empty() { enabled } else { leading }
    }

    /// Number of enabled stable instances, including multiple instances of
    /// the same analysis kind.
    pub fn enabled_analysis_instance_count(&self) -> usize {
        self.enabled_analysis_instances().count()
    }

    /// Whether at least one enabled instance has the requested canonical
    /// analysis kind.
    pub fn has_enabled_analysis_kind(&self, kind: AnalysisKind) -> bool {
        self.enabled_analysis_instances()
            .any(|instance| instance.kind() == kind)
    }

    /// Stable plan access used by preflight and presentation.
    pub fn stable_analysis_plan(&self) -> Result<&SimulationPlan, String> {
        self.analysis_plan
            .as_ref()
            .ok_or_else(|| "the setup holds no simulation plan".to_owned())
    }

    /// Mutable stable plan access used only by its transaction-owning editor.
    pub fn stable_analysis_plan_mut(&mut self) -> Result<&mut SimulationPlan, String> {
        self.analysis_plan
            .as_mut()
            .ok_or_else(|| "the setup holds no simulation plan".to_owned())
    }

    /// The first enabled analysis of `kind`, in plan order.
    pub fn first_enabled_instance_of(&self, kind: AnalysisKind) -> Option<&AnalysisInstance> {
        self.enabled_analysis_instances()
            .find(|instance| instance.kind() == kind)
    }
}
