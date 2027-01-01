//! Where the open test reads each of its variables.
//!
//! A variable is read by the parts on the drawings, which the design's own
//! walk counts, and by the test itself: its other variables, its analyses,
//! its rows of Corners & sweeps, its starting voltages and its measurements.
//! A shared variable has readers in every test that does not set the name
//! itself. They are read once for each change of the tests.

use std::cell::RefCell;
use std::sync::Arc;

use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::variable_uses::{VariableReaders, VariableUses};

use super::Model;

/// The places last read, under the stamps of the tests' setups and of what
/// their pages hold. Runtime only: a copy of the model reads its own.
#[derive(Debug, Default)]
pub(super) struct VariableUsesMemo(RefCell<Option<([u64; 2], Arc<VariableUses>)>>);

impl Clone for VariableUsesMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// Every place of the open test that reads a variable and, for each
    /// shared variable the open test reads, those of the other tests that
    /// read it too, with the name of their test.
    #[must_use]
    pub fn variable_uses(&self) -> Arc<VariableUses> {
        let stamps = [
            self.sim_setup.setup.content_stamp(),
            self.workspace.content.stamp(),
        ];
        if let Some((held, uses)) = &*self.variable_uses_memo.0.borrow()
            && *held == stamps
        {
            return Arc::clone(uses);
        }
        let uses = Arc::new(self.read_variable_uses());
        *self.variable_uses_memo.0.borrow_mut() = Some((stamps, Arc::clone(&uses)));
        uses
    }

    fn read_variable_uses(&self) -> VariableUses {
        let Ok(plan) = self.sim_setup.stable_analysis_plan() else {
            return VariableUses::default();
        };
        let content = &self.workspace.content;
        let effective = self.variables_of_test(plan.id());
        let mut uses = VariableUses::of(VariableReaders {
            variables: effective.variables(),
            analyses: plan,
            run_set: &self.sim_setup.run_set,
            options: &self.sim_setup.options,
            specifications: content.plan_data(plan.id()).map_or(&[][..], |payload| {
                payload.specification_definitions.as_slice()
            }),
        });
        let sets = |list: &[DesignVariable], name: &str| {
            list.iter()
                .any(|variable| variable.name.eq_ignore_ascii_case(name))
        };
        let own = |id| {
            content
                .plan_data(id)
                .map_or(&[][..], |payload| payload.design_variables.as_slice())
        };
        let shared = &self.sim_setup.shared_variables;
        if shared.is_empty() {
            return uses;
        }
        for stored in self.sim_setup.inactive_plans() {
            let test = stored.to_document();
            let theirs = own(stored.id());
            let read = VariableUses::of(VariableReaders {
                variables: theirs,
                analyses: &test.analysis_plan,
                run_set: &test.run_set,
                options: &test.options,
                specifications: content.plan_data(stored.id()).map_or(&[][..], |payload| {
                    payload.specification_definitions.as_slice()
                }),
            });
            uses.add_test(test.name.as_str(), &read, |name| {
                sets(shared, name) && !sets(theirs, name) && !sets(own(plan.id()), name)
            });
        }
        uses
    }
}

#[cfg(test)]
mod tests;
