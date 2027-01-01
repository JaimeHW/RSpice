//! The project's shared variables, edited as steps of the tests list.
//!
//! The shared list belongs to the tests list rather than to the open test,
//! so each edit of it is one Undo step of the list's, beside the open test's
//! own steps. Sharing a test's variable, or keeping a shared one in one test,
//! moves it between the shared list and that test in the same step. Every
//! test whose variables read differently after a step has its runs marked as
//! made before it, and its own steps carry on from where they stood.

use std::collections::HashSet;

use super::super::setup_rename::{MovedNames, adopt_names};
use super::super::variable_rename::TestReaders;
use super::*;
use crate::product::{DesignVariableId, ObjectRevision};
use crate::simulation::plan::OptionsDialogState;
use crate::workbench::app_state::sim_setup::SimSetupState;
use rspice_results::specification::SpecificationDefinition;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::effective_variables::{
    EffectiveDesignVariables, shared_list_refusal,
};
use rspice_simulation_contract::variable_uses::{
    VariableReaders, VariableUses, rename_in_variables,
};

/// What a step of the shared list changed: the list, and the variables of
/// the one test a variable moved into or out of.
#[derive(Debug, Clone)]
pub(super) struct SharedChange {
    pub(super) before: Vec<DesignVariable>,
    pub(super) after: Vec<DesignVariable>,
    pub(super) test: Option<TestVariables>,
}

/// One test's own variables before and after a step.
#[derive(Debug, Clone)]
pub(super) struct TestVariables {
    pub(super) id: SimulationPlanId,
    pub(super) before: Vec<DesignVariable>,
    pub(super) after: Vec<DesignVariable>,
}

/// A shared variable called something else, and what that replaced, so that
/// Undo gives back what stood there rather than the old name in every place
/// that reads the new one.
#[derive(Debug, Clone)]
pub(super) struct SharedRename {
    id: DesignVariableId,
    before: Vec<DesignVariable>,
    after: Vec<DesignVariable>,
    /// Every test that read the variable, or its new name already.
    tests: Vec<HeldReaders>,
}

/// What one test read its variables in before a rename.
#[derive(Debug, Clone)]
struct HeldReaders {
    setup: SimulationPlanImportDocument,
    variables: Vec<DesignVariable>,
    specifications: Vec<SpecificationDefinition>,
}

impl HeldReaders {
    fn readers(&self) -> VariableReaders<'_> {
        VariableReaders {
            variables: &self.variables,
            analyses: &self.setup.analysis_plan,
            run_set: &self.setup.run_set,
            options: &self.setup.options,
            specifications: &self.specifications,
        }
    }
}

impl SharedRename {
    /// Whether the list stands as the rename left it (`Undo`) or as it was
    /// before it (`Redo`).
    pub(super) fn stands(&self, model: &Model, way: Way) -> bool {
        let standing = if way == Way::Undo {
            &self.after
        } else {
            &self.before
        };
        model.sim_setup.shared_variables == *standing
    }

    /// Take the rename back (`Undo`) or make it again (`Redo`) in `next`.
    /// Returns the tests moved, from their revisions in `model`.
    pub(super) fn put(
        &self,
        next: &mut TestsList,
        model: &Model,
        way: Way,
    ) -> Result<Vec<Moved>, String> {
        let (list, back) = match way {
            Way::Undo => (&self.before, Some(self)),
            Way::Redo => (&self.after, None),
        };
        let name = list
            .iter()
            .find(|variable| variable.id == self.id)
            .map(|variable| variable.name.as_str())
            .ok_or_else(no_longer_shared)?;
        let (_, moved) = next.rename_shared(model, self.id, name, back)?;
        Ok(moved)
    }

    /// About what the step holds in memory.
    pub(super) fn bytes(&self) -> usize {
        let tests = self.tests.iter().map(|held| {
            held_bytes(&held.setup) + held_bytes(&held.variables) + held_bytes(&held.specifications)
        });
        held_bytes(&self.before) + held_bytes(&self.after) + tests.sum::<usize>()
    }
}

/// A test whose revision a step moved, from and to.
pub(super) type Moved = (SimulationPlanId, ObjectRevision, ObjectRevision);

impl SharedChange {
    /// Whether the lists stand as this step left them (`Undo`) or as they
    /// were before it (`Redo`).
    pub(super) fn stands(&self, model: &Model, way: Way) -> bool {
        let pick = |before, after| if way == Way::Undo { after } else { before };
        model.sim_setup.shared_variables == *pick(&self.before, &self.after)
            && self.test.as_ref().is_none_or(|test| {
                own_variables(&model.workspace, test.id)
                    == pick(&test.before, &test.after).as_slice()
            })
    }

