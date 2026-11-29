//! What the shown run gives the outputs its test gained or edited after it
//! ran.
//!
//! A run keeps a value for every output its test had when it ran. An output
//! added since (a measurement written in Results over the run, an expression
//! sent from the calculator) has none there, nor has one whose expression
//! was edited since, and the run is never rewritten for either: result
//! documents are bound to the run's content. Each such output
//! is read from the run's own data instead, as the run would have kept it,
//! and the reading is held here beside the run, once per output, until the
//! run or the output changes. Derived and never saved: the run and the test
//! both persist, so a loaded project reads it again.

use super::SimulationRun;
use crate::product::{DatasetId, SavedOutputId};
use rspice_results::saved_output::SavedOutputReceipt;
use rspice_simulation_contract::saved_output::SavedOutput;

/// The shown run's readings of the outputs its test gained after it ran.
#[derive(Debug, Clone, Default)]
pub struct LateOutputs {
    /// The run read, and how many analyses it held when it was read.
    run: Option<(DatasetId, usize)>,
    read: Vec<LateOutput>,
    /// Moves whenever a reading is added or let go, so a view that keeps
    /// anything drawn from them knows when to draw it again.
    revision: u64,
}

/// One output as it was read, and what each of the run's analyses gave it.
#[derive(Debug, Clone)]
struct LateOutput {
    output: SavedOutput,
    /// The analysis's position in the run, and its reading.
    receipts: Vec<(usize, SavedOutputReceipt)>,
}

impl LateOutputs {
    /// Read every output of `outputs` the finished run `run` holds no value
    /// of and was not read before; let go of the readings of any other run,
    /// and of outputs gone or changed. `None`, or a run still running, which
    /// keeps a value of every output it was started with, reads nothing and
    /// holds nothing.
    pub(super) fn refresh(&mut self, run: Option<&SimulationRun>, outputs: &[SavedOutput]) {
        let run = run.filter(|run| run.lifecycle.is_terminal());
        let identity = run.map(|run| (run.dataset_id, run.analyses.len()));
        let mut changed = false;
        if identity != self.run {
            changed = !self.read.is_empty();
            self.read.clear();
            self.run = identity;
        }
        let before = self.read.len();
        self.read.retain(|held| outputs.contains(&held.output));
        changed |= self.read.len() != before;
        if let Some(run) = run {
            for output in outputs {
                if self.read.iter().any(|held| held.output == *output) {
                    continue;
                }
                let receipts = run
                    .analyses
                    .iter()
                    .enumerate()
                    .filter_map(|(position, analysis)| {
                        rspice_simulation::output_contract::materialization::late_scalar_receipt(
                            output,
                            &analysis.data,
                        )
                        .map(|receipt| (position, receipt))
                    })
                    .collect::<Vec<_>>();
                changed |= !receipts.is_empty();
                self.read.push(LateOutput {
                    output: output.clone(),
                    receipts,
                });
            }
        }
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Changes whenever a reading is added or let go.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The readings held of the run `dataset`, analysis position by
    /// position.
    pub(super) fn of_run(
        &self,
        dataset: DatasetId,
    ) -> impl Iterator<Item = (usize, &SavedOutputReceipt)> {
        self.read
            .iter()
            .filter(move |_| self.run.as_ref().is_some_and(|(read, _)| *read == dataset))
            .flat_map(|held| {
                held.receipts
                    .iter()
                    .map(|(position, receipt)| (*position, receipt))
            })
    }

    /// Whether any reading is held of the output `output`.
    pub(super) fn holds(&self, output: SavedOutputId) -> bool {
        self.read
            .iter()
            .any(|held| held.output.id == output && !held.receipts.is_empty())
    }
}
