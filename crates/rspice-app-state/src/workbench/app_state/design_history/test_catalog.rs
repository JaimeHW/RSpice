//! The tests list's own steps: a test added, deleted, renamed, moved, or
//! taken into or out of the enabled tests' run, and an edit of the shared
//! variables every test reads, each one Undo step beside the open test's
//! setup steps.
//!
//! A step holds what it changed and no more. A deleted test is held whole,
//! its setup with its variables, outputs and limits, so Undo puts it back
//! where it stood; a rename holds the two names, a move the two places.
//! Undo on a Simulate page takes the newest step, a setup step of the open
//! test or a step of the list, and Redo the one it last took back.

mod shared_variables;

use std::collections::VecDeque;

use self::shared_variables::{SharedChange, SharedRename};
use super::*;
use crate::product::SimulationPlanId;
use crate::state::{UndoSequence, next_undo_sequence};
use rspice_simulation_contract::plan_catalog::{
    RemovedSimulationPlan, SimulationPlanImportDocument, SimulationPlanName,
};
use rspice_simulation_contract::plan_payload::{
    SimulationPlanPayload, SimulationPlanPayloadRecord,
};

/// One step of the tests list.
#[derive(Debug, Clone)]
pub(super) struct TestCatalogRecord {
    pub(super) description: String,
    change: TestCatalogChange,
    /// Where the step was recorded among every step, oldest lowest.
    pub(super) order: u64,
    /// Where the step sits in the undo order shared with the drawing,
    /// stamped again each time it is undone or redone.
    pub(super) sequence: UndoSequence,
    /// About what the step holds in memory.
    pub(super) bytes: usize,
}

#[derive(Debug, Clone)]
enum TestCatalogChange {
    /// Tests that joined the list, or left it when `joined` is false; the
    /// ones out of the list are held whole, in the order they left. The test
    /// open before the step and the one open after it are opened again by
    /// Undo and Redo.
    Membership {
        joined: bool,
        ids: Vec<SimulationPlanId>,
        held: Vec<HeldTest>,
        open_before: SimulationPlanId,
        open_after: SimulationPlanId,
    },
    Renamed {
        id: SimulationPlanId,
        before: SimulationPlanName,
        after: SimulationPlanName,
    },
    /// Tests taken into the enabled tests' run (`enabled`) or out of it,
    /// each with whether it ran before.
    Enabled {
        tests: Vec<(SimulationPlanId, bool)>,
        enabled: bool,
    },
    Moved {
        id: SimulationPlanId,
        from: usize,
        to: usize,
    },
    /// The shared variables, and the one test a variable moved into or out
    /// of with them.
    Shared(SharedChange),
    /// A shared variable called something else, with every place of every
    /// test that reads it.
    SharedRenamed(SharedRename),
}

/// A test out of the list, its setup and what its pages hold.
#[derive(Debug, Clone)]
struct HeldTest {
    removed: RemovedSimulationPlan,
    payload: Option<SimulationPlanPayload>,
}

/// Which way a step is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Way {
    Undo,
    Redo,
}

/// The tests list's steps, beside every test's setup steps.
#[derive(Debug, Clone, Default)]
pub(super) struct TestCatalogHistory {
    pub(super) undo: VecDeque<TestCatalogRecord>,
    pub(super) redo: Vec<TestCatalogRecord>,
}

