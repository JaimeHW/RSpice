//! The open test with the numbers its analyses' fields give.
//!
//! A field of an analysis may hold one of the test's variables or an
//! expression of them. Everything that reads an analysis's settings before a
//! run prepares them, its form, the list, the check and the size of a run,
//! asks here for the number the run takes at the test's own values. The
//! numbers are worked out once for each change of the test, of its variables
//! and of the `.param` notes on its drawing.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Deref;
use std::sync::Arc;

use rspice_simulation::test_values::{TestValues, WorkedOutPlan};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::field_expressions::{
    Unreadable, brace_expressions, reads_expressions, with_reasons,
};
use rspice_simulation_contract::field_refusal::FieldRefusal;
use rspice_vocabulary::product::AnalysisInstanceId;

use super::Model;
use crate::state::DesignVariable;
use crate::workbench::app_state::sim_setup::SimSetupState;

/// A test's setup whose analyses' fields hold numbers alone.
#[derive(Debug)]
pub struct WorkedOutTest {
    setup: SimSetupState,
    plan: WorkedOutPlan,
}

/// A test's setup as its analyses are read: the one it states, or, where a
/// field holds an expression, a copy with the number in its place.
#[derive(Debug, Clone)]
pub enum SettingsInForce<'a> {
    AsStated(&'a SimSetupState),
    WorkedOut(Arc<WorkedOutTest>),
}

impl Deref for SettingsInForce<'_> {
    type Target = SimSetupState;

    fn deref(&self) -> &SimSetupState {
        match self {
            Self::AsStated(setup) => setup,
            Self::WorkedOut(test) => &test.setup,
        }
    }
}

impl SettingsInForce<'_> {
    /// Every problem in the settings of `analysis`, as
    /// [`SimSetupState::analysis_draft_refusals`] lists them: an expression
    /// that gives no number says why.
    #[must_use]
    pub fn refusals(&self, analysis: AnalysisInstanceId) -> Vec<FieldRefusal> {
        let Some(draft) = self
            .stable_analysis_plan()
            .ok()
            .and_then(|plan| plan.instance(analysis))
            .map(|instance| instance.draft())
        else {
            return Vec::new();
        };
        let refusals = self.analysis_draft_refusals(draft);
        match self {
            Self::AsStated(_) => refusals,
            Self::WorkedOut(test) => with_reasons(refusals, test.plan.unreadable_in(analysis)),
        }
    }

    /// `errors` of a plan that does not build, with the reason an expression
    /// gives no number in place of the one that says its text is none.
    #[must_use]
    pub fn explained(&self, errors: Vec<String>) -> Vec<String> {
        match self {
            Self::AsStated(_) => errors,
            Self::WorkedOut(test) => test.plan.explained(errors),
        }
    }

    /// What names the numbers worked out: another stamp, other numbers.
    /// `None` where the test states them itself.
    #[must_use]
    pub fn worked_out_stamp(&self) -> Option<u64> {
        match self {
            Self::AsStated(_) => None,
            Self::WorkedOut(test) => Some(test.setup.setup.content_stamp()),
        }
    }
}

/// What the test's variables and notes were read from.
#[derive(Debug, PartialEq)]
struct ReadFrom {
    /// The setup, which holds the shared variables and the design to run.
    setup: u64,
    /// The open drawing, the saved ones and the libraries.
    design: [u64; 4],
    /// The view the open drawing is of.
    open: String,
}

impl ReadFrom {
    fn of(model: &Model) -> Self {
        Self {
            setup: model.sim_setup.setup.content_stamp(),
            design: [
                model.schematic.editor_ref().design.content_stamp(),
                model.design_execution_epoch,
                model.workspace.content.project.revision().get(),
                model.library_manager.content_stamp(),
            ],
            open: model.workspace.content.active_view.key(),
        }
    }
}

/// The values last worked out, with the test's own variables they are of.
type HeldValues = (ReadFrom, Vec<DesignVariable>, Arc<TestValues>);

/// The setup last read, by its stamp: `None` where none of its fields holds
/// an expression, and otherwise the numbers they gave.
type HeldTest = (u64, Option<(Arc<TestValues>, Arc<WorkedOutTest>)>);

