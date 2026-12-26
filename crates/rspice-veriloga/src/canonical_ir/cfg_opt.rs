//! Simplification passes over a [`CfgFunction`].
//!
//! Constant folding, algebraic identities, constant-exponent powers, common
//! subexpression elimination, and dead code. Individually unremarkable; the
//! reason they are here rather than left to the Rust compiler is source size.
//! Every value that survives to the emitter is a line of generated Rust, and
//! the models this backend exists for produce enough of them to hit file-size
//! limits before `rustc` ever sees them.
//!
//! ## What is deliberately not done
//!
//! `x * 0 → 0` and `x - x → 0` are not applied. They are wrong when `x` is NaN
//! or infinite, which in a compact model is not hypothetical: a Newton step can
//! walk a model into an overflow, and a simplification that quietly turns that
//! into a finite zero converts a diagnosable failure into a wrong answer.
//! Constant-only versions of the same expressions fold anyway.
//!
//! ## Powers
//!
//! Constant powers use the same exact shortcuts as the shared scalar kernel.
//! A product of rounded intermediates can shift a residual by many ulps
//! when a model subtracts two nearby values.
//!
//! ## Elimination is dominator-scoped
//!
//! Two occurrences of the same expression may only be merged if one dominates
//! the other; merging across sibling arms of a conditional would hoist work into
//! a path that does not need it, which is the very thing the CFG level exists to
//! stop. Dominance is computed by the Cooper-Harvey-Kennedy iteration, which is
//! a few dozen lines and needs no dominator tree of its own.

use std::collections::HashMap;

use crate::metrics::{NoPipelineControl, PipelineCancelled, PipelineControl, PipelinePhase};

use super::cfg::{
    CfgBinaryOp, CfgBlock, CfgFunction, CfgInstruction, CfgTerminator, CfgUnaryOp, CfgValue,
    CfgValueKind, CfgValueType, is_leaf_kind,
};
use super::cfg_eval::{apply_binary, apply_unary};
use super::schedule::intersect;
use super::{BlockId, ShapeId, ValueId};

/// A source operation that may report an evaluation error even when nobody
/// consumes its result. Integer bitwise operations include real-to-integer
/// conversion, represented by an OR with zero.
pub(crate) fn checks_input(kind: &CfgValueKind) -> bool {
    matches!(
        kind,
        CfgValueKind::ArrayIndex { .. }
            | CfgValueKind::EvaluationInputIndexed { .. }
            | CfgValueKind::IntegerArithmetic { .. }
            | CfgValueKind::IntegerBitwise { .. }
            | CfgValueKind::IntegerBitwiseNot { .. }
            | CfgValueKind::Binary {
                op: CfgBinaryOp::DiscreteValue,
                ..
            }
    )
}

/// Execution alone makes these observable. Task calls, random occurrences
/// and history writes have explicit owners in the load. Rooting all of them
/// here would also run them in independently pruned derivative/report slices.
pub(crate) fn must_execute(kind: &CfgValueKind) -> bool {
    checks_input(kind)
        || matches!(
            kind,
            CfgValueKind::Cross { .. } | CfgValueKind::Above { .. } | CfgValueKind::Timer { .. }
        )
}

/// Keep the entries `kept` marks, positionally.
///
/// A position past the end of the mask is kept. The two are parallel by
/// construction — an edge carries one argument per parameter of the block it
/// enters — and `CfgFunction::validate` rejects a function where they are not,
/// so silently dropping a trailing argument here would turn a violation of that
/// invariant into a differently-shaped one.
fn retain_by<T>(kept: &[bool], entries: &mut Vec<T>) {
    let mut position = 0;
    entries.retain(|_| {
        let keep = kept.get(position).copied().unwrap_or(true);
        position += 1;
        keep
    });
}

/// How many times the passes are re-run before giving up on further gains.
///
/// Each pass exposes work for the others — folding creates constants that
/// enable identities, which create duplicates for elimination — but the gains
/// converge quickly, and an unbounded loop over a rewriting pass is a hang
/// waiting for the one input that oscillates.
const MAX_ROUNDS: usize = 8;

/// Simplify `function`, reporting where `outputs` ended up.
///
/// Values are renumbered, so ids taken beforehand do not survive; the returned
/// vector is the only correct way to keep hold of one.
pub fn optimize(function: &CfgFunction, outputs: &[ValueId]) -> (CfgFunction, Vec<ValueId>) {
    optimize_with_control(function, outputs, &NoPipelineControl)
        .expect("the no-op pipeline control cannot cancel")
}

/// Retain only values and control-flow structure observable from `outputs`,
/// without performing algebraic simplification or common-subexpression work.
///
/// This is the linear-cost slice used by structural validators. They need dead
/// report-only paths removed, but rewriting a large compact model merely to
/// inspect the surviving operations adds substantial compile latency and can
/// obscure the original operation that a diagnostic should name.
pub fn prune_to_outputs(
    function: &CfgFunction,
    outputs: &[ValueId],
) -> (CfgFunction, Vec<ValueId>) {
    let (function, outputs, _) = prune_to_outputs_with_tracking(function, outputs, &[]);
    (function, outputs)
}