impl TestCatalogRecord {
    /// Whether the list stands as this step left it (`Undo`) or as it was
    /// before it (`Redo`), so taking it puts back exactly what it changed.
    pub(super) fn stands(&self, model: &Model, way: Way) -> bool {
        if !model.project_open.is_open() || model.safe_mode.project_read_only() {
            return false;
        }
        let setup = &model.sim_setup;
        let present = |id: &SimulationPlanId| setup.plan_name(*id).is_some();
        match &self.change {
            TestCatalogChange::Membership {
                joined, ids, held, ..
            } => {
                // Undo of a test added, or Redo of one deleted, takes tests
                // out; the other two put held tests back.
                let takes_out = *joined == (way == Way::Undo);
                if takes_out {
                    ids.iter().all(present)
                } else {
                    !held.is_empty() && !ids.iter().any(present)
                }
            }
            TestCatalogChange::Renamed { id, before, after } => {
                let standing = if way == Way::Undo { after } else { before };
                setup.plan_name(*id) == Some(standing)
            }
            TestCatalogChange::Enabled { tests, .. } => tests.iter().all(|(id, _)| present(id)),
            TestCatalogChange::Moved { id, from, to } => {
                let standing = if way == Way::Undo { *to } else { *from };
                setup.plan_order().get(standing) == Some(id)
            }
            TestCatalogChange::Shared(change) => change.stands(model, way),
            TestCatalogChange::SharedRenamed(rename) => rename.stands(model, way),
        }
    }

