//! Shared CFG charge recovery and qualification of the weighted F/Q equation.

pub(crate) use super::schedule::MergeReading;
use super::{
    BlockId, CfgBinaryOp, CfgFunction, CfgInstruction, CfgTerminator, CfgUnaryOp, CfgValue,
    CfgValueKind, CfgValueType, ValueId,
};
use std::collections::{BTreeSet, HashMap};

/// Recover reactive terms through arithmetic and guards, leaving conduction
/// in the original residual. This projection alone does not certify a complete
/// first-order DAE split: a supported term can sit beside an unrecovered one.
/// Split eligibility also uses the completeness result from the same walk.
///
/// # The CFG level's one charge extraction
///
/// Crate-visible rather than backend-private because it is the only
/// charge extraction that operates on the CFG, and the native block route needs
/// the same answer. The tree has two others and both work on flatter forms:
/// `DeviceIR::extract_charge` peels an arena expression, and
/// `jit::plan_builder::canonical_extract_reactive_charge` peels a MIR
/// expression. Neither can see a guarded contribution, because in a CFG the
/// guard is a block parameter rather than a `Conditional` node — which is
/// exactly the case this one exists to cover, and exactly the case a
/// self-heating model is written in. A fourth copy for the block route would be
/// a fourth set of shape rules to keep in step.
#[cfg(any(feature = "rust-codegen", feature = "native", feature = "wasm-jit"))]
pub(crate) fn stored_charges(
    function: &mut CfgFunction,
    residuals: &[ValueId],
) -> Vec<Option<ValueId>> {
    recover_stored_charges(function, residuals).0
}

pub(crate) fn recover_stored_charges(
    function: &mut CfgFunction,
    residuals: &[ValueId],
) -> (Vec<Option<ValueId>>, bool) {
    recover_stored_charges_holding(function, residuals, &BTreeSet::new())
}

/// [`recover_stored_charges`] with every `ddt` of `held` read as an opaque
/// input, as [`holding_derivatives`] reads it: its value stores no charge and
/// stays in the residual as conduction. A transient that keeps those sites'
/// own histories integrates only the charges recovered here.
pub(crate) fn recover_stored_charges_holding(
    function: &mut CfgFunction,
    residuals: &[ValueId],
    held: &BTreeSet<super::ExprId>,
) -> (Vec<Option<ValueId>>, bool) {
    let reaches = values_reaching_a_ddt_holding(function, held);
    let mut insertions: Vec<(ValueId, ValueId)> = Vec::new();
    let mut first_order_complete = true;
    let charges: Vec<Option<ValueId>> = residuals
        .iter()
        .map(|residual| {
            resolve_charge(function, &reaches, *residual, 0, &mut first_order_complete)
                .and_then(|charge| materialise_charge(function, &charge, &mut insertions))
        })
        .collect();
    // Once, at the end: an instruction list cannot be rebuilt while it is still
    // being read for the next residual, and two residuals routinely share a
    // subexpression.
    apply_insertions(function, &insertions);
    (charges, first_order_complete)
}

/// [`recover_stored_charges_holding`] for a transient that integrates the
/// recovered charges on their rows: `None` unless every residual a `ddt`
/// outside `held` reaches has its charge, every one of them first order.
pub(crate) fn row_charges_holding(
    function: &mut CfgFunction,
    residuals: &[ValueId],
    held: &BTreeSet<super::ExprId>,
) -> Option<Vec<Option<ValueId>>> {
    let reaches = values_reaching_a_ddt_holding(function, held);
    let reaching: Vec<bool> = residuals
        .iter()
        .map(|residual| reaches[usize::from(*residual)])
        .collect();
    let (charges, complete) = recover_stored_charges_holding(function, residuals, held);
    (complete
        && reaching
            .iter()
            .zip(&charges)
            .all(|(reaches, charge)| !reaches || charge.is_some()))
    .then_some(charges)
}

/// The module variables a device reports, by index into
/// `artifact.hir.variables`: in declaration order, numeric, one per name
/// compared as a deck compares them. A name the compiler made up has nothing
/// a deck could ask for it by.
#[cfg(feature = "rust-codegen")]
pub(crate) fn reported_variables(artifact: &super::CanonicalIrArtifact) -> Vec<usize> {
    let mut selected: Vec<usize> = Vec::new();
    for (index, variable) in artifact.hir.variables.iter().enumerate() {
        if variable
            .output
            .as_ref()
            .is_none_or(|output| output.flattened)
            || !matches!(
                variable.value_type,
                super::CanonicalValueType::Real | super::CanonicalValueType::Integer
            )
            || selected.iter().any(|&known| {
                artifact.hir.variables[known]
                    .name
                    .eq_ignore_ascii_case(&variable.name)
            })
        {
            continue;
        }
        selected.push(index);
    }
    selected
}

/// Splice each built instruction in directly after the one it mirrors.
fn apply_insertions(function: &mut CfgFunction, insertions: &[(ValueId, ValueId)]) {
    if insertions.is_empty() {
        return;
    }
    let mut after: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for (anchor, value) in insertions {
        after.entry(*anchor).or_default().push(*value);
    }
    for block in &mut function.blocks {
        if !block
            .instructions
            .iter()
            .any(|instruction| after.contains_key(&instruction.result))
        {
            continue;
        }
        let mut rebuilt = Vec::with_capacity(block.instructions.len() + insertions.len());
        for instruction in std::mem::take(&mut block.instructions) {
            let anchor = instruction.result;
            rebuilt.push(instruction);
            if let Some(values) = after.get(&anchor) {
                rebuilt.extend(
                    values
                        .iter()
                        .map(|result| CfgInstruction { result: *result }),
                );
            }
        }
        block.instructions = rebuilt;
    }
}

impl Charge {
    fn is_nothing(&self) -> bool {
        matches!(self, Self::Nothing)
    }
}

/// How deep a chain of merges to follow before giving up.
///
/// A charge behind more than a handful of nested guards is not a shape any
/// released model has, and a bound is what keeps a loop-carried residual — where
/// a block parameter can reach itself — from recursing forever.
const MAX_CHARGE_MERGE_DEPTH: usize = 8;

/// A primitive whose voltage/flow derivative gives the reactive Jacobian.
///
/// Outside coefficients carry a derivative barrier. The primitive is not a
/// conservative stored charge unless those coefficients are time independent.
///
/// Resolution is separated from construction because a merge has to be created
/// bottom-up: the parameter that carries a guarded charge can only be added once
/// every arm's charge exists to be passed on the edges.
enum Charge {
    /// A value the graph already holds — the operand of a `ddt`, or one side of
    /// an operation that carries no charge of its own.
    Value(ValueId),
    /// A multiplier/divisor outside ddt is evaluated at the bias point but
    /// held constant while differentiating the reactive primitive.
    HeldCoefficient { anchor: ValueId, value: ValueId },
    /// This path stores nothing. At the top that means the contribution is not
    /// reactive at all; inside a merge it is the arm that was not taken, and
    /// inside a sum it is the conduction half.
    Nothing,
    /// One charge per edge into `block`, in the order [`edges_into`] gives them.
    Merge { block: BlockId, arms: Vec<Charge> },
    /// An operation the charge needs that the graph only has in its `ddt` form.
    ///
    /// `I(db) <+ TYPE * ddt(QD)` projects to `held(TYPE) * QD`, and that product
    /// exists nowhere until it is built. It is inserted directly after `anchor` — the
    /// instruction it mirrors — so its operands are in scope exactly where the
    /// original's were, without any dominance question to answer.
    Op {
        anchor: ValueId,
        kind: Box<ChargeOp>,
    },
}

enum ChargeOp {
    Binary {
        op: CfgBinaryOp,
        left: Charge,
        right: Charge,
    },
    Unary {
        op: CfgUnaryOp,
        input: Charge,
    },
}

impl Charge {
    /// Every coefficient held outside a `ddt` anywhere in this charge, with
    /// the product or quotient it scales.
    fn held_coefficients(&self) -> Vec<(ValueId, ValueId)> {
        let mut found = Vec::new();
        let mut pending = vec![self];
        while let Some(charge) = pending.pop() {
            match charge {
                Self::HeldCoefficient { anchor, value } => found.push((*anchor, *value)),
                Self::Merge { arms, .. } => pending.extend(arms),
                Self::Op { kind, .. } => match kind.as_ref() {
                    ChargeOp::Binary { left, right, .. } => pending.extend([left, right]),
                    ChargeOp::Unary { input, .. } => pending.push(input),
                },
                Self::Value(_) | Self::Nothing => {}
            }
        }
        found
    }
}

