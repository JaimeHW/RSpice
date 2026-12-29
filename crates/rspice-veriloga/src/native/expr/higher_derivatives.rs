//! Higher derivatives of canonical expressions, using the shared algebra AD.
//!
//! Algebraic structure and local delay actions are imported. Opaque leaves retain the MIR
//! expression identity and ordered derivative axes; their loads and state
//! actions are resolved by the same canonical lowerer as ordinary entries.
//! No executable bytecode contributes an equation or an algebraic operand.

use super::*;
use crate::ast::BinaryOp;
use crate::ir::arena::{
    ArithmeticSharing, ExprArena, Heavy, IrUnaryOp, NameId, Node, NodeId as AlgebraId,
    for_each_child,
};
use crate::ir::autodiff::differentiate_with_variable_derivatives;
use crate::ir::{AbsDelaySiteId, IrFunction};
use std::collections::HashSet;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Leaf {
    expression: ExprId,
    axes: Vec<CanonicalDerivativeAxis>,
}

#[derive(Default)]
struct Algebra {
    arena: ExprArena,
    leaves: HashMap<NameId, Leaf>,
    leaf_nodes: HashMap<Leaf, AlgebraId>,
    imported: HashMap<ExprId, AlgebraId>,
    root: Option<ExprId>,
    guard: Option<FactorGuard>,
    /// Only interpolation controls enter the algebra. Samples and knots stay
    /// in the compiled model at the canonical slot of each original lookup.
    table_slots: Vec<usize>,
}