    /// Take the step `way`, through the same operations the list's commands
    /// use, adopted only once all of it succeeded. Says what was taken.
    pub(super) fn take(&mut self, model: &mut Model, way: Way) -> Result<String, String> {
        let verb = match way {
            Way::Undo => "Undid",
            Way::Redo => "Redid",
        };
        let detail = format!("{verb} {}.", self.description);
        if !self.stands(model, way) {
            return Err(format!(
                "{} cannot be {}: the tests list changed since.",
                capitalised(&self.description),
                if way == Way::Undo { "undone" } else { "redone" }
            ));
        }
        let mut next = model.clone_for_tests_list();
        let mut moved = Vec::new();
        match &mut self.change {
            TestCatalogChange::Membership {
                joined,
                ids,
                held,
                open_before,
                open_after,
            } => {
                let open = if way == Way::Undo {
                    *open_before
                } else {
                    *open_after
                };
                if *joined == (way == Way::Undo) {
                    *held = next.take_tests_out(ids)?;
                } else {
                    next.put_tests_back(std::mem::take(held))?;
                }
                next.open(open)?;
            }
            TestCatalogChange::Renamed { id, before, after } => {
                let name = if way == Way::Undo { before } else { after };
                next.setup
                    .rename_plan(*id, name.as_str())
                    .map_err(|error| error.to_string())?;
            }
            TestCatalogChange::Enabled { tests, enabled } => {
                for (id, before) in tests.iter() {
                    let state = if way == Way::Undo { *before } else { *enabled };
                    next.setup
                        .set_plan_enabled(*id, state)
                        .map_err(|error| error.to_string())?;
                }
            }
            TestCatalogChange::Moved { id, from, to } => {
                let place = if way == Way::Undo { *from } else { *to };
                next.setup
                    .move_plan(*id, place)
                    .map_err(|error| error.to_string())?;
            }
            TestCatalogChange::Shared(change) => {
                change.put(&mut next, way)?;
                moved = next.expire_runs(model)?;
            }
            TestCatalogChange::SharedRenamed(rename) => {
                moved = rename.put(&mut next, model, way)?;
            }
        }
        next.adopt(model)?;
        model.project_design_history.setup.carry(&moved);
        Ok(detail)
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

/// The tests list and the pages' data, copied so an operation is adopted
/// whole or not at all.
struct TestsList {
    setup: crate::workbench::app_state::sim_setup::SimSetupState,
    workspace: crate::state::ProjectWorkspace,
}

impl Model {
    fn clone_for_tests_list(&self) -> TestsList {
        TestsList {
            setup: self.sim_setup.clone(),
            workspace: self.workspace.clone(),
        }
    }

    /// Open the test `id` in place of the one that is: its setup and what
    /// its pages hold move together. Returns whether another test opened.
    pub fn open_test(&mut self, id: SimulationPlanId) -> Result<bool, String> {
        if self.sim_setup.stable_analysis_plan()?.id() == id {
            return Ok(false);
        }
        let mut next = self.clone_for_tests_list();
        next.open(id)?;
        next.adopt(self)?;
        Ok(true)
    }

    /// Add an empty test named `name` at the end of the list and open it:
    /// one step. It takes the preferred solver options and the models the
    /// open test binds, the project's own.
    pub fn add_test(&mut self, name: &str) -> Result<SimulationPlanId, String> {
        let open_before = self.sim_setup.stable_analysis_plan()?.id();
        let mut next = self.clone_for_tests_list();
        next.settle_open_payload()?;
        let id = next
            .setup
            .create_plan(name)
            .map_err(|error| error.to_string())?;
        next.setup.options =
            crate::workbench::app_state::sim_setup::SimSetupState::preferred_solver_options(
                &self.preferences,
            );
        next.setup.session.options_draft =
            crate::simulation::plan::OptionsDialogState::from_options(&next.setup.options);
        next.workspace.content.migrate_inactive_plan_data(id);
        next.workspace.content.sync_legacy_specs_projection(id);
        next.adopt(self)?;
        let name = self.test_name(id);
        self.record_tests_list_change(
            format!("adding {name}"),
            TestCatalogChange::Membership {
                joined: true,
                ids: vec![id],
                held: Vec::new(),
                open_before,
                open_after: id,
            },
        );
        Ok(id)
    }

    /// Copy the test `id`, everything it sets up and what its pages hold,
    /// as `name` right after it, and open the copy: one step.
    pub fn duplicate_test(
        &mut self,
        id: SimulationPlanId,
        name: &str,
    ) -> Result<SimulationPlanId, String> {
        let open_before = self.sim_setup.stable_analysis_plan()?.id();
        let mut next = self.clone_for_tests_list();
        next.settle_open_payload()?;
        next.workspace.content.migrate_inactive_plan_data(id);
        let outcome = next
            .setup
            .duplicate_plan(id, name)
            .map_err(|error| error.to_string())?;
        let outputs = next
            .workspace
            .content
            .clone_plan_data(
                outcome.source_plan_id,
                outcome.cloned_plan_id,
                true,
                true,
                &outcome.analysis_identity_map,
            )
            .map_err(|error| error.to_string())?;
        next.setup.run_set.optimization.follow_outputs(&outputs);
        next.adopt(self)?;
        let copy = outcome.cloned_plan_id;
        let source = self.test_name(id);
        self.record_tests_list_change(
            format!("duplicating {source}"),
            TestCatalogChange::Membership {
                joined: true,
                ids: vec![copy],
                held: Vec::new(),
                open_before,
                open_after: copy,
            },
        );
        Ok(copy)
    }

    /// Add the test `document` describes, with what its pages hold, at the
    /// end of the list and open it: one step.
    pub fn import_test(
        &mut self,
        document: SimulationPlanImportDocument,
        payload: &SimulationPlanPayload,
    ) -> Result<SimulationPlanId, String> {
        let open_before = self.sim_setup.stable_analysis_plan()?.id();
        let mut next = self.clone_for_tests_list();
        next.settle_open_payload()?;
        let outcome = next
            .setup
            .import_plan(document)
            .map_err(|error| error.to_string())?;
        let outputs = next
            .workspace
            .content
            .import_plan_data(
                outcome.cloned_plan_id,
                payload,
                &outcome.analysis_identity_map,
            )
            .map_err(|error| error.to_string())?;
        next.setup.run_set.optimization.follow_outputs(&outputs);
        next.adopt(self)?;
        let id = outcome.cloned_plan_id;
        let name = self.test_name(id);
        self.record_tests_list_change(
            format!("importing {name}"),
            TestCatalogChange::Membership {
                joined: true,
                ids: vec![id],
                held: Vec::new(),
                open_before,
                open_after: id,
            },
        );
        Ok(id)
    }

    /// Rename the test `id`: one step. A name it already has changes
    /// nothing and records nothing.
    pub fn rename_test(&mut self, id: SimulationPlanId, name: &str) -> Result<(), String> {
        let before = self
            .sim_setup
            .plan_name(id)
            .cloned()
            .ok_or_else(|| "That test is no longer in the project.".to_owned())?;
        let after = SimulationPlanName::new(name).map_err(|error| error.to_string())?;
        if before == after {
            return Ok(());
        }
        let mut next = self.clone_for_tests_list();
        next.setup
            .rename_plan(id, after.as_str())
            .map_err(|error| error.to_string())?;
        next.adopt(self)?;
        self.record_tests_list_change(
            format!("renaming {before}"),
            TestCatalogChange::Renamed { id, before, after },
        );
        Ok(())
    }

    /// Delete the tests `ids`, all of them or none: one step. Their runs
    /// stay in Results. Deleting the open test opens the one after it.
    pub fn delete_tests(&mut self, ids: &[SimulationPlanId]) -> Result<(), String> {
        let ids = self.listed(ids);
        if ids.is_empty() {
            return Ok(());
        }
        let open_before = self.sim_setup.stable_analysis_plan()?.id();
        let names = ids.iter().map(|id| self.test_name(*id)).collect::<Vec<_>>();
        let mut next = self.clone_for_tests_list();
        let held = next.take_tests_out(&ids)?;
        let open_after = next.setup.stable_analysis_plan()?.id();
        next.adopt(self)?;
        self.record_tests_list_change(
            format!("deleting {}", names_said(&names)),
            TestCatalogChange::Membership {
                joined: false,
                ids,
                held,
                open_before,
                open_after,
            },
        );
        Ok(())
    }

    /// Take the tests `ids` into the enabled tests' run, or out of it: one
    /// step, none when none changes.
    pub fn set_tests_enabled(
        &mut self,
        ids: &[SimulationPlanId],
        enabled: bool,
    ) -> Result<(), String> {
        let ids = self.listed(ids);
        let mut next = self.clone_for_tests_list();
        let mut tests = Vec::new();
        for id in ids {
            let before = next
                .setup
                .set_plan_enabled(id, enabled)
                .map_err(|error| error.to_string())?;
            if before != enabled {
                tests.push((id, before));
            }
        }
        if tests.is_empty() {
            return Ok(());
        }
        next.adopt(self)?;
        let names = tests
            .iter()
            .map(|(id, _)| self.test_name(*id))
            .collect::<Vec<_>>();
        let verb = if enabled { "enabling" } else { "disabling" };
        self.record_tests_list_change(
            format!("{verb} {}", names_said(&names)),
            TestCatalogChange::Enabled { tests, enabled },
        );
        Ok(())
    }

    /// Move the test `id` to `to` in the list: one step.
    pub fn move_test(&mut self, id: SimulationPlanId, to: usize) -> Result<(), String> {
        let mut next = self.clone_for_tests_list();
        let from = next
            .setup
            .move_plan(id, to)
            .map_err(|error| error.to_string())?;
        if from == to {
            return Ok(());
        }
        next.adopt(self)?;
        let name = self.test_name(id);
        self.record_tests_list_change(
            format!("moving {name}"),
            TestCatalogChange::Moved { id, from, to },
        );
        Ok(())
    }

    /// The name of the test `id` as the list shows it.
    fn test_name(&self, id: SimulationPlanId) -> String {
        self.sim_setup
            .plan_name(id)
            .map_or_else(String::new, ToString::to_string)
    }

    /// `ids` the list holds, each once, in list order.
    fn listed(&self, ids: &[SimulationPlanId]) -> Vec<SimulationPlanId> {
        self.sim_setup
            .plan_order()
            .into_iter()
            .filter(|id| ids.contains(id))
            .collect()
    }

    fn record_tests_list_change(&mut self, description: String, change: TestCatalogChange) {
        let histories = &mut self.project_design_history.setup;
        histories.recorded += 1;
        let held = match &change {
            TestCatalogChange::Membership { held, .. } => held
                .iter()
                .map(|test| {
                    held_bytes(&test.removed.plan) + test.payload.as_ref().map_or(0, held_bytes)
                })
                .sum(),
            TestCatalogChange::Shared(change) => {
                held_bytes(&change.before)
                    + held_bytes(&change.after)
                    + change
                        .test
                        .as_ref()
                        .map_or(0, |test| held_bytes(&test.before) + held_bytes(&test.after))
            }
            TestCatalogChange::SharedRenamed(rename) => rename.bytes(),
            _ => 0,
        };
        let bytes = std::mem::size_of::<TestCatalogRecord>() + description.len() + held;
        histories.catalog.undo.push_back(TestCatalogRecord {
            description,
            change,
            order: histories.recorded,
            sequence: next_undo_sequence(),
            bytes,
        });
        histories.catalog.redo.clear();
    }
}

/// `names` as a sentence says them: "ota_ac", "ota_ac and ota_tran",
/// "3 tests".
fn names_said(names: &[String]) -> String {
    match names {
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        _ => format!("{} tests", names.len()),
    }
}

impl TestsList {
    /// Settle the open test's pages' data under its own identity before it
    /// is put away, as opening another test does.
    fn settle_open_payload(&mut self) -> Result<(), String> {
        let open = self.setup.stable_analysis_plan()?.id();
        self.workspace.content.migrate_active_plan_data(open);
        Ok(())
    }

    fn open(&mut self, id: SimulationPlanId) -> Result<(), String> {
        let open = self.setup.stable_analysis_plan()?.id();
        if open == id {
            return Ok(());
        }
        self.workspace.content.migrate_active_plan_data(open);
        self.workspace.content.migrate_inactive_plan_data(id);
        self.setup
            .activate_plan(id)
            .map_err(|error| error.to_string())?;
        self.workspace.content.sync_legacy_specs_projection(id);
        Ok(())
    }

    /// Take the tests `ids` out of the list, the last in the list first, and
    /// hold each whole with what its pages hold.
    fn take_tests_out(&mut self, ids: &[SimulationPlanId]) -> Result<Vec<HeldTest>, String> {
        self.settle_open_payload()?;
        let order = self.setup.plan_order();
        let mut ids = ids.to_vec();
        ids.sort_by_key(|id| std::cmp::Reverse(order.iter().position(|listed| listed == id)));
        let mut held = Vec::with_capacity(ids.len());
        for id in ids {
            let removed = self
                .setup
                .remove_plan(id)
                .map_err(|error| error.to_string())?;
            let records = &mut self.workspace.content.simulation_plan_payloads;
            let payload = records
                .iter()
                .position(|record| record.plan_id == id)
                .map(|index| records.remove(index).payload);
            held.push(HeldTest { removed, payload });
        }
        let open = self.setup.stable_analysis_plan()?.id();
        self.workspace.content.migrate_active_plan_data(open);
        self.workspace.content.sync_legacy_specs_projection(open);
        Ok(held)
    }

    /// Put held tests back where each stood, the last taken out first.
    fn put_tests_back(&mut self, held: Vec<HeldTest>) -> Result<(), String> {
        self.settle_open_payload()?;
        for test in held.into_iter().rev() {
            let id = test.removed.plan.id();
            self.setup
                .restore_removed_plan(test.removed)
                .map_err(|error| error.to_string())?;
            if let Some(payload) = test.payload {
                self.workspace
                    .content
                    .simulation_plan_payloads
                    .push(SimulationPlanPayloadRecord {
                        plan_id: id,
                        payload,
                    });
            }
        }
        let open = self.setup.stable_analysis_plan()?.id();
        self.workspace.content.sync_legacy_specs_projection(open);
        Ok(())
    }

    /// Install the copy once it validates.
    fn adopt(mut self, model: &mut Model) -> Result<(), String> {
        self.setup
            .validate_plan_catalog()
            .map_err(|error| error.to_string())?;
        self.workspace
            .content
            .validate_simulation_configuration()
            .map_err(|error| error.to_string())?;
        let opened = model.sim_setup.analysis_plan.as_ref().map(|plan| plan.id())
            != self.setup.analysis_plan.as_ref().map(|plan| plan.id());
        if opened {
            self.setup.reset_plan_editor_transients();
        }
        model.sim_setup = self.setup;
        model.workspace = self.workspace;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
