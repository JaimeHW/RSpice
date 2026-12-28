//! Forward-mode differentiation of a [`CfgFunction`].
//!
//! Every unknown the solver owns — each node potential, each branch unknown —
//! gets a *lane*. Differentiating a value produces one more SSA value holding
//! its partial with respect to every lane it can reach. The result is one
//! function computing both the residual and its Jacobian row, which is what a
//! hand-written model does and what the level being replaced could not do
//! without folding control flow away first.
//!
//! ## Sparsity is structural, and is the point
//!
//! A lane belongs to a value only if some chain of operations connects that
//! value to that unknown. [`lane_liveness_with_control`] computes this as a fixed point over
//! the graph, so a wide model — ASM-HEMT has 23 nodes — does not pay 23 lanes on
//! every intermediate. Measured over the corpus, values that carry any lane at
//! all carry between two and five of them against thirty-odd unknowns; dense
//! forward mode on those models is why the current backend's largest outputs are
//! the size they are.
//!
//! ## One value per derivative, not one per lane
//!
//! The lanes of a derivative are held together, in a value whose *shape* is that
//! reachable set. Both halves of that matter and they pull against each other:
//!
//! - Packed, because scalarising costs one emitted line per lane. The rules are
//!   elementwise, so a whole derivative is one instruction whatever its width,
//!   and the emitted source stops scaling with the lane count.
//! - Shaped rather than a uniform per-model width, because the corpus's mean
//!   live width is a small fraction of its unknown count. Laying every
//!   derivative out over all the unknowns would be simpler and would multiply
//!   the arithmetic by that ratio — six-fold on HiSIM-HV.
//!
//! An operand narrower than its consumer is re-laid-out by a
//! [`CfgValueKind::LaneWiden`], which is the only place a shape changes.
//!
//! ## Structural zeros are dropped, not computed
//!
//! `d(a*b) = da*b + a*db`, but where `b` provably cannot reach an unknown the
//! second term is not a value that happens to be zero — it does not exist. The
//! rules below emit only the terms whose operands carry the lane, so a product
//! with a temperature-dependent coefficient costs one elementwise scale rather
//! than two and an add. This is also why it would be wrong to recover the same
//! saving downstream with `x * 0 -> 0`: that identity is false for NaN, whereas
//! the term's absence here is a fact about the graph.
//!
//! ## Merges differentiate to merges
//!
//! A block parameter is a merge of primals; its derivative is a merge of
//! derivatives, so the block simply gains more parameters and each predecessor
//! passes one more argument. A predecessor whose incoming value carries fewer
//! lanes widens; one that carries none passes a zero. No dominance reasoning is
//! needed and no rule is special-cased for loops: a back edge is an edge.
//!
//! ## `min` and `max`
//!
//! Their derivative follows whichever operand won, which is a run-time choice.
//! Rather than split the block — introducing control flow inside a pass that
//! should not be rewriting the graph's shape — it is written arithmetically as
//! `db + c*(da - db)` with `c` the comparison the primal already implies.

mod activity;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::metrics::{NoPipelineControl, PipelineCancelled, PipelineControl, PipelinePhase};

use super::cfg::{
    CfgBinaryOp, CfgBlock, CfgDdxAxis, CfgFunction, CfgInstruction, CfgTerminator, CfgUnaryOp,
    CfgValidationError, CfgValue, CfgValueKind, CfgValueType,
};
use super::{BlockId, BranchUnknownId, NodeId, ShapeId, ValueId};

/// An unknown the Jacobian is taken with respect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdSeed {
    NodePotential(NodeId),
    BranchUnknownFlow(BranchUnknownId),
    /// One independent syntactic noise process. Labels intentionally do not
    /// participate in this identity.
    NoiseProcess(u32),
    /// Not an unknown at all, and it must not reach the matrix.
    ///
    /// It is the directional affine correction stateful Newton limiting
    /// introduces: the displacement `$limit` moved the operating point by,
    /// carried through the same chain rule as the real lanes so that a residual
    /// built from a limited value knows how much of itself is limiter and not
    /// physics. The `Limit` arm of the derivative rules says why the convention
    /// needs it.
    ///
    /// Nothing seeds it. Every `$limit` *injects* into it, which is why it is
    /// the one lane whose liveness does not follow from the value graph.
    LimiterCorrection,
}

/// A function extended with the derivatives of its values.
#[derive(Debug, Clone, PartialEq)]
pub struct AdFunction {
    pub function: CfgFunction,
    /// The unknowns, in lane order.
    pub lanes: Vec<AdSeed>,
    /// The packed derivative of each value, `None` where nothing it computes
    /// can reach any unknown. Indexed by the *original* value ids, which the
    /// pass preserves.
    derivatives: Vec<Option<ValueId>>,
    /// Lanes already read out, so asking twice returns the same value rather
    /// than a second identical instruction.
    extracted: HashMap<(ValueId, u32), ValueId>,
    /// Where a read-out lands. See [`AdFunction::derivative`].
    return_block: BlockId,
}

impl AdFunction {
    /// The packed derivative of `value`.
    pub fn packed(&self, value: ValueId) -> Option<ValueId> {
        *self.derivatives.get(usize::from(value))?
    }

    /// Every lane of `value`'s derivative, in lane order.
    ///
    /// The form worth using: a caller wants a Jacobian row, and asking for it
    /// in one call means the function stops growing before anything reads it.
    pub fn derivative_row(&mut self, value: ValueId) -> Vec<Option<ValueId>> {
        (0..self.lanes.len())
            .map(|lane| self.derivative(value, lane))
            .collect()
    }

    /// One lane of `value`'s derivative, as a scalar.
    ///
    /// The read-out is appended to the block that returns, which is where a
    /// caller wanting a Jacobian entry — the only caller there is — needs it.
    /// A lane the value does not carry is structurally zero and reports `None`
    /// rather than a zero constant, so a caller can tell "no dependence" from
    /// "zero at this bias".
    ///
    /// Appending means this *changes the function*, so take every lane wanted
    /// before evaluating or emitting it. [`Self::derivative_row`] is the shape
    /// that makes that hard to get wrong.
    pub fn derivative(&mut self, value: ValueId, lane: usize) -> Option<ValueId> {
        let array = self.packed(value)?;
        let lane = u32::try_from(lane).ok()?;
        self.function.lane_position(array, lane)?;
        if let Some(existing) = self.extracted.get(&(array, lane)) {
            return Some(*existing);
        }
        let id = ValueId::from(self.function.values.len());
        self.function.values.push(CfgValue {
            id,
            value_type: CfgValueType::Real,
            kind: CfgValueKind::LaneExtract { input: array, lane },
        });
        self.function.blocks[usize::from(self.return_block)]
            .instructions
            .push(CfgInstruction { result: id });
        self.extracted.insert((array, lane), id);
        Some(id)
    }
}

/// Compact storage for the sparse lane sets used by the liveness fixed point.
///
/// The old representation allocated one `HashSet` per value and another
/// temporary set for every value on every fixed-point sweep. Compact models
/// routinely have hundreds of thousands of values but only a few dozen
/// derivative lanes, so a contiguous bit matrix is both materially smaller and
/// turns propagation into straight-line word unions. Pathological lane counts
/// fall back to sparse sets rather than being allowed to allocate an unbounded
/// dense matrix from untrusted model input.
struct LaneLiveness {
    lane_count: usize,
    words_per_value: usize,
    storage: LaneLivenessStorage,
}

enum LaneLivenessStorage {
    Dense(Vec<u64>),
    Sparse(Vec<HashSet<usize>>),
}

impl LaneLiveness {
    const MAX_DENSE_BYTES: usize = 64 * 1024 * 1024;

    fn new(value_count: usize, lane_count: usize) -> Self {
        let words_per_value = lane_count.div_ceil(u64::BITS as usize);
        let dense_words = value_count.checked_mul(words_per_value);
        let dense_bytes = dense_words.and_then(|words| words.checked_mul(size_of::<u64>()));
        let storage = match (dense_words, dense_bytes) {
            (Some(words), Some(bytes)) if bytes <= Self::MAX_DENSE_BYTES => {
                LaneLivenessStorage::Dense(vec![0; words])
            }
            _ => LaneLivenessStorage::Sparse(vec![HashSet::new(); value_count]),
        };
        Self {
            lane_count,
            words_per_value,
            storage,
        }
    }

    fn range(&self, value: ValueId) -> std::ops::Range<usize> {
        let start = usize::from(value) * self.words_per_value;
        start..start + self.words_per_value
    }

    fn insert(&mut self, value: ValueId, lane: usize) -> bool {
        debug_assert!(lane < self.lane_count);
        let value = usize::from(value);
        match &mut self.storage {
            LaneLivenessStorage::Dense(bits) => {
                let index = value * self.words_per_value + lane / u64::BITS as usize;
                let bit = 1_u64 << (lane % u64::BITS as usize);
                let changed = bits[index] & bit == 0;
                bits[index] |= bit;
                changed
            }
            LaneLivenessStorage::Sparse(sets) => sets[value].insert(lane),
        }
    }

    fn union_from(&mut self, target: ValueId, source: ValueId) -> bool {
        let target_index = usize::from(target);
        let source_index = usize::from(source);
        if target_index == source_index {
            return false;
        }
        match &mut self.storage {
            LaneLivenessStorage::Dense(bits) => {
                let target_start = target_index * self.words_per_value;
                let source_start = source_index * self.words_per_value;
                let mut changed = false;
                for offset in 0..self.words_per_value {
                    let previous = bits[target_start + offset];
                    let merged = previous | bits[source_start + offset];
                    bits[target_start + offset] = merged;
                    changed |= merged != previous;
                }
                changed
            }
            LaneLivenessStorage::Sparse(sets) => {
                let (target, source) = if target_index < source_index {
                    let (before_source, from_source) = sets.split_at_mut(source_index);
                    (&mut before_source[target_index], &from_source[0])
                } else {
                    let (before_target, from_target) = sets.split_at_mut(target_index);
                    (&mut from_target[0], &before_target[source_index])
                };
                let previous_len = target.len();
                target.extend(source.iter().copied());
                target.len() != previous_len
            }
        }
    }

    /// Keep only requested directions and count the scalar partials the
    /// intersection can need. Both matrices describe the same CFG and seeds.
    /// Reuse the forward matrix instead of building a third matrix lane by lane.
    fn intersect(&mut self, requested: &Self) -> usize {
        debug_assert_eq!(self.lane_count, requested.lane_count);
        match (&mut self.storage, &requested.storage) {
            (LaneLivenessStorage::Dense(live), LaneLivenessStorage::Dense(wanted)) => {
                debug_assert_eq!(live.len(), wanted.len());
                live.iter_mut()
                    .zip(wanted)
                    .map(|(bits, mask)| {
                        *bits &= *mask;
                        bits.count_ones() as usize
                    })
                    .sum()
            }
            (LaneLivenessStorage::Sparse(live), LaneLivenessStorage::Sparse(wanted)) => {
                debug_assert_eq!(live.len(), wanted.len());
                live.iter_mut()
                    .zip(wanted)
                    .map(|(set, mask)| {
                        set.retain(|lane| mask.contains(lane));
                        set.len()
                    })
                    .sum()
            }
            _ => unreachable!("equal lane dimensions choose the same representation"),
        }
    }

    fn is_empty(&self, value: ValueId) -> bool {
        match &self.storage {
            LaneLivenessStorage::Dense(bits) => {
                bits[self.range(value)].iter().all(|word| *word == 0)
            }
            LaneLivenessStorage::Sparse(sets) => sets[usize::from(value)].is_empty(),
        }
    }

    fn contains(&self, value: ValueId, lane: usize) -> bool {
        match &self.storage {
            LaneLivenessStorage::Dense(bits) => {
                let index = usize::from(value) * self.words_per_value + lane / u64::BITS as usize;
                bits[index] & (1_u64 << (lane % u64::BITS as usize)) != 0
            }
            LaneLivenessStorage::Sparse(sets) => sets[usize::from(value)].contains(&lane),
        }
    }

    fn lanes(&self, value: ValueId) -> Vec<usize> {
        match &self.storage {
            LaneLivenessStorage::Dense(bits) => {
                let mut lanes = Vec::new();
                for (word_offset, word) in bits[self.range(value)].iter().copied().enumerate() {
                    let mut word = word;
                    while word != 0 {
                        let bit = word.trailing_zeros() as usize;
                        let lane = word_offset * u64::BITS as usize + bit;
                        if lane < self.lane_count {
                            lanes.push(lane);
                        }
                        word &= word - 1;
                    }
                }
                lanes
            }
            LaneLivenessStorage::Sparse(sets) => {
                let mut lanes: Vec<usize> = sets[usize::from(value)].iter().copied().collect();
                lanes.sort_unstable();
                lanes
            }
        }
    }
}

/// Which lanes each value can depend on.
///
/// A fixed point rather than one pass, because a loop-carried block parameter
/// depends on values computed from itself: the first visit of a header sees
/// only the entry edge.
fn lane_liveness_with_control(
    function: &CfgFunction,
    lanes: &[AdSeed],
    control: &dyn PipelineControl,
) -> Result<LaneLiveness, PipelineCancelled> {
    check_cancelled(control)?;
    let seeds = seed_lanes(function, lanes);
    let mut live = LaneLiveness::new(function.values.len(), lanes.len());
    for (value, lane) in &seeds {
        live.insert(*value, *lane);
    }

    // Every `$limit` carries the correction lane whether or not what it limits
    // depends on an unknown: the displacement it introduces is a fact about the
    // iterate, not about the model's dependence on the solution.
    let correction = correction_lane(lanes);
    if let Some(correction) = correction {
        for (index, value) in function.values.iter().enumerate() {
            if index.is_multiple_of(1024) {
                check_cancelled(control)?;
            }
            if matches!(value.kind, CfgValueKind::Limit { .. }) {
                live.insert(value.id, correction);
            }
        }
    }

    // Which edge arguments feed which block parameter, computed once.
    let incoming = incoming_arguments(function);
    check_cancelled(control)?;

    loop {
        let mut changed = false;
        for (ordinal, value) in function.values.iter().enumerate() {
            if ordinal.is_multiple_of(1024) {
                check_cancelled(control)?;
            }
            match &value.kind {
                CfgValueKind::BlockParameter => {
                    if let Some(arguments) = incoming.get(&value.id) {
                        for argument in arguments {
                            changed |= live.union_from(value.id, *argument);
                        }
                    }
                }
                // Only `proposed`, not the limiter body: the rule chains through
                // the value that was offered, so a lane only the body can reach
                // would be a structural zero taking up a slot.
                CfgValueKind::Limit { proposed, .. } => {
                    changed |= live.union_from(value.id, *proposed);
                }
                kind if differentiable(kind) => match kind {
                    CfgValueKind::Unary { input, .. }
                    | CfgValueKind::Ddt { input, .. }
                    | CfgValueKind::DdtDerivative {
                        input_derivative: input,
                        ..
                    } => {
                        changed |= live.union_from(value.id, *input);
                    }
                    CfgValueKind::SumProductsDiv { terms, divisor } => {
                        for operand in terms
                            .iter()
                            .flat_map(|&(a, b)| [a, b])
                            .chain(std::iter::once(*divisor))
                        {
                            changed |= live.union_from(value.id, operand);
                        }
                    }
                    CfgValueKind::Binary { left, right, .. }
                    | CfgValueKind::Select {
                        then_value: left,
                        else_value: right,
                        ..
                    } => {
                        changed |= live.union_from(value.id, *left);
                        changed |= live.union_from(value.id, *right);
                    }
                    CfgValueKind::Idt { input, ic, .. } => {
                        changed |= live.union_from(value.id, *input);
                        changed |= live.union_from(value.id, *ic);
                    }
                    CfgValueKind::IdtMod {
                        input, ic, modulus, ..
                    } => {
                        changed |= live.union_from(value.id, *input);
                        changed |= live.union_from(value.id, *ic);
                        changed |= live.union_from(value.id, *modulus);
                    }
                    CfgValueKind::IntegralDerivative {
                        input_derivative,
                        ic_derivative,
                        wrap,
                        ..
                    } => {
                        changed |= live.union_from(value.id, *input_derivative);
                        changed |= live.union_from(value.id, *ic_derivative);
                        if let Some((_, _, derivative)) = wrap {
                            changed |= live.union_from(value.id, *derivative);
                        }
                    }
                    // A delay that depends on an unknown moves the sample
                    // point, so it carries lanes.
                    CfgValueKind::AbsDelay { input, delay, .. } => {
                        changed |= live.union_from(value.id, *input);
                        changed |= live.union_from(value.id, *delay);
                    }
                    CfgValueKind::AbsDelayDerivative {
                        input,
                        delay,
                        order,
                        input_derivative,
                        delay_derivative,
                        ..
                    } => {
                        if *order == 1 {
                            changed |= live.union_from(value.id, *input);
                            changed |= live.union_from(value.id, *delay);
                        }
                        changed |= live.union_from(value.id, *input_derivative);
                        changed |= live.union_from(value.id, *delay_derivative);
                    }
                    // A rate that depends on an unknown moves the clamp, so the
                    // rates carry lanes for the reason the delay above does.
                    CfgValueKind::Slew {
                        input,
                        max_rise,
                        max_fall,
                        ..
                    } => {
                        changed |= live.union_from(value.id, *input);
                        changed |= live.union_from(value.id, *max_rise);
                        if let Some(max_fall) = max_fall {
                            changed |= live.union_from(value.id, *max_fall);
                        }
                    }
                    CfgValueKind::SlewDerivative {
                        input_derivative,
                        max_rise_derivative,
                        max_fall_derivative,
                        ..
                    } => {
                        changed |= live.union_from(value.id, *input_derivative);
                        changed |= live.union_from(value.id, *max_rise_derivative);
                        changed |= live.union_from(value.id, *max_fall_derivative);
                    }
                    // Only the input. Filter coefficients are fixed, and the
                    // transition action samples timing rather than deriving it.
                    CfgValueKind::Transition { input, .. }
                    | CfgValueKind::Laplace { input, .. }
                    | CfgValueKind::Zi { input, .. } => {
                        changed |= live.union_from(value.id, *input);
                    }
                    CfgValueKind::TransitionDerivative {
                        input_derivative, ..
                    }
                    | CfgValueKind::LaplaceDerivative {
                        input_derivative, ..
                    }
                    | CfgValueKind::ZiDerivative {
                        input_derivative, ..
                    } => {
                        changed |= live.union_from(value.id, *input_derivative);
                    }
                    _ => unreachable!("every differentiable value kind is covered"),
                },
                _ => {}
            }
        }
        if !changed {
            return Ok(live);
        }
        check_cancelled(control)?;
    }
}