impl Algebra {
    fn leaf(
        &mut self,
        lowerer: &MirEquationLowerer<'_, '_>,
        expression: ExprId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<AlgebraId> {
        let leaf = Leaf {
            expression,
            axes: axes.to_vec(),
        };
        if let Some(&id) = self.leaf_nodes.get(&leaf) {
            return Ok(id);
        }
        let id = if let Some(value) = lowerer.opaque_derivative_constant(expression, axes)? {
            self.arena.push(Node::Const(value))
        } else {
            // These names never enter a model's storage namespace.
            let name = self
                .arena
                .intern(&format!("mir_leaf_{}", self.leaves.len()));
            self.leaves.insert(name, leaf.clone());
            self.arena.push(Node::Var(name))
        };
        self.leaf_nodes.insert(leaf, id);
        Ok(id)
    }

    fn import(&mut self, lowerer: &MirEquationLowerer<'_, '_>, id: ExprId) -> JitResult<AlgebraId> {
        if let Some(&imported) = self.imported.get(&id) {
            return Ok(imported);
        }
        let node = match &lowerer.expression(id)?.kind {
            HirExprKind::Number { value, .. } => Node::Const(*value),
            HirExprKind::ArrayIndex {
                operand,
                lower,
                len,
            } => {
                let inner = self.import(lowerer, *operand)?;
                let node = self.arena.push_array_index(inner, *lower, *len);
                self.imported.insert(id, node);
                return Ok(node);
            }
            HirExprKind::Unary { op, operand } => {
                let inner = self.import(lowerer, *operand)?;
                match op.as_str() {
                    "Pos" => Node::Unary(IrUnaryOp::Pos, inner),
                    "Neg" => Node::Unary(IrUnaryOp::Neg, inner),
                    "Not" => Node::Unary(IrUnaryOp::Not, inner),
                    "BitNot" => Node::Unary(IrUnaryOp::BitNot, inner),
                    "ToInteger" => Node::Unary(IrUnaryOp::ToInteger, inner),
                    FROZEN_DERIVATIVE_UNARY => Node::FreezeDerivative(inner),
                    _ => return Err(lowerer.unsupported(format!("unary operator {op}"))),
                }
            }
            HirExprKind::Binary { op, left, right } => {
                // Opaque leaves in the algebra are keyed by expression ID.
                // Keep a proven sum together so distinct occurrences of
                // the same read retain their relationship at every order.
                if matches!(op.as_str(), "Add" | "Sub")
                    && lowerer
                        .cancelling_terms(*left, *right, op == "Sub")
                        .is_some()
                {
                    return self.leaf(lowerer, id, &[]);
                }
                let op = binary_operator(op)
                    .ok_or_else(|| lowerer.unsupported(format!("binary operator {op}")))?;
                let left = self.import(lowerer, *left)?;
                let right = self.import(lowerer, *right)?;
                Node::Binary(op, left, right)
            }
            HirExprKind::Conditional { .. } => {
                // A right-nested chain imports in a loop, pushing the nodes
                // importing each arm's else-branch in turn would, in order.
                let (arms, tail) = conditional_chain(&lowerer.mir.expressions, id);
                let mut imported = Vec::with_capacity(arms.len());
                let mut done = None;
                for [conditional, condition, then_expr] in arms {
                    if let Some(&node) = self.imported.get(&conditional) {
                        done = Some(node);
                        break;
                    }
                    let condition = self.import(lowerer, condition)?;
                    imported.push((conditional, condition, self.import(lowerer, then_expr)?));
                }
                let mut else_expr = match done {
                    Some(node) => node,
                    None => self.import(lowerer, tail)?,
                };
                for (conditional, condition, then_expr) in imported.into_iter().rev() {
                    else_expr = self
                        .arena
                        .push(Node::Conditional(condition, then_expr, else_expr));
                    self.imported.insert(conditional, else_expr);
                }
                return Ok(else_expr);
            }
            HirExprKind::Call { name, args } | HirExprKind::SystemFunction { name, args }
                if math_function(name).is_some() =>
            {
                // Keep singular factors attached to the original MIR operands.
                // The algebra's opaque variables carry tangents but lose the
                // control-flow facts proving that a clamp is locally flat.
                // Direct first/second derivatives also avoid expanding each
                // occurrence of a normalized planar projection into a tree.
                if self.root != Some(id)
                    && FactorGuard::safe_value(&normalize_intrinsic_name(name)).is_some()
                {
                    return self.leaf(lowerer, id, &[]);
                }
                let function = math_function(name).unwrap();
                let arity = if matches!(
                    function,
                    IrFunction::Atan2
                        | IrFunction::Hypot
                        | IrFunction::Min
                        | IrFunction::Max
                        | IrFunction::Pow
                ) {
                    2
                } else {
                    1
                };
                lowerer.require_intrinsic_arity(name, args, arity)?;
                let args = args
                    .iter()
                    .map(|&arg| self.import(lowerer, arg))
                    .collect::<JitResult<Vec<_>>>()?;
                let node = if matches!(function, IrFunction::Atan2 | IrFunction::Hypot) {
                    // Normalize the primal before repeated AD. Normalizing
                    // only a first derivative leaves its unscaled numerator
                    // exposed to overflow when differentiated again (e.g.
                    // d^3 atan2(1e308*x, 1e308) at x=0 is -2, not -infinity).
                    // Homogeneity makes every derivative independent of this
                    // positive scale, so hold it fixed in every AD pass.
                    let a = self.arena.push_call(IrFunction::Abs, &[args[0]]);
                    let b = self.arena.push_call(IrFunction::Abs, &[args[1]]);
                    let scale = self.arena.push_call(IrFunction::Max, &[a, b]);
                    // Keep max normalization on the axes themselves. Away
                    // from the axes, a median scale preserves tiny weights.
                    let small = self.arena.push_call(IrFunction::Min, &[a, b]);
                    let one = self.arena.push(Node::Const(1.0));
                    let floor = self.arena.push_call(IrFunction::Max, &[one, small]);
                    let median = self.arena.push_call(IrFunction::Min, &[scale, floor]);
                    let scale = self.arena.push(Node::Conditional(small, median, scale));
                    let scale = self.arena.push(Node::FreezeDerivative(scale));
                    let a = self.arena.push(Node::Binary(BinaryOp::Div, args[0], scale));
                    let b = self.arena.push(Node::Binary(BinaryOp::Div, args[1], scale));
                    let normalized = self.arena.push_call(function, &[a, b]);
                    if function == IrFunction::Hypot {
                        self.arena
                            .push(Node::Binary(BinaryOp::Mul, scale, normalized))
                    } else {
                        normalized
                    }
                } else {
                    self.arena.push_call(function, &args)
                };
                self.imported.insert(id, node);
                return Ok(node);
            }
            HirExprKind::Call { name, args } | HirExprKind::SystemFunction { name, args }
                if normalize_intrinsic_name(name) == "table_model" =>
            {
                let slot = lowerer
                    .limits
                    .canonical_table_lookup_slot(id)
                    .ok_or_else(|| {
                        lowerer.unsupported(format!("table_model mixed derivative slot {id}"))
                    })?;
                if let Some(grid) = lowerer.table_grid(slot) {
                    let Some(inputs) = args.get(..grid.controls.len()) else {
                        return Err(lowerer.unsupported("table_model without all inputs"));
                    };
                    let inputs = inputs
                        .iter()
                        .map(|&input| self.import(lowerer, input))
                        .collect::<JitResult<Vec<_>>>()?;
                    let mut data = crate::ir::arena::TableData::linear(Vec::new(), Vec::new());
                    data.grid = Some(grid.clone());
                    let table = self.arena.push_table(data);
                    self.table_slots.push(slot);
                    let result = self.arena.push_grid(table, inputs, 0);
                    self.imported.insert(id, result);
                    return Ok(result);
                }
                let Some(control) = lowerer.spline_control(slot) else {
                    return self.leaf(lowerer, id, &[]);
                };
                let Some(&input) = args.first() else {
                    return Err(lowerer.unsupported("table_model without an input"));
                };
                let input = self.import(lowerer, input)?;
                let table = self.arena.push_table(crate::ir::arena::TableData::new(
                    Vec::new(),
                    Vec::new(),
                    control,
                ));
                self.table_slots.push(slot);
                Node::TableLookup { input, table }
            }
            HirExprKind::Call { name, args } if normalize_intrinsic_name(name) == "absdelay" => {
                lowerer.require_intrinsic_arity_range(name, args, 2, 3)?;
                // This temporary arena uses the canonical expression ID as
                // its site key. Emission resolves the original canonical slot.
                let site = AbsDelaySiteId {
                    source: 0,
                    start: 0,
                    end: 0,
                    ordinal: id.index(),
                };
                let expr = self.import(lowerer, args[0])?;
                let delay_time = self.import(lowerer, args[1])?;
                let max_delay = args
                    .get(2)
                    .map(|&arg| self.import(lowerer, arg))
                    .transpose()?;
                let imported = self.arena.push_heavy(Heavy::AbsDelay {
                    site,
                    expr,
                    delay_time,
                    max_delay,
                });
                self.imported.insert(id, imported);
                return Ok(imported);
            }
            HirExprKind::Call { name, args } if normalize_intrinsic_name(name) == "limexp" => {
                lowerer.require_intrinsic_arity(name, args, 1)?;
                Node::Limexp(self.import(lowerer, args[0])?)
            }
            _ => return self.leaf(lowerer, id, &[]),
        };
        let imported = self.arena.push(node);
        self.imported.insert(id, imported);
        Ok(imported)
    }

    fn differentiate(
        &mut self,
        lowerer: &MirEquationLowerer<'_, '_>,
        mut root: AlgebraId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<AlgebraId> {
        for &axis in axes {
            let mut names = HashSet::new();
            let mut seen = rustc_hash::FxHashSet::default();
            let mut pending = vec![root];
            while let Some(id) = pending.pop() {
                if !seen.insert(id) {
                    continue;
                }
                let node = self.arena.node(id);
                if let Node::Var(name) = node {
                    names.insert(*name);
                }
                for_each_child(&self.arena, node, &mut |child| pending.push(child));
            }
            let mut names = names.into_iter().collect::<Vec<_>>();
            names.sort_by_key(|name| name.index());
            let mut derivatives = HashMap::new();
            for name in names {
                let mut leaf = self.leaves[&name].clone();
                leaf.axes.push(axis);
                let derivative = self.leaf(lowerer, leaf.expression, &leaf.axes)?;
                derivatives.insert(name, derivative);
            }
            root = differentiate_with_variable_derivatives(&mut self.arena, root, &derivatives);
        }
        Ok(root)
    }

    fn emit(&self, lowerer: &mut MirEquationLowerer<'_, '_>, id: AlgebraId) -> JitResult<()> {
        // The algebra names opaque MIR leaves as variables. Only admit
        // stable scalar reads; an opaque leaf can evaluate a stateful call
        // or a checked array access, and a guard can lower another graph.
        let mut aliases = if self.root.is_some()
            && self.guard.is_none()
            && self.leaves.values().all(|leaf| {
                matches!(
                    lowerer.expression(leaf.expression).map(|expr| &expr.kind),
                    Ok(HirExprKind::Identifier { .. }
                        | HirExprKind::BranchAccess { .. }
                        | HirExprKind::NamedBranchAccess { .. })
                )
            }) {
            ArithmeticSharing::prepare(&self.arena, id).unwrap_or_default()
        } else {
            ArithmeticSharing::default()
        };
        self.emit_shared(lowerer, id, &mut aliases)
    }

    fn emit_shared(
        &self,
        lowerer: &mut MirEquationLowerer<'_, '_>,
        id: AlgebraId,
        aliases: &mut ArithmeticSharing,
    ) -> JitResult<()> {
        if let Some(distance) = aliases.distance(id) {
            return lowerer.push(NativeOp::Recall(distance));
        }
        self.emit_node(lowerer, id, aliases)?;
        if aliases.remember(id).is_some() {
            lowerer.ops.push(NativeOp::SaveTop);
        }
        Ok(())
    }

    fn emit_node(
        &self,
        lowerer: &mut MirEquationLowerer<'_, '_>,
        id: AlgebraId,
        aliases: &mut ArithmeticSharing,
    ) -> JitResult<()> {
        match *self.arena.node(id) {
            Node::Const(value) => lowerer.push(NativeOp::Const(value)),
            Node::Var(name) => {
                let leaf = &self.leaves[&name];
                if let Some(guard) = &self.guard
                    && guard.arg == leaf.expression
                {
                    return if leaf.axes.is_empty() {
                        lowerer.lower_guarded_input(guard)
                    } else {
                        lowerer.lower_mixed_derivative(leaf.expression, &leaf.axes)
                    };
                }
                lowerer.lower_opaque_mixed_derivative(leaf.expression, &leaf.axes)
            }
            Node::FreezeDerivative(inner) => {
                lowerer.lower_frozen_derivative(|this| self.emit_shared(this, inner, aliases))
            }
            Node::TableGrid {
                table,
                args,
                orders,
            } => {
                let inputs = self.arena.call_args(args);
                for &input in inputs {
                    self.emit_shared(lowerer, input, aliases)?;
                }
                lowerer.append_grid(
                    self.table_slots[table.index() as usize],
                    inputs.len(),
                    orders,
                )
            }
            Node::TableLookup { input, table } => {
                self.emit_shared(lowerer, input, aliases)?;
                lowerer.append_unary(NativeOp::TableLookup(
                    self.table_slots[table.index() as usize],
                ))
            }
            Node::TableDerivativeApply {
                input,
                input_derivative,
                table,
                order,
            } => {
                self.emit_shared(lowerer, input, aliases)?;
                self.emit_shared(lowerer, input_derivative, aliases)?;
                lowerer.pop_binary("mixed table derivative action")?;
                lowerer.ops.push(NativeOp::TableDerivativeApply(
                    self.table_slots[table.index() as usize],
                    order,
                ));
                Ok(())
            }
            Node::ArrayIndex { operand, bounds } => {
                self.emit_shared(lowerer, operand, aliases)?;
                let bounds = self.arena.array_index(bounds);
                lowerer.append_unary(NativeOp::CheckedArrayIndex {
                    lower: bounds.lower,
                    len: bounds.len as usize,
                })
            }
            Node::Unary(op, inner) => {
                self.emit_shared(lowerer, inner, aliases)?;
                match op {
                    IrUnaryOp::Pos | IrUnaryOp::ToReal => Ok(()),
                    IrUnaryOp::Neg => lowerer.append_unary(NativeOp::Neg),
                    IrUnaryOp::Not => lowerer.append_unary(NativeOp::Logical(LogicalOp::Not)),
                    IrUnaryOp::ToInteger => lowerer.append_unary(NativeOp::IntegerCast),
                    IrUnaryOp::BitNot => {
                        lowerer.push(NativeOp::Const(-1.0))?;
                        lowerer.append_integer_binary("BitXor")
                    }
                }
            }
            Node::Binary(op, left, right) => {
                self.emit_shared(lowerer, left, aliases)?;
                self.emit_shared(lowerer, right, aliases)?;
                let name = format!("{op:?}");
                match op {
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div => {
                        lowerer.append_arithmetic(&name)
                    }
                    BinaryOp::Pow | BinaryOp::Mod => lowerer.append_binary_math(&name),
                    BinaryOp::CheckedValue => lowerer.append_checked_value(),
                    BinaryOp::DiscreteValue => {
                        lowerer.pop_binary("discrete value")?;
                        lowerer.ops.push(NativeOp::DiscreteValue);
                        Ok(())
                    }
                    BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge => lowerer.append_compare(&name),
                    BinaryOp::And | BinaryOp::Or => lowerer.append_logical(&name),
                    _ => lowerer.append_integer_binary(&name),
                }
            }
            Node::Conditional(..) => {
                // A right-nested chain emits in a loop, in the order emitting
                // each arm's else-branch in turn would.
                let (arms, tail) = self.arena.conditional_chain(id);
                let mut after_condition = 0;
                for (index, &(_, condition, then_expr)) in arms.iter().enumerate() {
                    self.emit_shared(lowerer, condition, aliases)?;
                    let mark = aliases.checkpoint();
                    if index == 0 {
                        after_condition = mark;
                    }
                    self.emit_shared(lowerer, then_expr, aliases)?;
                    aliases.restore(mark);
                }
                self.emit_shared(lowerer, tail, aliases)?;
                // Only the first condition dominates the join.
                aliases.restore(after_condition);
                arms.iter().try_for_each(|_| lowerer.append_ifelse())
            }
            Node::Call { func, a, b, .. } => {
                let args = a.into_iter().chain(b).collect::<Vec<_>>();
                self.emit_call(lowerer, func, &args, aliases)
            }
            Node::CallSpilled { func, args } => {
                self.emit_call(lowerer, func, self.arena.call_args(args), aliases)
            }
            Node::Limexp(inner) => {
                self.emit_shared(lowerer, inner, aliases)?;
                lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Limexp))
            }
            Node::Heavy(_, payload) => match self.arena.heavy(payload) {
                Heavy::AbsDelay { site, .. } => lowerer.lower(ExprId::new(site.ordinal)),
                Heavy::AbsDelayDerivative {
                    site,
                    input,
                    input_derivative,
                    delay_time,
                    delay_derivative,
                    max_delay,
                    derivative_order,
                } => {
                    let id = ExprId::new(site.ordinal);
                    let slot = lowerer.limits.canonical_absdelay_slot(id).ok_or_else(|| {
                        lowerer.unsupported(format!("absdelay mixed derivative slot {id}"))
                    })?;
                    self.emit_shared(lowerer, *input, aliases)?;
                    self.emit_shared(lowerer, *input_derivative, aliases)?;
                    self.emit_shared(lowerer, *delay_time, aliases)?;
                    self.emit_shared(lowerer, *delay_derivative, aliases)?;
                    if let Some(maximum) = max_delay {
                        self.emit_shared(lowerer, *maximum, aliases)?;
                    }
                    let count = if max_delay.is_some() { 5 } else { 4 };
                    require_stack(
                        lowerer.model.clone(),
                        lowerer.entry_kind,
                        "canonical mixed absdelay action",
                        lowerer.depth,
                        count,
                    )?;
                    lowerer.depth -= count - 1;
                    let (operator, op) = match (*derivative_order, max_delay.is_some()) {
                        (1, false) => (
                            FramedOperator::AbsDelay,
                            NativeOp::AbsDelayStateDerivative(slot),
                        ),
                        (1, true) => (
                            FramedOperator::AbsDelayMax,
                            NativeOp::AbsDelayStateDerivativeMax(slot),
                        ),
                        (2, false) => (
                            FramedOperator::AbsDelayMixed,
                            NativeOp::AbsDelayStateMixedDerivative(slot),
                        ),
                        (2, true) => (
                            FramedOperator::AbsDelayMixedMax,
                            NativeOp::AbsDelayStateMixedDerivativeMax(slot),
                        ),
                        _ => return Err(lowerer.unsupported("invalid absdelay derivative action")),
                    };
                    lowerer.push_operator_derivative(operator, slot, op);
                    Ok(())
                }
                other => Err(lowerer.unsupported(format!(
                    "shared AD produced unsupported state action {other:?}"
                ))),
            },
            other => Err(lowerer.unsupported(format!(
                "shared algebra produced non-algebraic node {other:?}"
            ))),
        }
    }