/// Which values can reach a `ddt` at all.
///
/// A fixed point rather than one pass, because a loop-carried block parameter
/// depends on values computed from itself. It exists so resolution can answer
/// "stores nothing" in O(1) instead of walking a residual's whole expression
/// DAG as a tree — which on a compact model is both exponential and, if it were
/// bounded to stop that, silently wrong for anything deeper than the bound.
pub(crate) fn values_reaching_a_ddt(function: &CfgFunction) -> Vec<bool> {
    values_reaching_a_ddt_holding(function, &BTreeSet::new())
}

/// [`values_reaching_a_ddt`], where a `ddt` of `held` is not a derivative.
fn values_reaching_a_ddt_holding(
    function: &CfgFunction,
    held: &BTreeSet<super::ExprId>,
) -> Vec<bool> {
    let incoming = block_parameter_arguments(function);
    let mut reaches = vec![false; function.values.len()];
    loop {
        let mut changed = false;
        for value in &function.values {
            let index = usize::from(value.id);
            if reaches[index] {
                continue;
            }
            let reached = match &value.kind {
                CfgValueKind::Ddt { operator, .. } if held.contains(operator) => false,
                CfgValueKind::Ddt { .. } => true,
                CfgValueKind::BlockParameter => incoming
                    .get(&value.id)
                    .is_some_and(|args| args.iter().any(|arg| reaches[usize::from(*arg)])),
                kind => kind
                    .operands()
                    .into_iter()
                    .any(|operand| reaches[usize::from(operand)]),
            };
            if reached {
                reaches[index] = true;
                changed = true;
            }
        }
        if !changed {
            return reaches;
        }
    }
}

/// The arguments each edge passes to each block parameter: the values a
/// merge chooses among.
pub(crate) fn block_parameter_arguments(function: &CfgFunction) -> HashMap<ValueId, Vec<ValueId>> {
    let mut incoming: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for block in &function.blocks {
        for (target, args) in outgoing_edges(block) {
            for (param, argument) in function.block(target).params.iter().zip(args) {
                incoming.entry(*param).or_default().push(argument);
            }
        }
    }
    incoming
}

fn outgoing_edges(block: &crate::canonical_ir::cfg::CfgBlock) -> Vec<(BlockId, Vec<ValueId>)> {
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
        // See `canonical_ir::ad::outgoing`: the edge is reported, even though
        // this backend refuses a process before it can walk one.
        CfgTerminator::Wait {
            resume,
            resume_args,
            ..
        } => vec![(*resume, resume_args.clone())],
        CfgTerminator::Return | CfgTerminator::Unset => Vec::new(),
    }
}

/// `merges` counts only nested merges — arithmetic recurses freely, because in
/// SSA it is a DAG and the only way back to a value already on the stack is
/// through a loop-carried block parameter.
fn resolve_charge(
    function: &CfgFunction,
    reaches: &[bool],
    residual: ValueId,
    merges: usize,
    first_order_complete: &mut bool,
) -> Option<Charge> {
    // A nonlinear rate can appear repeatedly in a DAG, e.g. x=x*(1+x).
    // Revisit neither an unsupported projection nor a subtree which carries
    // no charge. Keep these outcomes distinct: an enclosing addition can
    // retain a linear sibling even after the first-order proof has failed.
    resolve_cached(
        function,
        reaches,
        residual,
        merges,
        first_order_complete,
        &mut HashMap::new(),
    )
}

#[derive(Clone, Copy)]
enum EmptyProjection {
    Unsupported,
    NoCharge,
}

fn resolve_cached(
    function: &CfgFunction,
    reaches: &[bool],
    residual: ValueId,
    merges: usize,
    first_order_complete: &mut bool,
    empty: &mut HashMap<(ValueId, usize), EmptyProjection>,
) -> Option<Charge> {
    if !reaches.get(usize::from(residual)).copied().unwrap_or(false) {
        return Some(Charge::Nothing);
    }
    if merges > MAX_CHARGE_MERGE_DEPTH {
        *first_order_complete = false;
        return None;
    }

    // The merge depth determines how far a loop-carried value can expand.
    // The completeness flag only ever clears during this one residual walk.
    let key = (residual, merges);
    if let Some(result) = empty.get(&key) {
        return match result {
            EmptyProjection::Unsupported => None,
            EmptyProjection::NoCharge => Some(Charge::Nothing),
        };
    }
    let charge = resolve_charge_kind(
        function,
        reaches,
        residual,
        merges,
        first_order_complete,
        empty,
    );
    match charge {
        None => {
            *first_order_complete = false;
            empty.insert(key, EmptyProjection::Unsupported);
        }
        Some(Charge::Nothing) => {
            empty.insert(key, EmptyProjection::NoCharge);
        }
        Some(_) => {}
    }
    charge
}

fn resolve_charge_kind(
    function: &CfgFunction,
    reaches: &[bool],
    residual: ValueId,
    merges: usize,
    first_order_complete: &mut bool,
    empty: &mut HashMap<(ValueId, usize), EmptyProjection>,
) -> Option<Charge> {
    match &function.value(residual).kind {
        CfgValueKind::Ddt { input, .. } => {
            // Preserve the existing reactive projection, but do not certify
            // a higher-order equation for the first-order OneStep split.
            *first_order_complete &= !reaches[usize::from(*input)];
            Some(Charge::Value(*input))
        }
        CfgValueKind::RealConstant(constant) if *constant == 0.0 => Some(Charge::Nothing),
        // Project arithmetic linear in ddt: k * ddt(q) has reactive derivative
        // k * dq/dx, with no q * dk/dx term. Holding the outside coefficient's
        // tangent gives that result while preserving its current bias value.
        // Products of derivatives are nonlinear and cannot use this projection.
        CfgValueKind::Binary { op, left, right } => {
            let (op, left, right) = (*op, *left, *right);
            // An unrecovered operand must invalidate split eligibility even
            // when the existing reactive projection retains the other term.
            let charged_left =
                resolve_cached(function, reaches, left, merges, first_order_complete, empty);
            let charged_right = resolve_cached(
                function,
                reaches,
                right,
                merges,
                first_order_complete,
                empty,
            );
            let stores =
                |charge: &Option<Charge>| matches!(charge, Some(charge) if !charge.is_nothing());
            match (op, stores(&charged_left), stores(&charged_right)) {
                // A sum of a conduction term and a charge stores only the
                // charge — the conduction half is already in the residual and
                // the reactive matrix does not want it. That is what the `0 + x`
                // accumulator is, generalised.
                (CfgBinaryOp::Add | CfgBinaryOp::Sub, true, false) => charged_left,
                (CfgBinaryOp::Add, false, true) => charged_right,
                (CfgBinaryOp::Sub, false, true) => Some(Charge::Op {
                    anchor: residual,
                    kind: Box::new(ChargeOp::Unary {
                        op: CfgUnaryOp::Neg,
                        input: charged_right?,
                    }),
                }),
                (CfgBinaryOp::Add | CfgBinaryOp::Sub, true, true) => Some(Charge::Op {
                    anchor: residual,
                    kind: Box::new(ChargeOp::Binary {
                        op,
                        left: charged_left?,
                        right: charged_right?,
                    }),
                }),
                (CfgBinaryOp::Mul, true, false) => Some(Charge::Op {
                    anchor: residual,
                    kind: Box::new(ChargeOp::Binary {
                        op,
                        left: charged_left?,
                        right: Charge::HeldCoefficient {
                            anchor: residual,
                            value: right,
                        },
                    }),
                }),
                (CfgBinaryOp::Mul, false, true) => Some(Charge::Op {
                    anchor: residual,
                    kind: Box::new(ChargeOp::Binary {
                        op,
                        left: Charge::HeldCoefficient {
                            anchor: residual,
                            value: left,
                        },
                        right: charged_right?,
                    }),
                }),
                // Dividing a charge by something that carries none is still
                // linear in the charge; the other way round is not.
                (CfgBinaryOp::Div, true, false) => Some(Charge::Op {
                    anchor: residual,
                    kind: Box::new(ChargeOp::Binary {
                        op,
                        left: charged_left?,
                        right: Charge::HeldCoefficient {
                            anchor: residual,
                            value: right,
                        },
                    }),
                }),
                (_, false, false) => Some(Charge::Nothing),
                _ => None,
            }
        }
        CfgValueKind::Unary {
            op: op @ CfgUnaryOp::Neg,
            input,
        } => {
            let (op, input) = (*op, *input);
            match resolve_cached(
                function,
                reaches,
                input,
                merges,
                first_order_complete,
                empty,
            )? {
                Charge::Nothing => Some(Charge::Nothing),
                charge => Some(Charge::Op {
                    anchor: residual,
                    kind: Box::new(ChargeOp::Unary { op, input: charge }),
                }),
            }
        }
        // A guarded contribution. `I(a, b) <+ ddt(q)` inside an `if` reaches its
        // equation as a merge of the `ddt` from the arm that ran and zero from
        // the arm that did not, so matching the residual against `Ddt` alone
        // finds nothing and the whole reactive contribution disappears — silent
        // in DC, wrong in AC and transient. Self-heating blocks are guarded as a
        // matter of course, so this is the common case rather than an edge one.
        CfgValueKind::BlockParameter => {
            let block = owning_block(function, residual)?;
            let position = function
                .block(block)
                .params
                .iter()
                .position(|param| *param == residual)?;
            let mut arms = Vec::new();
            let mut stores = false;
            for (source, slot) in edges_into(function, block) {
                let argument = *edge_arguments(function, source, slot).get(position)?;
                let arm = resolve_cached(
                    function,
                    reaches,
                    argument,
                    merges + 1,
                    first_order_complete,
                    empty,
                )?;
                stores |= !matches!(arm, Charge::Nothing);
                arms.push(arm);
            }
            // Every arm storing nothing is a merge worth building only if some
            // arm stores something; otherwise the contribution is conduction and
            // adding a parameter for it would be noise in the graph.
            stores.then_some(Charge::Merge { block, arms })
        }
        _ => None,
    }
}