/// Whether a value's derivative can be nonzero given nonzero operands.
///
/// Predicates are not: a comparison is piecewise constant, and treating it
/// otherwise would propagate lanes into every guard in the model.
fn differentiable(kind: &CfgValueKind) -> bool {
    match kind {
        CfgValueKind::Unary { op, .. } => !matches!(
            op,
            CfgUnaryOp::FreezeDerivative
                | CfgUnaryOp::Not
                | CfgUnaryOp::Floor
                | CfgUnaryOp::Ceil
        ),
        CfgValueKind::Binary { op, .. } => !op.is_predicate(),
        CfgValueKind::SumProductsDiv { .. } => true,
        // `$limit` is differentiable, but [`lane_liveness_with_control`] answers it ahead of
        // this rather than through it: its lanes are `proposed`'s plus the
        // correction lane, not every operand's.
        CfgValueKind::Select { .. }
        | CfgValueKind::Ddt { .. }
        | CfgValueKind::DdtDerivative { .. }
        | CfgValueKind::Idt { .. }
        | CfgValueKind::IdtMod { .. }
        | CfgValueKind::IntegralDerivative { .. }
        | CfgValueKind::AbsDelay { .. }
        | CfgValueKind::AbsDelayDerivative { .. }
        | CfgValueKind::Transition { .. }
        | CfgValueKind::TransitionDerivative { .. }
        | CfgValueKind::Slew { .. }
        | CfgValueKind::SlewDerivative { .. }
        // A filter is linear in its input, so its action is the same filter
        // driven by the input's derivative. Its coefficients are not operands
        // of the solve either way: a Laplace coefficient is a compile-time
        // constant, and a `zi_*` coefficient is frozen per instance before the
        // first Newton pass.
        | CfgValueKind::Laplace { .. }
        | CfgValueKind::LaplaceDerivative { .. }
        | CfgValueKind::Zi { .. }
        | CfgValueKind::ZiDerivative { .. }
        | CfgValueKind::Limit { .. } => true,
        // The previous iterate is a constant as far as this iteration's Newton
        // step is concerned; that is what makes limiting a damping and not a
        // change of equations.
        CfgValueKind::LimitPrevious { .. } => false,
        // A crossing time is piecewise constant in the bias: between two
        // crossings it does not move at all, and at one it jumps. The JIT
        // answers `0.0` for its derivative and this is the same contract, held
        // where the enum can be checked against it.
        CfgValueKind::LastCrossing { .. } => false,
        // Bitwise and shift results are piecewise constant on the reals, so
        // they get a comparison's answer for a comparison's reason.
        CfgValueKind::IntegerArithmetic { .. } | CfgValueKind::IntegerBitwise { .. } | CfgValueKind::IntegerBitwiseNot { .. } => false,
        // `ddx` is a first-order readback. Differentiating through it would
        // mean carrying second derivatives everywhere a model reports a
        // transconductance, for a term no solver reads.
        CfgValueKind::Ddx { .. } => false,
        _ => false,
    }
}

/// Which lane, if any, the caller reserved for the limiter correction.
fn correction_lane(lanes: &[AdSeed]) -> Option<usize> {
    lanes
        .iter()
        .position(|seed| *seed == AdSeed::LimiterCorrection)
}

fn seed_lanes(function: &CfgFunction, lanes: &[AdSeed]) -> Vec<(ValueId, usize)> {
    let index_of: HashMap<AdSeed, usize> = lanes
        .iter()
        .enumerate()
        .map(|(index, seed)| (*seed, index))
        .collect();
    function
        .values
        .iter()
        .filter_map(|value| {
            let seed = match value.kind {
                CfgValueKind::NodePotential(node) => AdSeed::NodePotential(node),
                CfgValueKind::BranchUnknownFlow(unknown) => AdSeed::BranchUnknownFlow(unknown),
                CfgValueKind::NoiseProcess(process) => AdSeed::NoiseProcess(process),
                _ => return None,
            };
            index_of.get(&seed).map(|lane| (value.id, *lane))
        })
        .collect()
}

/// Every argument passed to each block parameter, over all incoming edges.
fn incoming_arguments(function: &CfgFunction) -> HashMap<ValueId, Vec<ValueId>> {
    let mut incoming: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for block in &function.blocks {
        for (target, args) in outgoing(block) {
            for (param, argument) in function.block(target).params.iter().zip(args) {
                incoming.entry(*param).or_default().push(argument);
            }
        }
    }
    incoming
}

fn outgoing(block: &CfgBlock) -> Vec<(BlockId, Vec<ValueId>)> {
    match &block.terminator {
        CfgTerminator::Jump { target, args } => vec![(*target, args.clone())],
        CfgTerminator::Branch {
            then_target,
            then_args,
            else_target,
            else_args,
            ..
        } => vec![
            (*then_target, then_args.clone()),
            (*else_target, else_args.clone()),
        ],
        // Not reachable from an analog body, which never suspends, but the
        // edge is reported correctly rather than as "no successors" — a graph
        // utility that lies about its edges is worse than one that refuses.
        CfgTerminator::Wait {
            resume,
            resume_args,
            ..
        } => vec![(*resume, resume_args.clone())],
        CfgTerminator::Return | CfgTerminator::Unset => Vec::new(),
    }
}

/// Materialize directional readbacks before differentiating their consumers.
/// Each pass resolves the innermost readbacks; subsequent passes differentiate
/// that scalar arithmetic, including its merge parameters. This supports finite
/// higher derivatives without allocating a dense higher-order tensor.
fn resolve_ddx_primal_with_control<'a>(
    function: &'a CfgFunction,
    second_order_roots: Option<&[ValueId]>,
    control: &dyn PipelineControl,
) -> Result<Cow<'a, CfgFunction>, DifferentiationError> {
    // The builders copy the graph they extend. Borrow it until a readback
    // actually needs rewriting, including for the common case with no ddx.
    let mut resolved = Cow::Borrowed(function);
    loop {
        if !resolved
            .values
            .iter()
            .any(|value| matches!(value.kind, CfgValueKind::Ddx { .. }))
        {
            return Ok(resolved);
        }
        check_cancelled(control).map_err(DifferentiationError::Cancelled)?;
        // Even a report-only readback needs its inner readbacks materialized.
        // Its outermost derivative can still use the ordinary packed pass.
        let second_order = second_order_roots.map(|roots| derivative_ancestors(&resolved, roots));
        let reaches =
            ddx_dependencies(&resolved, control).map_err(DifferentiationError::Cancelled)?;
        let mut selected = vec![false; resolved.values.len()];
        let mut pending = None;
        let mut seeds = Vec::new();
        for value in &resolved.values {
            if second_order
                .as_ref()
                .is_some_and(|mask| !mask[usize::from(value.id)])
            {
                continue;
            }
            let CfgValueKind::Ddx {
                value: operand,
                axis,
            } = value.kind
            else {
                continue;
            };
            pending = Some(value.id);
            if reaches[usize::from(operand)] {
                continue;
            }
            selected[usize::from(value.id)] = true;
            for seed in ddx_axis_seeds(axis) {
                if !seeds.contains(&seed) {
                    seeds.push(seed);
                }
            }
        }
        let Some(pending) = pending else {
            return Ok(resolved);
        };
        if !selected.iter().any(|selected| *selected) {
            return Err(DifferentiationError::Validation(
                CfgValidationError::RecursiveDdx(pending),
            ));
        }
        let mut active = lane_liveness_with_control(&resolved, &seeds, control)
            .map_err(DifferentiationError::Cancelled)?;
        let requested = ddx_direction_liveness(&resolved, &seeds, &selected, control)
            .map_err(DifferentiationError::Cancelled)?;
        let partials = active.intersect(&requested);
        drop(requested);
        check_cancelled(control).map_err(DifferentiationError::Cancelled)?;
        let mut builder = ScalarDdxBuilder::new(&resolved, seeds, active, partials, selected);
        builder.source_values = function.values.len();
        builder.add_block_parameters();
        builder
            .rewrite_blocks(control)
            .map_err(DifferentiationError::Cancelled)?;
        resolved = Cow::Owned(CfgFunction {
            entry: resolved.entry,
            blocks: builder.blocks,
            values: builder.values,
            shapes: resolved.shapes.clone(),
        });
        resolved
            .validate()
            .map_err(DifferentiationError::Validation)?;
    }
}

/// A readback used only in a report or a predicate still needs its
/// operand's derivatives, independent of which rows the solver stamps.
fn derivative_ancestors(function: &CfgFunction, roots: &[ValueId]) -> Vec<bool> {
    let mut roots = roots.to_vec();
    roots.extend(function.values.iter().filter_map(|value| match value.kind {
        CfgValueKind::Ddx { value, .. } => Some(value),
        _ => None,
    }));
    ancestors_of(function, &roots)
}

/// Values whose primals can reach one of `roots`. Merge inputs participate in
/// the walk, so a `ddx` selected by a conditional equation is still recognized
/// as stamp-relevant.
fn ancestors_of(function: &CfgFunction, roots: &[ValueId]) -> Vec<bool> {
    let incoming = incoming_arguments(function);
    let mut ancestors = vec![false; function.values.len()];
    let mut pending = Vec::with_capacity(roots.len());
    for &root in roots {
        if let Some(slot) = ancestors.get_mut(usize::from(root))
            && !*slot
        {
            *slot = true;
            pending.push(root);
        }
    }
    // Walk each reachable definition once, including merge back-edges.
    while let Some(id) = pending.pop() {
        let dependencies = match &function.value(id).kind {
            CfgValueKind::BlockParameter => incoming.get(&id).cloned().unwrap_or_default(),
            kind => kind.operands(),
        };
        for dependency in dependencies {
            let slot = &mut ancestors[usize::from(dependency)];
            if !*slot {
                *slot = true;
                pending.push(dependency);
            }
        }
    }
    ancestors
}

/// Directional shadows are needed only on paths feeding a `ddx` operand. A
/// forward solution-dependence pass alone reaches every later value in a large
/// compact model and used to materialize model-wide shadows for a readback near
/// the end of one equation. This reverse pass keeps the higher-order work to
/// the actual operand slice and to the particular axes each readback names.
fn ddx_direction_liveness(
    function: &CfgFunction,
    seeds: &[AdSeed],
    second_order: &[bool],
    control: &dyn PipelineControl,
) -> Result<LaneLiveness, PipelineCancelled> {
    let seed_indices: HashMap<AdSeed, usize> = seeds
        .iter()
        .enumerate()
        .map(|(index, seed)| (*seed, index))
        .collect();
    let incoming = incoming_arguments(function);
    let mut needed = LaneLiveness::new(function.values.len(), seeds.len());
    for value in &function.values {
        if !second_order[usize::from(value.id)] {
            continue;
        }
        if let CfgValueKind::Ddx {
            value: operand,
            axis,
        } = value.kind
        {
            for seed in ddx_axis_seeds(axis) {
                if let Some(lane) = seed_indices.get(&seed) {
                    needed.insert(operand, *lane);
                }
            }
        }
    }

    loop {
        let mut changed = false;
        for (ordinal, value) in function.values.iter().enumerate().rev() {
            if ordinal.is_multiple_of(1024) {
                check_cancelled(control)?;
            }
            match &value.kind {
                CfgValueKind::BlockParameter => {
                    if let Some(arguments) = incoming.get(&value.id) {
                        for argument in arguments {
                            changed |= needed.union_from(*argument, value.id);
                        }
                    }
                }
                CfgValueKind::Limit { proposed, .. } => {
                    changed |= needed.union_from(*proposed, value.id);
                }
                CfgValueKind::Unary { input, .. } if differentiable(&value.kind) => {
                    changed |= needed.union_from(*input, value.id);
                }
                CfgValueKind::Ddt { input, .. }
                | CfgValueKind::DdtDerivative {
                    input_derivative: input,
                    ..
                } => {
                    changed |= needed.union_from(*input, value.id);
                }
                CfgValueKind::Idt { input, ic, .. } => {
                    changed |= needed.union_from(*input, value.id);
                    changed |= needed.union_from(*ic, value.id);
                }
                CfgValueKind::IdtMod {
                    input, ic, modulus, ..
                } => {
                    changed |= needed.union_from(*input, value.id);
                    changed |= needed.union_from(*ic, value.id);
                    changed |= needed.union_from(*modulus, value.id);
                }
                CfgValueKind::IntegralDerivative {
                    input_derivative,
                    ic_derivative,
                    wrap,
                    ..
                } => {
                    changed |= needed.union_from(*input_derivative, value.id);
                    changed |= needed.union_from(*ic_derivative, value.id);
                    if let Some((_, _, derivative)) = wrap {
                        changed |= needed.union_from(*derivative, value.id);
                    }
                }
                CfgValueKind::AbsDelay { input, delay, .. } => {
                    changed |= needed.union_from(*input, value.id);
                    changed |= needed.union_from(*delay, value.id);
                }
                CfgValueKind::AbsDelayDerivative {
                    input,
                    delay,
                    order,
                    input_derivative,
                    delay_derivative,
                    ..
                } => {
                    if *order == 1 {
                        changed |= needed.union_from(*input, value.id);
                        changed |= needed.union_from(*delay, value.id);
                    }
                    changed |= needed.union_from(*input_derivative, value.id);
                    changed |= needed.union_from(*delay_derivative, value.id);
                }
                CfgValueKind::Slew {
                    input,
                    max_rise,
                    max_fall,
                    ..
                } => {
                    changed |= needed.union_from(*input, value.id);
                    changed |= needed.union_from(*max_rise, value.id);
                    if let Some(max_fall) = max_fall {
                        changed |= needed.union_from(*max_fall, value.id);
                    }
                }
                CfgValueKind::SlewDerivative {
                    input_derivative,
                    max_rise_derivative,
                    max_fall_derivative,
                    ..
                } => {
                    changed |= needed.union_from(*input_derivative, value.id);
                    changed |= needed.union_from(*max_rise_derivative, value.id);
                    changed |= needed.union_from(*max_fall_derivative, value.id);
                }
                CfgValueKind::Transition { input, .. }
                | CfgValueKind::Laplace { input, .. }
                | CfgValueKind::Zi { input, .. } => {
                    changed |= needed.union_from(*input, value.id);
                }
                CfgValueKind::TransitionDerivative {
                    input_derivative, ..
                }
                | CfgValueKind::LaplaceDerivative {
                    input_derivative, ..
                }
                | CfgValueKind::ZiDerivative {
                    input_derivative, ..
                } => {
                    changed |= needed.union_from(*input_derivative, value.id);
                }
                CfgValueKind::Select {
                    then_value,
                    else_value,
                    ..
                } => {
                    changed |= needed.union_from(*then_value, value.id);
                    changed |= needed.union_from(*else_value, value.id);
                }
                CfgValueKind::SumProductsDiv { terms, divisor } => {
                    for operand in terms
                        .iter()
                        .flat_map(|&(a, b)| [a, b])
                        .chain(std::iter::once(*divisor))
                    {
                        changed |= needed.union_from(operand, value.id);
                    }
                }
                CfgValueKind::Binary { left, right, op } if !op.is_predicate() => {
                    changed |= needed.union_from(*left, value.id);
                    changed |= needed.union_from(*right, value.id);
                }
                _ => {}
            }
        }
        if !changed {
            return Ok(needed);
        }
        check_cancelled(control)?;
    }
}

fn cancelling_terms(
    values: &[CfgValue],
    op: CfgBinaryOp,
    left: ValueId,
    right: ValueId,
    derivative: impl Fn(ValueId) -> Option<ValueId>,
) -> Option<[(ValueId, f64); 3]> {
    use crate::derivative_rules::Arithmetic;
    if !matches!(op, CfgBinaryOp::Add | CfgBinaryOp::Sub) {
        return None;
    }
    let kind = |id: ValueId| &values[usize::from(id)].kind;
    let terms = crate::derivative_rules::cancelling_terms(
        left,
        right,
        op == CfgBinaryOp::Sub,
        |id| {
            Some(match *kind(id) {
                CfgValueKind::Binary { op, left, right } => match op {
                    CfgBinaryOp::Add => Arithmetic::Add(left, right),
                    CfgBinaryOp::Sub => Arithmetic::Sub(left, right),
                    CfgBinaryOp::Mul => Arithmetic::Mul(left, right),
                    _ => return None,
                },
                CfgValueKind::Unary {
                    op: CfgUnaryOp::Neg,
                    input,
                } => Arithmetic::Neg(input),
                CfgValueKind::RealConstant(k) => Arithmetic::Number(k),
                _ => return None,
            })
        },
        // Reuse the very same SSA result, never two distinct stateful calls.
        |a, b| {
            a == b
                || (matches!(
                    kind(a),
                    CfgValueKind::NodePotential(_) | CfgValueKind::BranchUnknownFlow(_)
                ) && kind(a) == kind(b))
        },
    )?;
    let [(a, x), (b, y), (c, z)] = terms;
    Some([
        (derivative(a)?, x),
        (derivative(b)?, y),
        (derivative(c)?, z),
    ])
}

/// Match just one add/subtract under a tiny literal multiplier. Restrict
/// this to derivative values so the user's primal order stays unchanged.
fn scaled_pair(
    values: &[CfgValue],
    input: ValueId,
    scalar: ValueId,
) -> Option<(ValueId, ValueId, f64, f64)> {
    let CfgValueKind::RealConstant(scale) = values[usize::from(scalar)].kind else {
        return None;
    };
    let doubled = crate::derivative_rules::split_sum_scale(scale)?;
    let (op, left, right) = match values[usize::from(input)].kind {
        CfgValueKind::Binary { op, left, right } | CfgValueKind::LaneBinary { op, left, right } => {
            (op, left, right)
        }
        _ => return None,
    };
    let sign = match op {
        CfgBinaryOp::Add => 1.0,
        CfgBinaryOp::Sub => -1.0,
        _ => return None,
    };
    Some((left, right, sign, doubled))
}

fn scaled_product(
    values: &[CfgValue],
    primal: ValueId,
    input: ValueId,
    scalar: ValueId,
) -> Option<crate::derivative_rules::ScaledProduct<ValueId>> {
    let literal = |id: ValueId| match values[usize::from(id)].kind {
        CfgValueKind::RealConstant(k) => Some(k),
        _ => None,
    };
    let scale = match values[usize::from(scalar)].kind {
        CfgValueKind::Unary {
            op: CfgUnaryOp::Neg,
            input,
        } => -literal(input)?,
        _ => literal(scalar)?,
    };
    let exponent = match values[usize::from(primal)].kind {
        CfgValueKind::Unary {
            op: CfgUnaryOp::Exp | CfgUnaryOp::ExpM1 | CfgUnaryOp::Sinh | CfgUnaryOp::Cosh,
            ..
        } => None,
        CfgValueKind::Binary {
            op: CfgBinaryOp::Pow,
            right,
            ..
        } => literal(right),
        _ => return None,
    };
    crate::derivative_rules::ScaledProduct::match_tangent(
        scale,
        input,
        |id| match values[usize::from(id)].kind {
            CfgValueKind::Binary {
                op: CfgBinaryOp::Mul,
                left,
                right,
            }
            | CfgValueKind::LaneScalar {
                op: CfgBinaryOp::Mul,
                input: left,
                scalar: right,
            } => Some((left, right)),
            _ => None,
        },
        exponent,
    )
}

fn factor_op(op: crate::derivative_rules::Factor<ValueId>) -> (CfgValueType, CfgValueKind) {
    use crate::derivative_rules::Factor::*;
    let binary = |op, left, right| CfgValueKind::Binary { op, left, right };
    let unary = |op, input| CfgValueKind::Unary { op, input };
    let value = match op {
        Constant(x) => CfgValueKind::RealConstant(x),
        Abs(x) => unary(CfgUnaryOp::Abs, x),
        Exp(x) => unary(CfgUnaryOp::Exp, x),
        Sinh(x) => unary(CfgUnaryOp::Sinh, x),
        Cosh(x) => unary(CfgUnaryOp::Cosh, x),
        Floor(x) => unary(CfgUnaryOp::Floor, x),
        Pow(a, b) => binary(CfgBinaryOp::Pow, a, b),
        Add(a, b) => binary(CfgBinaryOp::Add, a, b),
        Mul(a, b) => binary(CfgBinaryOp::Mul, a, b),
        Div(a, b) => binary(CfgBinaryOp::Div, a, b),
        Lt(a, b) => return (CfgValueType::Boolean, binary(CfgBinaryOp::Lt, a, b)),
        Select(condition, then_value, else_value) => CfgValueKind::Select {
            condition,
            then_value,
            else_value,
        },
    };
    (CfgValueType::Real, value)
}

