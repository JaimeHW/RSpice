//! Which solver options an analysis owns.
use super::*;
use crate::numeric_override::SolverOwnership;

impl SimulationPlan {
    pub fn solver_ownership(&self, id: AnalysisInstanceId) -> SolverOwnership {
        self.instance(id).map_or(SolverOwnership::NONE, |instance| {
            self.solver_ownership_for_draft(instance.draft(), instance.numeric_override())
        })
    }

    pub fn solver_ownership_for_draft(
        &self,
        draft: &AnalysisDraft,
        defaults: Option<&AnalysisNumericOverride>,
    ) -> SolverOwnership {
        draft.solver_ownership_with_options(defaults)
    }
}

#[cfg(test)]
mod tests;