fn materialise_charge(
    function: &mut CfgFunction,
    charge: &Charge,
    insertions: &mut Vec<(ValueId, ValueId)>,
) -> Option<ValueId> {
    match charge {
        Charge::Value(value) => Some(*value),
        Charge::HeldCoefficient { anchor, value } => {
            let held = push_value(
                function,
                CfgValueType::Real,
                CfgValueKind::Unary {
                    op: CfgUnaryOp::FreezeDerivative,
                    input: *value,
                },
            );
            insertions.push((*anchor, held));
            Some(held)
        }
        Charge::Nothing => None,
        Charge::Op { anchor, kind } => {
            let result = match &**kind {
                ChargeOp::Binary { op, left, right } => {
                    let left = materialise_operand(function, left, insertions);
                    let right = materialise_operand(function, right, insertions);
                    push_value(
                        function,
                        CfgValueType::Real,
                        CfgValueKind::Binary {
                            op: *op,
                            left,
                            right,
                        },
                    )
                }
                ChargeOp::Unary { op, input } => {
                    let input = materialise_operand(function, input, insertions);
                    push_value(
                        function,
                        CfgValueType::Real,
                        CfgValueKind::Unary { op: *op, input },
                    )
                }
            };
            insertions.push((*anchor, result));
            Some(result)
        }
        Charge::Merge { block, arms } => {
            // Depth first: an arm that is itself a merge has to own a parameter
            // before this one can name it on an edge.
            let mut arguments = Vec::with_capacity(arms.len());
            for arm in arms {
                let value = match materialise_charge(function, arm, insertions) {
                    Some(value) => value,
                    None => zero_constant(function),
                };
                arguments.push(value);
            }
            let parameter = push_value(function, CfgValueType::Real, CfgValueKind::BlockParameter);
            function.blocks[usize::from(*block)].params.push(parameter);
            for ((source, slot), argument) in
                edges_into(function, *block).into_iter().zip(arguments)
            {
                edge_arguments_mut(function, source, slot).push(argument);
            }
            Some(parameter)
        }
    }
}

/// An operand of a built operation, with "stores nothing" spelled as a zero.
fn materialise_operand(
    function: &mut CfgFunction,
    charge: &Charge,
    insertions: &mut Vec<(ValueId, ValueId)>,
) -> ValueId {
    match materialise_charge(function, charge, insertions) {
        Some(value) => value,
        None => zero_constant(function),
    }
}

/// Which arm of a terminator an edge leaves by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EdgeSlot {
    Jump,
    Then,
    Else,
}

/// Every edge into `block`, in a deterministic order: by source block id, then
/// then-arm before else-arm. Parameters and arguments are index-aligned, so this
/// order is the contract between resolution and construction.
fn edges_into(function: &CfgFunction, block: BlockId) -> Vec<(BlockId, EdgeSlot)> {
    let mut edges = Vec::new();
    for source in &function.blocks {
        match &source.terminator {
            CfgTerminator::Jump { target, .. } if *target == block => {
                edges.push((source.id, EdgeSlot::Jump));
            }
            CfgTerminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                if *then_target == block {
                    edges.push((source.id, EdgeSlot::Then));
                }
                if *else_target == block {
                    edges.push((source.id, EdgeSlot::Else));
                }
            }
            _ => {}
        }
    }
    edges
}

fn edge_arguments(function: &CfgFunction, source: BlockId, slot: EdgeSlot) -> &[ValueId] {
    match (&function.block(source).terminator, slot) {
        (CfgTerminator::Jump { args, .. }, EdgeSlot::Jump) => args,
        (CfgTerminator::Branch { then_args, .. }, EdgeSlot::Then) => then_args,
        (CfgTerminator::Branch { else_args, .. }, EdgeSlot::Else) => else_args,
        _ => &[],
    }
}

fn edge_arguments_mut(
    function: &mut CfgFunction,
    source: BlockId,
    slot: EdgeSlot,
) -> &mut Vec<ValueId> {
    match (&mut function.blocks[usize::from(source)].terminator, slot) {
        (CfgTerminator::Jump { args, .. }, EdgeSlot::Jump) => args,
        (CfgTerminator::Branch { then_args, .. }, EdgeSlot::Then) => then_args,
        (CfgTerminator::Branch { else_args, .. }, EdgeSlot::Else) => else_args,
        _ => unreachable!("edges_into only reports slots the terminator has"),
    }
}

fn owning_block(function: &CfgFunction, parameter: ValueId) -> Option<BlockId> {
    function
        .blocks
        .iter()
        .find(|block| block.params.contains(&parameter))
        .map(|block| block.id)
}

fn zero_constant(function: &mut CfgFunction) -> ValueId {
    if let Some(existing) = function
        .values
        .iter()
        .find(|value| matches!(value.kind, CfgValueKind::RealConstant(constant) if constant == 0.0))
    {
        return existing.id;
    }
    push_value(
        function,
        CfgValueType::Real,
        CfgValueKind::RealConstant(0.0),
    )
}

pub(crate) fn push_value(
    function: &mut CfgFunction,
    value_type: CfgValueType,
    kind: CfgValueKind,
) -> ValueId {
    let id = ValueId::from(function.values.len());
    function.values.push(CfgValue {
        id,
        value_type,
        kind,
    });
    id
}

/// What keeps a module's residual from being `F(x) + dQ(x)/dt` with every
/// `Q` a charge it contributes, the first such obstacle a proof meets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChargeSplitObstacle {
    /// The body does not lower to a CFG.
    Unlowered,
    /// A branch condition or a switch-branch form depends on a `ddt` value.
    DerivativeSteersControl,
    /// A readback, an event-state candidate, a timestep bound, a
    /// discontinuity, a noise magnitude or an analog task reads a `ddt`
    /// value, and would see the weighted numerical one.
    DerivativeObserved,
    /// Another operator with state takes a `ddt` value: a nested derivative.
    NestedDerivative,
    /// The body reads a branch current, which sees whatever the branch's
    /// `ddt` contributions evaluate to.
    FlowProbe,
    /// A residual reaches a `ddt` whose charge the walk cannot recover.
    UnrecoveredCharge,
    /// A `ddt` is scaled by a quantity that varies with bias, so its term is
    /// `k(x) dq/dt`, not the derivative of a charge.
    BiasScaledDerivative,
}

