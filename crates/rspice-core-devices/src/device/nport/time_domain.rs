//! The N-port's rational model in time: the realisation a time-domain
//! analysis integrates.
//!
//! The model `S(s) = Σ_m e^{-sτ_m}·(C_m·(sI/ω₀ - A)⁻¹·b + D_m)`, fitted to
//! the file by [`vector_fitting`](rspice_core_base::numerics::vector_fitting),
//! acts on the incident waves `a_j` and gives the reflected ones `b_k`. An
//! entry has one term, or one for each time its wave arrives. The states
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
//! V_k - R_k·I_k - 2√R_k·Σ_jm (c_kjm·x_j + d_kjm·a_j)(t - τ_kjm) = 0
//! ```
//!
//! An arrival without a delay reads the states and waves directly. One with
//! a delay drives an internal node to `c_kjm·x_j + d_kjm·a_j` with a current
//! of its own; that node launches a matched lossless line of delay `τ_kjm`,
//! whose far end, terminated in the line's impedance, the branch row reads.
//! The current is an unknown among the nodes, as an unnamed Verilog-A
//! branch's is, so that no result lists it as a current of the deck's. The
//! line keeps the history and the breakpoints, as a LAPLACE source's
//! `exp(-s·T)` does.
//!
//! With the capacitors open, at DC, the states settle to `-A⁻¹·b·a` and the
//! rows give `S(0)`, which the fit holds equal to the file's DC matrix.

use super::Equations;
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

    /// The near end of the delay line of arrival `m` of entry `(k, j)`.
    pub fn launch(block: &str, (k, j, m): (usize, usize, usize)) -> String {
        format!("{block}.__dly{k}_{j}_{m}")
    }

    /// The far end of the delay line of arrival `m` of entry `(k, j)`.
    pub fn far(block: &str, (k, j, m): (usize, usize, usize)) -> String {
        format!("{block}.__dlo{k}_{j}_{m}")
    }

    /// The current that drives the near end of that line.
    pub fn launch_current(block: &str, (k, j, m): (usize, usize, usize)) -> String {
        format!("{block}.__dli{k}_{j}_{m}")
    }

    /// The delay line of arrival `m` of entry `(k, j)`.
    pub fn line(block: &str, (k, j, m): (usize, usize, usize)) -> String {
        format!("{block}.__t{k}_{j}_{m}")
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
        // The numbers after `prefix`: ports, `of_ports` of them, then one more.
        let of = |prefix: &str, of_ports: usize| {
            rest.strip_prefix(prefix).is_some_and(|numbers| {
                let numbers: Vec<_> = numbers
                    .split('_')
                    .map(|text| {
                        text.bytes()
                            .all(|byte| byte.is_ascii_digit())
                            .then(|| text.parse::<usize>().ok())
                            .flatten()
                            .filter(|&n| n > 0)
                    })
                    .collect();
                numbers.len() == of_ports + 1
                    && numbers.iter().enumerate().all(|(place, number)| {
                        number.is_some_and(|n| place == of_ports || n <= ports)
                    })
            })
        };
        of(".__x", 1) || of(".__dly", 2) || of(".__dlo", 2) || of(".__dli", 2)
    }
}

/// The impedance of every delay line, in ohms, as a LAPLACE source's. The
/// line is matched at its far end, so the impedance only sets the current
/// that launches it; a high one keeps the line's DC short, a
/// milliohm, a part in 10⁹ of it.
pub const DELAY_LINE_OHMS: f64 = 1e6;

/// An N-port's equations in a circuit built for a time-domain analysis.
#[derive(Debug, Clone, PartialEq)]
pub enum TimeDomain {
    /// The rational model of a whole scattering matrix.
    Rational(RationalRealisation),
    /// A closed-form network's own equations.
    Equations(Equations),
}

impl TimeDomain {
    /// Every node of the realisation's own.
    pub fn wave_nodes(&self) -> Vec<NodeId> {
        match self {
            Self::Rational(realisation) => realisation.wave_nodes().collect(),
            Self::Equations(equations) => [&equations.states[..], &equations.waves[..]].concat(),
        }
    }

    /// How many delay lines it has in the circuit.
    pub fn delay_lines(&self) -> usize {
        match self {
            Self::Rational(realisation) => realisation.delayed.len(),
            Self::Equations(equations) => equations.lines.len(),
        }
    }

    /// The longest delay it applies, in seconds, if any.
    pub fn longest_delay(&self) -> Option<f64> {
        match self {
            Self::Rational(realisation) => realisation
                .realisation
                .arrivals
                .iter()
                .map(|arrival| arrival.delay_s)
                .filter(|delay| *delay > 0.0)
                .reduce(f64::max),
            Self::Equations(equations) => equations.longest_delay(),
        }
    }
}

/// A rational model's realisation in the circuit.
#[derive(Debug, Clone, PartialEq)]
pub struct RationalRealisation {
    pub model: Arc<RationalModel>,
    pub realisation: StateSpace,
    /// The node of state `n` of input port `j`, at `j·order + n`.
    pub states: Vec<NodeId>,
    /// The delayed arrivals' lines, in the arrivals' order.
    pub delayed: Vec<DelayLine>,
}

/// The line that holds back an arrival of the model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayLine {
    /// Which of the realisation's arrivals.
    pub arrival: usize,
    /// The node the arrival's undelayed value drives: the line's near end.
    pub launch: NodeId,
    /// The unknown that holds the current driving it.
    pub launch_current: NodeId,
    /// The line's far end, which the branch row reads.
    pub far: NodeId,
}

impl RationalRealisation {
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

    /// The line of the realisation's arrival `arrival`, if it has a delay.
    pub fn line_of(&self, arrival: usize) -> Option<&DelayLine> {
        let at = self
            .delayed
            .binary_search_by_key(&arrival, |line| line.arrival);
        at.ok().map(|at| &self.delayed[at])
    }
}

#[cfg(test)]
mod tests {
    use super::names;

    #[test]
    fn a_realisations_unknowns_are_told_from_every_other_name() {
        for own in [
            names::state("X1.S1", 2, 17),
            names::launch("X1.S1", (2, 1, 1)),
            names::far("X1.S1", (1, 2, 3)),
            names::launch_current("X1.S1", (2, 2, 14)),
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
            "X1.S1.__dly1_3_1",
            "X1.S1.__dly1_2",
            "X1.S1.__dly1_2_0",
            "X1.S1.__x1_1_1",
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