/// Runtime only: a copy of the model works out its own.
#[derive(Debug, Default)]
pub(super) struct FieldValuesMemo {
    values: RefCell<Option<HeldValues>>,
    test: RefCell<Option<HeldTest>>,
}

impl Clone for FieldValuesMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// What the open test's variables are worth in its analyses' fields, with
    /// the parameters the notes on its drawing define.
    #[must_use]
    pub fn field_values(&self) -> Arc<TestValues> {
        let own = self
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .and_then(|plan| self.workspace.content.plan_data(plan.id()))
            .map_or(&[][..], |payload| payload.design_variables.as_slice());
        let from = ReadFrom::of(self);
        if let Some((held_from, held_own, values)) = &*self.field_values_memo.values.borrow()
            && *held_from == from
            && held_own == own
        {
            return Arc::clone(values);
        }
        let values = Arc::new(
            TestValues::of(&self.sim_setup.variables_of(own)).with_cards(&self.deck_param_cards()),
        );
        *self.field_values_memo.values.borrow_mut() =
            Some((from, own.to_vec(), Arc::clone(&values)));
        values
    }

    /// The open test as its analyses are read at its own values.
    #[must_use]
    pub fn settings_in_force(&self) -> SettingsInForce<'_> {
        let stated = SettingsInForce::AsStated(&self.sim_setup);
        let Ok(plan) = self.sim_setup.stable_analysis_plan() else {
            return stated;
        };
        let stamp = self.sim_setup.setup.content_stamp();
        let held = self
            .field_values_memo
            .test
            .borrow()
            .as_ref()
            .filter(|(held, _)| *held == stamp)
            .map(|(_, test)| test.clone());
        let reads = match &held {
            Some(test) => test.is_some(),
            None => plan
                .instances()
                .iter()
                .any(|instance| reads_expressions(instance.draft())),
        };
        if !reads {
            if held.is_none() {
                *self.field_values_memo.test.borrow_mut() = Some((stamp, None));
            }
            return stated;
        }
        let values = self.field_values();
        if let Some(Some((held, test))) = held
            && Arc::ptr_eq(&held, &values)
        {
            return SettingsInForce::WorkedOut(test);
        }
        let celsius = self.sim_setup.reference_pvt.temperature_celsius;
        let Some(plan) = values.work_out_plan(plan, celsius) else {
            return stated;
        };
        let mut setup = self.sim_setup.clone();
        setup.setup.analysis_plan = Some(plan.plan.clone());
        let test = Arc::new(WorkedOutTest { setup, plan });
        *self.field_values_memo.test.borrow_mut() =
            Some((stamp, Some((values, Arc::clone(&test)))));
        SettingsInForce::WorkedOut(test)
    }

    /// `draft`, an analysis of the open test as it is typed, braces or not,
    /// with the numbers its fields' expressions give, and the fields whose
    /// expression gives none.
    #[must_use]
    pub fn worked_out<'d>(
        &self,
        draft: &'d AnalysisDraft,
    ) -> (Cow<'d, AnalysisDraft>, Vec<Unreadable>) {
        let mut worked_out = draft.clone();
        brace_expressions(&mut worked_out);
        if !reads_expressions(&worked_out) {
            return (Cow::Borrowed(draft), Vec::new());
        }
        let unreadable = self.field_values().work_out(
            &mut worked_out,
            self.sim_setup.reference_pvt.temperature_celsius,
        );
        (Cow::Owned(worked_out), unreadable)
    }

    /// Every problem in `draft`, an analysis of the open test as it is typed,
    /// read at the test's own values. See
    /// [`SimSetupState::analysis_draft_refusals`].
    #[must_use]
    pub fn analysis_draft_refusals(&self, draft: &AnalysisDraft) -> Vec<FieldRefusal> {
        let (draft, unreadable) = self.worked_out(draft);
        with_reasons(self.sim_setup.analysis_draft_refusals(&draft), &unreadable)
    }
}

#[cfg(test)]
mod tests;
