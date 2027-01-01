//! What the rows and corners of the open test make, kept between frames.
//!
//! The toolbar says on every frame how many points a run of corners and
//! sweeps solves, or why it will not run. Both are read from the rows
//! themselves, once for each change of the test.

use std::cell::RefCell;
use std::sync::Arc;

use rspice_simulation::execution::{run_memory::machine_memory, run_set_machine};
use rspice_simulation_contract::run_set::{RunMode, RunSetError, RunSetTargets, validate_for_plan};

use super::Model;

/// What the rows and corners make as a sweep, whichever mode Run uses.
#[derive(Debug, Clone, PartialEq)]
pub struct SweptRows {
    /// How many points they make, less the ones switched off.
    pub points: usize,
    /// Why they make no points to run, by the run set's own check of them,
    /// which reads the rows alone and not the sources, variables and model
    /// files of the design they name.
    pub refusal: Option<RunSetError>,
}

/// The rows last read, under the stamp of the test they were read from.
/// Runtime only: a copy of the model reads its own.
#[derive(Debug, Default)]
pub(super) struct SweptRowsMemo(RefCell<Option<(u64, Arc<SweptRows>)>>);

impl Clone for SweptRowsMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// What the open test's rows and corners make as a sweep.
    #[must_use]
    pub fn swept_rows(&self) -> Arc<SweptRows> {
        let stamp = self.sim_setup.setup.content_stamp();
        if let Some((held, rows)) = &*self.swept_rows_memo.0.borrow()
            && *held == stamp
        {
            return Arc::clone(rows);
        }
        let mut run_set = self.sim_setup.run_set.clone();
        run_set.mode = RunMode::SweepsAndCorners;
        let kinds = self
            .sim_setup
            .enabled_analysis_instances()
            .map(|instance| instance.kind())
            .collect::<Vec<_>>();
        let targets = RunSetTargets {
            machine: run_set_machine(machine_memory()),
            ..RunSetTargets::unchecked()
        };
        let validation = validate_for_plan(&run_set, &kinds, None, &targets);
        let rows = Arc::new(SweptRows {
            points: validation.forecast.point_count,
            refusal: validation.errors.into_iter().next(),
        });
        *self.swept_rows_memo.0.borrow_mut() = Some((stamp, Arc::clone(&rows)));
        rows
    }
}