    fn emit_call(
        &self,
        lowerer: &mut MirEquationLowerer<'_, '_>,
        function: IrFunction,
        args: &[AlgebraId],
        aliases: &mut ArithmeticSharing,
    ) -> JitResult<()> {
        for &arg in args {
            self.emit_shared(lowerer, arg, aliases)?;
        }
        let unary = match function {
            IrFunction::Abs => return lowerer.append_unary(NativeOp::Abs),
            IrFunction::Sqrt => return lowerer.append_unary(NativeOp::Sqrt),
            IrFunction::Min => return lowerer.append_extremum(ExtremumOp::Min),
            IrFunction::Max => return lowerer.append_extremum(ExtremumOp::Max),
            IrFunction::Pow => return lowerer.append_binary_math("Pow"),
            IrFunction::Atan2 | IrFunction::Hypot => {
                lowerer.pop_binary("shared algebra function")?;
                return lowerer.append_binary_math_op(if function == IrFunction::Atan2 {
                    BinaryMathOp::Atan2
                } else {
                    BinaryMathOp::Hypot
                });
            }
            IrFunction::RemainderQuotient => {
                lowerer.pop_binary("remainder quotient")?;
                return lowerer.append_binary_math_op(BinaryMathOp::RemainderQuotient);
            }
            IrFunction::SumProductsDiv => {
                return lowerer.append_sum_products_div((args.len() - 1) / 2);
            }
            IrFunction::Exp => UnaryMathOp::Exp,
            IrFunction::LimitedExp => UnaryMathOp::LimitedExp,
            IrFunction::Log => UnaryMathOp::Log,
            IrFunction::Log10 => UnaryMathOp::Log10,
            IrFunction::Sin => UnaryMathOp::Sin,
            IrFunction::Cos => UnaryMathOp::Cos,
            IrFunction::Tan => UnaryMathOp::Tan,
            IrFunction::Sinh => UnaryMathOp::Sinh,
            IrFunction::Cosh => UnaryMathOp::Cosh,
            IrFunction::Tanh => UnaryMathOp::Tanh,
            IrFunction::Asin => UnaryMathOp::Asin,
            IrFunction::Acos => UnaryMathOp::Acos,
            IrFunction::Atan => UnaryMathOp::Atan,
            IrFunction::Asinh => UnaryMathOp::Asinh,
            IrFunction::Acosh => UnaryMathOp::Acosh,
            IrFunction::Atanh => UnaryMathOp::Atanh,
            IrFunction::ExpM1 => UnaryMathOp::ExpM1,
            IrFunction::Ln1p => UnaryMathOp::Ln1p,
            IrFunction::Floor => UnaryMathOp::Floor,
            IrFunction::Ceil => UnaryMathOp::Ceil,
        };
        lowerer.append_unary(NativeOp::UnaryMath(unary))
    }
}