/// Result of checking the observed CFG during charge planning. This lives
/// only on the in-process compiled model. Persisted models and mismatched
/// artifact pairs must reproduce the proof from the canonical graph.
#[derive(Debug, Clone)]
pub struct OneStepProof {
    hir: smol_str::SmolStr,
    mir: smol_str::SmolStr,
    safe: bool,
}

impl OneStepProof {
    pub(crate) fn from_observed_graph(
        artifact: &super::CanonicalIrArtifact,
        graph: super::CfgModel,
    ) -> Self {
        Self {
            hir: artifact.hir_digest.clone(),
            mir: artifact.mir_digest.clone(),
            safe: lowered_charge_split_obstacle(artifact, graph, true, MergeReading::Chosen)
                .is_none(),
        }
    }

    fn matches(&self, artifact: &super::CanonicalIrArtifact) -> bool {
        self.hir == artifact.hir_digest && self.mir == artifact.mir_digest
    }
}

/// Call only after validating the model/artifact pair. The proof depends on
/// the HIR and MIR, including their observations, not the executable CFG.
pub(crate) fn validated_one_step_split(
    model: &crate::CompiledModel,
    artifact: &super::CanonicalIrArtifact,
) -> bool {
    match model.one_step_proof.as_ref() {
        Some(proof) if proof.matches(artifact) => proof.safe,
        _ => one_step_dae_split_safe(artifact),
    }
}

/// Prove that replacing each contributed derivative by its weighted charge
/// difference cannot change control, effects, state inputs or public readbacks.
/// Failure selects the ordinary companion formulation; it does not refuse the model.
pub(crate) fn one_step_dae_split_safe(artifact: &super::CanonicalIrArtifact) -> bool {
    charge_split_obstacle(artifact, true).is_none()
}

/// The first obstacle to the weighted F/Q split; `observed` also counts the
/// values a readback, a noise magnitude or a task observes.
fn charge_split_obstacle(
    artifact: &super::CanonicalIrArtifact,
    observed: bool,
) -> Option<ChargeSplitObstacle> {
    let Ok(cfg) = super::CfgModel::from_hir_with_observations(&artifact.hir, &artifact.mir) else {
        return Some(ChargeSplitObstacle::Unlowered);
    };
    lowered_charge_split_obstacle(artifact, cfg, observed, MergeReading::Chosen)
}

/// [`charge_split_obstacle`] of a lowered body. A branch-current read is an
/// obstacle only while some `ddt` remains in the body, when `observed` is
/// false and every `ddt` has been carried elsewhere (see
/// [`periodic_derivative_operators`]). Where `observed` is false, `reading`
/// says how a held coefficient's merges are read
/// ([`Schedule::value_classes_reading`](super::schedule::Schedule::value_classes_reading)).
fn lowered_charge_split_obstacle(
    artifact: &super::CanonicalIrArtifact,
    mut cfg: super::CfgModel,
    observed: bool,
    reading: MergeReading,
) -> Option<ChargeSplitObstacle> {
    let reaches = values_reaching_a_ddt(&cfg.function);
    let reaches_ddt = |id: ValueId| reaches[usize::from(id)];
    if cfg.function.blocks.iter().any(|block| {
        matches!(
            block.terminator, CfgTerminator::Branch { condition, .. } if reaches_ddt(condition)
        )
    }) || cfg.activations.iter().flatten().copied().any(reaches_ddt)
    {
        return Some(ChargeSplitObstacle::DerivativeSteersControl);
    }
    if observed
        && cfg
            .event_state_candidates
            .iter()
            .chain(&cfg.observation_roots)
            .chain(cfg.timestep_bound.iter())
            .chain(cfg.discontinuity.iter())
            .copied()
            .any(reaches_ddt)
    {
        return Some(ChargeSplitObstacle::DerivativeObserved);
    }
    // Noise magnitudes are retained separately from the deterministic residual.
    // Their inputs must see the physical derivative, never the doubled DDT rule.
    let noise_reads_ddt = cfg.noise.iter().any(|source| {
        [source.active, source.psd]
            .into_iter()
            .chain(source.exponent)
            .chain(source.table.iter().copied())
            .any(reaches_ddt)
    }) || cfg.noise_processes.iter().any(|process| {
        [process.active, process.psd]
            .into_iter()
            .chain(process.exponent)
            .chain(process.table.iter().copied())
            .chain(
                process
                    .site
                    .iter()
                    .flat_map(|site| std::iter::once(site.psd).chain(site.exponent)),
            )
            .any(reaches_ddt)
    });
    if observed && noise_reads_ddt {
        return Some(ChargeSplitObstacle::DerivativeObserved);
    }
    for value in &cfg.function.values {
        let kind = &value.kind;
        // A nested derivative has no first-order Q projection. A derivative
        // fed to another state operator or a task would observe the doubled
        // numerical value rather than merely contributing it to an equation.
        if kind.operands().into_iter().any(reaches_ddt) {
            if kind.state_site().is_some() {
                return Some(ChargeSplitObstacle::NestedDerivative);
            }
            if observed
                && matches!(
                    kind,
                    CfgValueKind::AnalogFileOpen { .. }
                        | CfgValueKind::AnalogTask(_)
                        | CfgValueKind::AnalogCounter { .. }
                )
            {
                return Some(ChargeSplitObstacle::DerivativeObserved);
            }
        }
        if matches!(
            kind,
            CfgValueKind::BranchFlow(_) | CfgValueKind::ContributedCurrent { .. }
        ) && (observed || reaches.iter().any(|reached| *reached))
        {
            return Some(ChargeSplitObstacle::FlowProbe);
        }
    }
    let (charges, complete) = recover_stored_charges(&mut cfg.function, &cfg.residuals);
    if !complete
        || cfg
            .residuals
            .iter()
            .zip(charges)
            .any(|(residual, charge)| reaches_ddt(*residual) && charge.is_none())
    {
        return Some(ChargeSplitObstacle::UnrecoveredCharge);
    }
    let scopes: Vec<_> = artifact
        .mir
        .parameters
        .iter()
        .map(|parameter| parameter.scope)
        .collect();
    let schedule = super::schedule::schedule_with_parameter_scopes(&cfg.function, &scopes);
    // A conditional contribution can select between rates without an
    // explicit multiplier. Its implicit gain (zero on an inactive arm)
    // obeys the same rule as a conditional expression multiplying ddt.
    if reading == MergeReading::Chosen && (!observed || !artifact.metadata.terminal_charges()) {
        use super::schedule::InvalidationClass::Temperature;
        for block in &cfg.function.blocks {
            let guarded = schedule.blocks[usize::from(block.id)] > Temperature
                || matches!(block.terminator, CfgTerminator::Branch { condition, .. }
                    if schedule.class(condition) > Temperature);
            // Charge recovery appended one parameter per recovered merge,
            // after the original graph whose length `reaches` records.
            let merges_charge = |target| {
                cfg.function
                    .block(target)
                    .params
                    .last()
                    .is_some_and(|&parameter| usize::from(parameter) >= reaches.len())
            };
            if guarded
                && match block.terminator {
                    CfgTerminator::Jump { target, .. } => merges_charge(target),
                    CfgTerminator::Branch {
                        then_target,
                        else_target,
                        ..
                    } => merges_charge(then_target) || merges_charge(else_target),
                    _ => false,
                }
            {
                return Some(ChargeSplitObstacle::BiasScaledDerivative);
            }
        }
    }
    // OneStep's split (`observed`) also holds a coefficient to the guards it
    // sits under. Harmonic balance and the transient's row integration ask
    // only whether its value moves with bias: `TYPE * ddt(QD)` inside
    // `if (Mode == FWD)` is the derivative of the charge `TYPE * QD` on every
    // evaluation that takes that arm.
    let values =
        (!observed).then(|| schedule.value_classes_reading(&cfg.function, &scopes, reading));
    let frozen_varies = cfg.function.values.iter().any(|value| {
        let CfgValueKind::Unary {
            op: CfgUnaryOp::FreezeDerivative,
            input,
        } = value.kind
        else {
            return false;
        };
        let class = match &values {
            Some(values) => values[usize::from(input)],
            None => schedule.class(value.id),
        };
        class > super::schedule::InvalidationClass::Temperature
    });
    frozen_varies.then_some(ChargeSplitObstacle::BiasScaledDerivative)
}