/// The bounded exponential's first derivative is exp(x) on the closed
/// interval between the knees and constant outside it. Keep the already
/// bounded slope so an eager backend never takes exp(x) on the upper tail.
fn limited_exp_curvature(
    input: ValueId,
    slope: ValueId,
    mut emit: impl FnMut(CfgValueType, CfgValueKind) -> ValueId,
) -> ValueId {
    let limit = emit(
        CfgValueType::Real,
        CfgValueKind::RealConstant(rspice_veriloga_runtime::LIMITED_EXP_THRESHOLD),
    );
    let magnitude = emit(
        CfgValueType::Real,
        CfgValueKind::Unary {
            op: CfgUnaryOp::Abs,
            input,
        },
    );
    let outside = emit(
        CfgValueType::Boolean,
        CfgValueKind::Binary {
            op: CfgBinaryOp::Gt,
            left: magnitude,
            right: limit,
        },
    );
    let zero = emit(CfgValueType::Real, CfgValueKind::RealConstant(0.0));
    emit(
        CfgValueType::Real,
        CfgValueKind::Select {
            condition: outside,
            then_value: zero,
            else_value: slope,
        },
    )
}

/// Normalize homogeneous functions without squaring or summing raw operands.
/// The positive scale is arbitrary: holding it fixed under differentiation
/// preserves every derivative order and avoids cancelling abs/max derivatives.
fn normalized_coordinates(
    left: ValueId,
    right: ValueId,
    norm_one: Option<ValueId>,
    mut emit: impl FnMut(CfgValueKind) -> ValueId,
) -> (ValueId, ValueId, ValueId) {
    let left_abs = emit(CfgValueKind::Unary {
        op: CfgUnaryOp::Abs,
        input: left,
    });
    let right_abs = emit(CfgValueKind::Unary {
        op: CfgUnaryOp::Abs,
        input: right,
    });
    let scale = emit(CfgValueKind::Binary {
        op: CfgBinaryOp::Max,
        left: left_abs,
        right: right_abs,
    });
    // Angle slopes need a bounded sum of squares. For a norm, hypot
    // already handles that. Use the median of |a|, |b|, 1 so neither
    // coordinate can vanish during normalization and even subnormal
    // or near-overflow pairs have a representable, normal radius.
    let scale = if let Some(one) = norm_one {
        let smaller = emit(CfgValueKind::Binary {
            op: CfgBinaryOp::Min,
            left: left_abs,
            right: right_abs,
        });
        let floor = emit(CfgValueKind::Binary {
            op: CfgBinaryOp::Max,
            left: smaller,
            right: one,
        });
        emit(CfgValueKind::Binary {
            op: CfgBinaryOp::Min,
            left: scale,
            right: floor,
        })
    } else {
        scale
    };
    let scale = emit(CfgValueKind::Unary {
        op: CfgUnaryOp::FreezeDerivative,
        input: scale,
    });
    let left = emit(CfgValueKind::Binary {
        op: CfgBinaryOp::Div,
        left,
        right: scale,
    });
    let right = emit(CfgValueKind::Binary {
        op: CfgBinaryOp::Div,
        left: right,
        right: scale,
    });
    (scale, left, right)
}

/// The scalar ddx and packed Jacobian use the same base for b*a^(b-1).
/// For a=0 keep zero when b>=1, even for live exponents. Retain the
/// finite one-sided regularization for singular fractional powers, and
/// give the vanishing coefficient at b=0 a harmless factor of one.
/// See also ir::autodiff::power_rule_base_term_base.
fn power_derivative_base(
    base: ValueId,
    exponent: ValueId,
    zero: ValueId,
    one: ValueId,
    floor: ValueId,
    mut emit: impl FnMut(CfgValueType, CfgValueKind) -> ValueId,
) -> ValueId {
    let binary = |op, left, right| CfgValueKind::Binary { op, left, right };
    let select = |condition, then_value, else_value| CfgValueKind::Select {
        condition,
        then_value,
        else_value,
    };
    let positive = emit(
        CfgValueType::Boolean,
        binary(CfgBinaryOp::Gt, exponent, zero),
    );
    let safe = emit(CfgValueType::Real, select(positive, floor, one));
    let singular = emit(
        CfgValueType::Boolean,
        binary(CfgBinaryOp::Lt, exponent, one),
    );
    let adjustment = emit(CfgValueType::Real, select(singular, safe, zero));
    let is_zero = emit(CfgValueType::Boolean, binary(CfgBinaryOp::Eq, base, zero));
    let nudge = emit(CfgValueType::Real, select(is_zero, adjustment, zero));
    emit(CfgValueType::Real, binary(CfgBinaryOp::Add, base, nudge))
}

/// Divide the incoming derivative by this denominator directly. Multiplying
/// by its reciprocal first can lose the entire slope on a second AD pass.
fn inverse_hyperbolic_denominator(
    op: CfgUnaryOp,
    input: ValueId,
    one: ValueId,
    mut emit: impl FnMut(CfgValueKind) -> ValueId,
) -> ValueId {
    let binary = |op, left, right| CfgValueKind::Binary { op, left, right };
    if op == CfgUnaryOp::Asinh {
        return emit(binary(CfgBinaryOp::Hypot, input, one));
    }
    debug_assert_eq!(op, CfgUnaryOp::Acosh);
    let [below, above] = [CfgBinaryOp::Sub, CfgBinaryOp::Add].map(|op| {
        let input = emit(binary(op, input, one));
        emit(CfgValueKind::Unary {
            op: CfgUnaryOp::Sqrt,
            input,
        })
    });
    emit(binary(CfgBinaryOp::Mul, below, above))
}

/// Only a differential probe with two independent terminals holds common
/// mode fixed. A grounded probe moves its sole unknown by the full voltage.
/// Combine two live lanes with one rounding so an intermediate sum cannot
/// overflow and half-weights cannot underflow independently.
fn ddx_readback<B>(
    builder: &mut B,
    axis: CfgDdxAxis,
    mut lookup: impl FnMut(&mut B, AdSeed) -> Option<ValueId>,
    mut emit: impl FnMut(&mut B, CfgValueKind) -> ValueId,
) -> ValueId {
    let mut oriented = |seed, reversed: bool| {
        let derivative = lookup(builder, seed)?;
        Some(if reversed {
            emit(
                builder,
                CfgValueKind::Unary {
                    op: CfgUnaryOp::Neg,
                    input: derivative,
                },
            )
        } else {
            derivative
        })
    };
    let value = match axis {
        CfgDdxAxis::Potential {
            pos_node: Some(pos),
            neg_node: Some(neg),
        } if pos != neg => {
            let pos = oriented(AdSeed::NodePotential(pos), false);
            let neg = oriented(AdSeed::NodePotential(neg), true);
            match (pos, neg) {
                (Some(left), Some(right)) => {
                    let one = emit(builder, CfgValueKind::RealConstant(1.0));
                    let divisor = emit(builder, CfgValueKind::RealConstant(2.0));
                    Some(emit(
                        builder,
                        CfgValueKind::SumProductsDiv {
                            terms: vec![(left, one), (right, one)],
                            divisor,
                        },
                    ))
                }
                (a, b) => a.or(b).map(|right| {
                    let left = emit(builder, CfgValueKind::RealConstant(0.5));
                    emit(
                        builder,
                        CfgValueKind::Binary {
                            op: CfgBinaryOp::Mul,
                            left,
                            right,
                        },
                    )
                }),
            }
        }
        CfgDdxAxis::Potential {
            pos_node: Some(pos),
            ..
        } => oriented(AdSeed::NodePotential(pos), false),
        CfgDdxAxis::Potential {
            pos_node: None,
            neg_node: Some(neg),
        } => oriented(AdSeed::NodePotential(neg), true),
        CfgDdxAxis::Potential {
            pos_node: None,
            neg_node: None,
        } => None,
        CfgDdxAxis::BranchFlow { unknown, reversed } => {
            oriented(AdSeed::BranchUnknownFlow(unknown), reversed)
        }
    };
    value.unwrap_or_else(|| emit(builder, CfgValueKind::RealConstant(0.0)))
}

/// Use u^b / u for b < 1, so reducing the exponent cannot underflow
/// before the incoming tangent is applied. For b >= 1 use u^(b-1),
/// including at zero. The guarded base also keeps b=0 safe.
fn power_ratio(
    base: ValueId,
    right: ValueId,
    one: ValueId,
    mut emit: impl FnMut(CfgValueType, CfgValueKind) -> ValueId,
) -> (ValueId, ValueId) {
    let below = emit(
        CfgValueType::Boolean,
        CfgValueKind::Binary {
            op: CfgBinaryOp::Lt,
            left: right,
            right: one,
        },
    );
    let reduced = emit(
        CfgValueType::Real,
        CfgValueKind::Binary {
            op: CfgBinaryOp::Sub,
            left: right,
            right: one,
        },
    );
    let exponent = emit(
        CfgValueType::Real,
        CfgValueKind::Select {
            condition: below,
            then_value: right,
            else_value: reduced,
        },
    );
    let divisor = emit(
        CfgValueType::Real,
        CfgValueKind::Select {
            condition: below,
            then_value: base,
            else_value: one,
        },
    );
    (exponent, divisor)
}

fn base_power_factors(
    base: ValueId,
    right: ValueId,
    literal: Option<f64>,
    one: ValueId,
    mut emit: impl FnMut(CfgValueType, CfgValueKind) -> ValueId,
) -> (ValueId, ValueId, ValueId, ValueId) {
    let (exponent, divisor, literal) = match literal {
        Some(b) if crate::derivative_rules::power_uses_ratio(b) => (right, base, Some(b)),
        Some(b) => {
            let reduced = emit(CfgValueType::Real, CfgValueKind::RealConstant(b - 1.0));
            (reduced, one, Some(b - 1.0))
        }
        None => {
            let (power, divisor) = power_ratio(base, right, one, &mut emit);
            (power, divisor, None)
        }
    };
    let (first, second, extra) =
        crate::derivative_rules::power_factors(base, exponent, literal, |op| {
            let (ty, kind) = factor_op(op);
            emit(ty, kind)
        });
    (first, second, extra, divisor)
}

fn ddx_axis_seeds(axis: CfgDdxAxis) -> Vec<AdSeed> {
    match axis {
        CfgDdxAxis::Potential { pos_node, neg_node } => {
            let mut seeds = Vec::with_capacity(2);
            if let Some(node) = pos_node {
                seeds.push(AdSeed::NodePotential(node));
            }
            if let Some(node) = neg_node
                && !seeds.contains(&AdSeed::NodePotential(node))
            {
                seeds.push(AdSeed::NodePotential(node));
            }
            seeds
        }
        CfgDdxAxis::BranchFlow { unknown, .. } => {
            vec![AdSeed::BranchUnknownFlow(unknown)]
        }
    }
}