/// Follow values through liveness pruning without making them roots or applying CSE.
pub(crate) fn prune_to_outputs_with_tracking(
    function: &CfgFunction,
    outputs: &[ValueId],
    tracked: &[ValueId],
) -> (CfgFunction, Vec<ValueId>, Vec<Option<ValueId>>) {
    prune_tracking(function, outputs, tracked, must_execute)
}

/// Classify dependencies of a numerical readback inside the joint task
/// prelude. A checked integer argument may be private to a disabled task.
/// Following data and control edges keeps checks feeding numerical outputs.
/// The original evaluation still executes an unused check.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) fn observation_dependencies(
    function: &CfgFunction,
    outputs: &[ValueId],
) -> Vec<Option<ValueId>> {
    let tracked: Vec<_> = function.values.iter().map(|value| value.id).collect();
    prune_tracking(function, outputs, &tracked, |kind| {
        must_execute(kind)
            && !matches!(
                kind,
                CfgValueKind::IntegerArithmetic { .. }
                    | CfgValueKind::IntegerBitwise { .. }
                    | CfgValueKind::IntegerBitwiseNot { .. }
            )
    })
    .2
}

fn prune_tracking(
    function: &CfgFunction,
    outputs: &[ValueId],
    tracked: &[ValueId],
    retain_effect: fn(&CfgValueKind) -> bool,
) -> (CfgFunction, Vec<ValueId>, Vec<Option<ValueId>>) {
    let mut optimizer = Optimizer {
        entry: function.entry,
        values: function.values.clone(),
        blocks: function.blocks.clone(),
        shapes: function.shapes.clone(),
        outputs: outputs.to_vec(),
        tracked: tracked.iter().copied().map(Some).collect(),
        replacement: vec![None; function.values.len()],
    };
    optimizer.eliminate_dead_code_retaining(retain_effect);
    let blocks = std::mem::take(&mut optimizer.blocks);
    (optimizer.blocks, optimizer.entry) = super::schedule::prune_blocks(blocks, optimizer.entry);
    optimizer.eliminate_dead_code_retaining(retain_effect);
    (
        CfgFunction {
            entry: optimizer.entry,
            blocks: optimizer.blocks,
            values: optimizer.values,
            shapes: optimizer.shapes,
        },
        optimizer.outputs,
        optimizer.tracked,
    )
}

pub(crate) fn optimize_with_control(
    function: &CfgFunction,
    outputs: &[ValueId],
    control: &dyn PipelineControl,
) -> Result<(CfgFunction, Vec<ValueId>), PipelineCancelled> {
    let (function, outputs, _) =
        optimize_with_control_and_tracking(function, outputs, &[], control)?;
    Ok((function, outputs))
}

pub(crate) fn optimize_with_tracking(
    function: &CfgFunction,
    outputs: &[ValueId],
    tracked: &[ValueId],
) -> (CfgFunction, Vec<ValueId>, Vec<Option<ValueId>>) {
    optimize_with_control_and_tracking(function, outputs, tracked, &NoPipelineControl)
        .expect("the no-op pipeline control cannot cancel")
}

/// Simplify `function` while following values that are not liveness roots.
///
/// A tracked value returns `None` when optimizing `outputs` made it dead, or
/// the surviving compacted id after folding and CSE redirected it. Tracking
/// must not keep candidates alive: doing so would defeat the source-size
/// optimization this analysis is intended to support.
pub(crate) fn optimize_with_control_and_tracking(
    function: &CfgFunction,
    outputs: &[ValueId],
    tracked: &[ValueId],
    control: &dyn PipelineControl,
) -> Result<(CfgFunction, Vec<ValueId>, Vec<Option<ValueId>>), PipelineCancelled> {
    check_cancelled(control)?;
    let mut optimizer = Optimizer {
        entry: function.entry,
        values: function.values.clone(),
        blocks: function.blocks.clone(),
        shapes: function.shapes.clone(),
        outputs: outputs.to_vec(),
        tracked: tracked.iter().copied().map(Some).collect(),
        replacement: vec![None; function.values.len()],
    };

    for _ in 0..MAX_ROUNDS {
        check_cancelled(control)?;
        let mut changed = optimizer.simplify(control)?;
        optimizer.apply_replacements();
        check_cancelled(control)?;
        changed |= optimizer.eliminate_common_subexpressions(control)?;
        optimizer.apply_replacements();
        if !changed {
            break;
        }
    }
    check_cancelled(control)?;
    optimizer.eliminate_dead_code();
    // Dead value elimination can leave a report-only conditional as an empty
    // diamond. Keeping its condition alive is not merely cosmetic: a `ddx` in
    // that condition makes every later block appear Newton-dependent and can
    // defeat the generated backend's otherwise profitable static stages.
    // Splice empty arms, collapse identical branch targets, then run liveness
    // once more so the now-unreferenced predicate and its derivative slice are
    // removed. Stateful/event work is included in `outputs` by each caller and
    // therefore cannot become an empty arm here.
    let blocks = std::mem::take(&mut optimizer.blocks);
    (optimizer.blocks, optimizer.entry) = super::schedule::prune_blocks(blocks, optimizer.entry);
    optimizer.eliminate_dead_code();
    check_cancelled(control)?;

    Ok((
        CfgFunction {
            entry: optimizer.entry,
            blocks: optimizer.blocks,
            values: optimizer.values,
            shapes: optimizer.shapes,
        },
        optimizer.outputs,
        optimizer.tracked,
    ))
}

