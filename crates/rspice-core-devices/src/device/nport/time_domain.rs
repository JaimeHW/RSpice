//! The N-port's rational model in time: the realisation a time-domain
//! analysis integrates.
//!
//! The model `S(s) = e^{-sτ}·(C·(sI/ω₀ - A)⁻¹·b + D)`, fitted to the file by
//! [`vector_fitting`](rspice_core_base::numerics::vector_fitting), acts on
//! the incident waves `a_j` and gives the reflected ones `b_k`. Its states
//! are node voltages, `order` of them for each input port `j`, each with a
//! grounded capacitance `1/ω₀`, so that
//!
//! ```text
//! (1/ω₀)·dx_j/dt - A·x_j - b·a_j = 0
//! ```
//!
//! is the state node's current balance, and the transient integrates the
//! states as it integrates any capacitor. Port `k`'s branch row becomes
//!
//! ```text
//! V_k - R_k·I_k - 2√R_k·Σ_j (c_kj·x_j + d_kj·a_j)(t - τ_kj) = 0
//! ```
//!
//! An entry without a delay reads the states and waves directly. An entry
//! with one drives an internal node to `c_kj·x_j + d_kj·a_j` through a
//! branch of its own; that node launches a matched lossless line of delay
//! `τ_kj`, whose far end, terminated in the line's impedance, the branch row
//! reads. The line keeps the history and the breakpoints, as a LAPLACE
//! source's `exp(-s·T)` does.
//!
//! With the capacitors open, at DC, the states settle to `-A⁻¹·b·a` and the
//! rows give `S(0)`, which the fit holds equal to the file's DC matrix.

use crate::NodeId;
use rspice_core_base::numerics::vector_fitting::{RationalModel, StateSpace};
use std::sync::Arc;

/// The impedance of every delay line, in ohms, as a LAPLACE source's. The
/// line is matched at its far end, so the impedance only sets the current
/// the launching branch carries; a high one keeps the line's DC short, a
/// milliohm, a part in 10⁹ of it.
pub const DELAY_LINE_OHMS: f64 = 1e6;

/// An N-port's realisation in the circuit.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeDomain {
    pub model: Arc<RationalModel>,
    pub realisation: StateSpace,
    /// The node of state `n` of input port `j`, at `j·order + n`.
    pub states: Vec<NodeId>,
    pub delayed: Vec<DelayedEntry>,
}

/// An entry of the model that arrives late.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayedEntry {
    /// The entry, `k·ports + j`.
    pub entry: usize,
    /// The node the entry's undelayed value drives: the line's near end.
    pub launch: NodeId,
    /// The branch ordinal that drives it.
    pub branch: NodeId,
    /// The line's far end, which the branch row reads.
    pub far: NodeId,
}

impl TimeDomain {
    /// The number of states for each input port.
    pub fn order(&self) -> usize {
        self.realisation.b.len()
    }

    /// The delayed entry `entry`, if it is one.
    pub fn delayed_entry(&self, entry: usize) -> Option<&DelayedEntry> {
        self.delayed.iter().find(|delayed| delayed.entry == entry)
    }
}
