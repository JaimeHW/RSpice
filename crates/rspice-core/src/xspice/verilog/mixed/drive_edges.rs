//! The last digital edge a mixed module's analog block read, for a terminal
//! transient failure to name.
//!
//! A module drives the analog circuit without a converter in one way: a
//! discrete value its analog block reads at its left limit
//! ([`DiscreteAnalogInput::reads_left_limit`]). It steps the analog problem
//! from the first instant after an accepted point where the discrete half
//! moved it, so the step leaving that point is where an ideal step fails
//! Newton. The circuit names an inserted converter's edge from the event
//! state (`circuit/boundary_edges.rs`); such a read has no event net, so each
//! acceptance keeps the last edge one of them took here.
//!
//! The record is accepted state. Only [`MixedSignalHost::accept_trial`]'s
//! commit writes it, so a rejected trial leaves it as it was, and a checkpoint
//! carries it as an optional section of its own.

use super::*;

/// One accepted step of a module's own drive: at `time`, from `before` to
/// `after`, spelled as the drive carries them.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct DriveEdge {
    /// The value read, by its index in `MixedSignalHost::discrete_inputs`.
    pub(super) read: usize,
    pub(super) time: f64,
    pub(super) before: String,
    pub(super) after: String,
}

/// What a terminal failure after a module's own drive edge names: the net
/// with its values before and after, the edge time, the processes writing it,
/// and the drive it crossed into the analog circuit through.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct DriveEdgeReport {
    pub net: String,
    pub before: String,
    pub after: String,
    pub time: f64,
    pub drivers: Vec<String>,
    pub into: String,
}

impl MixedSignalHost {
    /// The first of this module's own drives `trial` moved, as an edge at the
    /// trial's timepoint, comparing the settled store with the image the
    /// trial opened with. An operating point's trial has no edge: its value is
    /// the initial state.
    pub(super) fn drive_edge(&self, trial: &ActiveTrial) -> Option<DriveEdge> {
        if trial.timestep_seconds <= 0.0
            || trial.rollback.revision() == self.state.digital.revision()
        {
            return None;
        }
        for (index, input) in self.discrete_inputs.iter().enumerate() {
            if !input.reads_left_limit() || !input.feeds_equations {
                continue;
            }
            let before = trial.vectors.discrete_at_trial_start[index];
            let after = read_discrete_value(&self.state.digital, input);
            if before.map(f64::to_bits) != after.map(f64::to_bits) {
                return Some(DriveEdge {
                    read: index,
                    time: trial.time_seconds,
                    before: number(before),
                    after: number(after),
                });
            }
        }
        None
    }

    /// The last accepted edge of this module's own drives, when a terminal
    /// failure at `time` lies after it by no more than two steps of `step`:
    /// the window an inserted converter with no delay and no transition time
    /// is given.
    #[doc(hidden)]
    pub fn drive_edge_before_failure(&self, time: f64, step: f64) -> Option<DriveEdgeReport> {
        let edge = self.state.accepted_drive_edge.as_ref()?;
        if edge.time <= 0.0 || edge.time >= time || time - edge.time > 2.0 * step {
            return None;
        }
        let input = self.discrete_inputs.get(edge.read)?;
        let mut drivers: Vec<String> = self
            .state
            .digital
            .plan()
            .processes
            .iter()
            .filter(|process| super::super::host::process_writes(process).contains(&input.signal))
            .map(|process| self.process_name(process))
            .collect();
        if drivers.is_empty() {
            drivers.push(self.instance.clone());
        }
        Some(DriveEdgeReport {
            net: format!("{}.{}", self.instance, input.name),
            before: edge.before.clone(),
            after: edge.after.clone(),
            time: edge.time,
            drivers,
            into: format!("the analog block of {}, which reads it", self.instance),
        })
    }
}

/// A value the analog equations read, as an author would write it, and `x`
/// for one that is not a number.
fn number(value: Option<f64>) -> String {
    match value {
        None => "x".into(),
        Some(value) if value == 0.0 || (1.0e-3..1.0e6).contains(&value.abs()) => {
            format!("{value}")
        }
        Some(value) => format!("{value:e}"),
    }
}