/// Keep what `outputs` need of `function` and nothing else, following
/// `tracked` through the compaction as the optimizer does.
///
/// Dead-value elimination and empty-arm pruning only: no folding and no
/// common subexpressions, so every surviving value is the computation it was,
/// in the block it was in. That is what lets two slices cut from one optimized
/// function be compared value for value: a value both keep is computed by
/// each on the same paths.
#[cfg(feature = "rust-codegen")]
pub(crate) fn prune_with_tracking(
    function: &CfgFunction,
    outputs: &[ValueId],
    tracked: &[ValueId],
) -> (CfgFunction, Vec<ValueId>, Vec<Option<ValueId>>) {
    prune_tracking(function, outputs, tracked, must_execute)
}

fn check_cancelled(control: &dyn PipelineControl) -> Result<(), PipelineCancelled> {
    if control.is_cancelled() {
        Err(PipelineCancelled {
            phase: PipelinePhase::CfgOptimization,
        })
    } else {
        Ok(())
    }
}

struct Optimizer {
    entry: BlockId,
    values: Vec<CfgValue>,
    blocks: Vec<CfgBlock>,
    /// Carried through unchanged: shape ids are referenced by value types, and
    /// renumbering values does not renumber shapes.
    shapes: Vec<Vec<u32>>,
    outputs: Vec<ValueId>,
    tracked: Vec<Option<ValueId>>,
    /// Where each value has been redirected, as a union-find parent list.
    replacement: Vec<Option<ValueId>>,
}

impl Optimizer {
    /// Fold constants, apply identities, and lower constant-exponent powers.
    ///
    /// Rebuilds each block's instruction list because a power lowering may need
    /// temporaries, which have to land before the instruction that reads them.
    fn simplify(&mut self, control: &dyn PipelineControl) -> Result<bool, PipelineCancelled> {
        let mut changed = false;
        for index in 0..self.blocks.len() {
            check_cancelled(control)?;
            let instructions = std::mem::take(&mut self.blocks[index].instructions);
            let mut rewritten = Vec::with_capacity(instructions.len());
            for (ordinal, instruction) in instructions.into_iter().enumerate() {
                if ordinal.is_multiple_of(1024) {
                    check_cancelled(control)?;
                }
                let result = instruction.result;
                if self.replacement[usize::from(result)].is_some() {
                    // Already redirected by an earlier round; the sweep drops it.
                    rewritten.push(instruction);
                    continue;
                }
                if let Some(folded) = self.fold(result) {
                    self.values[usize::from(result)].kind = folded;
                    changed = true;
                    rewritten.push(instruction);
                    continue;
                }
                if let Some(identical) = self.identity(result) {
                    self.replacement[usize::from(result)] = Some(identical);
                    changed = true;
                    rewritten.push(instruction);
                    continue;
                }
                if self.lower_power(result, &mut rewritten) {
                    changed = true;
                }
                rewritten.push(instruction);
            }
            self.blocks[index].instructions = rewritten;
        }

        // A value that simplified to a constant is a leaf now, and a leaf
        // belongs to no block.
        //
        // Two passes rewrite a value's kind in place — folding, and `powf(x,0)`
        // — and leaving the instruction where it was is what HiSIM-HV caught.
        // Common subexpression elimination treats a constant as available
        // everywhere, which is right, so a second occurrence of `151.0` in a
        // sibling arm gets merged onto the first. But the first is still
        // lexically inside a guarded region, so the emitted Rust names a
        // binding Rust cannot see from there. Swept here rather than at each
        // site so a future pass that folds something cannot reintroduce it.
        let Self { blocks, values, .. } = self;
        for block in blocks.iter_mut() {
            block
                .instructions
                .retain(|instruction| !is_leaf_kind(&values[usize::from(instruction.result)].kind));
        }
        Ok(changed)
    }

