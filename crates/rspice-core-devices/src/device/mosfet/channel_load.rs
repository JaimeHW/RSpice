//! What the load of a transient takes from a transistor that is a channel and
//! a few branches beside it, which conduct and store charge.

use crate::device::traits::NonlinearConvergenceCriteria;
use crate::{NodeId, Value};

/// The branches such a transistor has beside its channel at most.
pub const CHANNEL_BRANCHES: usize = 3;

/// Where a branch beside the channel is, and what there is of it. Its voltage
/// is that of its first node over its second.
#[derive(Debug, Clone, Copy, Default)]
pub struct BranchPlace {
    pub nodes: [NodeId; 2],
    pub conducts: bool,
    pub stores: bool,
}

/// Where a transistor is connected: the drain and the source of its channel,
/// the gate that controls that, and its branches.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChannelNodes {
    pub channel: [NodeId; 2],
    pub gate: NodeId,
    pub branches: [BranchPlace; CHANNEL_BRANCHES],
}

/// A branch beside the channel at an iterate.
#[derive(Debug, Clone, Copy, Default)]
pub struct BranchLoad {
    /// Where the branch was evaluated, and how far beyond that the iterate has
    /// it. A junction that the limiter holds back leads there along its
    /// tangents: of its current and of its charge alike.
    pub voltage: Value,
    pub beyond: Value,
    /// What the branch conducts, and how that rises with its voltage.
    pub current: Value,
    pub conductance: Value,
    /// The charge, where the voltage settles it. Otherwise it moves by the
    /// capacitance times the change of the voltage.
    pub charge: Option<Value>,
    pub capacitance: Value,
}

/// A transistor at an iterate.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChannelLoad {
    /// What the channel carries from the drain to the source, and how that
    /// rises with the voltage of the gate and of the drain over the source.
    pub current: Value,
    pub gm: Value,
    pub gds: Value,
    pub branches: [BranchLoad; CHANNEL_BRANCHES],
    /// Whether the limiter left the transistor at the iterate itself. The
    /// channel's current of one it held back leads to the iterate along its
    /// tangent.
    pub unlimited: bool,
    /// Whether the transistor carries what its last linearization said it
    /// would, where that was to be judged.
    pub foretold: bool,
    /// Whether it has converged.
    pub converged: bool,
}

/// Whether a current is what a linearization `predicted`.
#[inline]
pub(super) fn is_foretold(
    criteria: NonlinearConvergenceCriteria,
    current: Value,
    predicted: Value,
) -> bool {
    (current - predicted).abs()
        <= criteria.relative_tolerance() * current.abs().max(predicted.abs())
            + criteria.current_tolerance()
}