fn ddx_dependencies(
    function: &CfgFunction,
    control: &dyn PipelineControl,
) -> Result<Vec<bool>, PipelineCancelled> {
    let incoming = incoming_arguments(function);
    let mut reaches_ddx = vec![false; function.values.len()];
    loop {
        check_cancelled(control)?;
        let mut changed = false;
        for (index, value) in function.values.iter().enumerate() {
            if index.is_multiple_of(1024) {
                check_cancelled(control)?;
            }
            let reaches = match &value.kind {
                CfgValueKind::Ddx { .. } => true,
                CfgValueKind::BlockParameter => incoming.get(&value.id).is_some_and(|arguments| {
                    arguments
                        .iter()
                        .any(|argument| reaches_ddx[usize::from(*argument)])
                }),
                kind => kind
                    .operands()
                    .iter()
                    .any(|operand| reaches_ddx[usize::from(*operand)]),
            };
            let slot = &mut reaches_ddx[usize::from(value.id)];
            if reaches && !*slot {
                *slot = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(reaches_ddx)
}

/// Direct indexing is cheap for a small or dense set of directions. For
/// many independent readbacks a value-by-direction table initializes mostly
/// absent partials, once per nesting level. Allow room for hash keys and
/// bucket overhead by requiring at most an eighth of the entries to be live.
enum ScalarPartials {
    Dense(Vec<Option<ValueId>>),
    Sparse(HashMap<(ValueId, usize), ValueId>),
}

impl ScalarPartials {
    fn new(values: usize, lanes: usize, active: usize) -> Self {
        match values.checked_mul(lanes) {
            Some(size) if size < 4096 || active > size / 8 => Self::Dense(vec![None; size]),
            _ => Self::Sparse(HashMap::with_capacity(active)),
        }
    }
}

/// Sparse scalar forward mode used only to materialize `ddx` primals. The
/// ordinary packed pass follows it and differentiates these expressions again.
struct ScalarDdxBuilder<'a> {
    /// Original values precede the tangents added while resolving ddx.
    source_values: usize,
    choices: activity::Choices,
    source: &'a CfgFunction,
    seed_indices: HashMap<AdSeed, usize>,
    live: LaneLiveness,
    second_order: Vec<bool>,
    values: Vec<CfgValue>,
    blocks: Vec<CfgBlock>,
    derivatives: ScalarPartials,
    constants: HashMap<u64, ValueId>,
    one: ValueId,
    added_params: HashMap<BlockId, Vec<(usize, usize)>>,
    emitted: Vec<CfgInstruction>,
}

impl<'a> ScalarDdxBuilder<'a> {
    fn new(
        source: &'a CfgFunction,
        seeds: Vec<AdSeed>,
        live: LaneLiveness,
        partials: usize,
        second_order: Vec<bool>,
    ) -> Self {
        let mut values = source.values.clone();
        let mut constants: HashMap<u64, ValueId> = values
            .iter()
            .filter_map(|value| match value.kind {
                CfgValueKind::RealConstant(constant) => Some((constant.to_bits(), value.id)),
                _ => None,
            })
            .collect();
        let one = constants
            .get(&1.0_f64.to_bits())
            .copied()
            .unwrap_or_else(|| {
                let id = ValueId::from(values.len());
                values.push(CfgValue {
                    id,
                    value_type: CfgValueType::Real,
                    kind: CfgValueKind::RealConstant(1.0),
                });
                constants.insert(1.0_f64.to_bits(), id);
                id
            });
        let source_value_count = source.values.len();
        let lane_count = seeds.len();
        let seed_indices = seeds
            .iter()
            .enumerate()
            .map(|(index, seed)| (*seed, index))
            .collect();
        let mut builder = Self {
            choices: activity::Choices::default(),
            source,
            seed_indices,
            live,
            second_order,
            source_values: source.values.len(),
            values,
            blocks: source.blocks.clone(),
            derivatives: ScalarPartials::new(source_value_count, lane_count, partials),
            constants,
            one,
            added_params: HashMap::new(),
            emitted: Vec::new(),
        };
        for (value, lane) in seed_lanes(source, &seeds) {
            builder.set_derivative(value, lane, Some(one));
        }
        builder
    }

    fn derivative(&self, value: ValueId, lane: usize) -> Option<ValueId> {
        match &self.derivatives {
            ScalarPartials::Dense(table) => table[usize::from(value) * self.live.lane_count + lane],
            ScalarPartials::Sparse(table) => table.get(&(value, lane)).copied(),
        }
    }

    fn set_derivative(&mut self, value: ValueId, lane: usize, derivative: Option<ValueId>) {
        match &mut self.derivatives {
            ScalarPartials::Dense(table) => {
                table[usize::from(value) * self.live.lane_count + lane] = derivative
            }
            ScalarPartials::Sparse(table) => {
                if let Some(derivative) = derivative {
                    table.insert((value, lane), derivative);
                } else {
                    table.remove(&(value, lane));
                }
            }
        }
    }

    fn add_block_parameters(&mut self) {
        for block in &self.source.blocks {
            let mut added = Vec::new();
            for (position, param) in block.params.iter().enumerate() {
                for lane in self.live.lanes(*param) {
                    let derivative =
                        self.new_value(CfgValueType::Real, CfgValueKind::BlockParameter);
                    self.blocks[usize::from(block.id)].params.push(derivative);
                    self.set_derivative(*param, lane, Some(derivative));
                    added.push((position, lane));
                }
            }
            self.added_params.insert(block.id, added);
        }
    }

    fn rewrite_blocks(&mut self, control: &dyn PipelineControl) -> Result<(), PipelineCancelled> {
        for block in reverse_postorder(self.source) {
            check_cancelled(control)?;
            self.emitted = Vec::new();
            for (ordinal, instruction) in self.source.block(block).instructions.iter().enumerate() {
                if ordinal.is_multiple_of(1024) {
                    check_cancelled(control)?;
                }
                let result = instruction.result;
                let original = self.source.value(result).kind.clone();
                if self.second_order[usize::from(result)]
                    && let CfgValueKind::Ddx { value, axis } = original
                {
                    let resolved = self.resolve_ddx_kind(value, axis);
                    self.values[usize::from(result)].kind = resolved;
                    self.emitted.push(CfgInstruction { result });
                    continue;
                }
                self.emitted.push(CfgInstruction { result });
                for lane in self.live.lanes(result) {
                    let derivative = self.scalar_rule(result, &original, lane);
                    self.set_derivative(result, lane, derivative);
                }
            }
            let terminator = self.rewrite_terminator(block);
            self.blocks[usize::from(block)].instructions = std::mem::take(&mut self.emitted);
            self.blocks[usize::from(block)].terminator = terminator;
        }
        Ok(())
    }

    fn resolve_ddx_kind(&mut self, value: ValueId, axis: CfgDdxAxis) -> CfgValueKind {
        let derivative = ddx_readback(
            self,
            axis,
            |this, seed| {
                let lane = *this.seed_indices.get(&seed)?;
                let partial = this.derivative(value, lane)?;
                // Further AD differentiates this scalar readback. Select
                // zero only on a proven locally constant direction, before
                // an unrelated singular partial can enter a product rule.
                let flat = this.flat_path(value, lane);
                if matches!(flat, crate::derivative_rules::Flat::Never) {
                    return Some(partial);
                }
                let zero = this.constant(0.0);
                Some(activity::protect(partial, zero, flat, |ty, kind| {
                    this.push(ty, kind)
                }))
            },
            |this, kind| this.push(CfgValueType::Real, kind),
        );
        CfgValueKind::Binary {
            op: CfgBinaryOp::CheckedValue,
            left: value,
            right: derivative,
        }
    }

    fn rewrite_terminator(&mut self, block: BlockId) -> CfgTerminator {
        match self.source.block(block).terminator.clone() {
            CfgTerminator::Jump { target, mut args } => {
                args.extend(self.derivative_arguments(target, &args));
                CfgTerminator::Jump { target, args }
            }
            CfgTerminator::Branch {
                condition,
                then_target,
                mut then_args,
                else_target,
                mut else_args,
            } => {
                then_args.extend(self.derivative_arguments(then_target, &then_args));
                else_args.extend(self.derivative_arguments(else_target, &else_args));
                CfgTerminator::Branch {
                    condition,
                    then_target,
                    then_args,
                    else_target,
                    else_args,
                }
            }
            other => other,
        }
    }

    fn derivative_arguments(&mut self, target: BlockId, args: &[ValueId]) -> Vec<ValueId> {
        let added = self.added_params.get(&target).cloned().unwrap_or_default();
        added
            .into_iter()
            .map(|(position, lane)| {
                args.get(position)
                    .and_then(|argument| self.derivative(*argument, lane))
                    .unwrap_or_else(|| self.constant(0.0))
            })
            .collect()
    }

    fn flat_path(&mut self, input: ValueId, lane: usize) -> crate::derivative_rules::Flat<ValueId> {
        activity::Proof {
            choices: &mut self.choices,
            source: self.source,
            values: &mut self.values,
            blocks: &mut self.blocks,
            emitted: &mut self.emitted,
            lane,
        }
        .path(input, |value| self.live.contains(value, lane))
    }

    fn scalar_rule(
        &mut self,
        result: ValueId,
        kind: &CfgValueKind,
        lane: usize,
    ) -> Option<ValueId> {
        match kind {
            CfgValueKind::Unary { op, input } => {
                let derivative = self.derivative(*input, lane)?;
                if matches!(op, CfgUnaryOp::Exp | CfgUnaryOp::ExpM1)
                    && !matches!(self.values[usize::from(derivative)].kind,
                        CfgValueKind::RealConstant(x) | CfgValueKind::LaneSplat(x) if x.abs() == 1.0)
                {
                    let (scale, factor) = crate::derivative_rules::exp_factors(*input, |op| {
                        let (ty, kind) = factor_op(op);
                        self.push(ty, kind)
                    });
                    let scaled = self.push_binary(CfgBinaryOp::Mul, derivative, scale);
                    return Some(self.push_binary(CfgBinaryOp::Mul, scaled, factor));
                }
                let argument = if let Some(safe) = activity::regular_argument(*op) {
                    let flat = self.flat_path(*input, lane);
                    let safe = self.constant(safe);
                    // sqrt(1) is 1. Gate its existing result instead of
                    // computing a second root of a guarded argument.
                    let operand = if *op == CfgUnaryOp::Sqrt {
                        result
                    } else {
                        *input
                    };
                    activity::protect(operand, safe, flat, |ty, kind| self.push(ty, kind))
                } else {
                    *input
                };
                let (action, factor) = self.unary_factor(*op, argument, result);
                if *op == CfgUnaryOp::Log10 {
                    // Keep dx * log10(e) / x finite when either x*ln(10)
                    // or dx/x would overflow. Recover subnormal products.
                    let scale = self.constant(std::f64::consts::LOG10_E);
                    return Some(self.push(
                        CfgValueType::Real,
                        CfgValueKind::SumProductsDiv {
                            terms: vec![(derivative, scale)],
                            divisor: factor,
                        },
                    ));
                }
                // Carry the tangent into the first factor. Squaring first
                // can overflow hypot(1,x) or underflow sech(x).
                if *op == CfgUnaryOp::Tanh {
                    // This expression will be differentiated again. Split
                    // dx across the two factors so d(dx*sech) cannot
                    // overflow before the remaining sech rescales it.
                    let abs = self.push_unary(CfgUnaryOp::Abs, derivative);
                    let gain = self.push_binary(CfgBinaryOp::Max, abs, self.one);
                    let root = self.push_unary(CfgUnaryOp::Sqrt, gain);
                    let scale = self.push_unary(CfgUnaryOp::FreezeDerivative, root);
                    let reduced = self.push_binary(CfgBinaryOp::Div, derivative, scale);
                    let first = self.push_binary(CfgBinaryOp::Mul, reduced, factor);
                    let second = self.push_binary(CfgBinaryOp::Mul, scale, factor);
                    return Some(self.push_binary(CfgBinaryOp::Mul, first, second));
                }
                let term = self.push_binary(action, derivative, factor);
                if *op == CfgUnaryOp::Atan {
                    Some(self.push_binary(action, term, factor))
                } else {
                    Some(term)
                }
            }
            CfgValueKind::Binary { op, left, right } => self.binary_rule(*op, *left, *right, lane),
            CfgValueKind::SumProductsDiv { terms, divisor } => {
                let mut differentiated = Vec::new();
                for &(a, b) in terms {
                    if let Some(da) = self.derivative(a, lane) {
                        differentiated.push((da, b));
                    }
                    if let Some(db) = self.derivative(b, lane) {
                        differentiated.push((a, db));
                    }
                }
                if let Some(dd) = self.derivative(*divisor, lane) {
                    let negative = self.push_unary(CfgUnaryOp::Neg, result);
                    differentiated.push((negative, dd));
                }
                if differentiated.is_empty() {
                    None
                } else {
                    Some(self.push(
                        CfgValueType::Real,
                        CfgValueKind::SumProductsDiv {
                            terms: differentiated,
                            divisor: *divisor,
                        },
                    ))
                }
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => self.select_derivative(
                *condition,
                self.derivative(*then_value, lane),
                self.derivative(*else_value, lane),
            ),
            CfgValueKind::Ddt { operator, input } => self.ddt_rule(*operator, result, *input, lane),
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            } => self.ddt_rule(*operator, *primal, *input_derivative, lane),
            CfgValueKind::Idt {
                operator,
                input,
                ic,
            } => self.integral_rule(*operator, result, *input, *ic, None, lane),
            CfgValueKind::IdtMod {
                operator,
                input,
                ic,
                modulus,
                offset,
            } => self.integral_rule(
                *operator,
                result,
                *input,
                *ic,
                Some((*modulus, *offset, *modulus)),
                lane,
            ),
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap,
            } => self.integral_rule(
                *operator,
                *primal,
                *input_derivative,
                *ic_derivative,
                *wrap,
                lane,
            ),
            CfgValueKind::AbsDelay {
                operator,
                input,
                delay,
                max_delay,
            } => {
                let (input_derivative, delay_derivative) =
                    self.delayed_derivatives(*input, *delay, lane)?;
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::AbsDelayDerivative {
                        operator: *operator,
                        input: *input,
                        input_derivative,
                        delay: *delay,
                        delay_derivative,
                        max_delay: *max_delay,
                        order: 1,
                    },
                ))
            }
            CfgValueKind::AbsDelayDerivative {
                operator,
                input,
                input_derivative,
                delay,
                delay_derivative,
                max_delay,
                order,
            } => {
                let d_delay = self.derivative(*delay, lane);
                let fixed = *order == 1
                    && d_delay.is_none()
                    && matches!(self.values[usize::from(*delay_derivative)].kind,
                        CfgValueKind::RealConstant(v) if v == 0.0);
                let make = |this: &mut Self, p, q, order| {
                    this.push(
                        CfgValueType::Real,
                        CfgValueKind::AbsDelayDerivative {
                            operator: *operator,
                            input: *input,
                            delay: *delay,
                            max_delay: *max_delay,
                            input_derivative: p,
                            delay_derivative: q,
                            order,
                        },
                    )
                };
                if fixed {
                    let (p, q) =
                        self.delayed_derivatives(*input_derivative, *delay_derivative, lane)?;
                    return Some(make(self, p, q, 1));
                }
                let p = self.derivative(*input_derivative, lane);
                let q = self.derivative(*delay_derivative, lane);
                let p = self.or_zero(p);
                let q = self.or_zero(q);
                if *order == 2 {
                    let left = make(self, p, *delay_derivative, 2);
                    let right = make(self, *input_derivative, q, 2);
                    Some(self.push_binary(CfgBinaryOp::Add, left, right))
                } else {
                    let base = make(self, p, q, 1);
                    let dx = self.derivative(*input, lane);
                    let dx = self.or_zero(dx);
                    let dt = self.or_zero(d_delay);
                    let left = make(self, dx, *delay_derivative, 2);
                    let right = make(self, *input_derivative, dt, 2);
                    let mixed = self.push_binary(CfgBinaryOp::Add, left, right);
                    Some(self.push_binary(CfgBinaryOp::Add, base, mixed))
                }
            }
            CfgValueKind::Slew {
                operator,
                input,
                max_rise,
                max_fall,
            } => {
                let (max_fall, max_fall_negated) = self.slew_falling_rate(*max_rise, *max_fall);
                let input_derivative = self.derivative(*input, lane);
                let max_rise_derivative = self.derivative(*max_rise, lane);
                let max_fall_derivative = if max_fall_negated {
                    max_rise_derivative.map(|value| self.push_unary(CfgUnaryOp::Neg, value))
                } else {
                    self.derivative(max_fall, lane)
                };
                if input_derivative.is_none()
                    && max_rise_derivative.is_none()
                    && max_fall_derivative.is_none()
                {
                    return None;
                }
                let input_derivative = self.or_zero(input_derivative);
                let max_rise_derivative = self.or_zero(max_rise_derivative);
                let max_fall_derivative = self.or_zero(max_fall_derivative);
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::SlewDerivative {
                        operator: *operator,
                        input: *input,
                        input_derivative,
                        max_rise: *max_rise,
                        max_rise_derivative,
                        max_fall,
                        max_fall_derivative,
                    },
                ))
            }
            CfgValueKind::SlewDerivative {
                operator,
                input,
                input_derivative,
                max_rise,
                max_rise_derivative,
                max_fall,
                max_fall_derivative,
            } => {
                let next_input = self.derivative(*input_derivative, lane);
                let next_rise = self.derivative(*max_rise_derivative, lane);
                let next_fall = self.derivative(*max_fall_derivative, lane);
                if next_input.is_none() && next_rise.is_none() && next_fall.is_none() {
                    return None;
                }
                let input_derivative = self.or_zero(next_input);
                let max_rise_derivative = self.or_zero(next_rise);
                let max_fall_derivative = self.or_zero(next_fall);
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::SlewDerivative {
                        operator: *operator,
                        input: *input,
                        input_derivative,
                        max_rise: *max_rise,
                        max_rise_derivative,
                        max_fall: *max_fall,
                        max_fall_derivative,
                    },
                ))
            }
            // With its active segment and schedule fixed, the transition
            // action and the linear filters below have no local curvature.
            // Reapply the same gain to the next derivative of the input.
            CfgValueKind::Transition {
                operator,
                input,
                timing,
            }
            | CfgValueKind::TransitionDerivative {
                operator,
                input,
                timing,
                ..
            } => {
                let operand = match kind {
                    CfgValueKind::TransitionDerivative {
                        input_derivative, ..
                    } => *input_derivative,
                    _ => *input,
                };
                let input_derivative = self.derivative(operand, lane)?;
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::TransitionDerivative {
                        operator: *operator,
                        input: *input,
                        timing: *timing,
                        input_derivative,
                    },
                ))
            }
            CfgValueKind::Laplace {
                operator,
                input,
                transfer,
            } => {
                let input_derivative = self.derivative(*input, lane)?;
                let transfer = transfer.clone();
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::LaplaceDerivative {
                        operator: *operator,
                        input_derivative,
                        transfer,
                    },
                ))
            }
            CfgValueKind::LaplaceDerivative {
                operator,
                input_derivative,
                transfer,
            } => {
                let next = self.derivative(*input_derivative, lane)?;
                let transfer = transfer.clone();
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::LaplaceDerivative {
                        operator: *operator,
                        input_derivative: next,
                        transfer,
                    },
                ))
            }
            CfgValueKind::Zi {
                operator,
                input,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                direct_assignment,
            } => {
                let input_derivative = self.derivative(*input, lane)?;
                let (numerator, denominator) = (numerator.clone(), denominator.clone());
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::ZiDerivative {
                        operator: *operator,
                        input_derivative,
                        numerator,
                        denominator,
                        period: *period,
                        transition: *transition,
                        first_transition: *first_transition,
                        direct_assignment: *direct_assignment,
                    },
                ))
            }
            CfgValueKind::ZiDerivative {
                operator,
                input_derivative,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                direct_assignment,
            } => {
                let next = self.derivative(*input_derivative, lane)?;
                let (numerator, denominator) = (numerator.clone(), denominator.clone());
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::ZiDerivative {
                        operator: *operator,
                        input_derivative: next,
                        numerator,
                        denominator,
                        period: *period,
                        transition: *transition,
                        first_transition: *first_transition,
                        direct_assignment: *direct_assignment,
                    },
                ))
            }
            CfgValueKind::Limit { proposed, .. } => self.derivative(*proposed, lane),
            _ => None,
        }
    }

    fn scale_tangent(&mut self, primal: ValueId, input: ValueId, scalar: ValueId) -> ValueId {
        if let Some(scale) = scaled_product(&self.values, primal, input, scalar) {
            let (a, b, divisor, tail) = scale.factors(|op| {
                let (ty, kind) = factor_op(op);
                self.push(ty, kind)
            });
            let (b, divisor) = match self.values[usize::from(b)].kind {
                CfgValueKind::Unary {
                    op: op @ (CfgUnaryOp::Sinh | CfgUnaryOp::Cosh),
                    input,
                } => crate::derivative_rules::scaled_hyperbolic_pair(
                    input,
                    op == CfgUnaryOp::Cosh,
                    divisor,
                    |op| {
                        let (ty, kind) = factor_op(op);
                        self.push(ty, kind)
                    },
                ),
                CfgValueKind::Unary {
                    op: CfgUnaryOp::Exp,
                    input,
                } => crate::derivative_rules::scaled_exp_pair(input, divisor, |op| {
                    let (ty, kind) = factor_op(op);
                    self.push(ty, kind)
                }),
                _ => (b, divisor),
            };
            let product = self.push(
                CfgValueType::Real,
                CfgValueKind::SumProductsDiv {
                    terms: vec![(a, b)],
                    divisor,
                },
            );
            let Some(tail) = tail else {
                return product;
            };
            return self.push_binary(CfgBinaryOp::Mul, product, tail);
        }
        let Some((a, b, sign, doubled)) = scaled_pair(&self.values, input, scalar) else {
            return self.push_binary(CfgBinaryOp::Mul, input, scalar);
        };
        let sign = self.constant(sign);
        let divisor = self.constant(2.0);
        let half = self.push(
            CfgValueType::Real,
            CfgValueKind::SumProductsDiv {
                terms: vec![(a, self.one), (b, sign)],
                divisor,
            },
        );
        let scale = self.constant(doubled);
        self.push_binary(CfgBinaryOp::Mul, half, scale)
    }

    #[allow(clippy::too_many_lines)]
    fn binary_rule(
        &mut self,
        op: CfgBinaryOp,
        left: ValueId,
        right: ValueId,
        lane: usize,
    ) -> Option<ValueId> {
        let d_left = self.derivative(left, lane);
        let d_right = self.derivative(right, lane);
        if d_left.is_some()
            && d_right.is_some()
            && let Some(terms) =
                cancelling_terms(&self.values, op, left, right, |v| self.derivative(v, lane))
        {
            let terms = terms
                .into_iter()
                .map(|(v, k)| (v, self.constant(k)))
                .collect();
            return Some(self.push(
                CfgValueType::Real,
                CfgValueKind::SumProductsDiv {
                    terms,
                    divisor: self.one,
                },
            ));
        }
        match op {
            CfgBinaryOp::CheckedValue | CfgBinaryOp::DiscreteValue => d_right,
            CfgBinaryOp::Add => match (d_left, d_right) {
                (Some(a), Some(b)) => Some(self.push_binary(CfgBinaryOp::Add, a, b)),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
            CfgBinaryOp::Sub => match (d_left, d_right) {
                (Some(a), Some(b)) => Some(self.push_binary(CfgBinaryOp::Sub, a, b)),
                (Some(only), None) => Some(only),
                (None, Some(only)) => Some(self.push_unary(CfgUnaryOp::Neg, only)),
                (None, None) => None,
            },
            CfgBinaryOp::Mul => match (d_left, d_right) {
                (Some(a), Some(b)) => {
                    // Unlike two separate products, the shared primitive
                    // can recover a finite cancellation after overflow.
                    Some(self.push(
                        CfgValueType::Real,
                        CfgValueKind::SumProductsDiv {
                            terms: vec![(a, right), (b, left)],
                            divisor: self.one,
                        },
                    ))
                }
                (Some(a), None) => Some(self.scale_tangent(left, a, right)),
                (None, Some(b)) => Some(self.scale_tangent(right, b, left)),
                (None, None) => None,
            },
            CfgBinaryOp::Div => {
                let Some(d_right) = d_right else {
                    return d_left.map(|d_left| self.push_binary(CfgBinaryOp::Div, d_left, right));
                };
                let (scale, quotient, weight) = crate::derivative_rules::quotient_factors(
                    left,
                    right,
                    None,
                    if usize::from(left) >= self.source_values {
                        crate::derivative_rules::QuotientInput::Tangent
                    } else {
                        crate::derivative_rules::QuotientInput::Primal
                    },
                    |op| {
                        let (ty, kind) = factor_op(op);
                        self.push(ty, kind)
                    },
                );
                let d_right = self.push_binary(CfgBinaryOp::Mul, d_right, scale);
                let negative = self.push_unary(CfgUnaryOp::Neg, quotient);
                let mut terms = Vec::with_capacity(2);
                if let Some(d_left) = d_left {
                    terms.push((d_left, weight.unwrap_or(self.one)));
                }
                terms.push((negative, d_right));
                let divisor =
                    weight.map_or(right, |w| self.push_binary(CfgBinaryOp::Mul, right, w));
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::SumProductsDiv { terms, divisor },
                ))
            }
            CfgBinaryOp::Pow => {
                let from_base = d_left.map(|derivative| {
                    let base = self.power_rule_base_term_base(left, right);
                    // Express the half-power via a ratio. Its next derivative
                    // stays in range even when base^(-3/2) would not.
                    if matches!(
                        self.values[usize::from(right)].kind,
                        CfgValueKind::RealConstant(0.5)
                    ) {
                        let root = self.push_unary(CfgUnaryOp::Sqrt, base);
                        let two = self.constant(2.0);
                        let scaled = self.push_binary(CfgBinaryOp::Mul, two, root);
                        return self.push_binary(CfgBinaryOp::Div, derivative, scaled);
                    }
                    let literal = match self.values[usize::from(right)].kind {
                        CfgValueKind::RealConstant(b) => Some(b),
                        _ => None,
                    };
                    let (first, second, extra, divisor) =
                        base_power_factors(base, right, literal, self.one, |ty, kind| {
                            self.push(ty, kind)
                        });
                    let (derivative, power) =
                        crate::derivative_rules::balance_power(derivative, first, second, |op| {
                            let (ty, kind) = factor_op(op);
                            self.push(ty, kind)
                        });
                    let factor = self.push_binary(CfgBinaryOp::Mul, right, power);
                    let term = if divisor == self.one {
                        self.push_binary(CfgBinaryOp::Mul, derivative, factor)
                    } else {
                        self.push(
                            CfgValueType::Real,
                            CfgValueKind::SumProductsDiv {
                                terms: vec![(derivative, factor)],
                                divisor,
                            },
                        )
                    };
                    self.push_binary(CfgBinaryOp::Mul, term, extra)
                });
                // `a^b · ln(a)` is defined only for `a > 0`. At `a = 0` the
                // power is 0 and the logarithm −∞, and IEEE makes their
                // product NaN even when `db` is 0 — which it numerically is
                // wherever the exponent's dependence on the unknown is only
                // structural (a merge whose other arm carries it; BSIM-IMG's
                // `pow(vds / Vdsat, MEXP_t)` at `vds = 0` with `MEXP_t`
                // reaching the thermal node through a self-heating branch
                // that is off). Use ln(1) at nonpositive bases to keep
                // the inactive term zero.
                let from_exponent = d_right.map(|derivative| {
                    let zero = self.constant(0.0);
                    let positive =
                        self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Gt, left, zero);
                    let argument = self.push(
                        CfgValueType::Real,
                        CfgValueKind::Select {
                            condition: positive,
                            then_value: left,
                            else_value: self.one,
                        },
                    );
                    let half = self.constant(0.5);
                    let half = self.push_binary(CfgBinaryOp::Mul, right, half);
                    let power = self.push_binary(CfgBinaryOp::Pow, argument, half);
                    let masked = self.push_unary(CfgUnaryOp::Ln, argument);
                    let factor = self.push_binary(CfgBinaryOp::Mul, power, masked);
                    let (first, second) =
                        crate::derivative_rules::balance_power(derivative, power, factor, |op| {
                            let (ty, kind) = factor_op(op);
                            self.push(ty, kind)
                        });
                    self.push_binary(CfgBinaryOp::Mul, first, second)
                });
                match (from_base, from_exponent) {
                    (Some(a), Some(b)) => Some(self.push_binary(CfgBinaryOp::Add, a, b)),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
            CfgBinaryOp::ExpTail => d_left.map(|dx| {
                let factor = self.push_binary(op, left, right);
                self.push_binary(CfgBinaryOp::Mul, dx, factor)
            }),
            CfgBinaryOp::RemainderQuotient => None,
            CfgBinaryOp::Mod => {
                let Some(d_right) = d_right else {
                    return d_left;
                };
                let quotient = self.push_binary(CfgBinaryOp::RemainderQuotient, left, right);
                let scaled = self.push_binary(CfgBinaryOp::Mul, quotient, d_right);
                Some(match d_left {
                    Some(d_left) => self.push_binary(CfgBinaryOp::Sub, d_left, scaled),
                    None => self.push_unary(CfgUnaryOp::Neg, scaled),
                })
            }
            CfgBinaryOp::Min | CfgBinaryOp::Max => {
                // LRM 2.4 §4.3.1 takes the second tangent on equality.
                // Testing the selected value against the right operand
                // also keeps a number ahead of an inactive NaN.
                let selected = self.push_binary(op, left, right);
                let takes_right =
                    self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Eq, selected, right);
                self.select_derivative(takes_right, d_right, d_left)
            }
            CfgBinaryOp::Hypot => {
                if d_left.is_none() && d_right.is_none() {
                    return None;
                }
                let flat = self.flat_path(left, lane).both(self.flat_path(right, lane));
                let left = activity::protect(left, self.one, flat, |ty, kind| self.push(ty, kind));
                let (_, left, right) =
                    normalized_coordinates(left, right, Some(self.one), |kind| {
                        self.push(CfgValueType::Real, kind)
                    });
                let magnitude = self.push_binary(CfgBinaryOp::Hypot, left, right);
                let mut terms = Vec::with_capacity(2);
                if let Some(dl) = d_left {
                    terms.push((dl, left));
                }
                if let Some(dr) = d_right {
                    terms.push((dr, right));
                }
                Some(self.push(
                    CfgValueType::Real,
                    CfgValueKind::SumProductsDiv {
                        terms,
                        divisor: magnitude,
                    },
                ))
            }
            CfgBinaryOp::Atan2 => {
                if d_left.is_none() && d_right.is_none() {
                    return None;
                }
                let flat = self.flat_path(left, lane).both(self.flat_path(right, lane));
                let left = activity::protect(left, self.one, flat, |ty, kind| self.push(ty, kind));
                // Use the median scale for cross-product weights, and only
                // one maximum-scaled factor per square in the denominator.
                // This preserves even a tiny nonzero weight. One median-
                // scaled coordinate is <= 1, so the denominator stays finite.
                let raw = [left, right];
                let (scale, y, x) = normalized_coordinates(left, right, None, |kind| {
                    self.push(CfgValueType::Real, kind)
                });
                let (_, left, right) =
                    normalized_coordinates(left, right, Some(self.one), |kind| {
                        self.push(CfgValueType::Real, kind)
                    });
                let (left, right, denominator, scale) =
                    crate::derivative_rules::angle_factors(scale, raw, [left, right], y, x, |op| {
                        let (ty, kind) = factor_op(op);
                        self.push(ty, kind)
                    });
                let mut terms = Vec::with_capacity(2);
                if let Some(dy) = d_left {
                    terms.push((dy, right));
                }
                if let Some(dx) = d_right {
                    let negative = self.push_unary(CfgUnaryOp::Neg, left);
                    terms.push((dx, negative));
                }
                let normalized = self.push(
                    CfgValueType::Real,
                    CfgValueKind::SumProductsDiv {
                        terms,
                        divisor: denominator,
                    },
                );
                Some(self.push_binary(CfgBinaryOp::Div, normalized, scale))
            }
            CfgBinaryOp::Eq
            | CfgBinaryOp::Ne
            | CfgBinaryOp::Lt
            | CfgBinaryOp::Le
            | CfgBinaryOp::Gt
            | CfgBinaryOp::Ge
            | CfgBinaryOp::And
            | CfgBinaryOp::Or => None,
        }
    }

    fn select_derivative(
        &mut self,
        condition: ValueId,
        left: Option<ValueId>,
        right: Option<ValueId>,
    ) -> Option<ValueId> {
        if left.is_none() && right.is_none() {
            return None;
        }
        let then_value = self.or_zero(left);
        let else_value = self.or_zero(right);
        Some(self.push(
            CfgValueType::Real,
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            },
        ))
    }

    /// The slope of `limexp`: `exp(x)` below the threshold, and `exp` of the
    /// threshold above it, where `limexp` continues as a straight line. Written
    /// as `limexp(min(x, threshold))`, which is both pieces with no new
    /// operator, and whose own derivative is `exp(x)` below the threshold and
    /// zero above it.
    fn limexp_slope(&mut self, input: ValueId) -> ValueId {
        let threshold = self.constant(rspice_veriloga_runtime::LIMEXP_THRESHOLD);
        let knee = self.push_binary(CfgBinaryOp::Min, input, threshold);
        self.push_unary(CfgUnaryOp::LimExp, knee)
    }

    fn unary_factor(
        &mut self,
        op: CfgUnaryOp,
        input: ValueId,
        result: ValueId,
    ) -> (CfgBinaryOp, ValueId) {
        let factor = match op {
            CfgUnaryOp::FreezeDerivative => self.constant(0.0),
            CfgUnaryOp::Neg => self.constant(-1.0),
            CfgUnaryOp::Exp | CfgUnaryOp::ExpM1 => self.push_unary(CfgUnaryOp::Exp, input),
            CfgUnaryOp::Ln1p => {
                let shifted = self.push_binary(CfgBinaryOp::Add, input, self.one);
                return (CfgBinaryOp::Div, shifted);
            }
            CfgUnaryOp::LimExp => self.limexp_slope(input),
            CfgUnaryOp::LimitedExp => self.push_unary(CfgUnaryOp::LimitedExpDerivative, input),
            CfgUnaryOp::LimitedExpDerivative => {
                limited_exp_curvature(input, result, |ty, kind| self.push(ty, kind))
            }
            // Divide the tangent first. Both 1/x and x*ln(10)
            // can overflow despite the final ratio being finite.
            CfgUnaryOp::Ln | CfgUnaryOp::Log10 => return (CfgBinaryOp::Div, input),
            CfgUnaryOp::Sqrt => {
                let root = input;
                let two = self.constant(2.0);
                let denominator = self.push_binary(CfgBinaryOp::Mul, two, root);
                return (CfgBinaryOp::Div, denominator);
            }
            CfgUnaryOp::Abs => {
                let zero = self.constant(0.0);
                let positive = self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Gt, input, zero);
                let two = self.constant(2.0);
                let doubled = self.push_binary(CfgBinaryOp::Mul, two, positive);
                self.push_binary(CfgBinaryOp::Sub, doubled, self.one)
            }
            CfgUnaryOp::Sin => self.push_unary(CfgUnaryOp::Cos, input),
            CfgUnaryOp::Cos => {
                let sine = self.push_unary(CfgUnaryOp::Sin, input);
                let minus_one = self.constant(-1.0);
                self.push_binary(CfgBinaryOp::Mul, minus_one, sine)
            }
            CfgUnaryOp::Tan => {
                let cosine = self.push_unary(CfgUnaryOp::Cos, input);
                let squared = self.push_binary(CfgBinaryOp::Mul, cosine, cosine);
                self.push_binary(CfgBinaryOp::Div, self.one, squared)
            }
            CfgUnaryOp::Sinh => self.push_unary(CfgUnaryOp::Cosh, input),
            CfgUnaryOp::Cosh => self.push_unary(CfgUnaryOp::Sinh, input),
            CfgUnaryOp::Tanh => {
                let magnitude = self.push_unary(CfgUnaryOp::Abs, input);
                // sech(x) = exp(-|x|) * (1 + |tanh(x)|). Even after tanh
                // rounds to one, the exponential retains the slope.
                let negative = self.push_unary(CfgUnaryOp::Neg, magnitude);
                let decay = self.push_unary(CfgUnaryOp::Exp, negative);
                let value = self.push_unary(CfgUnaryOp::Tanh, input);
                let absolute = self.push_unary(CfgUnaryOp::Abs, value);
                let weight = self.push_binary(CfgBinaryOp::Add, self.one, absolute);
                let tail = self.push_binary(CfgBinaryOp::Mul, decay, weight);
                // A subsequent derivative of the product cancels at small x.
                // Preserve sinh(x) there, keeping cosh bounded if both
                // operands of the select execute.
                // Keep the live operand second at the inclusive cutoff.
                let x = self.push_binary(CfgBinaryOp::Min, self.one, magnitude);
                let cosh = self.push_unary(CfgUnaryOp::Cosh, x);
                let near = self.push_binary(CfgBinaryOp::Div, self.one, cosh);
                let small =
                    self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Le, magnitude, self.one);
                self.push(
                    CfgValueType::Real,
                    CfgValueKind::Select {
                        condition: small,
                        then_value: near,
                        else_value: tail,
                    },
                )
            }
            CfgUnaryOp::Asin | CfgUnaryOp::Acos => {
                let squared = self.push_binary(CfgBinaryOp::Mul, input, input);
                let difference = self.push_binary(CfgBinaryOp::Sub, self.one, squared);
                let root = self.push_unary(CfgUnaryOp::Sqrt, difference);
                let numerator = if matches!(op, CfgUnaryOp::Acos) {
                    self.constant(-1.0)
                } else {
                    self.one
                };
                self.push_binary(CfgBinaryOp::Div, numerator, root)
            }
            CfgUnaryOp::Atan => {
                let magnitude = self.push_binary(CfgBinaryOp::Hypot, input, self.one);
                return (CfgBinaryOp::Div, magnitude);
            }
            CfgUnaryOp::Asinh | CfgUnaryOp::Acosh => {
                let denominator = inverse_hyperbolic_denominator(op, input, self.one, |kind| {
                    self.push(CfgValueType::Real, kind)
                });
                return (CfgBinaryOp::Div, denominator);
            }
            CfgUnaryOp::Atanh => {
                let squared = self.push_binary(CfgBinaryOp::Mul, input, input);
                let denominator = self.push_binary(CfgBinaryOp::Sub, self.one, squared);
                self.push_binary(CfgBinaryOp::Div, self.one, denominator)
            }
            CfgUnaryOp::Not | CfgUnaryOp::Floor | CfgUnaryOp::Ceil => self.constant(0.0),
        };
        (CfgBinaryOp::Mul, factor)
    }

    fn ddt_rule(
        &mut self,
        operator: super::ExprId,
        primal: ValueId,
        input: ValueId,
        lane: usize,
    ) -> Option<ValueId> {
        let input_derivative = self.derivative(input, lane)?;
        Some(self.push(
            CfgValueType::Real,
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            },
        ))
    }

    fn constant(&mut self, value: f64) -> ValueId {
        if let Some(existing) = self.constants.get(&value.to_bits()) {
            return *existing;
        }
        let id = self.new_value(CfgValueType::Real, CfgValueKind::RealConstant(value));
        self.constants.insert(value.to_bits(), id);
        id
    }

    fn power_rule_base_term_base(&mut self, base: ValueId, exponent: ValueId) -> ValueId {
        if let CfgValueKind::RealConstant(value) = self.values[usize::from(exponent)].kind {
            if value >= 1.0 {
                return base;
            }
            let zero = self.constant(0.0);
            let is_zero = self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Eq, base, zero);
            let floor = self.constant(if value > 0.0 { f64::MIN_POSITIVE } else { 1.0 });
            let nudge = self.push_binary(CfgBinaryOp::Mul, is_zero, floor);
            return self.push_binary(CfgBinaryOp::Add, base, nudge);
        }
        let zero = self.constant(0.0);
        let floor = self.constant(f64::MIN_POSITIVE);
        power_derivative_base(base, exponent, zero, self.one, floor, |ty, kind| {
            self.push(ty, kind)
        })
    }

    fn new_value(&mut self, value_type: CfgValueType, kind: CfgValueKind) -> ValueId {
        let id = ValueId::from(self.values.len());
        self.values.push(CfgValue {
            id,
            value_type,
            kind,
        });
        id
    }

    fn push(&mut self, value_type: CfgValueType, kind: CfgValueKind) -> ValueId {
        if let CfgValueKind::RealConstant(value) = kind {
            return self.constant(value);
        }
        let id = self.new_value(value_type, kind);
        self.emitted.push(CfgInstruction { result: id });
        id
    }

    fn push_binary(&mut self, op: CfgBinaryOp, left: ValueId, right: ValueId) -> ValueId {
        self.push_typed(CfgValueType::Real, op, left, right)
    }

    fn push_typed(
        &mut self,
        value_type: CfgValueType,
        op: CfgBinaryOp,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.push(value_type, CfgValueKind::Binary { op, left, right })
    }

    fn push_unary(&mut self, op: CfgUnaryOp, input: ValueId) -> ValueId {
        self.push(CfgValueType::Real, CfgValueKind::Unary { op, input })
    }

    /// A derivative or an explicit zero.
    ///
    /// A [`CfgValueKind::AbsDelayDerivative`] or
    /// [`CfgValueKind::SlewDerivative`] names every operand it multiplies, so a
    /// missing lane has to become a value rather than an absence: the runtime
    /// multiplies whatever the node points at.
    fn or_zero(&mut self, derivative: Option<ValueId>) -> ValueId {
        match derivative {
            Some(value) => value,
            None => self.constant(0.0),
        }
    }

    /// Derivative action retaining the candidate of the original integral.
    fn integral_rule(
        &mut self,
        operator: super::ExprId,
        primal: ValueId,
        input: ValueId,
        ic: ValueId,
        wrap: Option<(ValueId, ValueId, ValueId)>,
        lane: usize,
    ) -> Option<ValueId> {
        let input = self.derivative(input, lane);
        let ic = self.derivative(ic, lane);
        let modulus = wrap.and_then(|(_, _, derivative)| self.derivative(derivative, lane));
        if input.is_none() && ic.is_none() && modulus.is_none() {
            return None;
        }
        let input_derivative = self.or_zero(input);
        let ic_derivative = self.or_zero(ic);
        let wrap = wrap.map(|(value, offset, _)| (value, offset, self.or_zero(modulus)));
        Some(self.push(
            CfgValueType::Real,
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap,
            },
        ))
    }

    fn delayed_derivatives(
        &mut self,
        input: ValueId,
        delay: ValueId,
        lane: usize,
    ) -> Option<(ValueId, ValueId)> {
        let input_derivative = self.derivative(input, lane);
        let delay_derivative = self.derivative(delay, lane);
        if input_derivative.is_none() && delay_derivative.is_none() {
            return None;
        }
        let input_derivative = self.or_zero(input_derivative);
        let delay_derivative = self.or_zero(delay_derivative);
        Some((input_derivative, delay_derivative))
    }

    /// The falling rate a `slew` node stands for, and whether it had to be
    /// built by negating the rising one.
    ///
    /// Verilog-AMS gives an omitted `max_fall` the rising rate's magnitude in
    /// the falling direction. Materialising it here rather than leaving the
    /// node's operand absent is what lets the derivative carry `-d(max_rise)`
    /// as an ordinary lane instead of a special case at every consumer.
    fn slew_falling_rate(
        &mut self,
        max_rise: ValueId,
        max_fall: Option<ValueId>,
    ) -> (ValueId, bool) {
        match max_fall {
            Some(max_fall) => (max_fall, false),
            None => (self.push_unary(CfgUnaryOp::Neg, max_rise), true),
        }
    }
}

