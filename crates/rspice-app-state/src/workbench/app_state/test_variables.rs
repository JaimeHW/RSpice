//! A test's variables as its runs read them: the project's shared variables
//! under the test's own. Every page and check that reads a test's variables
//! asks here, so a shared variable reaches each of them as one of the test's
//! own would.

use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;

use crate::product::SimulationPlanId;
use crate::workbench::app_state::model::Model;

impl Model {
    /// The open test's variables as its runs read them.
    #[must_use]
    pub fn test_variables(&self) -> EffectiveDesignVariables {
        match self.sim_setup.stable_analysis_plan() {
            Ok(plan) => self.variables_of_test(plan.id()),
            Err(_) => EffectiveDesignVariables::default(),
        }
    }

    /// The variables of the test `plan` as its runs read them.
    #[must_use]
    pub fn variables_of_test(&self, plan: SimulationPlanId) -> EffectiveDesignVariables {
        let own = self
            .workspace
            .content
            .plan_data(plan)
            .map_or(&[][..], |payload| payload.design_variables.as_slice());
        self.sim_setup.variables_of(own)
    }
}