impl MirEquationLowerer<'_, '_> {
    pub(super) fn lower_algebra_derivative(
        &mut self,
        expression: ExprId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        let mut algebra = Algebra {
            root: Some(expression),
            ..Algebra::default()
        };
        // A third or higher derivative still needs the symbolic rule. Guard
        // just the primal input in its factors, never its tangents or the
        // value of the original call in a containing expression.
        if let HirExprKind::Call { name, args } | HirExprKind::SystemFunction { name, args } =
            &self.expression(expression)?.kind
            && let Some(guard) = self.factor_guard(&normalize_intrinsic_name(name), args, axes)?
        {
            let input = algebra.leaf(self, guard.arg, &[])?;
            algebra.imported.insert(guard.arg, input);
            algebra.guard = Some(guard);
        }
        let root = algebra.import(self, expression)?;
        let derivative = algebra.differentiate(self, root, axes)?;
        algebra.emit(self, derivative)
    }

    /// Emit the two operands of -q * dr, with the same scale as CFG AD.
    /// Preserve the direct second-order formula's single rounded quotient.
    pub(super) fn lower_quotient_term(
        &mut self,
        left: ExprId,
        right: ExprId,
        derivative: impl FnOnce(&mut Self) -> JitResult<()>,
    ) -> JitResult<()> {
        let mut algebra = Algebra::default();
        let a = algebra.leaf(self, left, &[])?;
        let b = algebra.leaf(self, right, &[])?;
        let (scale, quotient, _) = crate::derivative_rules::quotient_factors(
            a,
            b,
            None,
            crate::derivative_rules::QuotientInput::Primal,
            |op| crate::ir::autodiff::factor_op(&mut algebra.arena, op),
        );
        algebra.emit(self, quotient)?;
        self.append_unary(NativeOp::Neg)?;
        derivative(self)?;
        algebra.emit(self, scale)?;
        self.append_arithmetic("Mul")
    }