    /// The constant a value evaluates to, when every operand is one.
    fn fold(&self, value: ValueId) -> Option<CfgValueKind> {
        let boolean = self.values[usize::from(value)].value_type == CfgValueType::Boolean;
        let folded = match &self.values[usize::from(value)].kind {
            CfgValueKind::Unary { op, input } => apply_unary(*op, self.constant(*input)?),
            CfgValueKind::Binary {
                op: CfgBinaryOp::CheckedValue,
                left,
                right,
            } => rspice_veriloga_runtime::checked_derivative_value(
                self.constant(*left)?,
                self.constant(*right)?,
            )
            .ok()?,
            CfgValueKind::Binary {
                op: CfgBinaryOp::DiscreteValue,
                left,
                right,
            } => rspice_veriloga_runtime::checked_discrete_value(
                self.constant(*left)?,
                self.constant(*right)?,
            )
            .ok()?,
            CfgValueKind::SumProductsDiv { terms, divisor } => {
                let pairs = terms
                    .iter()
                    .map(|&(a, b)| Some([self.constant(a)?, self.constant(b)?]))
                    .collect::<Option<Vec<_>>>()?;
                rspice_veriloga_runtime::arithmetic::sum_products_div(
                    &pairs,
                    self.constant(*divisor)?,
                )
            }
            CfgValueKind::Binary { op, left, right } => {
                apply_binary(*op, self.constant(*left)?, self.constant(*right)?)
            }
            CfgValueKind::IntegerArithmetic { op, left, right } => {
                crate::integer_runtime::integer_arithmetic(
                    *op,
                    self.constant(*left)?,
                    self.constant(*right)?,
                )
                .ok()?
            }
            _ => return None,
        };
        // A folded predicate stays a predicate, so a later pass reading its type
        // does not see a real where a branch condition belongs.
        Some(if boolean {
            CfgValueKind::BooleanConstant(folded != 0.0)
        } else {
            CfgValueKind::RealConstant(folded)
        })
    }

    fn constant(&self, value: ValueId) -> Option<f64> {
        match self.values[usize::from(value)].kind {
            CfgValueKind::RealConstant(constant) => Some(constant),
            CfgValueKind::BooleanConstant(constant) => Some(f64::from(u8::from(constant))),
            _ => None,
        }
    }

    fn shape(&self, value: ValueId) -> Option<ShapeId> {
        self.values[usize::from(value)].value_type.shape()
    }

    fn is_splat(&self, value: ValueId, constant: f64) -> bool {
        matches!(
            self.values[usize::from(value)].kind,
            CfgValueKind::LaneSplat(held) if held.to_bits() == constant.to_bits()
        )
    }

    /// The operand a value is equal to, by an identity that holds for every
    /// input including signed zero, NaN and infinity.
    fn identity(&self, value: ValueId) -> Option<ValueId> {
        let (op, left, right) = match self.values[usize::from(value)].kind {
            // Select reads all three operands. A literal gate can drop an
            // unused literal, but never a checked ddx, index or conversion.
            // An unknown predicate can carry a check even on identical arms.
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => {
                let (keep, discard) = match self.values[usize::from(condition)].kind {
                    CfgValueKind::BooleanConstant(true) => (then_value, else_value),
                    CfgValueKind::BooleanConstant(false) => (else_value, then_value),
                    _ => return None,
                };
                return (self.values[usize::from(keep)].value_type
                    == self.values[usize::from(value)].value_type
                    && matches!(
                        self.values[usize::from(discard)].kind,
                        CfgValueKind::RealConstant(_)
                            | CfgValueKind::LaneSplat(_)
                            | CfgValueKind::BooleanConstant(_)
                    ))
                .then_some(keep);
            }
            CfgValueKind::Binary { op, left, right } => (op, left, right),
            // A widen that changes nothing, which replacements can produce even
            // though the derivative pass never emits one.
            CfgValueKind::LaneWiden { input } => {
                return (self.shape(input) == self.shape(value)).then_some(input);
            }
            // Only negative zero is an additive identity for both zero signs.
            // Packed values obey the same arithmetic as scalar values.
            CfgValueKind::LaneBinary { op, left, right } => {
                return match op {
                    CfgBinaryOp::Add if self.is_splat(left, -0.0) => Some(right),
                    CfgBinaryOp::Add if self.is_splat(right, -0.0) => Some(left),
                    CfgBinaryOp::Sub if self.is_splat(right, 0.0) => Some(left),
                    _ => None,
                };
            }
            CfgValueKind::LaneScalar { op, input, scalar } => {
                let unit = self.constant(scalar) == Some(1.0)
                    && matches!(op, CfgBinaryOp::Mul | CfgBinaryOp::Div);
                return unit.then_some(input);
            }
            _ => return None,
        };
        let left_constant = self.constant(left);
        let right_constant = self.constant(right);
        match op {
            CfgBinaryOp::Add if right_constant.map(f64::to_bits) == Some((-0.0_f64).to_bits()) => {
                Some(left)
            }
            CfgBinaryOp::Add if left_constant.map(f64::to_bits) == Some((-0.0_f64).to_bits()) => {
                Some(right)
            }
            CfgBinaryOp::Sub if right_constant.map(f64::to_bits) == Some(0) => Some(left),
            CfgBinaryOp::Mul if right_constant == Some(1.0) => Some(left),
            CfgBinaryOp::Mul if left_constant == Some(1.0) => Some(right),
            CfgBinaryOp::Div if right_constant == Some(1.0) => Some(left),
            CfgBinaryOp::Pow if right_constant == Some(1.0) => Some(left),
            _ => None,
        }
    }

