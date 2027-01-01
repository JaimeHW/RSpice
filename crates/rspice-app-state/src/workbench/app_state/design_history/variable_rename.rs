//! A variable given another name, everywhere the tests read it.
//!
//! A test reads a variable by its name: in other variables, in its analyses,
//! in a row of Corners & sweeps, in the voltages a run starts from and in its
//! measurements. Each of them takes the new name in the same step as the
//! variable, so that one Undo takes all of it back. A variable of one test is
//! renamed in that test, as a step of its own. A shared variable is renamed
//! in every test, as a step of the tests list, and a test that sets the name
//! itself gives its own value the new name too, since that value is the
//! shared variable's in that test.
//!
//! What a part on a drawing reads is not the test's to change, so it keeps
//! the old name here.

use rspice_simulation_contract::options::SimulationOptions;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_simulation_contract::plan_payload::SimulationPlanPayload;
use rspice_simulation_contract::run_set::RunSetState;
use rspice_simulation_contract::variable_uses::{
    RenamedReaders, VariableReaders, readers_before_rename, renamed_readers,
};

use super::setup_rename::{MovedNames, adopt_names};
use super::*;
use crate::product::{DesignVariableId, SimulationPlanId};
use crate::simulation::plan::OptionsDialogState;

/// The page a rename is made on, which names its step of Undo.
const VARIABLES_PAGE: &str = "Variables";

/// The parts of one test's setup, beside what its pages hold, that read a
/// variable.
pub(super) struct TestReaders<'a> {
    pub(super) analyses: &'a SimulationPlan,
    pub(super) run_set: &'a RunSetState,
    pub(super) options: &'a SimulationOptions,
}

impl TestReaders<'_> {
    /// Write `to` for `from` in what the test's pages hold, and return the
    /// parts of its setup that changed with it and how many places there
    /// were. The variable itself is the caller's to rename.
    pub(super) fn rename(
        &self,
        payload: &mut SimulationPlanPayload,
        from: &str,
        to: &str,
    ) -> Result<(MovedNames, usize), String> {
        let renamed = renamed_readers(self.with(payload), from, to)?;
        Self::take(payload, renamed)
    }

    /// The way back of [`Self::rename`] of `from` to `to`, made when the test
    /// read as `before`: what the rename left as it is reads again what it
    /// read then, letter for letter.
    pub(super) fn rename_back(
        &self,
        payload: &mut SimulationPlanPayload,
        before: VariableReaders<'_>,
        from: &str,
        to: &str,
    ) -> Result<(MovedNames, usize), String> {
        let back = readers_before_rename(self.with(payload), before, from, to)?;
        Self::take(payload, back)
    }

    fn with<'r>(&'r self, payload: &'r SimulationPlanPayload) -> VariableReaders<'r> {
        VariableReaders {
            variables: &payload.design_variables,
            analyses: self.analyses,
            run_set: self.run_set,
            options: self.options,
            specifications: &payload.specification_definitions,
        }
    }

    /// Give the pages what `renamed` holds of them, and return the rest.
    fn take(
        payload: &mut SimulationPlanPayload,
        renamed: RenamedReaders,
    ) -> Result<(MovedNames, usize), String> {
        if let Some(mut variables) = renamed.variables {
            for (held, variable) in payload.design_variables.iter().zip(&mut variables) {
                if held != variable {
                    variable.revision = held.revision.next().map_err(|error| error.to_string())?;
                }
            }
            payload.design_variables = variables;
        }
        if let Some(specifications) = renamed.specifications {
            payload.specs = specifications
                .iter()
                .map(|specification| specification.projected_entry())
                .collect();
            payload.specification_definitions = specifications;
        }
        Ok((
            MovedNames {
                analyses: renamed.analyses,
                run_set: renamed.run_set,
                options: renamed.options,
                soa_checks: None,
                fields: renamed.places,
            },
            renamed.places,
        ))
    }
}

impl Model {
    /// Call the variable `id`, one of the test `plan`, which is open, or a
    /// shared one, `to`, with every place of the tests that reads it: one
    /// step. Returns how many places took the name with it.
    ///
    /// # Errors
    ///
    /// Why the name cannot be taken. Nothing changed then.
    pub fn rename_variable(
        &mut self,
        plan: SimulationPlanId,
        id: DesignVariableId,
        to: &str,
    ) -> Result<usize, String> {
        let is_shared = self
            .sim_setup
            .shared_variables
            .iter()
            .any(|variable| variable.id == id);
        if is_shared {
            return self.rename_shared_variable(id, to);
        }
        let step = self.setup_snapshot(
            SetupParts::PLAN_DATA
                .and(SetupParts::ANALYSES)
                .and(SetupParts::RUN_SET)
                .and(SetupParts::OPTIONS),
        );
        let gone = || "The variable is no longer in this test.".to_owned();
        let mut workspace = self.workspace.clone();
        let mut variable = workspace
            .content
            .plan_data(plan)
            .and_then(|payload| payload.design_variables.iter().find(|held| held.id == id))
            .cloned()
            .ok_or_else(gone)?;
        let from = std::mem::replace(&mut variable.name, to.to_owned());
        workspace
            .content
            .replace_design_variable(plan, id, variable)
            .map_err(|error| error.to_string())?;
        let mut setup = self.sim_setup.clone();
        let readers = TestReaders {
            analyses: self.sim_setup.stable_analysis_plan()?,
            run_set: &self.sim_setup.run_set,
            options: &self.sim_setup.options,
        };
        let payload = workspace.content.plan_data_mut(plan).ok_or_else(gone)?;
        let (names, places) = readers.rename(payload, &from, to)?;
        workspace.content.sync_legacy_specs_projection(plan);
        workspace
            .content
            .validate_simulation_configuration()
            .map_err(|error| error.to_string())?;
        if let Some(options) = &names.options {
            setup.session.options_draft = OptionsDialogState::from_options(options);
        }
        let receipt = adopt_names(
            &mut setup.setup,
            names,
            &format!("Renamed design variable {from} to {to}."),
        )?;
        self.workspace = workspace;
        self.sim_setup = setup;
        self.record_setup_change(VARIABLES_PAGE, step);
        self.record_plan_receipt(receipt);
        Ok(places)
    }
}

#[cfg(test)]
mod tests;