    pub(super) fn lower_mixed_derivative(
        &mut self,
        expression: ExprId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        match axes {
            [] => self.lower(expression),
            [axis] => self.lower_derivative(expression, *axis),
            [first, second] => self.lower_second_derivative(expression, *first, *second),
            _ => self.lower_algebra_derivative(expression, axes),
        }
    }

    fn opaque_derivative_constant(
        &self,
        expression: ExprId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<Option<f64>> {
        if axes.is_empty() {
            return Ok(None);
        }
        match &self.expression(expression)?.kind {
            HirExprKind::Identifier { name } => {
                let constant = match self.limits.identifier_slot(self.mir, name) {
                    Some(NativeIdentifierSlot::Parameter(_)) => true,
                    Some(NativeIdentifierSlot::Variable(_)) => self
                        .limits
                        .identifier_slot(self.mir, &shadow_name(name, axes))
                        .is_none(),
                    None => {
                        return Err(self.unsupported(format!("derivative of identifier {name}")));
                    }
                };
                Ok(constant.then_some(0.0))
            }
            HirExprKind::ArrayAccess {
                packed: Some(_), ..
            } => Ok(Some(0.0)),
            HirExprKind::ArrayAccess { array, .. } => Ok(self
                .resolve_mixed_array_shadow(array, axes)?
                .is_none()
                .then_some(0.0)),
            HirExprKind::BranchAccess { .. } | HirExprKind::NamedBranchAccess { .. } => {
                if axes.len() > 1 {
                    return Ok(Some(0.0));
                }
                let mut leaf = MirEquationLowerer::new(
                    self.model.clone(),
                    self.entry_kind,
                    self.mir,
                    self.equation_id,
                    self.limits,
                );
                leaf.lower_derivative(expression, axes[0])?;
                match leaf.ops.as_slice() {
                    [NativeOp::Const(value)] => Ok(Some(*value)),
                    _ => Ok(None),
                }
            }
            // Zi must retain its scheduling action even for a zero payload.
            HirExprKind::Call { name, .. }
                if matches!(
                    normalize_intrinsic_name(name).as_str(),
                    "zi_zp" | "zi_zd" | "zi_np" | "zi_nd"
                ) =>
            {
                Ok(None)
            }
            _ => Ok(self
                .expr_derivative_is_zero(expression, axes[0])?
                .then_some(0.0)),
        }
    }

    fn resolve_mixed_array_shadow(
        &self,
        array: &str,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<Option<(usize, usize, i64)>> {
        self.resolve_variable_range_with_affixes(
            array,
            &format!("{array}["),
            &shadow_name("]", axes),
        )
    }

    fn lower_opaque_mixed_derivative(
        &mut self,
        expression: ExprId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        if axes.len() < 3 {
            return self.lower_mixed_derivative(expression, axes);
        }
        match &self.expression(expression)?.kind {
            HirExprKind::Identifier { name } => self.lower_identifier(&shadow_name(name, axes)),
            HirExprKind::ArrayAccess {
                packed: Some(_), ..
            } => self.push(NativeOp::Const(0.0)),
            HirExprKind::ArrayAccess { array, index, .. } => {
                let Some((base, len, lower)) = self.resolve_mixed_array_shadow(array, axes)? else {
                    return self.push(NativeOp::Const(0.0));
                };
                validate_range(
                    self.model.clone(),
                    "canonical array mixed derivative",
                    base,
                    len,
                    self.limits.variable_count,
                )?;
                self.lower(*index)?;
                if !lower_constant_dynamic_variable_read(&mut self.ops, base, len, lower) {
                    self.ops
                        .push(NativeOp::LoadVariableDyn { base, len, lower });
                }
                Ok(())
            }
            HirExprKind::Binary { op, left, right }
                if matches!(op.as_str(), "Add" | "Sub")
                    && let Some(terms) = self.cancelling_terms(*left, *right, op == "Sub") =>
            {
                self.lower_cancelling_terms(terms, axes)
            }
            HirExprKind::Call { name, args } | HirExprKind::SystemFunction { name, args } => {
                self.lower_opaque_call_mixed_derivative(expression, name, args, axes)
            }
            HirExprKind::AnalogOperator {
                op:
                    HirAnalogOperator::Limit {
                        proposed,
                        type_metadata,
                        ..
                    },
            } => {
                if let Some(metadata) = type_metadata {
                    let mut algebra = Algebra::default();
                    let metadata = algebra.import(self, *metadata)?;
                    let proposed = algebra.import(self, *proposed)?;
                    let root = algebra
                        .arena
                        .push(Node::Binary(BinaryOp::Mul, metadata, proposed));
                    let derivative = algebra.differentiate(self, root, axes)?;
                    algebra.emit(self, derivative)
                } else {
                    self.lower_mixed_derivative(*proposed, axes)
                }
            }
            _ => Err(self.unsupported(format!(
                "mixed derivative of canonical expression {expression}"
            ))),
        }
    }

    // The leading axis is the explicit ddx probe. Local constancy in
    // that direction protects the entire mixed partial, including products
    // with singular factors on other axes. Keep the primal check separate.
    fn lower_ddx_partial(
        &mut self,
        expression: ExprId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        let flat = self.flat_path(expression, axes[0])?;
        if matches!(flat, Flat::Never) {
            return self.lower_mixed_derivative(expression, axes);
        }
        self.lower_flat_predicate(&flat)?;
        self.push(NativeOp::Const(0.0))?;
        self.lower_mixed_derivative(expression, axes)?;
        self.append_ifelse()
    }

    pub(super) fn lower_ddx_projection_mixed(
        &mut self,
        expression: ExprId,
        probe: ExprId,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        self.lower(expression)?;
        let mut projected = Vec::with_capacity(axes.len() + 1);
        projected.push(CanonicalDerivativeAxis::Node(NodeId::new(0)));
        projected.extend_from_slice(axes);
        match self.ddx_probe_projection(probe)? {
            DdxProjection::Potential(pos, neg) => {
                if let Some(pos) = pos {
                    projected[0] = CanonicalDerivativeAxis::Node(pos);
                    self.lower_ddx_partial(expression, &projected)?;
                } else {
                    self.push(NativeOp::Const(0.0))?;
                }
                if let Some(neg) = neg {
                    if pos.is_some() {
                        self.push(NativeOp::Const(1.0))?;
                    }
                    projected[0] = CanonicalDerivativeAxis::Node(neg);
                    self.lower_ddx_partial(expression, &projected)?;
                    if pos.is_some() {
                        // Round (positive - negative) / 2 just once.
                        self.push(NativeOp::Const(-1.0))?;
                        self.push(NativeOp::Const(2.0))?;
                        self.append_sum_products_div(2)?;
                    } else {
                        // Ground is fixed, including a ground-first probe.
                        self.append_arithmetic("Sub")?;
                    }
                }
            }
            DdxProjection::Branch {
                runtime_index,
                inverted,
            } => {
                projected[0] = CanonicalDerivativeAxis::Branch(runtime_index);
                self.lower_ddx_partial(expression, &projected)?;
                if inverted {
                    self.append_unary(NativeOp::Neg)?;
                }
            }
        }
        if axes.is_empty() {
            self.append_checked_value()
        } else {
            self.pop_binary("checked derivative")?;
            self.ops.push(NativeOp::CheckedTangent);
            Ok(())
        }
    }

    fn lower_opaque_call_mixed_derivative(
        &mut self,
        expression: ExprId,
        name: &str,
        args: &[ExprId],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        match normalize_intrinsic_name(name).as_str() {
            intrinsic if FactorGuard::safe_value(intrinsic).is_some() => {
                self.lower_algebra_derivative(expression, axes)
            }
            "ddt" => self.lower_ddt_derivative(expression, name, args, axes),
            "idt" | "idtmod" => self.lower_idt_derivative(expression, name, args, axes),
            "transition" => self.lower_transition_operator(expression, args, Some(axes)),
            "absdelay" => self.lower_absdelay_call_derivative(expression, name, args, axes),
            "slew" => {
                self.require_intrinsic_arity_range(name, args, 1, 3)?;
                self.lower_slew_derivative_operator(
                    expression,
                    args[0],
                    args.get(1).copied(),
                    args.get(2).copied(),
                    axes,
                )
            }
            "zi_zp" | "zi_zd" | "zi_np" | "zi_nd" => {
                self.lower_zi_call_derivative(expression, name, args, axes)
            }
            "limit" => {
                self.require_intrinsic_arity_range(name, args, 1, 2)?;
                self.lower_mixed_derivative(args[0], axes)
            }
            "table_model" => self.lower_table_model_derivative(expression, name, args, axes),
            "ddx" => {
                self.require_intrinsic_arity(name, args, 2)?;
                self.lower_ddx_projection_mixed(args[0], args[1], axes)
            }
            "vt" | "thermal_vt" => self.lower_thermal_voltage_intrinsic(
                name,
                args,
                NativeOp::Const(0.0),
                |this, argument| this.lower_mixed_derivative(argument, axes),
            ),
            "simparam" => self.lower_simparam_action(name, args, true, |this, fallback| {
                this.lower_mixed_derivative(fallback, axes)
            }),
            "laplace_zp" | "laplace_zd" | "laplace_np" | "laplace_nd" => {
                let slot = self.laplace_slot(expression, name, args)?;
                self.lower_mixed_derivative(args[0], axes)?;
                self.append_laplace_derivative(slot)
            }
            _ => Err(self.unsupported(format!(
                "mixed derivative of intrinsic function '{name}' at {expression}"
            ))),
        }
    }
}

fn shadow_name(name: &str, axes: &[CanonicalDerivativeAxis]) -> String {
    let mut name = name.to_owned();
    for axis in axes {
        name.push_str(&axis.shadow_suffix());
    }
    name
}

fn binary_operator(name: &str) -> Option<BinaryOp> {
    Some(match name {
        "Add" => BinaryOp::Add,
        "Sub" => BinaryOp::Sub,
        "Mul" => BinaryOp::Mul,
        "Div" => BinaryOp::Div,
        "Mod" => BinaryOp::Mod,
        "Pow" => BinaryOp::Pow,
        "IntAdd" => BinaryOp::IntAdd,
        "IntSub" => BinaryOp::IntSub,
        "IntMul" => BinaryOp::IntMul,
        "IntDiv" => BinaryOp::IntDiv,
        "IntMod" => BinaryOp::IntMod,
        "IntPow" => BinaryOp::IntPow,
        "Eq" => BinaryOp::Eq,
        "Ne" => BinaryOp::Ne,
        "Lt" => BinaryOp::Lt,
        "Le" => BinaryOp::Le,
        "Gt" => BinaryOp::Gt,
        "Ge" => BinaryOp::Ge,
        "And" => BinaryOp::And,
        "Or" => BinaryOp::Or,
        "BitAnd" => BinaryOp::BitAnd,
        "BitOr" => BinaryOp::BitOr,
        "BitXor" => BinaryOp::BitXor,
        "Shl" => BinaryOp::Shl,
        "Shr" => BinaryOp::Shr,
        "CheckedValue" => BinaryOp::CheckedValue,
        "DiscreteValue" => BinaryOp::DiscreteValue,
        _ => return None,
    })
}

/// The bytecode converter's function table, read as the native lowerings
/// spell names, which also take `fabs`.
fn math_function(name: &str) -> Option<IrFunction> {
    match normalize_intrinsic_name(name).as_str() {
        "fabs" => Some(IrFunction::Abs),
        name => IrFunction::from_call_name(name),
    }
}