    /// Rewrite `pow(x, k)` for a constant `k` into cheaper operations.
    ///
    /// The result keeps its own id. A half power can insert a square root
    /// just before it to normalize the sign of zero.
    fn lower_power(&mut self, value: ValueId, emitted: &mut Vec<CfgInstruction>) -> bool {
        let CfgValueKind::Binary {
            op: CfgBinaryOp::Pow,
            left: base,
            right: exponent,
        } = self.values[usize::from(value)].kind
        else {
            return false;
        };
        let Some(exponent) = self.constant(exponent) else {
            return false;
        };

        // `powf(x, 0)` is 1 for every x, NaN included, so this is exact.
        if exponent == 0.0 {
            self.values[usize::from(value)].kind = CfgValueKind::RealConstant(1.0);
            return true;
        }
        if exponent == 0.5 && self.nonnegative_or_nan(base, &mut 64) {
            // pow(-0, 0.5) is +0, while sqrt(-0) retains the negative sign.
            // The sign proof excludes -infinity, whose half power is +infinity
            // rather than sqrt(-infinity)'s NaN.
            let root = self.push_unary(emitted, CfgUnaryOp::Sqrt, base);
            self.values[usize::from(value)].kind = CfgValueKind::Unary {
                op: CfgUnaryOp::Abs,
                input: root,
            };
            return true;
        }
        if exponent == -1.0 {
            let one = self.real_constant(1.0);
            self.values[usize::from(value)].kind = CfgValueKind::Binary {
                op: CfgBinaryOp::Div,
                left: one,
                right: base,
            };
            return true;
        }
        // A square has just one rounding. Higher powers and x*sqrt(x)
        // introduce intermediate roundings that the portable kernel avoids.
        if exponent != 2.0 {
            return false;
        }
        self.values[usize::from(value)].kind = CfgValueKind::Binary {
            op: CfgBinaryOp::Mul,
            left: base,
            right: base,
        };
        true
    }