/// The `ddt` operators harmonic balance carries as unknowns of their own, or
/// the obstacle no choice of them removes.
///
/// Harmonic balance can give any `ddt` site two waveforms, its input `u` and
/// its output `y`, tied by `Y = jkω U` at every harmonic; the residual then
/// reads `y` as an ordinary input. That is exact for every shape of `ddt`,
/// but each carried site costs the solver unknowns and samples, so a site is
/// carried only when the residual is not `F(x, y) + dQ(x, y)/dt` without it:
///
/// * its value steers a branch condition or a topology activation;
/// * another operator with state reads it (the inner `ddt` of a nested
///   derivative);
/// * the body reads a branch current, which sees every `ddt` contributed to
///   the branch (then every site is carried);
/// * it reaches an equation whose charge the walk cannot recover (then every
///   site reaching that equation is carried), or a quantity that varies with
///   bias scales it.
///
/// The answer is checked, not trusted: with the carried sites replaced by
/// opaque inputs, the charge-split proof of the residual alone (what a
/// readback, a noise magnitude or a task makes of a `ddt` value does not
/// enter it) must find no obstacle. An empty list means the residual is already
/// `F(x) + dQ(x)/dt`.
///
/// `reading` says whether a coefficient that routes a charge by operating
/// mode ([`MergeReading::Routing`]) scales it by a quantity that varies with
/// bias. Only the compact-model terminal routing convention treats the
/// selected charge as belonging to a different row after a mode switch.
#[cfg(any(feature = "rust-codegen", all(test, feature = "native")))]
pub(crate) fn periodic_derivative_operators(
    artifact: &super::CanonicalIrArtifact,
    reading: MergeReading,
) -> Result<Vec<super::ExprId>, ChargeSplitObstacle> {
    let Ok(cfg) = super::CfgModel::from_hir_with_observations(&artifact.hir, &artifact.mir) else {
        return Err(ChargeSplitObstacle::Unlowered);
    };
    lowered_periodic_derivative_operators(artifact, &cfg, reading)
}

/// [`periodic_derivative_operators`] of `artifact`'s lowered body `cfg`.
pub(crate) fn lowered_periodic_derivative_operators(
    artifact: &super::CanonicalIrArtifact,
    cfg: &super::CfgModel,
    reading: MergeReading,
) -> Result<Vec<super::ExprId>, ChargeSplitObstacle> {
    use std::collections::BTreeSet;
    if lowered_charge_split_obstacle(artifact, cfg.clone(), false, reading).is_none() {
        return Ok(Vec::new());
    }
    let incoming = block_parameter_arguments(&cfg.function);
    let everything: BTreeSet<super::ExprId> = cfg
        .function
        .values
        .iter()
        .filter_map(|value| match value.kind {
            CfgValueKind::Ddt { operator, .. } => Some(operator),
            _ => None,
        })
        .collect();
    let reached_from = |roots: &mut dyn Iterator<Item = ValueId>| {
        derivatives_reached(&cfg.function, &incoming, roots)
    };
    let mut carried: BTreeSet<super::ExprId> = BTreeSet::new();
    // Control: a branch condition or an activation.
    carried.extend(reached_from(
        &mut cfg
            .function
            .blocks
            .iter()
            .filter_map(|block| match block.terminator {
                CfgTerminator::Branch { condition, .. } => Some(condition),
                _ => None,
            })
            .chain(cfg.activations.iter().flatten().copied()),
    ));
    // The inner site of a nested derivative.
    carried.extend(reached_from(
        &mut cfg
            .function
            .values
            .iter()
            .filter(|value| value.kind.state_site().is_some())
            .flat_map(|value| value.kind.operands()),
    ));
    if cfg.function.values.iter().any(|value| {
        matches!(
            value.kind,
            CfgValueKind::BranchFlow(_) | CfgValueKind::ContributedCurrent { .. }
        )
    }) {
        carried.clone_from(&everything);
    }
    let scopes: Vec<_> = artifact
        .mir
        .parameters
        .iter()
        .map(|parameter| parameter.scope)
        .collect();
    loop {
        let held = holding_derivatives(cfg, &carried);
        let Some(obstacle) = lowered_charge_split_obstacle(artifact, held.clone(), false, reading)
        else {
            return Ok(carried.into_iter().collect());
        };
        // Every site of an equation whose charge is unrecovered, and every
        // site a quantity that varies with bias scales.
        let reaches = values_reaching_a_ddt(&held.function);
        let schedule = super::schedule::schedule_with_parameter_scopes(&held.function, &scopes)
            .value_classes_reading(&held.function, &scopes, reading);
        let held_incoming = block_parameter_arguments(&held.function);
        let mut more = BTreeSet::new();
        for &residual in &held.residuals {
            if !reaches[usize::from(residual)] {
                continue;
            }
            let mut complete = true;
            let charge = resolve_charge(&held.function, &reaches, residual, 0, &mut complete);
            let scaled: Vec<ValueId> = match &charge {
                Some(charge) if complete => charge
                    .held_coefficients()
                    .into_iter()
                    .filter(|&(_, value)| {
                        schedule[usize::from(value)]
                            > super::schedule::InvalidationClass::Temperature
                    })
                    .map(|(anchor, _)| anchor)
                    .collect(),
                _ => vec![residual],
            };
            more.extend(derivatives_reached(
                &held.function,
                &held_incoming,
                &mut scaled.into_iter(),
            ));
        }
        let before = carried.len();
        carried.extend(more);
        if carried.len() == before {
            if carried == everything {
                return Err(obstacle);
            }
            carried.clone_from(&everything);
        }
    }
}

/// The `ddt` sites a transient keeps a history for one by one, given the
/// sites harmonic balance carries; `None` when the residual is not
/// `F(x, y) + dQ(x, y)/dt` with them held, and every site keeps its own.
///
/// ngspice integrates an OSDI device's reactive residual per equation row:
/// the model reports each row's summed charge and its Jacobian, and the
/// history, the companion current and the truncation error are the row's.
/// Which `ddt` carried which part of that charge does not matter there, and
/// a model that routes one charge to different terminals by operating mode
/// (EKV 2.6's `QD` and `QS`) integrates each terminal's charge, not the
/// operand's. A `ddt` can take part if its value is the derivative of a
/// charge the residual contributes. The sites kept are the carried ones
/// (a value that steers control,
/// feeds another stateful operator, sits beside a branch-current probe or is
/// not a contributed charge's derivative) and every site whose value a
/// readback, an event-state candidate, a timestep bound, a discontinuity, a
/// noise magnitude or an analog task reads: each of those sees the
/// operator's own value. `readbacks` are the values the model reports. `cfg`
/// must be the body before any charge recovery, whose held coefficients the
/// proof would otherwise count. A coefficient that routes a charge by
/// operating mode ([`MergeReading::Routing`]) belongs to the row charge.
/// The rate can also retain a separate site history for readbacks.
pub(crate) fn per_site_derivative_operators(
    artifact: &super::CanonicalIrArtifact,
    cfg: &super::CfgModel,
    carried: &[super::ExprId],
    readbacks: &[ValueId],
) -> Option<DerivativeHistories> {
    let incoming = block_parameter_arguments(&cfg.function);
    let mut roots: Vec<ValueId> = cfg
        .event_state_candidates
        .iter()
        .chain(readbacks)
        .chain(cfg.timestep_bound.iter())
        .chain(cfg.discontinuity.iter())
        .copied()
        .collect();
    for source in &cfg.noise {
        roots.extend([source.active, source.psd]);
        roots.extend(source.exponent);
        roots.extend(source.table.iter().copied());
    }
    for process in &cfg.noise_processes {
        roots.extend([process.active, process.psd]);
        roots.extend(process.exponent);
        roots.extend(process.table.iter().copied());
        if let Some(site) = &process.site {
            roots.push(site.psd);
            roots.extend(site.exponent);
        }
    }
    for value in &cfg.function.values {
        if matches!(
            value.kind,
            CfgValueKind::AnalogFileOpen { .. }
                | CfgValueKind::AnalogTask(_)
                | CfgValueKind::AnalogCounter { .. }
        ) {
            roots.extend(value.kind.operands());
        }
    }
    let mut held: BTreeSet<super::ExprId> = carried.iter().copied().collect();
    let mut observed = BTreeSet::new();
    for site in derivatives_reached(&cfg.function, &incoming, &mut roots.into_iter()) {
        if !held.contains(&site) {
            observed.insert(site);
        }
    }
    // A compact-model report needs the authored rate even when the row
    // needs the derivative of its routed total. Neither history replaces
    // the other. Restrict this split to sites a switch actually routes.
    if artifact.metadata.terminal_charges() && !observed.is_empty() {
        let switched =
            lowered_periodic_derivative_operators(artifact, cfg, MergeReading::Chosen).ok()?;
        held.extend(
            observed
                .iter()
                .copied()
                .filter(|site| !switched.contains(site)),
        );
        observed.retain(|site| !held.contains(site));
    } else {
        held.append(&mut observed);
    }
    lowered_charge_split_obstacle(
        artifact,
        holding_derivatives(cfg, &held),
        false,
        MergeReading::Routing,
    )
    .is_none()
    .then_some(DerivativeHistories { held, observed })
}