/// Differentiate `function` with respect to `lanes`.
pub fn differentiate(
    function: &CfgFunction,
    lanes: &[AdSeed],
) -> Result<AdFunction, CfgValidationError> {
    differentiate_with_probe(function, lanes, None)
}

/// The JIT can reserve a private variable input for measuring dynamic
/// transfers independently of a much larger direct contribution. It affects
/// the physical seeds only, never the primal graph or a literal unit gain.
pub(crate) fn differentiate_with_probe(
    function: &CfgFunction,
    lanes: &[AdSeed],
    probe: Option<(u32, bool)>,
) -> Result<AdFunction, CfgValidationError> {
    match differentiate_with_control_for_optional_roots(
        function,
        lanes,
        None,
        probe,
        &NoPipelineControl,
    ) {
        Ok(function) => Ok(function),
        Err(DifferentiationError::Validation(error)) => Err(error),
        Err(DifferentiationError::Cancelled(error)) => {
            unreachable!("the no-op pipeline control cannot cancel: {error}")
        }
    }
}

/// Replace every `ddx` readback in `function` by the scalar arithmetic of its
/// derivative, so an evaluator of primal values alone can read it.
///
/// Value ids stay valid: a readback is rewritten in place and the derivative
/// arithmetic it reads is appended.
pub(crate) fn resolve_ddx_readbacks(
    function: &CfgFunction,
) -> Result<CfgFunction, CfgValidationError> {
    match resolve_ddx_primal_with_control(function, None, &NoPipelineControl) {
        Ok(function) => Ok(function.into_owned()),
        Err(DifferentiationError::Validation(error)) => Err(error),
        Err(DifferentiationError::Cancelled(error)) => {
            unreachable!("the no-op pipeline control cannot cancel: {error}")
        }
    }
}

pub(crate) enum DifferentiationError {
    Validation(CfgValidationError),
    Cancelled(PipelineCancelled),
}

#[cfg(feature = "rust-codegen")]
pub(crate) fn differentiate_with_control(
    function: &CfgFunction,
    lanes: &[AdSeed],
    control: &dyn PipelineControl,
) -> Result<AdFunction, DifferentiationError> {
    differentiate_with_control_for_optional_roots(function, lanes, None, None, control)
}

/// Differentiate a generated stamp while expanding second-order `ddx` work
/// only for values that can reach the residual or charge rows the backend will
/// extract. Other `ddx` readbacks (notably noise/reporting expressions) are
/// still resolved by the packed first-order pass, but do not inflate the stamp
/// with second derivatives no caller observes.
#[cfg(feature = "rust-codegen")]
pub(crate) fn differentiate_with_control_for_roots(
    function: &CfgFunction,
    lanes: &[AdSeed],
    roots: &[ValueId],
    control: &dyn PipelineControl,
) -> Result<AdFunction, DifferentiationError> {
    differentiate_with_control_for_optional_roots(function, lanes, Some(roots), None, control)
}

fn differentiate_with_control_for_optional_roots(
    function: &CfgFunction,
    lanes: &[AdSeed],
    roots: Option<&[ValueId]>,
    probe: Option<(u32, bool)>,
    control: &dyn PipelineControl,
) -> Result<AdFunction, DifferentiationError> {
    // Refuse a discrete-domain value up front rather than letting one fall
    // through `differentiable`'s catch-all, which would report `false` and
    // leave a silent zero where a derivative should be. The check is one pass
    // over the value table and runs before anything is allocated.
    //
    // The *kind* is asked as well as the type, and the two do not answer the
    // same question. Every four-state kind carries a four-state type, so the
    // type alone caught them; a real net's read (Verilog-AMS LRM 2.4 section
    // 3.7) carries `CfgValueType::Real`, which is exactly the type an analog
    // quantity has, and would sail through a type-only guard to be
    // differentiated as though a `wreal` were a node voltage.
    if let Some(value) = function
        .values
        .iter()
        .find(|value| value.value_type.is_digital() || value.kind.is_digital())
    {
        return Err(DifferentiationError::Validation(
            CfgValidationError::DigitalValueInDerivative(value.id),
        ));
    }
    let resolved = resolve_ddx_primal_with_control(function, roots, control)?;
    let live = lane_liveness_with_control(&resolved, lanes, control)
        .map_err(DifferentiationError::Cancelled)?;
    // The generated stamp requests only a subset of derivatives. Leave
    // the primal graph and its checked operations intact. An additional
    // backward walk is not worthwhile for small graphs.
    let needed = roots
        .filter(|_| resolved.values.len() >= 256)
        .map(|roots| derivative_ancestors(&resolved, roots));
    let mut builder = AdBuilder::new(&resolved, lanes, &live, needed.as_deref(), probe, control)
        .map_err(DifferentiationError::Cancelled)?;
    // Any solver seed instructions have to dominate the first trip
    // through a loop as well as every branch.
    let seed_instructions = std::mem::take(&mut builder.emitted);
    // The last AD pass is never differentiated again. With static
    // readbacks a zero numerator stays zero, including in the correction
    // term. Only a frequency-dependent readback can have a nonzero AC
    // component there. Leave ordinary model quotients on the short path.
    if resolved.values.iter().skip(function.values.len()).any(|v| {
        matches!(
            v.kind,
            CfgValueKind::IdtScale
                | CfgValueKind::DdtDerivative { .. }
                | CfgValueKind::IntegralDerivative { .. }
                | CfgValueKind::AbsDelayDerivative { .. }
                | CfgValueKind::LaplaceDerivative { .. }
                | CfgValueKind::SlewDerivative { .. }
                | CfgValueKind::TransitionDerivative { .. }
                | CfgValueKind::ZiDerivative { .. }
        )
    }) {
        builder.source_values = function.values.len();
    }
    // Only generated Rust stamps consume the roots-specific entry point.
    builder.lazy_select = roots.is_some();
    builder
        .add_block_parameters(control)
        .map_err(DifferentiationError::Cancelled)?;
    builder
        .rewrite_blocks(control)
        .map_err(DifferentiationError::Cancelled)?;

    if !seed_instructions.is_empty() {
        builder.blocks[usize::from(function.entry)]
            .instructions
            .splice(0..0, seed_instructions);
    }
    let differentiated = CfgFunction {
        entry: function.entry,
        blocks: builder.blocks,
        values: builder.values,
        shapes: builder.shapes,
    };
    check_cancelled(control).map_err(DifferentiationError::Cancelled)?;
    differentiated
        .validate()
        .map_err(DifferentiationError::Validation)?;
    let return_block = differentiated
        .blocks
        .iter()
        .find(|block| matches!(block.terminator, CfgTerminator::Return))
        .map_or(differentiated.entry, |block| block.id);

    Ok(AdFunction {
        function: differentiated,
        lanes: lanes.to_vec(),
        derivatives: builder.derivatives,
        extracted: HashMap::new(),
        return_block,
    })
}