    /// Make the lists what they were before the step (`Undo`) or after it
    /// (`Redo`) in `next`.
    pub(super) fn put(&self, next: &mut TestsList, way: Way) -> Result<(), String> {
        let pick = |before: &Vec<DesignVariable>, after: &Vec<DesignVariable>| {
            if way == Way::Undo {
                before.clone()
            } else {
                after.clone()
            }
        };
        next.setup.shared_variables = pick(&self.before, &self.after);
        if let Some(test) = &self.test {
            next.own_variables_mut(test.id)?.design_variables = pick(&test.before, &test.after);
        }
        Ok(())
    }
}

impl Model {
    /// Change the project's shared variables with `change`, as one step of
    /// the tests list named `description` ("adding the shared variable
    /// VDD"). A change that leaves the list as it was records nothing.
    pub fn edit_shared_variables(
        &mut self,
        description: &str,
        change: impl FnOnce(&mut Vec<DesignVariable>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut next = self.clone_for_tests_list();
        change(&mut next.setup.shared_variables)?;
        self.commit_shared_change(description.to_owned(), next, None)
    }

    /// Make the variable `id` of the test `plan` one every test reads: one
    /// step. Where the list shares the name already, the test's value takes
    /// the shared one's place. A test that sets the name itself keeps its
    /// own value.
    pub fn share_variable(
        &mut self,
        plan: SimulationPlanId,
        id: DesignVariableId,
    ) -> Result<(), String> {
        let mut next = self.clone_for_tests_list();
        let name = next.share(plan, id)?;
        self.commit_shared_change(format!("sharing {name}"), next, Some(plan))
    }

    /// Why [`Self::share_variable`] would refuse `id` of the test `plan`,
    /// tried on a copy that changes nothing: what a control offering it is
    /// greyed for.
    #[must_use]
    pub fn share_variable_refusal(
        &self,
        plan: SimulationPlanId,
        id: DesignVariableId,
    ) -> Option<String> {
        let mut next = self.clone_for_tests_list();
        next.share(plan, id)
            .and_then(|_| next.check_shared_list(self))
            .err()
    }

    /// Why [`Self::keep_variable_in_test`] would refuse the shared `id` for
    /// the test `plan`, tried on a copy that changes nothing.
    #[must_use]
    pub fn keep_variable_refusal(
        &self,
        plan: SimulationPlanId,
        id: DesignVariableId,
    ) -> Option<String> {
        let mut next = self.clone_for_tests_list();
        next.keep(plan, id)
            .and_then(|_| next.check_shared_list(self))
            .err()
    }

    /// Take the shared variable `id` out of the shared list and keep it in
    /// the test `plan` alone: one step. A test that sets the name itself
    /// already keeps its own value, and the shared one goes.
    pub fn keep_variable_in_test(
        &mut self,
        plan: SimulationPlanId,
        id: DesignVariableId,
    ) -> Result<(), String> {
        let mut next = self.clone_for_tests_list();
        let name = next.keep(plan, id)?;
        let test = self.test_name(plan);
        self.commit_shared_change(format!("keeping {name} in {test}"), next, Some(plan))
    }

    /// Call the shared variable `id` `to`, with every place of every test
    /// that reads it: one step of the tests list. A test that sets the name
    /// itself gives its own value the new name too. Returns how many places
    /// took the name.
    pub(in crate::workbench::app_state::design_history) fn rename_shared_variable(
        &mut self,
        id: DesignVariableId,
        to: &str,
    ) -> Result<usize, String> {
        let before = self.sim_setup.shared_variables.clone();
        let from = before
            .iter()
            .find(|variable| variable.id == id)
            .map(|variable| variable.name.clone())
            .ok_or_else(no_longer_shared)?;
        let mut next = self.clone_for_tests_list();
        let tests = next.held_readers(&from, to)?;
        let (places, moved) = next.rename_shared(self, id, to, None)?;
        next.check_shared_list(self)?;
        let after = next.setup.shared_variables.clone();
        next.adopt(self)?;
        self.project_design_history.setup.carry(&moved);
        self.record_tests_list_change(
            format!("renaming the shared variable {from}"),
            TestCatalogChange::SharedRenamed(SharedRename {
                id,
                before,
                after,
                tests,
            }),
        );
        Ok(places)
    }

    /// Change the project's shared variables and the own variables of the
    /// test `plan` together with `change`, as one step of the tests list
    /// named `description`: an edit that reaches a shared variable and one
    /// of the test's own at once, such as deleting both.
    pub fn edit_variables(
        &mut self,
        plan: SimulationPlanId,
        description: &str,
        change: impl FnOnce(&mut Vec<DesignVariable>, &mut Vec<DesignVariable>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut next = self.clone_for_tests_list();
        let mut own = std::mem::take(&mut next.own_variables_mut(plan)?.design_variables);
        change(&mut next.setup.shared_variables, &mut own)?;
        next.own_variables_mut(plan)?.design_variables = own;
        self.commit_shared_change(description.to_owned(), next, Some(plan))
    }

    /// Adopt `next`, whose shared list (and the own variables of `test`)
    /// a step changed, and record the step.
    fn commit_shared_change(
        &mut self,
        description: String,
        mut next: TestsList,
        test: Option<SimulationPlanId>,
    ) -> Result<(), String> {
        let test = test.map(|id| TestVariables {
            id,
            before: own_variables(&self.workspace, id).to_vec(),
            after: own_variables(&next.workspace, id).to_vec(),
        });
        let change = SharedChange {
            before: self.sim_setup.shared_variables.clone(),
            after: next.setup.shared_variables.clone(),
            test,
        };
        if change.before == change.after
            && change
                .test
                .as_ref()
                .is_none_or(|test| test.before == test.after)
        {
            return Ok(());
        }
        next.check_shared_list(self)?;
        let moved = next.expire_runs(self)?;
        next.adopt(self)?;
        self.project_design_history.setup.carry(&moved);
        self.record_tests_list_change(description, TestCatalogChange::Shared(change));
        Ok(())
    }
}

impl TestsList {
    /// Move the variable `id` of the test `plan` into the shared list, in
    /// the place of a shared one of its name. Returns its name.
    fn share(&mut self, plan: SimulationPlanId, id: DesignVariableId) -> Result<String, String> {
        let own = &mut self.own_variables_mut(plan)?.design_variables;
        let at = own
            .iter()
            .position(|variable| variable.id == id)
            .ok_or_else(|| "The variable is no longer in this test.".to_owned())?;
        let variable = own.remove(at);
        let name = variable.name.clone();
        let shared = &mut self.setup.shared_variables;
        match shared
            .iter()
            .position(|held| held.name.eq_ignore_ascii_case(&variable.name))
        {
            Some(place) => shared[place] = variable,
            None => shared.push(variable),
        }
        Ok(name)
    }

    /// Move the shared variable `id` into the test `plan`, which keeps its
    /// own value where it sets the name itself. Returns its name.
    fn keep(&mut self, plan: SimulationPlanId, id: DesignVariableId) -> Result<String, String> {
        let shared = &mut self.setup.shared_variables;
        let at = shared
            .iter()
            .position(|variable| variable.id == id)
            .ok_or_else(no_longer_shared)?;
        let variable = shared.remove(at);
        let name = variable.name.clone();
        let own = &mut self.own_variables_mut(plan)?.design_variables;
        if !own
            .iter()
            .any(|held| held.name.eq_ignore_ascii_case(&variable.name))
        {
            own.push(variable);
        }
        Ok(name)
    }

    /// What each test that reads the variable `from`, or `to` already, reads
    /// its variables in, for Undo to give back after `from` is renamed `to`.
    fn held_readers(&self, from: &str, to: &str) -> Result<Vec<HeldReaders>, String> {
        let mut held = Vec::new();
        for test in self.setup.plan_order() {
            let payload = self.workspace.content.plan_data(test);
            let readers = HeldReaders {
                setup: self
                    .setup
                    .export_plan(test)
                    .map_err(|error| error.to_string())?,
                variables: own_variables(&self.workspace, test).to_vec(),
                specifications: payload.map_or_else(Vec::new, |payload| {
                    payload.specification_definitions.clone()
                }),
            };
            let uses = VariableUses::of(readers.readers());
            let sets_it = readers
                .variables
                .iter()
                .any(|variable| variable.name.eq_ignore_ascii_case(from));
            if sets_it || !uses.places(from).is_empty() || !uses.places(to).is_empty() {
                held.push(readers);
            }
        }
        Ok(held)
    }

    /// Call the shared variable `id` `to`, and write the name in every place
    /// of every test that reads it. Where this takes the rename `back`, what
    /// it replaced is put back instead. Returns how many places there were
    /// and the tests moved, from their revisions in `model`.
    fn rename_shared(
        &mut self,
        model: &Model,
        id: DesignVariableId,
        to: &str,
        back: Option<&SharedRename>,
    ) -> Result<(usize, Vec<Moved>), String> {
        let tests = self.setup.plan_order();
        let shared = &mut self.setup.shared_variables;
        let at = shared
            .iter()
            .position(|variable| variable.id == id)
            .ok_or_else(no_longer_shared)?;
        let from = shared[at].name.clone();
        let named = |variable: &DesignVariable| variable.name.eq_ignore_ascii_case(to);
        if !from.eq_ignore_ascii_case(to) {
            if shared.iter().any(named) {
                return Err(format!("{to} is taken by another variable."));
            }
            if let Some(test) = tests
                .iter()
                .find(|test| own_variables(&self.workspace, **test).iter().any(named))
            {
                return Err(format!(
                    "{to} is taken by a variable of the test {}.",
                    model.test_name(*test)
                ));
            }
        }
        let mut places = rename_in_variables(shared, &from, to);
        shared[at].name = to.to_owned();
        shared[at].validate()?;
        if let Some(rename) = back {
            shared.clone_from(&rename.before);
        }
        let mut reading = Vec::new();
        for test in tests {
            let held = back.and_then(|rename| {
                let mut tests = rename.tests.iter();
                tests.find(|held| held.setup.source_plan_id == test)
            });
            let (names, count) = self.rename_in_test(test, &from, to, held)?;
            places += count;
            if names.analyses.is_some() || names.run_set.is_some() || names.options.is_some() {
                reading.push((test, names));
            }
        }
        // Every test that reads the variable reads it by another name now.
        let mut moved = self.expire_runs(model)?;
        let detail = format!("Renamed shared variable {from} to {to}.");
        for (test, names) in reading {
            self.adopt_in(test, names, &detail)?;
        }
        for (test, _, reached) in &mut moved {
            *reached = revision_of(&self.setup, *test)?;
        }
        Ok((places, moved))
    }

    /// Write `to` for the shared variable `from` in what the pages of `test`
    /// hold, its own value for the name included, or give them back what
    /// they `held` before the rename this takes back. Returns the parts of
    /// its setup that change with it, and how many places there were.
    fn rename_in_test(
        &mut self,
        test: SimulationPlanId,
        from: &str,
        to: &str,
        held: Option<&HeldReaders>,
    ) -> Result<(MovedNames, usize), String> {
        let setup = self
            .setup
            .export_plan(test)
            .map_err(|error| error.to_string())?;
        let payload = self.own_variables_mut(test)?;
        let readers = TestReaders {
            analyses: &setup.analysis_plan,
            run_set: &setup.run_set,
            options: &setup.options,
        };
        let changed = match held {
            Some(held) => readers.rename_back(payload, held.readers(), to, from)?,
            None => readers.rename(payload, from, to)?,
        };
        if let Some(own) = payload
            .design_variables
            .iter_mut()
            .find(|variable| variable.name.eq_ignore_ascii_case(from))
        {
            // As the test wrote it, where it set the name before the rename.
            own.name = held
                .and_then(|held| held.variables.iter().find(|held| held.id == own.id))
                .filter(|held| held.name.eq_ignore_ascii_case(to))
                .map_or_else(|| to.to_owned(), |held| held.name.clone());
            own.revision = own.revision.next().map_err(|error| error.to_string())?;
        }
        if self.setup.stable_analysis_plan()?.id() == test {
            self.workspace.content.sync_legacy_specs_projection(test);
        }
        Ok(changed)
    }

    /// Make `names` those of `test`, as one change of it named `detail`. A
    /// test put away takes them open, then goes back to its place.
    fn adopt_in(
        &mut self,
        test: SimulationPlanId,
        names: MovedNames,
        detail: &str,
    ) -> Result<(), String> {
        let open = self.setup.stable_analysis_plan()?.id();
        if test == open {
            if let Some(options) = &names.options {
                self.setup.session.options_draft = OptionsDialogState::from_options(options);
            }
            return adopt_names(&mut self.setup.setup, names, detail).map(|_| ());
        }
        let setup = &mut self.setup.setup;
        setup
            .activate_plan(test)
            .map_err(|error| error.to_string())?;
        adopt_names(setup, names, detail)?;
        setup
            .activate_plan(open)
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// The payload of the test `plan`, made where it has none yet.
    pub(super) fn own_variables_mut(
        &mut self,
        plan: SimulationPlanId,
    ) -> Result<&mut rspice_simulation_contract::plan_payload::SimulationPlanPayload, String> {
        if self.setup.plan_name(plan).is_none() {
            return Err("That test is no longer in the project.".to_owned());
        }
        if self.setup.stable_analysis_plan()?.id() == plan {
            Ok(self.workspace.content.ensure_active_plan_data(plan))
        } else {
            self.workspace.content.migrate_inactive_plan_data(plan);
            self.workspace
                .content
                .plan_data_mut(plan)
                .ok_or_else(|| "That test is no longer in the project.".to_owned())
        }
    }

    /// Refuse a shared list that `model`'s did not already hold in the same
    /// way: one that uses a variable a test sets alone, or that lists a
    /// variable a test holds too.
    pub(super) fn check_shared_list(&self, model: &Model) -> Result<(), String> {
        let shared = &self.setup.shared_variables;
        let held = self
            .workspace
            .content
            .simulation_plan_payloads
            .iter()
            .flat_map(|record| &record.payload.design_variables)
            .map(|variable| variable.id)
            .collect::<HashSet<_>>();
        if shared.iter().any(|variable| held.contains(&variable.id)) {
            return Err("A variable cannot be shared and kept in a test at once.".to_owned());
        }
        let refusal = |setup: &SimSetupState, workspace: &crate::state::ProjectWorkspace| {
            let names = setup
                .plan_order()
                .into_iter()
                .map(|id| {
                    let name = setup
                        .plan_name(id)
                        .map_or_else(String::new, ToString::to_string);
                    (name, own_variables(workspace, id).to_vec())
                })
                .collect::<Vec<_>>();
            shared_list_refusal(
                &setup.shared_variables,
                names
                    .iter()
                    .map(|(name, own)| (name.as_str(), own.as_slice())),
            )
        };
        match refusal(&self.setup, &self.workspace) {
            Some(reason)
                if refusal(&model.sim_setup, &model.workspace).as_ref() != Some(&reason) =>
            {
                Err(reason)
            }
            _ => Ok(()),
        }
    }

    /// Mark the runs of every test whose variables read differently in this
    /// copy than in `model` as made before the change: each one's revision
    /// moves on. Returns the tests moved, from and to.
    pub(super) fn expire_runs(&mut self, model: &Model) -> Result<Vec<Moved>, String> {
        let mut moved = Vec::new();
        for id in self.setup.plan_order() {
            let before = model
                .sim_setup
                .variables_of(own_variables(&model.workspace, id));
            let after = self.setup.variables_of(own_variables(&self.workspace, id));
            if reads_alike(&before, &after) {
                continue;
            }
            let from = revision_of(&self.setup, id)?;
            self.setup
                .commit_plan_configuration_change(id, "The shared variables changed.")
                .map_err(|error| error.to_string())?;
            moved.push((id, from, revision_of(&self.setup, id)?));
        }
        Ok(moved)
    }
}

fn no_longer_shared() -> String {
    "The variable is no longer shared.".to_owned()
}

/// The own variables of the test `id` in `workspace`; none where it holds
/// none yet.
fn own_variables(
    workspace: &crate::state::ProjectWorkspace,
    id: SimulationPlanId,
) -> &[DesignVariable] {
    workspace
        .content
        .plan_data(id)
        .map_or(&[][..], |payload| payload.design_variables.as_slice())
}

/// Whether a run reads the same variables under `before` and `after`: the
/// same records by name, wherever each comes from.
fn reads_alike(before: &EffectiveDesignVariables, after: &EffectiveDesignVariables) -> bool {
    let by_name = |variables: &EffectiveDesignVariables| {
        let mut sorted = variables.variables().to_vec();
        sorted.sort_by_key(|variable| variable.name.to_ascii_lowercase());
        sorted
    };
    by_name(before) == by_name(after)
}

/// The revision of the test `id`, open or not.
fn revision_of(setup: &SimSetupState, id: SimulationPlanId) -> Result<ObjectRevision, String> {
    if let Some(plan) = setup.analysis_plan.as_ref().filter(|plan| plan.id() == id) {
        return Ok(plan.revision());
    }
    setup
        .inactive_plans()
        .iter()
        .find(|plan| plan.id() == id)
        .map(|plan| plan.revision())
        .ok_or_else(|| "That test is no longer in the project.".to_owned())
}

#[cfg(test)]
mod tests;
