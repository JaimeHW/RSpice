//! The Newton solve of a time step, as an instance with a `slew` operator
//! follows it; see [`rspice_veriloga_runtime::rate_limit`].

use super::VerilogADevice;

impl VerilogADevice {
    /// Whether the module has a `slew` operator. The other functions here do
    /// nothing for a module without one, so a caller with many instances asks
    /// this once.
    pub fn limits_output_rate(&self) -> bool {
        self.facts.limits_output_rate(&self.model)
    }

    /// A step's solve begins: no iterate of it came before.
    pub fn begin_newton_solve(&mut self) {
        for filter in &mut self.context.slew_filters {
            filter.begin_newton_solve();
        }
    }

    /// The linear system has been solved, so the next evaluation is another
    /// iterate. Any other evaluation is one more look at the same iterate.
    pub fn next_newton_iterate(&mut self) {
        for filter in &mut self.context.slew_filters {
            filter.next_newton_iterate();
        }
    }

    /// The solve is over: every evaluation finds the module's own output.
    pub fn end_newton_solve(&mut self) {
        for filter in &mut self.context.slew_filters {
            filter.end_newton_solve();
        }
    }

    /// Go on in the solve `rejected` is evaluated in, of which this instance
    /// is the earlier image a rollback returns to.
    pub fn continue_newton_solve_of(&mut self, rejected: &Self) {
        let filters = &mut self.context.slew_filters;
        for (filter, rejected) in filters.iter_mut().zip(&rejected.context.slew_filters) {
            filter.continue_newton_solve_of(rejected);
        }
    }

    /// Whether the last evaluation put a `slew` on the line inside its window,
    /// so that the stamp is not the module's own.
    pub fn stands_on_a_rate_limit_line(&self) -> bool {
        let filters = &self.context.slew_filters;
        filters.iter().any(|filter| filter.stands_on_its_line())
    }
}