fn check_cancelled(control: &dyn PipelineControl) -> Result<(), PipelineCancelled> {
    if control.is_cancelled() {
        Err(PipelineCancelled {
            phase: PipelinePhase::Differentiation,
        })
    } else {
        Ok(())
    }
}

struct AdBuilder<'a> {
    /// Original values precede the tangents added while resolving ddx.
    source_values: usize,
    /// One-use select operands are lazy in emitted Rust.
    lazy_select: bool,
    choices: activity::Choices,
    source: &'a CfgFunction,
    lanes: Vec<AdSeed>,
    /// The shape each source value's derivative must end up with, from
    /// liveness. `None` where the value reaches no unknown at all.
    target: Vec<Option<ShapeId>>,
    values: Vec<CfgValue>,
    blocks: Vec<CfgBlock>,
    derivatives: Vec<Option<ValueId>>,
    shapes: Vec<Vec<u32>>,
    interned: HashMap<Vec<u32>, ShapeId>,
    /// Uniform packed constants, shared per (value, shape).
    splats: HashMap<(u64, ShapeId), ValueId>,
    /// Scalar constants the rules reach for, shared so a corpus-scale model
    /// does not carry tens of thousands of copies of `-1.0` into the optimiser.
    constants: HashMap<u64, ValueId>,
    one: ValueId,
    /// The shared `d/dt` coefficient, created on first use so a purely
    /// resistive model carries no reference to it.
    /// The lane reserved for [`AdSeed::LimiterCorrection`], if the caller asked
    /// for one. Without it a `$limit` differentiates to its proposed value's
    /// row and the displacement is dropped, which is what a consumer that does
    /// not apply the correction should get.
    correction_lane: Option<u32>,
    /// Derivative parameters each block gained: the position of the primal
    /// parameter they follow, and the shape they merge into.
    added_params: HashMap<BlockId, Vec<(usize, ShapeId)>>,
    /// Instructions accumulated for the block being rewritten.
    emitted: Vec<CfgInstruction>,
}

impl<'a> AdBuilder<'a> {
    fn new(
        source: &'a CfgFunction,
        lanes: &[AdSeed],
        live: &LaneLiveness,
        needed: Option<&[bool]>,
        probe: Option<(u32, bool)>,
        control: &dyn PipelineControl,
    ) -> Result<Self, PipelineCancelled> {
        let mut values = source.values.clone();
        let one = ValueId::from(values.len());
        values.push(CfgValue {
            id: one,
            value_type: CfgValueType::Real,
            kind: CfgValueKind::RealConstant(1.0),
        });

        let mut builder = Self {
            choices: activity::Choices::default(),
            source,
            lanes: lanes.to_vec(),
            lazy_select: false,
            source_values: source.values.len(),
            target: vec![None; source.values.len()],
            derivatives: vec![None; values.len()],
            values,
            blocks: source.blocks.clone(),
            shapes: Vec::new(),
            interned: HashMap::new(),
            splats: HashMap::new(),
            constants: HashMap::from([(1.0f64.to_bits(), one)]),
            one,
            correction_lane: correction_lane(lanes)
                .map(|lane| u32::try_from(lane).expect("lane count fits a u32")),
            added_params: HashMap::new(),
            emitted: Vec::new(),
        };

        for index in 0..source.values.len() {
            if index.is_multiple_of(1024) {
                check_cancelled(control)?;
            }
            let value = ValueId::from(index);
            if live.is_empty(value) || needed.is_some_and(|mask| !mask[index]) {
                continue;
            }
            let lanes: Vec<u32> = live
                .lanes(value)
                .into_iter()
                .map(|lane| u32::try_from(lane).expect("lane count fits a u32"))
                .collect();
            builder.target[index] = Some(builder.intern(lanes));
        }

        // The seeds. A node potential's derivative is one in its own lane, and
        // liveness gives it exactly that lane, so the packed form is a one-wide
        // value holding 1.0.
        // ddx readbacks were resolved on the physical graph. Scale only
        // the independent solver seeds, sharing one value per lane shape.
        let scale = probe.map(|(slot, scaled)| {
            let flag = builder.new_value(CfgValueType::Real, CfgValueKind::EventState(slot));
            let unit = builder.push_binary(CfgBinaryOp::Sub, builder.one, flag);
            if scaled {
                let low = builder.new_value(CfgValueType::Real, CfgValueKind::EventState(slot + 1));
                builder.push_binary(CfgBinaryOp::Add, unit, low)
            } else {
                unit
            }
        });
        let mut scaled = HashMap::new();
        for (ordinal, (value, lane)) in seed_lanes(source, lanes).into_iter().enumerate() {
            if ordinal.is_multiple_of(1024) {
                check_cancelled(control)?;
            }
            let Some(shape) = builder.target[usize::from(value)] else {
                // This seed reaches no requested derivative.
                continue;
            };
            let mut seed = builder.splat(1.0, shape);
            if let Some(scale) = scale
                && matches!(
                    lanes[lane],
                    AdSeed::NodePotential(_) | AdSeed::BranchUnknownFlow(_)
                )
            {
                seed = *scaled
                    .entry(shape)
                    .or_insert_with(|| builder.scale(seed, scale));
            }
            builder.derivatives[usize::from(value)] = Some(seed);
        }

        Ok(builder)
    }

    // ---- shapes and constants ---------------------------------------------

    fn intern(&mut self, lanes: Vec<u32>) -> ShapeId {
        if let Some(existing) = self.interned.get(&lanes) {
            return *existing;
        }
        let id = ShapeId::from(self.shapes.len());
        self.interned.insert(lanes.clone(), id);
        self.shapes.push(lanes);
        id
    }

    fn shape_of(&self, value: ValueId) -> Option<ShapeId> {
        self.values[usize::from(value)].value_type.shape()
    }

    fn splat(&mut self, constant: f64, shape: ShapeId) -> ValueId {
        let key = (constant.to_bits(), shape);
        if let Some(existing) = self.splats.get(&key) {
            return *existing;
        }
        let value = self.new_value(
            CfgValueType::Lanes(shape),
            CfgValueKind::LaneSplat(constant),
        );
        self.splats.insert(key, value);
        value
    }