    /// A small, bounded sign proof for fractional-power specialization. Unknown
    /// parameters, probes and merges keep powf; no runtime guard or extra IR
    /// operation is needed for them. Both zero signs and NaN are admitted.
    fn nonnegative_or_nan(&self, value: ValueId, remaining: &mut usize) -> bool {
        if *remaining == 0 {
            return false;
        }
        *remaining -= 1;
        match self.values[usize::from(value)].kind {
            CfgValueKind::RealConstant(value) => value >= 0.0 || value.is_nan(),
            CfgValueKind::BooleanConstant(_) => true,
            CfgValueKind::Unary { op, input } => match op {
                CfgUnaryOp::Abs
                | CfgUnaryOp::Sqrt
                | CfgUnaryOp::Exp
                | CfgUnaryOp::LimExp
                | CfgUnaryOp::LimitedExp
                | CfgUnaryOp::Cosh
                | CfgUnaryOp::Not => true,
                CfgUnaryOp::FreezeDerivative => self.nonnegative_or_nan(input, remaining),
                _ => false,
            },
            CfgValueKind::Binary { op, left, right } => match op {
                CfgBinaryOp::Hypot
                | CfgBinaryOp::Eq
                | CfgBinaryOp::Ne
                | CfgBinaryOp::Lt
                | CfgBinaryOp::Le
                | CfgBinaryOp::Gt
                | CfgBinaryOp::Ge
                | CfgBinaryOp::And
                | CfgBinaryOp::Or => true,
                CfgBinaryOp::Mul if left == right => true,
                CfgBinaryOp::Pow => self.constant(right).is_some_and(|exponent| {
                    exponent.is_finite() && (exponent.fract() != 0.0 || exponent % 2.0 == 0.0)
                }),
                CfgBinaryOp::CheckedValue | CfgBinaryOp::DiscreteValue => {
                    self.nonnegative_or_nan(right, remaining)
                }
                // A denominator known only to be nonnegative can be -0;
                // a positive numerator divided by it produces -infinity.
                CfgBinaryOp::Div
                    if self.constant(right).is_some_and(|constant| {
                        constant >= 0.0 && !constant.is_sign_negative()
                    }) =>
                {
                    self.nonnegative_or_nan(left, remaining)
                }
                CfgBinaryOp::Max
                    if [left, right].into_iter().any(|operand| {
                        self.constant(operand)
                            .is_some_and(|constant| constant >= 0.0)
                    }) =>
                {
                    true
                }
                CfgBinaryOp::Add | CfgBinaryOp::Mul | CfgBinaryOp::Min | CfgBinaryOp::Max => {
                    self.nonnegative_or_nan(left, remaining)
                        && self.nonnegative_or_nan(right, remaining)
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Merge values that compute the same thing, where one dominates the other.
    fn eliminate_common_subexpressions(
        &mut self,
        control: &dyn PipelineControl,
    ) -> Result<bool, PipelineCancelled> {
        let dominators = dominators(&self.blocks, self.entry);
        let order = reverse_postorder(&self.blocks, self.entry);

        // Borrow quotient operands for the duration of this pass. Definitions
        // share one allocation instead of a heap allocation for every key.
        // Definitions of a single key on sibling paths form a short chain.
        struct Definition {
            block: BlockId,
            value: ValueId,
            previous: usize,
        }
        let mut definitions: Vec<Definition> = Vec::new();
        let mut seen: HashMap<CseKey<'_>, usize> = HashMap::new();
        let mut changed = false;
        for block in order {
            check_cancelled(control)?;
            for (ordinal, instruction) in self.blocks[usize::from(block)]
                .instructions
                .iter()
                .enumerate()
            {
                if ordinal.is_multiple_of(1024) {
                    check_cancelled(control)?;
                }
                let result = instruction.result;
                if self.replacement[usize::from(result)].is_some() {
                    continue;
                }
                let Some(key) = Self::cse_key(&self.values[usize::from(result)]) else {
                    continue;
                };
                let head = seen.entry(key).or_insert(usize::MAX);
                let mut cursor = *head;
                while let Some(definition) = definitions.get(cursor) {
                    if dominates(&dominators, definition.block, block) {
                        self.replacement[usize::from(result)] = Some(definition.value);
                        changed = true;
                        break;
                    }
                    cursor = definition.previous;
                }
                if cursor == usize::MAX {
                    let previous = std::mem::replace(head, definitions.len());
                    definitions.push(Definition {
                        block,
                        value: result,
                        previous,
                    });
                }
            }
        }
        Ok(changed)
    }

    /// A value's identity for elimination, or `None` if it must not be merged.
    ///
    /// Stateful kinds are excluded: two `ddt`s that look alike own different
    /// history slots, and merging them would make one of them read the other's
    /// past.
    fn cse_key(value: &CfgValue) -> Option<CseKey<'_>> {
        // Packed keys carry the shape: two values built the same way over
        // different lane sets are different values, and merging them would move
        // a partial into another unknown's slot.
        let shape = value.value_type.shape();
        Some(match value.kind {
            CfgValueKind::RealConstant(constant) => CseKey::RealConstant(constant.to_bits()),
            CfgValueKind::BooleanConstant(constant) => CseKey::BooleanConstant(constant),
            CfgValueKind::Unary { op, input } => CseKey::Unary(op, input),
            CfgValueKind::Binary { op, left, right } => {
                // Commutative operands are ordered so `a + b` and `b + a` share
                // a key.
                if is_commutative(op) && usize::from(left) > usize::from(right) {
                    CseKey::Binary(op, right, left)
                } else {
                    CseKey::Binary(op, left, right)
                }
            }
            CfgValueKind::SumProductsDiv { ref terms, divisor } => {
                CseKey::SumProductsDiv(terms, divisor)
            }
            CfgValueKind::LaneSumProductsDiv { ref terms, divisor } => {
                CseKey::LaneSumProductsDiv(terms, divisor, shape?)
            }
            CfgValueKind::LaneSplat(constant) => CseKey::LaneSplat(constant.to_bits(), shape?),
            CfgValueKind::LaneWiden { input } => CseKey::LaneWiden(input, shape?),
            CfgValueKind::LaneBinary { op, left, right } => {
                if is_commutative(op) && usize::from(left) > usize::from(right) {
                    CseKey::LaneBinary(op, right, left, shape?)
                } else {
                    CseKey::LaneBinary(op, left, right, shape?)
                }
            }
            CfgValueKind::LaneScalar { op, input, scalar } => {
                CseKey::LaneScalar(op, input, scalar, shape?)
            }
            CfgValueKind::LaneExtract { input, lane } => CseKey::LaneExtract(input, lane),
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => CseKey::Select(condition, then_value, else_value),
            _ => return None,
        })
    }

    /// Point every use at the value it was redirected to.
    fn apply_replacements(&mut self) {
        if self.replacement.iter().all(Option::is_none) {
            return;
        }
        let resolved: Vec<ValueId> = (0..self.values.len())
            .map(|index| self.resolve(ValueId::from(index)))
            .collect();
        let translate = |id: ValueId| resolved[usize::from(id)];

        for value in &mut self.values {
            value.kind.map_operands(translate);
        }
        for block in &mut self.blocks {
            match &mut block.terminator {
                CfgTerminator::Jump { args, .. } => {
                    for arg in args {
                        *arg = translate(*arg);
                    }
                }
                CfgTerminator::Branch {
                    condition,
                    then_args,
                    else_args,
                    ..
                } => {
                    *condition = translate(*condition);
                    for arg in then_args.iter_mut().chain(else_args.iter_mut()) {
                        *arg = translate(*arg);
                    }
                }
                CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {}
            }
        }
        for output in &mut self.outputs {
            *output = translate(*output);
        }
        for tracked in self.tracked.iter_mut().flatten() {
            *tracked = translate(*tracked);
        }
        // Instructions whose result was redirected no longer define anything.
        for block in &mut self.blocks {
            block.instructions.retain(|instruction| {
                resolved[usize::from(instruction.result)] == instruction.result
            });
        }
        self.replacement = vec![None; self.values.len()];
    }

    fn resolve(&self, value: ValueId) -> ValueId {
        let mut current = value;
        // Bounded rather than recursive: a cycle in the replacement map would be
        // a bug, and hanging is a worse way to report it than settling.
        for _ in 0..self.values.len() {
            match self.replacement[usize::from(current)] {
                Some(next) if next != current => current = next,
                _ => return current,
            }
        }
        current
    }

    /// Drop values nothing reads — merges included — then renumber what is left.
    fn eliminate_dead_code(&mut self) {
        self.eliminate_dead_code_retaining(must_execute)
    }

    fn eliminate_dead_code_retaining(&mut self, retain_effect: fn(&CfgValueKind) -> bool) {
        let mut live = vec![false; self.values.len()];
        let mut worklist: Vec<ValueId> = Vec::new();
        let mark = |id: ValueId, live: &mut Vec<bool>, worklist: &mut Vec<ValueId>| {
            if !live[usize::from(id)] {
                live[usize::from(id)] = true;
                worklist.push(id);
            }
        };

        // Some values are live for their effect, not for any reader. Among
        // them, an event detector is evaluated for what it asks of the
        // stepper — a refinement point at a crossing, a timer's next
        // breakpoint — whether or not anything reads its value. `@(cross(e));`
        // reads nothing: its empty branch collapses, and pruning the detector
        // with it put no point at the crossing, where the interpreter, which
        // prunes nothing, does.
        for block in &self.blocks {
            for instruction in &block.instructions {
                if retain_effect(&self.values[usize::from(instruction.result)].kind) {
                    mark(instruction.result, &mut live, &mut worklist);
                }
            }
        }
        for output in &self.outputs {
            mark(*output, &mut live, &mut worklist);
        }
        // A branch condition decides which edge is taken, so it is read whether
        // or not any value downstream of it is. Nothing else is live by being
        // written: a merge is live only when something reads it, and the
        // arguments on the edges into it are live only then too.
        for block in &self.blocks {
            if let CfgTerminator::Branch { condition, .. } = &block.terminator {
                mark(*condition, &mut live, &mut worklist);
            }
        }

        // Which merge a value is, so that reaching one can reach back through
        // the edges that supply it, and which edges enter each block, so that
        // doing so visits those edges rather than every terminator in the
        // function once per merge.
        let mut merges: Vec<Option<(usize, usize)>> = vec![None; self.values.len()];
        for (block, data) in self.blocks.iter().enumerate() {
            for (position, param) in data.params.iter().enumerate() {
                merges[usize::from(*param)] = Some((block, position));
            }
        }
        let mut edges_into: Vec<Vec<(usize, bool)>> = vec![Vec::new(); self.blocks.len()];
        for (source, data) in self.blocks.iter().enumerate() {
            match &data.terminator {
                CfgTerminator::Jump { target, .. } => {
                    edges_into[usize::from(*target)].push((source, true));
                }
                CfgTerminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    edges_into[usize::from(*then_target)].push((source, true));
                    edges_into[usize::from(*else_target)].push((source, false));
                }
                _ => {}
            }
        }

        while let Some(id) = worklist.pop() {
            for operand in self.values[usize::from(id)].kind.operands() {
                mark(operand, &mut live, &mut worklist);
            }
            let Some((block, position)) = merges[usize::from(id)] else {
                continue;
            };
            for &(source, first) in &edges_into[block] {
                let args = match &self.blocks[source].terminator {
                    CfgTerminator::Jump { args, .. } => args,
                    CfgTerminator::Branch { then_args, .. } if first => then_args,
                    CfgTerminator::Branch { else_args, .. } => else_args,
                    _ => continue,
                };
                if let Some(&argument) = args.get(position) {
                    mark(argument, &mut live, &mut worklist);
                }
            }
        }

        // The second pass after block pruning often changes no values.
        // In that case all IDs, merge arguments and tracked IDs are intact.
        if live.iter().all(|&used| used) {
            return;
        }

        // A merge and the edges into it are one thing: dropping the parameter
        // means dropping the argument at the same position on every edge, and
        // they are dropped together or not at all. Keeping them instead — which
        // is what this pass used to do, to avoid exactly this rewrite — holds a
        // residual alive in every slice cut from the function, along with
        // everything that feeds it.
        let kept: Vec<Vec<bool>> = self
            .blocks
            .iter()
            .map(|block| {
                block
                    .params
                    .iter()
                    .map(|param| live[usize::from(*param)])
                    .collect()
            })
            .collect();
        for (index, block) in self.blocks.iter_mut().enumerate() {
            retain_by(&kept[index], &mut block.params);
            match &mut block.terminator {
                CfgTerminator::Jump { target, args } => {
                    retain_by(&kept[usize::from(*target)], args)
                }
                CfgTerminator::Branch {
                    then_target,
                    then_args,
                    else_target,
                    else_args,
                    ..
                } => {
                    retain_by(&kept[usize::from(*then_target)], then_args);
                    retain_by(&kept[usize::from(*else_target)], else_args);
                }
                CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {}
            }
        }

        for block in &mut self.blocks {
            block
                .instructions
                .retain(|instruction| live[usize::from(instruction.result)]);
        }

        // Move survivors in place. Some values own large operand vectors
        // that otherwise have to be cloned on every derivative slice.
        let mut remap = vec![None; self.values.len()];
        let mut next = 0usize;
        self.values.retain_mut(|value| {
            let index = usize::from(value.id);
            if live[index] {
                value.id = ValueId::from(next);
                remap[index] = Some(value.id);
                next += 1;
            }
            live[index]
        });
        let translate =
            |id: ValueId| remap[usize::from(id)].expect("a live value must survive compaction");

        for value in &mut self.values {
            value.kind.map_operands(translate);
        }
        for output in &mut self.outputs {
            *output = translate(*output);
        }
        for tracked in &mut self.tracked {
            *tracked = tracked.and_then(|value| remap[usize::from(value)]);
        }
        for block in &mut self.blocks {
            for param in &mut block.params {
                *param = translate(*param);
            }
            for instruction in &mut block.instructions {
                instruction.result = translate(instruction.result);
            }
            match &mut block.terminator {
                CfgTerminator::Jump { args, .. } => {
                    for arg in args {
                        *arg = translate(*arg);
                    }
                }
                CfgTerminator::Branch {
                    condition,
                    then_args,
                    else_args,
                    ..
                } => {
                    *condition = translate(*condition);
                    for arg in then_args.iter_mut().chain(else_args.iter_mut()) {
                        *arg = translate(*arg);
                    }
                }
                CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {}
            }
        }
    }

    fn real_constant(&mut self, constant: f64) -> ValueId {
        self.new_value(CfgValueType::Real, CfgValueKind::RealConstant(constant))
    }

    fn push_unary(
        &mut self,
        emitted: &mut Vec<CfgInstruction>,
        op: CfgUnaryOp,
        input: ValueId,
    ) -> ValueId {
        let id = self.new_value(CfgValueType::Real, CfgValueKind::Unary { op, input });
        emitted.push(CfgInstruction { result: id });
        id
    }

    fn new_value(&mut self, value_type: CfgValueType, kind: CfgValueKind) -> ValueId {
        let id = ValueId::from(self.values.len());
        self.values.push(CfgValue {
            id,
            value_type,
            kind,
        });
        self.replacement.push(None);
        id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CseKey<'a> {
    RealConstant(u64),
    BooleanConstant(bool),
    Unary(CfgUnaryOp, ValueId),
    Binary(CfgBinaryOp, ValueId, ValueId),
    LaneSplat(u64, ShapeId),
    LaneWiden(ValueId, ShapeId),
    LaneBinary(CfgBinaryOp, ValueId, ValueId, ShapeId),
    LaneScalar(CfgBinaryOp, ValueId, ValueId, ShapeId),
    SumProductsDiv(&'a [(ValueId, ValueId)], ValueId),
    LaneSumProductsDiv(&'a [(ValueId, ValueId)], ValueId, ShapeId),
    LaneExtract(ValueId, u32),
    Select(ValueId, ValueId, ValueId),
}

fn is_commutative(op: CfgBinaryOp) -> bool {
    matches!(
        op,
        CfgBinaryOp::Add
            | CfgBinaryOp::Mul
            | CfgBinaryOp::Eq
            | CfgBinaryOp::Ne
            | CfgBinaryOp::And
            | CfgBinaryOp::Or
    )
}

fn reverse_postorder(blocks: &[CfgBlock], entry: BlockId) -> Vec<BlockId> {
    let mut visited = vec![false; blocks.len()];
    let mut postorder = Vec::with_capacity(blocks.len());
    // An explicit stack rather than recursion: a deeply nested model would
    // otherwise be limited by the host's stack rather than by anything real.
    let mut stack = vec![(entry, 0usize)];
    visited[usize::from(entry)] = true;
    while let Some((block, index)) = stack.pop() {
        let successors = blocks[usize::from(block)].successors();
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
    postorder
}

/// Immediate dominators, by the Cooper-Harvey-Kennedy iteration. The entry is
/// its own, and a block it does not reach has none.
pub(super) fn dominators(blocks: &[CfgBlock], entry: BlockId) -> Vec<Option<BlockId>> {
    let order = reverse_postorder(blocks, entry);
    let mut position = vec![usize::MAX; blocks.len()];
    for (index, block) in order.iter().enumerate() {
        position[usize::from(*block)] = index;
    }

    let mut predecessors: Vec<Vec<BlockId>> = vec![Vec::new(); blocks.len()];
    for block in blocks {
        for successor in block.successors() {
            predecessors[usize::from(successor)].push(block.id);
        }
    }

    let mut idom: Vec<Option<BlockId>> = vec![None; blocks.len()];
    idom[usize::from(entry)] = Some(entry);
    loop {
        let mut changed = false;
        for block in &order {
            if *block == entry {
                continue;
            }
            let mut new_idom: Option<BlockId> = None;
            for predecessor in &predecessors[usize::from(*block)] {
                if idom[usize::from(*predecessor)].is_none() {
                    continue;
                }
                new_idom = Some(match new_idom {
                    Some(current) => intersect(&idom, &position, *predecessor, current, entry),
                    None => *predecessor,
                });
            }
            if new_idom.is_some() && idom[usize::from(*block)] != new_idom {
                idom[usize::from(*block)] = new_idom;
                changed = true;
            }
        }
        if !changed {
            return idom;
        }
    }
}

fn dominates(idom: &[Option<BlockId>], candidate: BlockId, block: BlockId) -> bool {
    let mut current = block;
    loop {
        if current == candidate {
            return true;
        }
        match idom[usize::from(current)] {
            Some(next) if next != current => current = next,
            _ => return false,
        }
    }
}