pub(crate) struct DerivativeHistories {
    /// Keep these original derivatives in both the equations and reports.
    pub held: BTreeSet<super::ExprId>,
    /// Keep the original history for reporting only. The equations use a
    /// second, independently integrated row history.
    pub observed: BTreeSet<super::ExprId>,
}

/// Recover the conduction part of a proven linear-in-ddt residual without
/// editing the shared expression. A diagnostic may still need all of it.
/// Only sums, signs and merges can carry both conduction and a rate. The
/// charge proof has already excluded every other non-linear use.
fn conduction(function: &CfgFunction, reaches: &[bool], value: ValueId) -> Charge {
    if !reaches[usize::from(value)] {
        return Charge::Value(value);
    }
    let project = |v| conduction(function, reaches, v);
    let op = |kind| Charge::Op {
        anchor: value,
        kind: Box::new(kind),
    };
    let negate = |input| {
        op(ChargeOp::Unary {
            op: CfgUnaryOp::Neg,
            input,
        })
    };
    match function.value(value).kind {
        CfgValueKind::Binary {
            op: kind,
            left,
            right,
        } => match (kind, project(left), project(right)) {
            (CfgBinaryOp::Add | CfgBinaryOp::Sub, left, Charge::Nothing) => left,
            (CfgBinaryOp::Sub, Charge::Nothing, right) => negate(right),
            (CfgBinaryOp::Add, Charge::Nothing, right) => right,
            (_, Charge::Nothing, _) | (_, _, Charge::Nothing) => Charge::Nothing,
            (_, left, right) => op(ChargeOp::Binary {
                op: kind,
                left,
                right,
            }),
        },
        CfgValueKind::Unary {
            op: CfgUnaryOp::Neg,
            input,
        } => match project(input) {
            Charge::Nothing => Charge::Nothing,
            input => negate(input),
        },
        CfgValueKind::BlockParameter => {
            let block = owning_block(function, value).expect("proven charge merge");
            let position = function
                .block(block)
                .params
                .iter()
                .position(|&v| v == value)
                .unwrap();
            let arms = edges_into(function, block)
                .into_iter()
                .map(|(source, slot)| project(edge_arguments(function, source, slot)[position]))
                .collect();
            Charge::Merge { block, arms }
        }
        _ => Charge::Nothing,
    }
}

pub(crate) fn project_conduction(
    function: &mut CfgFunction,
    residuals: &mut [ValueId],
    held: &BTreeSet<super::ExprId>,
    observed: &BTreeSet<super::ExprId>,
) -> Vec<usize> {
    let unobserved = function
        .values
        .iter()
        .filter_map(|value| match value.kind {
            CfgValueKind::Ddt { operator, .. } if !observed.contains(&operator) => Some(operator),
            _ => None,
        })
        .collect();
    let shared = values_reaching_a_ddt_holding(function, &unobserved);
    let reaches = values_reaching_a_ddt_holding(function, held);
    let mut affected = Vec::new();
    let mut insertions = Vec::new();
    for (index, residual) in residuals.iter_mut().enumerate() {
        if !shared[usize::from(*residual)] {
            continue;
        }
        affected.push(index);
        let projected = conduction(function, &reaches, *residual);
        *residual = materialise_operand(function, &projected, &mut insertions);
    }
    apply_insertions(function, &insertions);
    affected
}