    fn ddt_lane_rule(
        &mut self,
        operator: super::ExprId,
        primal: ValueId,
        input: ValueId,
        target: ShapeId,
    ) -> Option<ValueId> {
        let derivative = self.derivatives[usize::from(input)]?;
        let input_derivative = self.widen(derivative, target);
        Some(self.push(
            CfgValueType::Lanes(target),
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            },
        ))
    }

    fn widen(&mut self, value: ValueId, target: ShapeId) -> ValueId {
        if self.shape_of(value) == Some(target) {
            return value;
        }
        self.push(
            CfgValueType::Lanes(target),
            CfgValueKind::LaneWiden { input: value },
        )
    }

    /// Elementwise `op` of two packed values, widening both to `target`.
    fn lane_binary(
        &mut self,
        op: CfgBinaryOp,
        left: ValueId,
        right: ValueId,
        target: ShapeId,
    ) -> ValueId {
        let left = self.widen(left, target);
        let right = self.widen(right, target);
        self.push(
            CfgValueType::Lanes(target),
            CfgValueKind::LaneBinary { op, left, right },
        )
    }

    /// Every lane of `input` combined with one scalar.
    fn lane_scalar(&mut self, op: CfgBinaryOp, input: ValueId, scalar: ValueId) -> ValueId {
        let shape = self
            .shape_of(input)
            .expect("a packed operand carries a shape");
        self.push(
            CfgValueType::Lanes(shape),
            CfgValueKind::LaneScalar { op, input, scalar },
        )
    }

    fn sum_products_div(
        &mut self,
        terms: Vec<(ValueId, ValueId)>,
        divisor: ValueId,
        target: ShapeId,
    ) -> Option<ValueId> {
        if terms.is_empty() {
            return None;
        }
        let terms = terms
            .into_iter()
            .map(|(input, scalar)| (self.widen(input, target), scalar))
            .collect();
        Some(self.push(
            CfgValueType::Lanes(target),
            CfgValueKind::LaneSumProductsDiv { terms, divisor },
        ))
    }

    fn scale(&mut self, input: ValueId, scalar: ValueId) -> ValueId {
        self.lane_scalar(CfgBinaryOp::Mul, input, scalar)
    }

    fn negate(&mut self, input: ValueId) -> ValueId {
        let minus_one = self.constant(-1.0);
        self.scale(input, minus_one)
    }

    // ---- the walk ----------------------------------------------------------

    /// Give every block one derivative parameter per merged value that carries
    /// lanes, so an edge knows how many arguments it owes before any terminator
    /// is rewritten.
    fn add_block_parameters(
        &mut self,
        control: &dyn PipelineControl,
    ) -> Result<(), PipelineCancelled> {
        for (ordinal, block) in self.source.blocks.clone().iter().enumerate() {
            if ordinal.is_multiple_of(64) {
                check_cancelled(control)?;
            }
            let mut added = Vec::new();
            for (position, param) in block.params.iter().enumerate() {
                let Some(shape) = self.target[usize::from(*param)] else {
                    continue;
                };
                let derivative =
                    self.new_value(CfgValueType::Lanes(shape), CfgValueKind::BlockParameter);
                self.blocks[usize::from(block.id)].params.push(derivative);
                self.derivatives[usize::from(*param)] = Some(derivative);
                added.push((position, shape));
            }
            self.added_params.insert(block.id, added);
        }
        Ok(())
    }

    fn rewrite_blocks(&mut self, control: &dyn PipelineControl) -> Result<(), PipelineCancelled> {
        // Reverse postorder, so every operand's derivative exists before a rule
        // names it. Values crossing a back edge do not need the ordering: they
        // arrive as block parameters, which were allocated up front.
        for block in reverse_postorder(self.source) {
            check_cancelled(control)?;
            self.emitted = Vec::with_capacity(self.source.block(block).instructions.len());
            for (ordinal, instruction) in self
                .source
                .block(block)
                .instructions
                .clone()
                .iter()
                .enumerate()
            {
                if ordinal.is_multiple_of(1024) {
                    check_cancelled(control)?;
                }
                let result = instruction.result;
                // Read-outs have to land before the instruction that reads them.
                if let CfgValueKind::Ddx { value, axis } = self.source.value(result).kind {
                    self.resolve_ddx(result, value, axis);
                }
                self.emitted.push(CfgInstruction { result });
                let derivative = self.rule(result);
                self.derivatives[usize::from(result)] = derivative;
            }
            let terminator = self.rewrite_terminator(block);
            self.blocks[usize::from(block)].instructions = std::mem::take(&mut self.emitted);
            self.blocks[usize::from(block)].terminator = terminator;
        }
        Ok(())
    }

    /// Turn a `ddx` into the lane it names.
    ///
    /// `ddx(f, V(p, n))` is `(∂f/∂p − ∂f/∂n)/2`: changing the differential
    /// voltage holds common mode fixed, so each endpoint moves by half the
    /// requested change. A branch-flow probe selects its solver-owned branch
    /// lane directly, with orientation applied.
    /// Reading it back rather than lowering it separately is what lets a model
    /// asking for its own transconductance get the entry the backend already
    /// produces instead of a second, separately maintained one.
    ///
    /// A lane the value does not carry is a structural zero and folds away here.
    fn resolve_ddx(&mut self, result: ValueId, value: ValueId, axis: CfgDdxAxis) {
        let derivative = ddx_readback(
            self,
            axis,
            |this, seed| this.extract_lane(value, seed),
            |this, kind| this.push(CfgValueType::Real, kind),
        );
        self.values[usize::from(result)].kind = CfgValueKind::Binary {
            op: CfgBinaryOp::CheckedValue,
            left: value,
            right: derivative,
        };
    }

    /// The scalar partial of `value` with respect to one solver unknown.
    fn extract_lane(&mut self, value: ValueId, seed: AdSeed) -> Option<ValueId> {
        let lane = self.lanes.iter().position(|candidate| *candidate == seed)?;
        let lane = u32::try_from(lane).ok()?;
        let array = self.derivatives[usize::from(value)]?;
        let shape = self.shape_of(array)?;
        if !self.shapes[usize::from(shape)].contains(&lane) {
            return None;
        }
        Some(self.push(
            CfgValueType::Real,
            CfgValueKind::LaneExtract { input: array, lane },
        ))
    }

    /// Append the derivative arguments this block owes each successor.
    fn rewrite_terminator(&mut self, block: BlockId) -> CfgTerminator {
        match self.source.block(block).terminator.clone() {
            CfgTerminator::Jump { target, mut args } => {
                let derivative_args = self.derivative_arguments(target, &args);
                args.extend(derivative_args);
                CfgTerminator::Jump { target, args }
            }
            CfgTerminator::Branch {
                condition,
                then_target,
                mut then_args,
                else_target,
                mut else_args,
            } => {
                let then_derivatives = self.derivative_arguments(then_target, &then_args);
                let else_derivatives = self.derivative_arguments(else_target, &else_args);
                then_args.extend(then_derivatives);
                else_args.extend(else_derivatives);
                CfgTerminator::Branch {
                    condition,
                    then_target,
                    then_args,
                    else_target,
                    else_args,
                }
            }
            other => other,
        }
    }

    /// The derivative of each argument, in the order the target added its
    /// derivative parameters.
    ///
    /// A predecessor whose incoming value carries fewer lanes than the merge
    /// widens; one that carries none passes a zero. That is what makes "this arm
    /// cannot depend on that unknown" a correct statement rather than a missing
    /// edge.
    fn derivative_arguments(&mut self, target: BlockId, args: &[ValueId]) -> Vec<ValueId> {
        let Some(added) = self.added_params.get(&target).cloned() else {
            return Vec::new();
        };
        let mut arguments: Vec<ValueId> = Vec::with_capacity(added.len());
        for (position, shape) in added {
            let incoming = args
                .get(position)
                .and_then(|argument| self.derivatives[usize::from(*argument)]);
            arguments.push(match incoming {
                Some(derivative) => self.widen(derivative, shape),
                None => self.splat(0.0, shape),
            });
        }
        arguments
    }

    // ---- the rules ---------------------------------------------------------

    fn flat_path(&mut self, input: ValueId) -> crate::derivative_rules::Flat<ValueId> {
        let flat = activity::Proof {
            choices: &mut self.choices,
            source: self.source,
            values: &mut self.values,
            blocks: &mut self.blocks,
            emitted: &mut self.emitted,
            lane: 0,
        }
        .path(input, |value| self.target[usize::from(value)].is_some());
        self.derivatives.resize(self.values.len(), None);
        flat
    }

    /// The packed derivative of `result`, laid out over the shape liveness
    /// proved it needs.
    fn rule(&mut self, result: ValueId) -> Option<ValueId> {
        let target = self.target[usize::from(result)]?;
        let kind = self.source.value(result).kind.clone();
        let natural = self.natural_rule(result, &kind, target);
        // A shape wider than the rule produced means an operand the derivative
        // does not flow through carried lanes anyway — `$limit`'s proposed
        // value, `%`'s divisor. Those lanes are genuinely zero here.
        let natural = natural.unwrap_or_else(|| self.splat(0.0, target));
        Some(self.widen(natural, target))
    }

    fn natural_rule(
        &mut self,
        result: ValueId,
        kind: &CfgValueKind,
        target: ShapeId,
    ) -> Option<ValueId> {
        match kind {
            CfgValueKind::Unary { op, input } => {
                let derivative = self.derivatives[usize::from(*input)]?;
                if matches!(op, CfgUnaryOp::Exp | CfgUnaryOp::ExpM1)
                    && !matches!(self.values[usize::from(derivative)].kind,
                        CfgValueKind::RealConstant(x) | CfgValueKind::LaneSplat(x) if x.abs() == 1.0)
                {
                    let primal = if *op == CfgUnaryOp::Exp {
                        result
                    } else {
                        self.push_unary(CfgUnaryOp::Exp, *input)
                    };
                    let threshold = self.constant(-709.0);
                    let tiny =
                        self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Lt, *input, threshold);
                    let decay = self.constant(1.216780750623423e-308);
                    let scale = self.push(
                        CfgValueType::Real,
                        CfgValueKind::Select {
                            condition: tiny,
                            then_value: decay,
                            else_value: self.one,
                        },
                    );
                    let factor = self.push_binary(CfgBinaryOp::ExpTail, *input, primal);
                    let scaled = self.scale(derivative, scale);
                    return Some(self.scale(scaled, factor));
                }
                let argument = if let Some(safe) = activity::regular_argument(*op) {
                    let flat = self.flat_path(*input);
                    let safe = self.constant(safe);
                    // sqrt(1) is 1. Gate its existing result instead of
                    // computing a second root of a guarded argument.
                    let operand = if *op == CfgUnaryOp::Sqrt {
                        result
                    } else {
                        *input
                    };
                    activity::protect(operand, safe, flat, |ty, kind| self.push(ty, kind))
                } else {
                    *input
                };
                let (action, factor) = self.unary_factor(*op, argument, result);
                if *op == CfgUnaryOp::Log10 {
                    // Keep dx * log10(e) / x finite when either x*ln(10)
                    // or dx/x would overflow. Recover subnormal products.
                    let scale = self.constant(std::f64::consts::LOG10_E);
                    return self.sum_products_div(vec![(derivative, scale)], factor, target);
                }
                // Carry the tangent into the first factor. Squaring first
                // can overflow hypot(1,x) or underflow sech(x).
                let term = self.lane_scalar(action, derivative, factor);
                if matches!(op, CfgUnaryOp::Atan | CfgUnaryOp::Tanh) {
                    Some(self.lane_scalar(action, term, factor))
                } else {
                    Some(term)
                }
            }
            CfgValueKind::Binary { op, left, right } => {
                self.binary_rule(result, *op, *left, *right, target)
            }
            CfgValueKind::SumProductsDiv { terms, divisor } => {
                let mut differentiated = Vec::new();
                for &(a, b) in terms {
                    if let Some(da) = self.derivatives[usize::from(a)] {
                        differentiated.push((da, b));
                    }
                    if let Some(db) = self.derivatives[usize::from(b)] {
                        differentiated.push((db, a));
                    }
                }
                if let Some(dd) = self.derivatives[usize::from(*divisor)] {
                    let negative = self.push_unary(CfgUnaryOp::Neg, result);
                    differentiated.push((dd, negative));
                }
                self.sum_products_div(differentiated, *divisor, target)
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => self.select_derivative(
                *condition,
                self.derivatives[usize::from(*then_value)],
                self.derivatives[usize::from(*else_value)],
                target,
            ),
            // Share the primal site so synthetic and accepted history produce
            // the same local derivative as the current candidate.
            CfgValueKind::Ddt { operator, input } => {
                self.ddt_lane_rule(*operator, result, *input, target)
            }
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            } => self.ddt_lane_rule(*operator, *primal, *input_derivative, target),
            CfgValueKind::Idt {
                operator,
                input,
                ic,
            } => self.integral_lane_rule(*operator, result, *input, *ic, None, target),
            CfgValueKind::IdtMod {
                operator,
                input,
                ic,
                modulus,
                offset,
            } => self.integral_lane_rule(
                *operator,
                result,
                *input,
                *ic,
                Some((*modulus, *offset, *modulus)),
                target,
            ),
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap,
            } => self.integral_lane_rule(
                *operator,
                *primal,
                *input_derivative,
                *ic_derivative,
                *wrap,
                target,
            ),
            CfgValueKind::AbsDelay {
                operator,
                input,
                delay,
                max_delay,
            } => {
                let (input_derivative, delay_derivative) =
                    self.delayed_lane_derivatives(*input, *delay, target)?;
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::AbsDelayDerivative {
                        operator: *operator,
                        input: *input,
                        input_derivative,
                        delay: *delay,
                        delay_derivative,
                        max_delay: *max_delay,
                        order: 1,
                    },
                ))
            }
            CfgValueKind::AbsDelayDerivative {
                operator,
                input,
                input_derivative,
                delay,
                delay_derivative,
                max_delay,
                order,
            } => {
                let d_delay = self.derivatives[usize::from(*delay)];
                let fixed = *order == 1
                    && d_delay.is_none()
                    && matches!(self.values[usize::from(*delay_derivative)].kind,
                        CfgValueKind::RealConstant(v) | CfgValueKind::LaneSplat(v) if v == 0.0);
                let make = |this: &mut Self, p, q, order| {
                    this.push(
                        CfgValueType::Lanes(target),
                        CfgValueKind::AbsDelayDerivative {
                            operator: *operator,
                            input: *input,
                            delay: *delay,
                            max_delay: *max_delay,
                            input_derivative: p,
                            delay_derivative: q,
                            order,
                        },
                    )
                };
                if fixed {
                    let (p, q) = self.delayed_lane_derivatives(
                        *input_derivative,
                        *delay_derivative,
                        target,
                    )?;
                    return Some(make(self, p, q, 1));
                }
                let p = self.derivatives[usize::from(*input_derivative)];
                let q = self.derivatives[usize::from(*delay_derivative)];
                let p = self.or_zero_lanes(p, target);
                let q = self.or_zero_lanes(q, target);
                let broadcast = |this: &mut Self, value| {
                    if this.shape_of(value).is_some() {
                        this.widen(value, target)
                    } else {
                        let one = this.splat(1.0, target);
                        this.scale(one, value)
                    }
                };
                let old_p = broadcast(self, *input_derivative);
                let old_q = broadcast(self, *delay_derivative);
                if *order == 2 {
                    let left = make(self, p, old_q, 2);
                    let right = make(self, old_p, q, 2);
                    Some(self.lane_binary(CfgBinaryOp::Add, left, right, target))
                } else {
                    let base = make(self, p, q, 1);
                    let dx = self.derivatives[usize::from(*input)];
                    let dx = self.or_zero_lanes(dx, target);
                    let dt = self.or_zero_lanes(d_delay, target);
                    let left = make(self, dx, old_q, 2);
                    let right = make(self, old_p, dt, 2);
                    let mixed = self.lane_binary(CfgBinaryOp::Add, left, right, target);
                    Some(self.lane_binary(CfgBinaryOp::Add, base, mixed, target))
                }
            }
            CfgValueKind::Slew {
                operator,
                input,
                max_rise,
                max_fall,
            } => {
                let (max_fall, negated) = self.slew_falling_rate(*max_rise, *max_fall);
                let input_derivative = self.derivatives[usize::from(*input)];
                let max_rise_derivative = self.derivatives[usize::from(*max_rise)];
                let max_fall_derivative = if negated {
                    max_rise_derivative.map(|value| self.negate_lanes(value, target))
                } else {
                    self.derivatives[usize::from(max_fall)]
                };
                if input_derivative.is_none()
                    && max_rise_derivative.is_none()
                    && max_fall_derivative.is_none()
                {
                    return None;
                }
                let input_derivative = self.or_zero_lanes(input_derivative, target);
                let max_rise_derivative = self.or_zero_lanes(max_rise_derivative, target);
                let max_fall_derivative = self.or_zero_lanes(max_fall_derivative, target);
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::SlewDerivative {
                        operator: *operator,
                        input: *input,
                        input_derivative,
                        max_rise: *max_rise,
                        max_rise_derivative,
                        max_fall,
                        max_fall_derivative,
                    },
                ))
            }
            CfgValueKind::SlewDerivative {
                operator,
                input,
                input_derivative,
                max_rise,
                max_rise_derivative,
                max_fall,
                max_fall_derivative,
            } => {
                let next_input = self.derivatives[usize::from(*input_derivative)];
                let next_rise = self.derivatives[usize::from(*max_rise_derivative)];
                let next_fall = self.derivatives[usize::from(*max_fall_derivative)];
                if next_input.is_none() && next_rise.is_none() && next_fall.is_none() {
                    return None;
                }
                let input_derivative = self.or_zero_lanes(next_input, target);
                let max_rise_derivative = self.or_zero_lanes(next_rise, target);
                let max_fall_derivative = self.or_zero_lanes(next_fall, target);
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::SlewDerivative {
                        operator: *operator,
                        input: *input,
                        input_derivative,
                        max_rise: *max_rise,
                        max_rise_derivative,
                        max_fall: *max_fall,
                        max_fall_derivative,
                    },
                ))
            }
            CfgValueKind::Transition {
                operator,
                input,
                timing,
            }
            | CfgValueKind::TransitionDerivative {
                operator,
                input,
                timing,
                ..
            } => {
                let operand = match kind {
                    CfgValueKind::TransitionDerivative {
                        input_derivative, ..
                    } => *input_derivative,
                    _ => *input,
                };
                let input_derivative = self.derivatives[usize::from(operand)]?;
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::TransitionDerivative {
                        operator: *operator,
                        input: *input,
                        timing: *timing,
                        input_derivative,
                    },
                ))
            }
            CfgValueKind::Laplace {
                operator,
                input,
                transfer,
            } => {
                let input_derivative = self.derivatives[usize::from(*input)]?;
                let transfer = transfer.clone();
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::LaplaceDerivative {
                        operator: *operator,
                        input_derivative,
                        transfer,
                    },
                ))
            }
            CfgValueKind::LaplaceDerivative {
                operator,
                input_derivative,
                transfer,
            } => {
                let next = self.derivatives[usize::from(*input_derivative)]?;
                let transfer = transfer.clone();
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::LaplaceDerivative {
                        operator: *operator,
                        input_derivative: next,
                        transfer,
                    },
                ))
            }
            CfgValueKind::Zi {
                operator,
                input,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                direct_assignment,
            } => {
                let input_derivative = self.derivatives[usize::from(*input)]?;
                let (numerator, denominator) = (numerator.clone(), denominator.clone());
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::ZiDerivative {
                        operator: *operator,
                        input_derivative,
                        numerator,
                        denominator,
                        period: *period,
                        transition: *transition,
                        first_transition: *first_transition,
                        direct_assignment: *direct_assignment,
                    },
                ))
            }
            CfgValueKind::ZiDerivative {
                operator,
                input_derivative,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                direct_assignment,
            } => {
                let next = self.derivatives[usize::from(*input_derivative)]?;
                let (numerator, denominator) = (numerator.clone(), denominator.clone());
                Some(self.push(
                    CfgValueType::Lanes(target),
                    CfgValueKind::ZiDerivative {
                        operator: *operator,
                        input_derivative: next,
                        numerator,
                        denominator,
                        period: *period,
                        transition: *transition,
                        first_transition: *first_transition,
                        direct_assignment: *direct_assignment,
                    },
                ))
            }
            // The classic SPICE convention pinned by the compiler contract: what
            // `$limit` returned takes the *proposed* value's slope. `dL/dv := 1`
            // rather than the limiter body's own derivative.
            //
            // Chaining through the body reads better and is wrong for a solver.
            // A saturating limiter has slope zero wherever its clamp is active,
            // so the device would linearise as disconnected exactly on the
            // iterations that needed help, and the equations Newton sees would
            // change with the iterate. Limiting is damping applied to a step,
            // not a change to the equations being solved.
            //
            // The price of that pretence is here: the returned value really is
            // `proposed + (candidate - proposed)`, and the second term is a
            // displacement the residual has to be corrected by. It goes into its
            // own lane rather than into the matrix, because it is not a partial
            // with respect to any unknown — the stamp subtracts it once, at the
            // linearisation point, and only while limiting is enabled.
            CfgValueKind::Limit {
                proposed,
                candidate,
                ..
            } => {
                let base = self.derivatives[usize::from(*proposed)];
                let Some(lane) = self.correction_lane else {
                    return base;
                };
                let displacement = self.push_binary(CfgBinaryOp::Sub, *candidate, *proposed);
                let shape = self.intern(vec![lane]);
                // One-lane packed value holding the displacement. `1.0 *` is
                // exact and this is the only way to lift a scalar into a lane
                // without a kind that exists for one construct.
                let unit = self.splat(1.0, shape);
                let injected = self.scale(unit, displacement);
                Some(match base {
                    // Nested limiters accumulate: an outer displacement adds to
                    // whatever an inner one already put in the lane, which is
                    // what makes the correction the total offset rather than the
                    // last one applied.
                    Some(base) => self.lane_binary(CfgBinaryOp::Add, base, injected, target),
                    None => injected,
                })
            }
            _ => None,
        }
    }

    fn scale_tangent(
        &mut self,
        primal: ValueId,
        input: ValueId,
        scalar: ValueId,
        target: ShapeId,
    ) -> Option<ValueId> {
        if let Some(scale) = scaled_product(&self.values, primal, input, scalar) {
            let (a, b, divisor, tail) = scale.factors(|op| {
                let (ty, kind) = factor_op(op);
                self.push(ty, kind)
            });
            let product = self.sum_products_div(vec![(a, b)], divisor, target)?;
            let Some(tail) = tail else {
                return Some(product);
            };
            return Some(self.scale(product, tail));
        }
        let Some((a, b, sign, doubled)) = scaled_pair(&self.values, input, scalar) else {
            return Some(self.scale(input, scalar));
        };
        let sign = self.constant(sign);
        let divisor = self.constant(2.0);
        let half = self.sum_products_div(vec![(a, self.one), (b, sign)], divisor, target)?;
        let scale = self.constant(doubled);
        Some(self.scale(half, scale))
    }

    #[allow(clippy::too_many_lines)]
    fn binary_rule(
        &mut self,
        result: ValueId,
        op: CfgBinaryOp,
        left: ValueId,
        right: ValueId,
        target: ShapeId,
    ) -> Option<ValueId> {
        let d_left = self.derivatives[usize::from(left)];
        let d_right = self.derivatives[usize::from(right)];
        if d_left.is_some()
            && d_right.is_some()
            && let Some(terms) = cancelling_terms(&self.values, op, left, right, |v| {
                self.derivatives[usize::from(v)]
            })
        {
            let terms = terms
                .into_iter()
                .map(|(v, k)| (v, self.constant(k)))
                .collect();
            return self.sum_products_div(terms, self.one, target);
        }
        match op {
            CfgBinaryOp::CheckedValue | CfgBinaryOp::DiscreteValue => d_right,
            CfgBinaryOp::Add => match (d_left, d_right) {
                (Some(d_left), Some(d_right)) => {
                    Some(self.lane_binary(CfgBinaryOp::Add, d_left, d_right, target))
                }
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
            CfgBinaryOp::Sub => match (d_left, d_right) {
                (Some(d_left), Some(d_right)) => {
                    Some(self.lane_binary(CfgBinaryOp::Sub, d_left, d_right, target))
                }
                (Some(d_left), None) => Some(d_left),
                (None, Some(d_right)) => Some(self.negate(d_right)),
                (None, None) => None,
            },
            CfgBinaryOp::Mul => match (d_left, d_right) {
                (Some(d_left), Some(d_right)) => {
                    // Disjoint directions cannot cancel. Keep their narrow
                    // scales and only widen on the addition as before.
                    let a = self.shape_of(d_left).expect("packed left tangent");
                    let b = self.shape_of(d_right).expect("packed right tangent");
                    let overlap = a == b
                        || self.shapes[usize::from(a)]
                            .iter()
                            .any(|lane| self.shapes[usize::from(b)].binary_search(lane).is_ok());
                    if overlap {
                        return self.sum_products_div(
                            vec![(d_left, right), (d_right, left)],
                            self.one,
                            target,
                        );
                    }
                    let first = self.scale(d_left, right);
                    let second = self.scale(d_right, left);
                    Some(self.lane_binary(CfgBinaryOp::Add, first, second, target))
                }
                (Some(d_left), None) => self.scale_tangent(left, d_left, right, target),
                (None, Some(d_right)) => self.scale_tangent(right, d_right, left, target),
                (None, None) => None,
            },
            CfgBinaryOp::Div => {
                let Some(d_right) = d_right else {
                    return d_left.map(|d_left| self.lane_scalar(CfgBinaryOp::Div, d_left, right));
                };
                let (scale, quotient, weight) = crate::derivative_rules::quotient_factors(
                    left,
                    right,
                    self.lazy_select.then_some(result),
                    if usize::from(left) >= self.source_values {
                        crate::derivative_rules::QuotientInput::Tangent
                    } else {
                        crate::derivative_rules::QuotientInput::Primal
                    },
                    |op| {
                        let (ty, kind) = factor_op(op);
                        self.push(ty, kind)
                    },
                );
                let d_right = self.scale(d_right, scale);
                let negative = self.push_unary(CfgUnaryOp::Neg, quotient);
                let mut terms = Vec::with_capacity(2);
                if let Some(d_left) = d_left {
                    terms.push((d_left, weight.unwrap_or(self.one)));
                }
                terms.push((d_right, negative));
                let divisor =
                    weight.map_or(right, |w| self.push_binary(CfgBinaryOp::Mul, right, w));
                self.sum_products_div(terms, divisor, target)
            }
            // d(a^b) = b*a^(b-1)*da + a^b*ln(a)*db. Written as two terms so a
            // constant exponent — which is almost all of them — costs one power
            // and no logarithm.
            CfgBinaryOp::Pow => {
                let from_base = d_left.and_then(|d_left| {
                    let base = self.power_rule_base_term_base(left, right);
                    if matches!(
                        self.values[usize::from(right)].kind,
                        CfgValueKind::RealConstant(0.5)
                    ) {
                        let root = self.push_unary(CfgUnaryOp::Sqrt, base);
                        let two = self.constant(2.0);
                        let scaled = self.push_binary(CfgBinaryOp::Mul, two, root);
                        return Some(self.lane_scalar(CfgBinaryOp::Div, d_left, scaled));
                    }
                    let literal = match self.values[usize::from(right)].kind {
                        CfgValueKind::RealConstant(b) => Some(b),
                        _ => None,
                    };
                    let (first, second, extra, divisor) =
                        base_power_factors(base, right, literal, self.one, |ty, kind| {
                            self.push(ty, kind)
                        });
                    let d_left = self.scale(d_left, first);
                    let factor = self.push_binary(CfgBinaryOp::Mul, right, second);
                    let term = if divisor == self.one {
                        self.scale(d_left, factor)
                    } else {
                        self.sum_products_div(vec![(d_left, factor)], divisor, target)?
                    };
                    Some(self.scale(term, extra))
                });
                // Guarded like the scalar rule above: `a^b · ln(a)` exists
                // only for `a > 0`, and at `a = 0` the unguarded product is
                // `0 · −∞ = NaN` even for a lane whose `db` is 0.
                let from_exponent = d_right.map(|d_right| {
                    let zero = self.constant(0.0);
                    let positive =
                        self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Gt, left, zero);
                    let argument = self.push(
                        CfgValueType::Real,
                        CfgValueKind::Select {
                            condition: positive,
                            then_value: left,
                            else_value: self.one,
                        },
                    );
                    let half = self.constant(0.5);
                    let half = self.push_binary(CfgBinaryOp::Mul, right, half);
                    let power = self.push_binary(CfgBinaryOp::Pow, argument, half);
                    let masked = self.push_unary(CfgUnaryOp::Ln, argument);
                    let scaled = self.push_binary(CfgBinaryOp::Mul, power, masked);
                    let first = self.scale(d_right, power);
                    self.scale(first, scaled)
                });
                match (from_base, from_exponent) {
                    (Some(from_base), Some(from_exponent)) => {
                        Some(self.lane_binary(CfgBinaryOp::Add, from_base, from_exponent, target))
                    }
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
            CfgBinaryOp::ExpTail => d_left.map(|dx| {
                let factor = self.push_binary(op, left, right);
                self.scale(dx, factor)
            }),
            CfgBinaryOp::RemainderQuotient => None,
            CfgBinaryOp::Mod => {
                let Some(d_right) = d_right else {
                    return d_left;
                };
                let quotient = self.push_binary(CfgBinaryOp::RemainderQuotient, left, right);
                let scaled = self.scale(d_right, quotient);
                Some(match d_left {
                    Some(d_left) => self.lane_binary(CfgBinaryOp::Sub, d_left, scaled, target),
                    None => self.negate(scaled),
                })
            }
            CfgBinaryOp::Min | CfgBinaryOp::Max => {
                let selected = self.push_binary(op, left, right);
                let takes_right =
                    self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Eq, selected, right);
                self.select_derivative(takes_right, d_right, d_left, target)
            }
            CfgBinaryOp::Hypot => {
                if d_left.is_none() && d_right.is_none() {
                    return None;
                }
                let flat = self.flat_path(left).both(self.flat_path(right));
                let left = activity::protect(left, self.one, flat, |ty, kind| self.push(ty, kind));
                let (_, left, right) =
                    normalized_coordinates(left, right, Some(self.one), |kind| {
                        self.push(CfgValueType::Real, kind)
                    });
                let magnitude = self.push_binary(CfgBinaryOp::Hypot, left, right);
                let mut terms = Vec::with_capacity(2);
                if let Some(dl) = d_left {
                    terms.push((dl, left));
                }
                if let Some(dr) = d_right {
                    terms.push((dr, right));
                }
                self.sum_products_div(terms, magnitude, target)
            }
            CfgBinaryOp::Atan2 => {
                if d_left.is_none() && d_right.is_none() {
                    return None;
                }
                let flat = self.flat_path(left).both(self.flat_path(right));
                let left = activity::protect(left, self.one, flat, |ty, kind| self.push(ty, kind));
                // Use the median scale for cross-product weights, and only
                // one maximum-scaled factor per square in the denominator.
                // This preserves even a tiny nonzero weight. One median-
                // scaled coordinate is <= 1, so the denominator stays finite.
                let raw = [left, right];
                let (scale, y, x) = normalized_coordinates(left, right, None, |kind| {
                    self.push(CfgValueType::Real, kind)
                });
                let (_, left, right) =
                    normalized_coordinates(left, right, Some(self.one), |kind| {
                        self.push(CfgValueType::Real, kind)
                    });
                let (left, right, denominator, scale) =
                    crate::derivative_rules::angle_factors(scale, raw, [left, right], y, x, |op| {
                        let (ty, kind) = factor_op(op);
                        self.push(ty, kind)
                    });
                let mut terms = Vec::with_capacity(2);
                if let Some(dy) = d_left {
                    terms.push((dy, right));
                }
                if let Some(dx) = d_right {
                    let negative = self.push_unary(CfgUnaryOp::Neg, left);
                    terms.push((dx, negative));
                }
                let normalized = self.sum_products_div(terms, denominator, target)?;
                Some(self.lane_scalar(CfgBinaryOp::Div, normalized, scale))
            }
            CfgBinaryOp::Eq
            | CfgBinaryOp::Ne
            | CfgBinaryOp::Lt
            | CfgBinaryOp::Le
            | CfgBinaryOp::Gt
            | CfgBinaryOp::Ge
            | CfgBinaryOp::And
            | CfgBinaryOp::Or => None,
        }
    }

    fn select_derivative(
        &mut self,
        condition: ValueId,
        left: Option<ValueId>,
        right: Option<ValueId>,
        target: ShapeId,
    ) -> Option<ValueId> {
        if left.is_none() && right.is_none() {
            return None;
        }
        let then_value = self.or_zero_lanes(left, target);
        let then_value = self.widen(then_value, target);
        let else_value = self.or_zero_lanes(right, target);
        let else_value = self.widen(else_value, target);
        Some(self.push(
            CfgValueType::Lanes(target),
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            },
        ))
    }

    /// The slope of `limexp`: `exp(x)` below the threshold, and `exp` of the
    /// threshold above it, where `limexp` continues as a straight line. Written
    /// as `limexp(min(x, threshold))`, which is both pieces with no new
    /// operator, and whose own derivative is `exp(x)` below the threshold and
    /// zero above it.
    fn limexp_slope(&mut self, input: ValueId) -> ValueId {
        let threshold = self.constant(rspice_veriloga_runtime::LIMEXP_THRESHOLD);
        let knee = self.push_binary(CfgBinaryOp::Min, input, threshold);
        self.push_unary(CfgUnaryOp::LimExp, knee)
    }

    /// Returns the multiplier or divisor to apply to each input derivative.
    fn unary_factor(
        &mut self,
        op: CfgUnaryOp,
        input: ValueId,
        result: ValueId,
    ) -> (CfgBinaryOp, ValueId) {
        let factor = match op {
            CfgUnaryOp::FreezeDerivative => self.constant(0.0),
            CfgUnaryOp::Neg => self.constant(-1.0),
            CfgUnaryOp::Exp | CfgUnaryOp::ExpM1 => self.push_unary(CfgUnaryOp::Exp, input),
            CfgUnaryOp::Ln1p => {
                let shifted = self.push_binary(CfgBinaryOp::Add, input, self.one);
                return (CfgBinaryOp::Div, shifted);
            }
            CfgUnaryOp::LimExp => self.limexp_slope(input),
            CfgUnaryOp::LimitedExp => self.push_unary(CfgUnaryOp::LimitedExpDerivative, input),
            CfgUnaryOp::LimitedExpDerivative => {
                limited_exp_curvature(input, result, |ty, kind| self.push(ty, kind))
            }
            // Divide the tangent first. Both 1/x and x*ln(10)
            // can overflow despite the final ratio being finite.
            CfgUnaryOp::Ln | CfgUnaryOp::Log10 => return (CfgBinaryOp::Div, input),
            CfgUnaryOp::Sqrt => {
                let root = input;
                let two = self.constant(2.0);
                let denominator = self.push_binary(CfgBinaryOp::Mul, two, root);
                return (CfgBinaryOp::Div, denominator);
            }
            // sign(x), written so the derivative is +1 or -1 rather than a
            // branch: 2*(x > 0) - 1 (LRM 2.4 §4.3.1).
            CfgUnaryOp::Abs => {
                let zero = self.constant(0.0);
                let positive = self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Gt, input, zero);
                let two = self.constant(2.0);
                let doubled = self.push_binary(CfgBinaryOp::Mul, two, positive);
                let one = self.one;
                self.push_binary(CfgBinaryOp::Sub, doubled, one)
            }
            CfgUnaryOp::Sin => self.push_unary(CfgUnaryOp::Cos, input),
            CfgUnaryOp::Cos => {
                let sine = self.push_unary(CfgUnaryOp::Sin, input);
                let minus_one = self.constant(-1.0);
                self.push_binary(CfgBinaryOp::Mul, minus_one, sine)
            }
            CfgUnaryOp::Tan => {
                let cosine = self.push_unary(CfgUnaryOp::Cos, input);
                let squared = self.push_binary(CfgBinaryOp::Mul, cosine, cosine);
                let one = self.one;
                self.push_binary(CfgBinaryOp::Div, one, squared)
            }
            CfgUnaryOp::Sinh => self.push_unary(CfgUnaryOp::Cosh, input),
            CfgUnaryOp::Cosh => self.push_unary(CfgUnaryOp::Sinh, input),
            CfgUnaryOp::Tanh => {
                let magnitude = self.push_unary(CfgUnaryOp::Abs, input);
                // sech(x) = exp(-|x|) * (1 + |tanh(x)|). Even after tanh
                // rounds to one, the exponential retains the slope.
                let negative = self.push_unary(CfgUnaryOp::Neg, magnitude);
                let decay = self.push_unary(CfgUnaryOp::Exp, negative);
                let value = self.push_unary(CfgUnaryOp::Tanh, input);
                let absolute = self.push_unary(CfgUnaryOp::Abs, value);
                let weight = self.push_binary(CfgBinaryOp::Add, self.one, absolute);
                self.push_binary(CfgBinaryOp::Mul, decay, weight)
            }
            // `1 / sqrt(1 - x²)`, shared with `acos` up to the sign.
            CfgUnaryOp::Asin | CfgUnaryOp::Acos => {
                let squared = self.push_binary(CfgBinaryOp::Mul, input, input);
                let one = self.one;
                let difference = self.push_binary(CfgBinaryOp::Sub, one, squared);
                let root = self.push_unary(CfgUnaryOp::Sqrt, difference);
                let numerator = if matches!(op, CfgUnaryOp::Acos) {
                    self.constant(-1.0)
                } else {
                    one
                };
                self.push_binary(CfgBinaryOp::Div, numerator, root)
            }
            CfgUnaryOp::Atan => {
                let magnitude = self.push_binary(CfgBinaryOp::Hypot, input, self.one);
                return (CfgBinaryOp::Div, magnitude);
            }
            CfgUnaryOp::Asinh | CfgUnaryOp::Acosh => {
                let denominator = inverse_hyperbolic_denominator(op, input, self.one, |kind| {
                    self.push(CfgValueType::Real, kind)
                });
                return (CfgBinaryOp::Div, denominator);
            }
            CfgUnaryOp::Atanh => {
                let squared = self.push_binary(CfgBinaryOp::Mul, input, input);
                let one = self.one;
                let denominator = self.push_binary(CfgBinaryOp::Sub, one, squared);
                self.push_binary(CfgBinaryOp::Div, one, denominator)
            }
            // Piecewise constant, so zero away from the steps. `differentiable`
            // keeps these out, and this arm exists so adding a unary op cannot
            // silently take the wrong branch.
            CfgUnaryOp::Not | CfgUnaryOp::Floor | CfgUnaryOp::Ceil => self.constant(0.0),
        };
        (CfgBinaryOp::Mul, factor)
    }

    // ---- stateful-operator operands ----------------------------------------

    /// A packed derivative laid out in `target`, or a zero of that shape.
    ///
    /// The runtime multiplies every operand an `absdelay` or `slew` derivative
    /// names, so a lane the operand cannot reach has to be a value rather than
    /// an absence.
    fn or_zero_lanes(&mut self, derivative: Option<ValueId>, target: ShapeId) -> ValueId {
        match derivative {
            Some(value) => self.widen(value, target),
            None => self.splat(0.0, target),
        }
    }

    fn negate_lanes(&mut self, value: ValueId, target: ShapeId) -> ValueId {
        let widened = self.widen(value, target);
        let zero = self.splat(0.0, target);
        self.push(
            CfgValueType::Lanes(target),
            CfgValueKind::LaneBinary {
                op: CfgBinaryOp::Sub,
                left: zero,
                right: widened,
            },
        )
    }

    /// Packed derivative action retaining the original integral candidate.
    fn integral_lane_rule(
        &mut self,
        operator: super::ExprId,
        primal: ValueId,
        input: ValueId,
        ic: ValueId,
        wrap: Option<(ValueId, ValueId, ValueId)>,
        target: ShapeId,
    ) -> Option<ValueId> {
        let input = self.derivatives[usize::from(input)];
        let ic = self.derivatives[usize::from(ic)];
        let modulus = wrap.and_then(|(_, _, derivative)| self.derivatives[usize::from(derivative)]);
        if input.is_none() && ic.is_none() && modulus.is_none() {
            return None;
        }
        let input_derivative = self.or_zero_lanes(input, target);
        let ic_derivative = self.or_zero_lanes(ic, target);
        let wrap =
            wrap.map(|(value, offset, _)| (value, offset, self.or_zero_lanes(modulus, target)));
        Some(self.push(
            CfgValueType::Lanes(target),
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap,
            },
        ))
    }

    fn delayed_lane_derivatives(
        &mut self,
        input: ValueId,
        delay: ValueId,
        target: ShapeId,
    ) -> Option<(ValueId, ValueId)> {
        let input_derivative = self.derivatives[usize::from(input)];
        let delay_derivative = self.derivatives[usize::from(delay)];
        if input_derivative.is_none() && delay_derivative.is_none() {
            return None;
        }
        let input_derivative = self.or_zero_lanes(input_derivative, target);
        let delay_derivative = self.or_zero_lanes(delay_derivative, target);
        Some((input_derivative, delay_derivative))
    }

    /// The falling rate a `slew` node stands for, and whether it was built by
    /// negating the rising one.
    fn slew_falling_rate(
        &mut self,
        max_rise: ValueId,
        max_fall: Option<ValueId>,
    ) -> (ValueId, bool) {
        match max_fall {
            Some(max_fall) => (max_fall, false),
            None => (self.push_unary(CfgUnaryOp::Neg, max_rise), true),
        }
    }

    // ---- value construction ------------------------------------------------

    fn constant(&mut self, value: f64) -> ValueId {
        if let Some(existing) = self.constants.get(&value.to_bits()) {
            return *existing;
        }
        let id = self.new_value(CfgValueType::Real, CfgValueKind::RealConstant(value));
        self.constants.insert(value.to_bits(), id);
        id
    }

    fn power_rule_base_term_base(&mut self, base: ValueId, exponent: ValueId) -> ValueId {
        if let CfgValueKind::RealConstant(value) = self.values[usize::from(exponent)].kind {
            if value >= 1.0 {
                return base;
            }
            let zero = self.constant(0.0);
            let is_zero = self.push_typed(CfgValueType::Boolean, CfgBinaryOp::Eq, base, zero);
            let floor = self.constant(if value > 0.0 { f64::MIN_POSITIVE } else { 1.0 });
            let nudge = self.push_binary(CfgBinaryOp::Mul, is_zero, floor);
            return self.push_binary(CfgBinaryOp::Add, base, nudge);
        }
        let zero = self.constant(0.0);
        let floor = self.constant(f64::MIN_POSITIVE);
        power_derivative_base(base, exponent, zero, self.one, floor, |ty, kind| {
            self.push(ty, kind)
        })
    }

    fn new_value(&mut self, value_type: CfgValueType, kind: CfgValueKind) -> ValueId {
        let id = ValueId::from(self.values.len());
        self.values.push(CfgValue {
            id,
            value_type,
            kind,
        });
        self.derivatives.push(None);
        id
    }

    fn push(&mut self, value_type: CfgValueType, kind: CfgValueKind) -> ValueId {
        if let CfgValueKind::RealConstant(value) = kind {
            return self.constant(value);
        }
        let id = self.new_value(value_type, kind);
        self.emitted.push(CfgInstruction { result: id });
        id
    }

    fn push_binary(&mut self, op: CfgBinaryOp, left: ValueId, right: ValueId) -> ValueId {
        self.push_typed(CfgValueType::Real, op, left, right)
    }

    fn push_typed(
        &mut self,
        value_type: CfgValueType,
        op: CfgBinaryOp,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.push(value_type, CfgValueKind::Binary { op, left, right })
    }

    fn push_unary(&mut self, op: CfgUnaryOp, input: ValueId) -> ValueId {
        self.push(CfgValueType::Real, CfgValueKind::Unary { op, input })
    }
}

