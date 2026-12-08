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

    /// The `.param` cards the directive notes on the design the open test
    /// runs write into its deck, in the order the deck carries them. A block's
    /// notes are written inside its own sub-circuit, so only the top cell's
    /// reach the whole deck.
    #[must_use]
    pub fn deck_param_cards(&self) -> Vec<String> {
        let Ok(projection) = self.plan_inspect_design_projection() else {
            return Vec::new();
        };
        let Some(root) = projection.root_schematic() else {
            return Vec::new();
        };
        root.document()
            .design_notes
            .iter()
            .filter(|note| note.kind == crate::state::DesignNoteKind::SpiceDirective)
            .flat_map(|note| rspice_simulation::netlist_gen::directive_cards(&note.text))
            .filter(|(_, keyword, _)| matches!(keyword.as_str(), ".param" | ".params"))
            .map(|(_, _, card)| card)
            .collect()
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