/// Takes every `ddt` outside `held` out of the residuals it contributes to,
/// for a transient that integrates those sites' charges on their rows.
///
/// The removed value does not stay behind as a zero: the optimizer rightly
/// refuses to fold `x * 0`, which is NaN for an infinite `x`, and does not
/// merge a merge of zeros, so a zero the residual still carried would keep
/// its arithmetic and stamp every equation it reached. Instead a product or
/// quotient of a removed value is removed with it, a sum or difference keeps
/// its other operand, and a merge whose arms are all removed or zero is
/// removed; a residual that is removed becomes the constant zero. That is the
/// algebra of moving a term, not of evaluating `x * 0`: every removed site's
/// value reaches only residuals (`per_site_derivative_operators`), and the
/// row charges carry the same coefficients, so a non-finite one still
/// surfaces there. `residuals` are every root that names a residual.
#[cfg(any(feature = "native", feature = "wasm-jit", feature = "rust-codegen"))]
pub(crate) fn remove_row_integrated_derivatives<'a>(
    function: &mut CfgFunction,
    held: &BTreeSet<super::ExprId>,
    residuals: impl IntoIterator<Item = &'a mut ValueId>,
) {
    let incoming = block_parameter_arguments(function);
    let mut removed = vec![false; function.values.len()];
    let zero: Vec<bool> = function
        .values
        .iter()
        .map(|value| matches!(value.kind, CfgValueKind::RealConstant(constant) if constant == 0.0))
        .collect();
    loop {
        let mut changed = false;
        for value in &function.values {
            let index = usize::from(value.id);
            if removed[index] {
                continue;
            }
            let gone = |id: &ValueId| removed[usize::from(*id)];
            let nothing = |id: &ValueId| gone(id) || zero[usize::from(*id)];
            let now = match &value.kind {
                CfgValueKind::Ddt { operator, .. } => !held.contains(operator),
                CfgValueKind::Binary {
                    op: CfgBinaryOp::Mul,
                    left,
                    right,
                } => gone(left) || gone(right),
                CfgValueKind::Binary {
                    op: CfgBinaryOp::Div,
                    left,
                    ..
                } => gone(left),
                CfgValueKind::Binary {
                    op: CfgBinaryOp::Add | CfgBinaryOp::Sub,
                    left,
                    right,
                } => (gone(left) || gone(right)) && nothing(left) && nothing(right),
                CfgValueKind::Unary {
                    op: CfgUnaryOp::Neg,
                    input,
                } => gone(input),
                CfgValueKind::BlockParameter => incoming
                    .get(&value.id)
                    .is_some_and(|args| args.iter().any(gone) && args.iter().all(nothing)),
                _ => false,
            };
            if now {
                removed[index] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // The additive identities the optimizer folds for every input: `x + -0`
    // and `x - +0`.
    let negative_zero = push_value(
        function,
        CfgValueType::Real,
        CfgValueKind::RealConstant(-0.0),
    );
    let positive_zero = push_value(
        function,
        CfgValueType::Real,
        CfgValueKind::RealConstant(0.0),
    );
    removed.resize(function.values.len(), false);
    let gone = |id: ValueId| removed[usize::from(id)];
    for value in &mut function.values {
        if gone(value.id) {
            // A merge keeps its place among its block's parameters, and dies
            // once nothing reads it.
            if !matches!(value.kind, CfgValueKind::BlockParameter) {
                value.kind = CfgValueKind::RealConstant(0.0);
            }
            continue;
        }
        let CfgValueKind::Binary { op, left, right } = value.kind else {
            continue;
        };
        value.kind = match (op, gone(left), gone(right)) {
            (CfgBinaryOp::Add, true, false) => CfgValueKind::Binary {
                op,
                left: negative_zero,
                right,
            },
            (CfgBinaryOp::Add, false, true) => CfgValueKind::Binary {
                op,
                left,
                right: negative_zero,
            },
            (CfgBinaryOp::Sub, false, true) => CfgValueKind::Binary {
                op,
                left,
                right: positive_zero,
            },
            (CfgBinaryOp::Sub, true, false) => CfgValueKind::Unary {
                op: CfgUnaryOp::Neg,
                input: right,
            },
            _ => continue,
        };
    }
    // A removed merge's arguments, and every residual that is removed, read
    // the constant zero instead.
    let params: Vec<Vec<ValueId>> = function
        .blocks
        .iter()
        .map(|block| block.params.clone())
        .collect();
    for block in &mut function.blocks {
        let edges: Vec<(BlockId, &mut Vec<ValueId>)> = match &mut block.terminator {
            CfgTerminator::Jump { target, args } => vec![(*target, args)],
            CfgTerminator::Branch {
                then_target,
                then_args,
                else_target,
                else_args,
                ..
            } => vec![(*then_target, then_args), (*else_target, else_args)],
            _ => Vec::new(),
        };
        for (target, args) in edges {
            for (param, argument) in params[usize::from(target)].iter().zip(args.iter_mut()) {
                if gone(*param) {
                    *argument = positive_zero;
                }
            }
        }
    }
    for residual in residuals {
        if gone(*residual) {
            *residual = positive_zero;
        }
    }
}

/// Makes each contribution integrate its own charge, as a model written with
/// one `ddt` per contribution does: every `ddt` outside `held` leaves the
/// residuals ([`remove_row_integrated_derivatives`]), and each residual that
/// carried a share of their charges gains one `ddt` of its whole charge,
/// owned by `lane(n)` for the `n`-th such residual in residual order. Its
/// history is the contribution's, so a coefficient that moves a charge from
/// one contribution to another across a step moves the charge, and the
/// companion's ordinary state machinery integrates it.
///
/// The charges are those [`row_charges_holding`] recovers, returned per
/// residual: `None` where any residual a removed `ddt` reaches has none.
/// They read only the removed operands' inputs, so the removal leaves every
/// one of them as it was.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) fn integrate_row_charges(
    function: &mut CfgFunction,
    residuals: &mut [ValueId],
    held: &BTreeSet<super::ExprId>,
    observed: &BTreeSet<super::ExprId>,
    lane: impl Fn(usize) -> super::ExprId,
) -> Option<Vec<Option<ValueId>>> {
    let charges = row_charges_holding(function, residuals, held)?;
    let exit = function
        .blocks
        .iter()
        .position(|block| matches!(block.terminator, CfgTerminator::Return))?;
    if observed.is_empty() {
        remove_row_integrated_derivatives(function, held, residuals.iter_mut());
    } else {
        project_conduction(function, residuals, held, observed);
        remove_row_integrated_derivatives(
            function,
            &held.union(observed).copied().collect(),
            residuals.iter_mut(),
        );
    }
    let mut lanes = 0;
    for (residual, charge) in residuals.iter_mut().zip(&charges) {
        let Some(charge) = *charge else {
            continue;
        };
        let derivative = push_value(
            function,
            CfgValueType::Real,
            CfgValueKind::Ddt {
                operator: lane(lanes),
                input: charge,
            },
        );
        let sum = push_value(
            function,
            CfgValueType::Real,
            CfgValueKind::Binary {
                op: CfgBinaryOp::Add,
                left: *residual,
                right: derivative,
            },
        );
        function.blocks[exit].instructions.extend([
            CfgInstruction { result: derivative },
            CfgInstruction { result: sum },
        ]);
        *residual = sum;
        lanes += 1;
    }
    Some(charges)
}

/// The `ddt` operators whose values reach any of `roots`, through operands
/// and the arguments a merge chooses among.
fn derivatives_reached(
    function: &CfgFunction,
    incoming: &HashMap<ValueId, Vec<ValueId>>,
    roots: &mut dyn Iterator<Item = ValueId>,
) -> Vec<super::ExprId> {
    let mut seen = vec![false; function.values.len()];
    let mut pending: Vec<ValueId> = roots.collect();
    let mut found = Vec::new();
    while let Some(id) = pending.pop() {
        let index = usize::from(id);
        if std::mem::replace(&mut seen[index], true) {
            continue;
        }
        match &function.value(id).kind {
            CfgValueKind::Ddt { operator, input } => {
                found.push(*operator);
                pending.push(*input);
            }
            CfgValueKind::BlockParameter => {
                pending.extend(incoming.get(&id).into_iter().flatten().copied());
            }
            kind => pending.extend(kind.operands()),
        }
    }
    found
}

/// The `ddt` operators whose charge holds the value of other `ddt`s, each
/// with those others.
pub(crate) fn nested_derivatives(
    cfg: &super::CfgModel,
) -> Vec<(super::ExprId, Vec<super::ExprId>)> {
    let incoming = block_parameter_arguments(&cfg.function);
    cfg.function
        .values
        .iter()
        .filter_map(|value| {
            let CfgValueKind::Ddt { operator, input } = value.kind else {
                return None;
            };
            let rates = derivatives_reached(&cfg.function, &incoming, &mut std::iter::once(input));
            (!rates.is_empty()).then_some((operator, rates))
        })
        .collect()
}

/// What a value is formed from by arithmetic alone, as far as the next `ddt`.
#[derive(Debug, Default)]
pub(crate) struct FormedFrom {
    /// The nodes whose potentials it holds.
    pub(crate) nodes: Vec<super::NodeId>,
    /// The `ddt` operators whose values it holds.
    pub(crate) rates: Vec<super::ExprId>,
}

/// What `root` is formed from. An operator with a state of its own ends the
/// walk: what it leaves of a rate is not in the module's text.
fn formed_from(
    function: &CfgFunction,
    incoming: &HashMap<ValueId, Vec<ValueId>>,
    root: ValueId,
) -> FormedFrom {
    let mut seen = vec![false; function.values.len()];
    let mut pending = vec![root];
    let mut found = FormedFrom::default();
    while let Some(id) = pending.pop() {
        if std::mem::replace(&mut seen[usize::from(id)], true) {
            continue;
        }
        match &function.value(id).kind {
            CfgValueKind::Ddt { operator, .. } if !found.rates.contains(operator) => {
                found.rates.push(*operator);
            }
            CfgValueKind::NodePotential(node) if !found.nodes.contains(node) => {
                found.nodes.push(*node);
            }
            CfgValueKind::BlockParameter => {
                pending.extend(incoming.get(&id).into_iter().flatten().copied());
            }
            CfgValueKind::Select {
                then_value,
                else_value,
                ..
            } => pending.extend([*then_value, *else_value]),
            kind @ (CfgValueKind::Unary { .. }
            | CfgValueKind::Binary { .. }
            | CfgValueKind::SumProductsDiv { .. }) => pending.extend(kind.operands()),
            _ => {}
        }
    }
    found
}

/// What the operand of each `ddt` of `cfg` is formed from, and what each of
/// the contributions `potentials` sets its branch to.
pub(crate) fn rate_flow(
    cfg: &super::CfgModel,
    potentials: &[usize],
) -> (Vec<(super::ExprId, FormedFrom)>, Vec<(usize, FormedFrom)>) {
    let function = &cfg.function;
    let incoming = block_parameter_arguments(function);
    let operands = (function.values.iter())
        .filter_map(|value| {
            let CfgValueKind::Ddt { operator, input } = value.kind else {
                return None;
            };
            Some((operator, formed_from(function, &incoming, input)))
        })
        .collect();
    let voltages = (potentials.iter())
        .map(|&index| {
            (
                index,
                formed_from(function, &incoming, cfg.residuals[index]),
            )
        })
        .collect();
    (operands, voltages)
}

/// `cfg` with every `ddt` of `carried` read as an opaque input, which varies
/// with bias and stores no charge: the residual as harmonic balance samples it
/// with those sites' outputs supplied.
fn holding_derivatives(
    cfg: &super::CfgModel,
    carried: &std::collections::BTreeSet<super::ExprId>,
) -> super::CfgModel {
    let mut held = cfg.clone();
    for value in &mut held.function.values {
        if let CfgValueKind::Ddt { operator, .. } = value.kind
            && carried.contains(&operator)
        {
            value.kind = CfgValueKind::EvaluationInput(u32::MAX);
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use super::one_step_dae_split_safe;
    use crate::VerilogACompiler;

    #[cfg(feature = "rust-codegen")]
    #[test]
    fn output_visibility_follows_the_declaration_not_the_slot_name() {
        let source = r#"
            module leaf(p); inout p; electrical p;
                (* desc="child" *) real reported;
                analog begin reported=V(p); I(p)<+reported; end
            endmodule
            module top(p); inout p; electrical p;
                (* units="V" *) real __guard1, \y@d0 , __rspice_h0_reported;
                real scratch;
                leaf stage(p);
                analog begin
                    scratch=V(p); __guard1=scratch; \y@d0 =scratch+2;
                    __rspice_h0_reported=scratch*3;
                end
            endmodule
        "#;
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir_module(source, Some("top"))
            .unwrap();
        let variables = &artifact.hir.variables;
        assert_eq!(
            super::reported_variables(&artifact)
                .into_iter()
                .map(|index| variables[index].name.as_str())
                .collect::<Vec<_>>(),
            ["__guard1", "y@d0", "__rspice_h0_reported"]
        );
        assert!(variables.iter().any(|variable| {
            variable
                .output
                .as_ref()
                .is_some_and(|output| output.flattened && output.description == "child")
        }));
    }

    #[test]
    fn a_one_step_proof_is_local_to_its_validated_input_graphs() {
        let compiler = VerilogACompiler::default();
        let load = |body: &str| {
            compiler
                .compile_runtime(
                    &format!(
                        "module proof(p); inout p; electrical p; analog begin {body} end endmodule"
                    ),
                    None,
                )
                .unwrap()
        };
        let mut safe = load("I(p)<+ddt(V(p));");
        let observed = load("$bound_step(abs(ddt(V(p)))+1); I(p)<+V(p);");
        let proof = safe.model.one_step_proof.as_ref().unwrap();
        assert!(proof.matches(&safe.canonical_ir));
        assert!(!proof.matches(&observed.canonical_ir));
        for report in [&safe, &observed] {
            assert_eq!(
                report.model.one_step_proof.as_ref().unwrap().safe,
                one_step_dae_split_safe(&report.canonical_ir)
            );
        }
        safe.model.one_step_proof = observed.model.one_step_proof;
        assert!(super::validated_one_step_split(
            &safe.model,
            &safe.canonical_ir
        ));
        let bytes = serde_json::to_vec(&safe.model).unwrap();
        let restored: crate::CompiledModel = serde_json::from_slice(&bytes).unwrap();
        assert!(restored.one_step_proof.is_none());
        assert!(super::validated_one_step_split(
            &restored,
            &safe.canonical_ir
        ));
    }

    #[cfg(all(feature = "native", feature = "wasm-jit"))]
    #[test]
    fn one_step_proof_is_carried_by_native_and_wasm_images() {
        for (source, safe) in [
            (
                include_str!("../../tests/fixtures/distinct_integration_rules.va"),
                true,
            ),
            (
                "module effect(p,n); inout p,n; electrical p,n; analog begin $bound_step(abs(ddt(V(p,n)))+1); I(p,n)<+V(p,n); end endmodule",
                false,
            ),
        ] {
            let report = VerilogACompiler::default()
                .compile_runtime(source, None)
                .unwrap();
            let wasm =
                crate::wasm_jit::compile_model_value_module(&report.model, &report.canonical_ir)
                    .unwrap();
            let executable =
                crate::wasm_jit::WasmJitExecutable::from_artifact(&report.model, &wasm).unwrap();
            assert_eq!(executable.one_step_dae_split_safe(), safe);
            let device = crate::device::VerilogADevice::try_new_with_canonical_ir(
                "proof",
                report.model,
                &report.canonical_ir,
                &[1, 0],
            )
            .unwrap();
            assert_eq!(device.one_step_dae_split_safe(), safe);
        }
    }

    /// Harmonic balance carries exactly the `ddt` sites the residual cannot
    /// read as the derivative of a contributed charge, by the slot their
    /// instructions address.
    #[test]
    fn harmonic_balance_carries_only_the_derivatives_outside_the_charge_form() {
        for (body, carried) in [
            ("I(p,n)<+2*V(p,n)+ddt(V(p,n)*V(p,n));", 0),
            ("I(p,n)<+k*ddt(V(p,n));", 0),
            ("I(p,n)<+(V(p,n)>0?2.0:4.0)*ddt(V(p,n));", 1),
            ("I(p,n)<+ddt((V(p,n)>0?2.0:4.0)*V(p,n));", 0),
            ("I(p,n)<+V(p,n)*ddt(V(p,n));", 1),
            ("I(p,n)<+V(p,n)*ddt(V(p,n))+ddt(2*V(p,n));", 1),
            ("I(p,n)<+ddt(ddt(V(p,n)));", 1),
            ("I(p,n)<+ddt(V(p,n))+sin(ddt(3*V(p,n)));", 2),
            ("if(ddt(V(p,n))>0) I(p,n)<+V(p,n);", 1),
            // A branch current read after the branch's contributions is the
            // sum of them, recomputed: the charge stays recoverable.
            ("I(p,n)<+ddt(V(p,n)); I(n)<+I(p,n);", 0),
        ] {
            let source = format!(
                "module m(p,n); inout p,n; electrical p,n; parameter real k=2; \
                 analog begin {body} end endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, None)
                .unwrap();
            let slots = report
                .model
                .periodic_derivative_slots()
                .unwrap_or_else(|| panic!("{body}: harmonic balance must carry it"));
            assert_eq!(slots.len(), carried, "{body}: {slots:?}");
            let device = crate::device::VerilogADevice::try_new_with_canonical_ir(
                "carried",
                report.model.clone(),
                &report.canonical_ir,
                &[1, 0],
            )
            .unwrap();
            let sites = device.periodic_operator_sites();
            assert_eq!(sites.len(), carried, "{body}: {sites:?}");
        }
    }

    #[test]
    fn one_step_proof_covers_equations_effects_and_observed_values() {
        for (body, safe) in [
            ("I(p,n)<+2*V(p,n)+ddt(V(p,n)*V(p,n));", true),
            ("I(p,n)<+k*ddt(V(p,n));", true),
            ("if(k>0) I(p,n)<+ddt(V(p,n));", true),
            ("I(p,n)<+(V(p,n)>0?2.0:4.0)*ddt(V(p,n));", false),
            ("I(p,n)<+V(p,n)*ddt(V(p,n));", false),
            ("I(p,n)<+ddt(V(p,n))*ddt(V(p,n));", false),
            ("I(p,n)<+ddt(ddt(V(p,n)));", false),
            ("I(p,n)<+ddt(V(p,n))+sin(ddt(V(p,n)));", false),
            ("if(ddt(V(p,n))>0) I(p,n)<+V(p,n);", false),
            ("I(p,n)<+idt(V(p,n),2)+ddt(V(p,n));", true),
            ("I(p,n)<+idt(ddt(V(p,n)),2);", false),
            (
                "I(p,n)<+ddx(idt(V(p,n),V(p,n)*V(p,n)),V(p,n))+ddt(V(p,n));",
                true,
            ),
            ("I(p,n)<+ddx(idt(ddt(V(p,n)),2),V(p,n));", false),
            (
                "I(p,n)<+ddx(idtmod(V(p,n),2,V(p,n),0.25),V(p,n))+ddt(V(p,n));",
                true,
            ),
            ("I(p,n)<+white_noise(1e-12,\"n\")+ddt(V(p,n));", true),
            ("I(p,n)<+white_noise(abs(ddt(V(p,n))),\"n\");", false),
            (
                "I(p,n)<+flicker_noise(1e-12,abs(ddt(V(p,n))),\"n\");",
                false,
            ),
            ("$bound_step(abs(ddt(V(p,n)))+1); I(p,n)<+V(p,n);", false),
            ("$finish(ddt(V(p,n))); I(p,n)<+V(p,n);", false),
            ("observed=ddt(V(p,n)); I(p,n)<+V(p,n);", false),
            ("observed=ddt(V(p,n)); observed=2; I(p,n)<+V(p,n);", true),
            (
                "sampled=ddt(V(p,n)); @(timer(1)) observed=sampled; sampled=2; I(p,n)<+observed;",
                false,
            ),
            (
                "I(p,n)<+laplace_nd(V(p,n),'{1.0},'{1.0,1.0})+ddt(V(p,n));",
                true,
            ),
        ] {
            let source = format!(
                "module proof(p,n); inout p,n; electrical p,n; parameter real k=2; real observed, sampled; analog begin {body} end endmodule"
            );
            let artifact = VerilogACompiler::default()
                .compile_canonical_ir(&source)
                .unwrap();
            assert_eq!(one_step_dae_split_safe(&artifact), safe, "source={body}");
        }
    }
}