/// Blocks in reverse postorder, which is an order in which every definition
/// precedes the uses that are not carried by a block parameter.
pub(super) fn reverse_postorder(function: &CfgFunction) -> Vec<BlockId> {
    let mut visited = vec![false; function.blocks.len()];
    let mut postorder = Vec::with_capacity(function.blocks.len());
    let mut stack = vec![(function.entry, 0usize)];
    visited[usize::from(function.entry)] = true;
    while let Some((block, index)) = stack.pop() {
        let successors = function.block(block).successors();
        if index < successors.len() {
            stack.push((block, index + 1));
            let successor = successors[index];
            if !visited[usize::from(successor)] {
                visited[usize::from(successor)] = true;
                stack.push((successor, 0));
            }
        } else {
            postorder.push(block);
        }
    }
    postorder.reverse();
    // An unreachable block still has to keep its instructions, and it has no
    // derivative to compute because nothing reachable reads what it defines.
    postorder.extend(
        function
            .blocks
            .iter()
            .map(|block| block.id)
            .filter(|block| !visited[usize::from(*block)]),
    );
    postorder
}

#[cfg(test)]
mod tests {
    use super::{LaneLiveness, LaneLivenessStorage};
    use crate::canonical_ir::ValueId;

    #[cfg(feature = "rust-codegen")]
    #[test]
    fn stamp_demand_keeps_report_readbacks_without_differentiating_report_only_math() {
        use crate::canonical_ir::{AdSeed, CfgEvalInputs, CfgModel, evaluate_cfg};
        let report = (1..=80)
            .map(|i| format!("tanh(V(q)*{i}.0)"))
            .collect::<Vec<_>>()
            .join("+");
        let source = format!(
            r#"
            module dut(p,q); inout p,q; electrical p,q;
            (* units="A" *) real result;
            analog begin
                result = {report};
                I(p) <+ 2.0*V(p);
                $bound_step(1.0+ddx(exp(V(q)),V(q)));
            end
            endmodule"#
        );
        let ir = crate::VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap();
        let cfg = CfgModel::from_hir(&ir.hir, &ir.mir).unwrap();
        let lanes = [
            AdSeed::NodePotential(0.into()),
            AdSeed::NodePotential(1.into()),
        ];
        let full = super::differentiate(&cfg.function, &lanes).unwrap();
        let Ok(mut sliced) = super::differentiate_with_control_for_roots(
            &cfg.function,
            &lanes,
            &cfg.residuals,
            &super::NoPipelineControl,
        ) else {
            panic!("stamp differentiation failed")
        };
        assert!(sliced.function.values.len() < full.function.values.len());
        let row = sliced.derivative_row(cfg.residuals[0]);
        assert!(row[1].is_none());
        let input = CfgEvalInputs {
            node_potentials: vec![1.0_f64, 0.25],
            multiplicity: 1.,
            ..Default::default()
        };
        let values = evaluate_cfg(&sliced.function, &input).unwrap();
        assert_eq!(values.value(row[0].unwrap()), Some(2.));
        let bound = values.value(cfg.timestep_bound.unwrap()).unwrap();
        assert!((bound - (1. + 0.25_f64.exp())).abs() < 1e-13);
    }

    #[test]
    fn nested_readbacks_use_sparse_directions_and_preserve_primal_checks() {
        use crate::canonical_ir::{
            AdSeed, CfgEvalError, CfgEvalInputs, CfgModel, CfgValueKind, evaluate_cfg,
        };

        // One independent readback per terminal. Cross a bitset word boundary
        // and exercise two scalar expansions followed by packed differentiation.
        let n = 65usize;
        let names = (0..n)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let terms = (0..n)
            .map(|i| format!("ddx(ddx(V(p{i})*V(p{i})*V(p{i}),V(p{i})),V(p{i}))"))
            .collect::<Vec<_>>()
            .join("+");
        let source = format!(
            "module dut({names}); inout {names}; electrical {names}; analog I(p0)<+{terms}; endmodule"
        );
        let ir = crate::VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap();
        let cfg = CfgModel::from_hir(&ir.hir, &ir.mir).unwrap();
        let lanes: Vec<_> = (0..n).map(|i| AdSeed::NodePotential(i.into())).collect();
        let control = &super::NoPipelineControl;
        let function = &cfg.function;
        let reaches = super::ddx_dependencies(function, control).unwrap();
        let selected: Vec<_> = function
            .values
            .iter()
            .map(|v| {
                matches!(
                    v.kind,
                    CfgValueKind::Ddx { value, .. } if !reaches[usize::from(value)]
                )
            })
            .collect();
        let mut active = super::lane_liveness_with_control(function, &lanes, control).unwrap();
        let requested =
            super::ddx_direction_liveness(function, &lanes, &selected, control).unwrap();
        let count = active.intersect(&requested);
        assert!(
            count <= 4 * n,
            "{count} active directions for {n} independent cubics"
        );
        assert!(matches!(
            super::ScalarPartials::new(function.values.len(), n, count),
            super::ScalarPartials::Sparse(_)
        ));

        let mut ad = super::differentiate(function, &lanes).unwrap();
        let row = ad.derivative_row(cfg.residuals[0]);
        let mut inputs = CfgEvalInputs {
            node_potentials: vec![0.25; n],
            multiplicity: 1.,
            ..Default::default()
        };
        let values = evaluate_cfg(&ad.function, &inputs).unwrap();
        assert_eq!(values.value(cfg.residuals[0]), Some(1.5 * n as f64));
        for v in row {
            assert_eq!(values.value(v.unwrap()), Some(6.));
        }

        // The second derivative is still finite, but its checked primal is not.
        inputs.node_potentials[n - 1] = 1e150;
        assert!(matches!(
            evaluate_cfg(&ad.function, &inputs),
            Err(CfgEvalError::InvalidDerivative { .. })
        ));
    }

    #[test]
    fn compact_lane_liveness_crosses_word_boundaries() {
        let first = ValueId::from(0);
        let second = ValueId::from(1);
        let third = ValueId::from(2);
        let mut live = LaneLiveness::new(3, 130);

        for lane in [0, 63, 64, 65, 127, 129] {
            assert!(live.insert(first, lane));
            assert!(!live.insert(first, lane));
        }
        for lane in [1, 64, 128] {
            live.insert(second, lane);
        }
        assert!(live.union_from(third, first));
        assert!(live.union_from(third, second));
        assert!(!live.union_from(third, first));

        assert_eq!(live.lanes(first), [0, 63, 64, 65, 127, 129]);
        assert_eq!(live.lanes(third), [0, 1, 63, 64, 65, 127, 128, 129]);
    }

    #[test]
    fn pathological_dense_matrix_uses_sparse_storage() {
        let mut live = LaneLiveness::new(100, 10_000_000);
        assert!(matches!(live.storage, LaneLivenessStorage::Sparse(_)));
        let first = ValueId::from(0);
        let second = ValueId::from(1);
        assert!(live.insert(first, 9_999_999));
        assert!(live.union_from(second, first));
        assert_eq!(live.lanes(second), [9_999_999]);
        let mut requested = LaneLiveness::new(100, 10_000_000);
        requested.insert(second, 9_999_999);
        assert_eq!(live.intersect(&requested), 1);
        assert!(live.is_empty(first));
        assert_eq!(live.lanes(second), [9_999_999]);
    }
}
