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
//! with one drives an internal node to `c_kj·x_j + d_kj·a_j` with a current
//! of its own; that node launches a matched lossless line of delay `τ_kj`,
//! whose far end, terminated in the line's impedance, the branch row reads.
//! The current is an unknown among the nodes, as an unnamed Verilog-A
//! branch's is, so that no result lists it as a current of the deck's. The
//! line keeps the history and the breakpoints, as a LAPLACE source's
//! `exp(-s·T)` does.
//!
//! With the capacitors open, at DC, the states settle to `-A⁻¹·b·a` and the
//! rows give `S(0)`, which the fit holds equal to the file's DC matrix.

use crate::NodeId;
use rspice_core_base::numerics::vector_fitting::{RationalModel, StateSpace};
use std::sync::Arc;

/// The unknowns a realisation adds to its circuit, by name. Each is the
/// block's own: no net or current of the deck's.
pub mod names {
    /// State `state` of input port `j`, both from 1.
    pub fn state(block: &str, j: usize, state: usize) -> String {
        format!("{block}.__x{j}_{state}")
    }

    /// The near end of the delay line of entry `(k, j)`.
    pub fn launch(block: &str, k: usize, j: usize) -> String {
        format!("{block}.__dly{k}_{j}")
    }

    /// The far end of the delay line of entry `(k, j)`.
    pub fn far(block: &str, k: usize, j: usize) -> String {
        format!("{block}.__dlo{k}_{j}")
    }

    /// The current that drives the near end of entry `(k, j)`'s line.
    pub fn launch_current(block: &str, k: usize, j: usize) -> String {
        format!("{block}.__dli{k}_{j}")
    }

    /// The delay line of entry `(k, j)`.
    pub fn line(block: &str, k: usize, j: usize) -> String {
        format!("{block}.__t{k}_{j}")
    }

    /// Whether `name` is an unknown that the realisation of `block`, which
    /// has `ports` ports, adds.
    pub fn is_unknown_of(block: &str, ports: usize, name: &str) -> bool {
        let Some(rest) = name
            .get(..block.len())
            .filter(|start| start.eq_ignore_ascii_case(block))
            .and_then(|_| name.get(block.len()..))
        else {
            return false;
        };
        let rest = rest.to_ascii_lowercase();
        // Every second number but a state's is a port.
        let of = |prefix: &str, second_is_port: bool| {
            rest.strip_prefix(prefix)
                .and_then(|pair| pair.split_once('_'))
                .is_some_and(|(first, second)| {
                    let number = |text: &str| {
                        text.bytes()
                            .all(|byte| byte.is_ascii_digit())
                            .then(|| text.parse::<usize>().ok())
                            .flatten()
                            .filter(|&n| n > 0)
                    };
                    number(first).is_some_and(|n| n <= ports)
                        && number(second).is_some_and(|n| !second_is_port || n <= ports)
                })
        };
        of(".__x", false) || of(".__dly", true) || of(".__dlo", true) || of(".__dli", true)
    }
}

/// The impedance of every delay line, in ohms, as a LAPLACE source's. The
/// line is matched at its far end, so the impedance only sets the current
/// that launches it; a high one keeps the line's DC short, a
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
    /// The unknown that holds the current driving it.
    pub launch_current: NodeId,
    /// The line's far end, which the branch row reads.
    pub far: NodeId,
}

impl TimeDomain {
    /// The number of states for each input port.
    pub fn order(&self) -> usize {
        self.realisation.b.len()
    }

    /// Every node of the realisation's own: the states, both ends of each
    /// delay line and the current that launches it.
    pub fn wave_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.states.iter().copied().chain(
            self.delayed
                .iter()
                .flat_map(|delayed| [delayed.launch, delayed.far, delayed.launch_current]),
        )
    }

    /// The delayed entry `entry`, if it is one.
    pub fn delayed_entry(&self, entry: usize) -> Option<&DelayedEntry> {
        self.delayed.iter().find(|delayed| delayed.entry == entry)
    }
}

#[cfg(test)]
mod tests {
    use super::names;

    #[test]
    fn a_realisations_unknowns_are_told_from_every_other_name() {
        for own in [
            names::state("X1.S1", 2, 17),
            names::launch("X1.S1", 2, 1),
            names::far("X1.S1", 1, 2),
            names::launch_current("X1.S1", 2, 2),
            "x1.s1.__X1_1".to_owned(),
        ] {
            assert!(names::is_unknown_of("X1.S1", 2, &own), "{own}");
        }
        for other in [
            "X1.S1",
            "X1.S1#p1",
            "X1.S1.__x3_1",
            "X1.S1.__x0_1",
            "X1.S1.__x1",
            "X1.S1.__dly1_3",
            "X1.S1.__xtal_1",
            "X1.S12.__x1_1",
            "S1.__x1_1",
            "out",
            "",
        ] {
            assert!(!names::is_unknown_of("X1.S1", 2, other), "{other}");
        }
    }
}
