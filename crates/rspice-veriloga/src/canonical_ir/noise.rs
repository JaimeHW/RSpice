//! Static noise-source projection from HIR and MIR.
//!
//! [`CanonicalNoiseSourcePlan::from_hir_and_mir`] records directly contributed
//! static sources, their injection endpoints, magnitudes, and activation guards.
//! This projection serves the source-wise noise API. Assigned process reuse and
//! expressions requiring linearization belong to the grouped CFG noise plan.
//! It reads the original HIR/MIR and preserves process identity and complex gains.
//! Original expressions remain intact; extraction only appends expressions for
//! the static magnitudes and guards to the shared expression arena.

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use super::{
    BranchUnknownId, CompilerPhase, EquationId, ExprId, HirAnalogOperator, HirExprKind, HirExprRef,
    HirExpression, HirModel, IrDiagnostic, MirEquation, MirEquationKind, MirModel, NodeId,
    NoiseSourceId, SourceSpanRef,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CanonicalNoiseSourceKind {
    White,
    Flicker,
    Table,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalNoiseEndpoint {
    pub node: Option<NodeId>,
    pub name: SmolStr,
    pub is_internal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalNoiseTable {
    pub operands: Vec<HirExprRef>,
    pub log_interp: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalNoiseSource {
    pub id: NoiseSourceId,
    pub equation: EquationId,
    pub kind: CanonicalNoiseSourceKind,
    pub label: Option<SmolStr>,
    pub mechanism: SmolStr,
    pub is_current: bool,
    pub branch_ordinal: Option<BranchUnknownId>,
    pub pos: CanonicalNoiseEndpoint,
    pub neg: CanonicalNoiseEndpoint,
    /// Condition under which this source contributes during noise analysis.
    ///
    /// Semantic lowering flattens statement control flow into conditional
    /// contribution expressions. Retaining that condition separately keeps
    /// disabled source operands unevaluated instead of merely multiplying
    /// their result by a numeric zero gate.
    #[serde(default)]
    pub activation: Option<HirExprRef>,
    pub psd: HirExprRef,
    pub exponent: Option<HirExprRef>,
    pub table: Option<CanonicalNoiseTable>,
    pub span: SourceSpanRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CanonicalNoiseSourcePlan {
    pub sources: Vec<CanonicalNoiseSource>,
}

impl CanonicalNoiseSourcePlan {
    pub fn from_hir_and_mir(
        hir: &mut HirModel,
        mir: &mut MirModel,
    ) -> Result<Self, Vec<IrDiagnostic>> {
        Self::extract(hir, mir, 0)
    }

    /// Immediately after MirModel::from_hir the original expressions match.
    /// Only synthetic magnitudes and activation guards need copying.
    pub(crate) fn from_fresh_mir(
        hir: &mut HirModel,
        mir: &mut MirModel,
    ) -> Result<Self, Vec<IrDiagnostic>> {
        let shared = hir.expressions.len();
        debug_assert_eq!(shared, mir.expressions.len());
        Self::extract(hir, mir, shared)
    }

    fn extract(
        hir: &mut HirModel,
        mir: &mut MirModel,
        shared: usize,
    ) -> Result<Self, Vec<IrDiagnostic>> {
        let mut sources = Vec::new();
        let mut diagnostics = Vec::new();

        let span = crate::metrics::FineSpan::new("noise.extract");
        let noise = NoisePresence::new(&hir.expressions);
        for equation in &mir.equations {
            if let Err(diagnostic) = extract_equation(hir, mir, equation, &noise, &mut sources) {
                diagnostics.push(diagnostic);
            }
        }

        for (index, source) in sources.iter_mut().enumerate() {
            source.id = NoiseSourceId::from(index);
        }
        span.finish(&format!(
            "equations={} sources={}",
            mir.equations.len(),
            sources.len()
        ));

        if diagnostics.is_empty() {
            let span = crate::metrics::FineSpan::new("noise.arena_sync");
            mir.expressions.truncate(shared);
            mir.expressions
                .extend_from_slice(&hir.expressions[shared..]);
            span.finish(&format!("expressions={}", hir.expressions.len()));
            Ok(Self { sources })
        } else {
            Err(diagnostics)
        }
    }

    pub fn diagnostics(&self, hir: &HirModel, mir: &MirModel) -> Vec<IrDiagnostic> {
        let mut diagnostics = Vec::new();
        for (index, source) in self.sources.iter().enumerate() {
            if usize::from(source.id) != index {
                diagnostics.push(plan_error(format!(
                    "canonical noise source id {} is not dense at index {index}",
                    source.id
                )));
            }
            let Some(equation) = mir.equations.get(usize::from(source.equation)) else {
                diagnostics.push(plan_error(format!(
                    "canonical noise source {} references missing equation {}",
                    source.id, source.equation
                )));
                continue;
            };
            if source.pos.node != equation.branch.pos_node
                || source.neg.node != equation.branch.neg_node
            {
                diagnostics.push(plan_error(format!(
                    "canonical noise source {} endpoints do not match equation {}",
                    source.id, source.equation
                )));
            }
            if source.is_current != matches!(equation.kind, MirEquationKind::Current) {
                diagnostics.push(plan_error(format!(
                    "canonical noise source {} contribution kind does not match equation {}",
                    source.id, source.equation
                )));
            }
            let expected_mechanism = canonical_mechanism(
                source.kind,
                &source.pos,
                &source.neg,
                source.label.as_deref(),
            );
            if source.mechanism != expected_mechanism {
                diagnostics.push(plan_error(format!(
                    "canonical noise source {} mechanism '{}' is stale; expected '{}'",
                    source.id, source.mechanism, expected_mechanism
                )));
            }
            let expected_ordinal = equation.branch_unknown;
            if source.branch_ordinal != expected_ordinal {
                diagnostics.push(plan_error(format!(
                    "canonical noise source {} branch ordinal does not match equation {}",
                    source.id, source.equation
                )));
            }
            match source.kind {
                CanonicalNoiseSourceKind::White
                    if source.exponent.is_some() || source.table.is_some() =>
                {
                    diagnostics.push(plan_error(format!(
                        "canonical white-noise source {} cannot carry exponent/table metadata",
                        source.id
                    )));
                }
                CanonicalNoiseSourceKind::Flicker
                    if source.exponent.is_none() || source.table.is_some() =>
                {
                    diagnostics.push(plan_error(format!(
                        "canonical flicker-noise source {} requires only exponent metadata",
                        source.id
                    )));
                }
                CanonicalNoiseSourceKind::Table
                    if source.exponent.is_some() || source.table.is_none() =>
                {
                    diagnostics.push(plan_error(format!(
                        "canonical table-noise source {} requires only table metadata",
                        source.id
                    )));
                }
                _ => {}
            }
            if let Some(activation) = &source.activation {
                if usize::from(activation.id) >= hir.expressions.len() {
                    diagnostics.push(plan_error(format!(
                        "canonical noise source {} activation references missing expression {}",
                        source.id, activation.id
                    )));
                } else if contains_noise(hir, activation.id) {
                    diagnostics.push(plan_error(format!(
                        "canonical noise source {} activation contains a noise function",
                        source.id
                    )));
                }
            }
            let mut refs = vec![&source.psd];
            refs.extend(source.exponent.iter());
            if let Some(table) = &source.table {
                refs.extend(&table.operands);
            }
            for expression in refs {
                if usize::from(expression.id) >= hir.expressions.len() {
                    diagnostics.push(plan_error(format!(
                        "canonical noise source {} references missing expression {}",
                        source.id, expression.id
                    )));
                }
            }
        }
        diagnostics
    }
}

fn plan_error(message: impl Into<String>) -> IrDiagnostic {
    IrDiagnostic::global_error(CompilerPhase::Artifact, message)
}

fn extract_equation(
    hir: &mut HirModel,
    mir: &MirModel,
    equation: &MirEquation,
    noise: &NoisePresence,
    sources: &mut Vec<CanonicalNoiseSource>,
) -> Result<(), IrDiagnostic> {
    let branch_ordinal = equation.branch_unknown;
    let is_current = matches!(equation.kind, MirEquationKind::Current);
    let pos = endpoint(mir, equation.branch.pos_node);
    let neg = endpoint(mir, equation.branch.neg_node);
    if !noise.contains(equation.expression.id) {
        return Ok(());
    }
    let amplitude = append_number(hir, 1.0, equation.expression.span);
    extract_expression(
        hir,
        noise,
        equation.expression.id,
        amplitude,
        None,
        equation,
        is_current,
        branch_ordinal,
        &pos,
        &neg,
        sources,
    )
}

fn endpoint(mir: &MirModel, node: Option<NodeId>) -> CanonicalNoiseEndpoint {
    let Some(node) = node else {
        return CanonicalNoiseEndpoint {
            node: None,
            name: "0".into(),
            is_internal: false,
        };
    };
    let metadata = &mir.nodes[usize::from(node)];
    CanonicalNoiseEndpoint {
        node: Some(node),
        name: metadata.name.clone(),
        is_internal: !metadata.is_external,
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_expression(
    hir: &mut HirModel,
    noise: &NoisePresence,
    expr: ExprId,
    amplitude: HirExprRef,
    activation: Option<HirExprRef>,
    equation: &MirEquation,
    is_current: bool,
    branch_ordinal: Option<BranchUnknownId>,
    pos: &CanonicalNoiseEndpoint,
    neg: &CanonicalNoiseEndpoint,
    sources: &mut Vec<CanonicalNoiseSource>,
) -> Result<(), IrDiagnostic> {
    if !noise.contains(expr) {
        return Ok(());
    }
    let expression = hir.expressions[usize::from(expr)].clone();
    let unsupported = |placement: &str| {
        IrDiagnostic::error(
            CompilerPhase::HirLowering,
            format!(
                "noise function in a {placement} (noise terms must enter contributions additively, optionally scaled)"
            ),
            expression.span,
        )
    };
    let mut push = |kind, label: Option<SmolStr>, psd, exponent, table| {
        let mechanism = canonical_mechanism(kind, pos, neg, label.as_deref());
        sources.push(CanonicalNoiseSource {
            id: NoiseSourceId::new(0),
            equation: equation.id,
            kind,
            label,
            mechanism,
            is_current,
            branch_ordinal,
            pos: pos.clone(),
            neg: neg.clone(),
            activation: activation.clone(),
            psd,
            exponent,
            table,
            span: expression.span,
        });
    };

    match &expression.kind {
        HirExprKind::Call { name, args } | HirExprKind::SystemFunction { name, args }
            if is_noise_call(name) =>
        {
            let mechanism = args.last().and_then(|id| string_literal(hir, *id));
            match name.trim_start_matches('$') {
                "white_noise" if !args.is_empty() => {
                    let squared = multiply(hir, amplitude.id, amplitude.id, expression.span);
                    let psd = multiply(hir, squared.id, args[0], expression.span);
                    push(CanonicalNoiseSourceKind::White, mechanism, psd, None, None);
                    Ok(())
                }
                "flicker_noise" if args.len() >= 2 => {
                    let squared = multiply(hir, amplitude.id, amplitude.id, expression.span);
                    let psd = multiply(hir, squared.id, args[0], expression.span);
                    push(
                        CanonicalNoiseSourceKind::Flicker,
                        mechanism,
                        psd,
                        Some(expr_ref(hir, args[1])),
                        None,
                    );
                    Ok(())
                }
                "noise_table" | "noise_table_log" if !args.is_empty() => {
                    let operands = match &hir.expressions[usize::from(args[0])].kind {
                        HirExprKind::ArrayLiteral { elements, .. } => {
                            elements.iter().map(|id| expr_ref(hir, *id)).collect()
                        }
                        _ => vec![expr_ref(hir, args[0])],
                    };
                    let psd = multiply(hir, amplitude.id, amplitude.id, expression.span);
                    push(
                        CanonicalNoiseSourceKind::Table,
                        mechanism,
                        psd,
                        None,
                        Some(CanonicalNoiseTable {
                            operands,
                            log_interp: name.trim_start_matches('$') == "noise_table_log",
                        }),
                    );
                    Ok(())
                }
                _ => Err(IrDiagnostic::error(
                    CompilerPhase::HirLowering,
                    format!(
                        "canonical noise source '{}' has invalid operand count {}",
                        name,
                        args.len()
                    ),
                    expression.span,
                )),
            }
        }
        HirExprKind::NoiseSource {
            source,
            operands,
            name,
            ..
        } => match source.as_str() {
            "White" if operands.len() == 1 => {
                push(
                    CanonicalNoiseSourceKind::White,
                    name.clone(),
                    multiply(hir, amplitude.id, amplitude.id, expression.span),
                    None,
                    None,
                );
                let last = sources.last_mut().expect("source was just pushed");
                last.psd = multiply(hir, last.psd.id, operands[0], expression.span);
                Ok(())
            }
            "Flicker" if operands.len() == 2 => {
                push(
                    CanonicalNoiseSourceKind::Flicker,
                    name.clone(),
                    multiply(hir, amplitude.id, amplitude.id, expression.span),
                    Some(expr_ref(hir, operands[1])),
                    None,
                );
                let last = sources.last_mut().expect("source was just pushed");
                last.psd = multiply(hir, last.psd.id, operands[0], expression.span);
                Ok(())
            }
            "Table" | "TableLog" if !operands.is_empty() => {
                push(
                    CanonicalNoiseSourceKind::Table,
                    name.clone(),
                    multiply(hir, amplitude.id, amplitude.id, expression.span),
                    None,
                    Some(CanonicalNoiseTable {
                        operands: operands.iter().map(|id| expr_ref(hir, *id)).collect(),
                        log_interp: source == "TableLog",
                    }),
                );
                Ok(())
            }
            _ => Err(IrDiagnostic::error(
                CompilerPhase::HirLowering,
                format!(
                    "canonical noise source '{}' has invalid operand count {}",
                    source,
                    operands.len()
                ),
                expression.span,
            )),
        },
        HirExprKind::Binary { op, left, right } if matches!(op.as_str(), "Add" | "Sub") => {
            extract_expression(
                hir,
                noise,
                *left,
                amplitude.clone(),
                activation.clone(),
                equation,
                is_current,
                branch_ordinal,
                pos,
                neg,
                sources,
            )?;
            extract_expression(
                hir,
                noise,
                *right,
                amplitude,
                activation,
                equation,
                is_current,
                branch_ordinal,
                pos,
                neg,
                sources,
            )
        }
        HirExprKind::Binary { op, left, right } if op == "Mul" => {
            match (noise.contains(*left), noise.contains(*right)) {
                (true, true) => Err(unsupported("product of noise terms")),
                (true, false) => {
                    let scaled = multiply(hir, amplitude.id, *right, expression.span);
                    extract_expression(
                        hir,
                        noise,
                        *left,
                        scaled,
                        activation,
                        equation,
                        is_current,
                        branch_ordinal,
                        pos,
                        neg,
                        sources,
                    )
                }
                (false, true) => {
                    let scaled = multiply(hir, amplitude.id, *left, expression.span);
                    extract_expression(
                        hir,
                        noise,
                        *right,
                        scaled,
                        activation,
                        equation,
                        is_current,
                        branch_ordinal,
                        pos,
                        neg,
                        sources,
                    )
                }
                (false, false) => Ok(()),
            }
        }
        HirExprKind::Binary { op, left, right } if op == "Div" => {
            if noise.contains(*right) {
                return Err(unsupported("divisor"));
            }
            let scaled = binary(hir, "Div", amplitude.id, *right, expression.span);
            extract_expression(
                hir,
                noise,
                *left,
                scaled,
                activation,
                equation,
                is_current,
                branch_ordinal,
                pos,
                neg,
                sources,
            )
        }
        HirExprKind::Unary { op, operand } if matches!(op.as_str(), "Neg" | "Pos") => {
            extract_expression(
                hir,
                noise,
                *operand,
                amplitude,
                activation,
                equation,
                is_current,
                branch_ordinal,
                pos,
                neg,
                sources,
            )
        }
        HirExprKind::Conditional { .. } => {
            // A right-nested chain is extracted in a loop: each arm's
            // else-branch carries the activation on into the next, as
            // extracting each else-branch in turn would.
            let (arms, tail) = hir.conditional_chain(expr);
            let mut activation = activation;
            for (index, &[conditional, condition, then_expr]) in arms.iter().enumerate() {
                let span = hir.expressions[usize::from(conditional)].span;
                if noise.contains(condition) {
                    return Err(IrDiagnostic::error(
                        CompilerPhase::HirLowering,
                        "noise function in a condition (noise terms must enter contributions additively, optionally scaled)",
                        span,
                    ));
                }
                if noise.contains(then_expr) {
                    let branch_activation =
                        combine_activation(hir, activation.clone(), condition, false, span);
                    extract_expression(
                        hir,
                        noise,
                        then_expr,
                        amplitude.clone(),
                        Some(branch_activation),
                        equation,
                        is_current,
                        branch_ordinal,
                        pos,
                        neg,
                        sources,
                    )?;
                }
                let next = arms.get(index + 1).map_or(tail, |arm| arm[0]);
                if !noise.contains(next) {
                    return Ok(());
                }
                activation = Some(combine_activation(hir, activation, condition, true, span));
            }
            extract_expression(
                hir,
                noise,
                tail,
                amplitude,
                activation,
                equation,
                is_current,
                branch_ordinal,
                pos,
                neg,
                sources,
            )
        }
        HirExprKind::Call { name, args } if name == "slew" && args.len() == 1 => {
            // With both rates omitted, slew is an exact stateless identity.
            // Retain its source in the static projection, including amplitude
            // and activation, instead of treating it as a dynamic transfer.
            extract_expression(
                hir,
                noise,
                args[0],
                amplitude,
                activation,
                equation,
                is_current,
                branch_ordinal,
                pos,
                neg,
                sources,
            )
        }
        HirExprKind::Call { .. } => {
            // This partial projection cannot represent general linearization.
            // The grouped plan reads the original call, exactly as when its
            // process is read through an assignment. It owns the small-signal
            // transfer; backend validation still checks the retained operation.
            Ok(())
        }
        _ => Err(unsupported("nonlinear or dynamic position")),
    }
}

fn combine_activation(
    hir: &mut HirModel,
    parent: Option<HirExprRef>,
    condition: ExprId,
    negate: bool,
    span: SourceSpanRef,
) -> HirExprRef {
    let condition = if negate {
        unary(hir, "Not", condition, span)
    } else {
        expr_ref(hir, condition)
    };
    match parent {
        Some(parent) => binary(hir, "And", parent.id, condition.id, span),
        None => condition,
    }
}

fn multiply(hir: &mut HirModel, left: ExprId, right: ExprId, span: SourceSpanRef) -> HirExprRef {
    binary(hir, "Mul", left, right, span)
}

fn binary(
    hir: &mut HirModel,
    op: &str,
    left: ExprId,
    right: ExprId,
    span: SourceSpanRef,
) -> HirExprRef {
    append_expression(
        hir,
        HirExprKind::Binary {
            op: op.into(),
            left,
            right,
        },
        "binary",
        span,
    )
}

fn unary(hir: &mut HirModel, op: &str, operand: ExprId, span: SourceSpanRef) -> HirExprRef {
    append_expression(
        hir,
        HirExprKind::Unary {
            op: op.into(),
            operand,
        },
        "unary",
        span,
    )
}

fn append_number(hir: &mut HirModel, value: f64, span: SourceSpanRef) -> HirExprRef {
    append_expression(
        hir,
        HirExprKind::Number {
            value,
            raw: value.to_string().into(),
        },
        "number",
        span,
    )
}

fn append_expression(
    hir: &mut HirModel,
    kind: HirExprKind,
    label: &str,
    span: SourceSpanRef,
) -> HirExprRef {
    let id = ExprId::from(hir.expressions.len());
    hir.expressions.push(HirExpression { id, kind, span });
    HirExprRef {
        id,
        kind: label.into(),
        span,
    }
}

fn expr_ref(hir: &HirModel, id: ExprId) -> HirExprRef {
    let expression = &hir.expressions[usize::from(id)];
    HirExprRef {
        id,
        kind: expression_kind_label(&expression.kind).into(),
        span: expression.span,
    }
}

fn expression_kind_label(kind: &HirExprKind) -> &'static str {
    match kind {
        HirExprKind::NullArgument => "null_argument",
        HirExprKind::Number { .. } => "number",
        HirExprKind::StringLiteral { .. } => "string",
        HirExprKind::Identifier { .. } => "identifier",
        HirExprKind::SystemFunction { .. } => "system_function",
        HirExprKind::Binary { .. } => "binary",
        HirExprKind::Unary { .. } => "unary",
        HirExprKind::ArrayIndex { .. } => "array-index",
        HirExprKind::Conditional { .. } => "conditional",
        HirExprKind::Call { .. } => "call",
        HirExprKind::BranchAccess { .. } => "branch_access",
        HirExprKind::NamedBranchAccess { .. } => "named_branch_access",
        HirExprKind::ArrayAccess { .. } => "array_access",
        HirExprKind::ArrayLiteral { .. } => "array_literal",
        HirExprKind::AnalogOperator { .. } => "analog_operator",
        HirExprKind::NoiseSource { .. } => "noise_source",
    }
}

/// HIR validation requires children to precede their parents. Record
/// membership once in that order, even for shared subexpressions. Before
/// the first source there is nothing to propagate, so a silent model needs
/// no table. Noise planning only appends source-free synthetic expressions.
pub(super) struct NoisePresence(Vec<bool>);

impl NoisePresence {
    pub(super) fn new(expressions: &[HirExpression]) -> Self {
        let Some(first) = expressions.iter().position(|expr| is_source(&expr.kind)) else {
            return Self(Vec::new());
        };
        let mut present = vec![false; expressions.len()];
        let mut children = Vec::new();
        for (index, expression) in expressions.iter().enumerate().skip(first) {
            if is_source(&expression.kind) {
                present[index] = true;
            } else {
                children.clear();
                push_expression_children(&expression.kind, &mut children);
                present[index] = children
                    .iter()
                    .any(|&id| present.get(usize::from(id)).copied().unwrap_or(false));
            }
        }
        Self(present)
    }

    pub(super) fn contains(&self, id: ExprId) -> bool {
        self.0.get(usize::from(id)).copied().unwrap_or(false)
    }
}

fn is_source(kind: &HirExprKind) -> bool {
    match kind {
        HirExprKind::NoiseSource { .. } => true,
        HirExprKind::Call { name, .. } | HirExprKind::SystemFunction { name, .. } => {
            is_noise_call(name)
        }
        _ => false,
    }
}

pub(super) fn contains_noise(hir: &HirModel, root: ExprId) -> bool {
    let mut stack = vec![root];
    let mut visited = std::collections::HashSet::new();
    while let Some(expr) = stack.pop() {
        if !visited.insert(expr) {
            continue;
        }
        let Some(expression) = hir.expressions.get(usize::from(expr)) else {
            // Arena integrity is diagnosed by HIR validation. Keep plan
            // validation total so a malformed child reference cannot panic
            // while gathering the complete artifact diagnostic set.
            continue;
        };
        if is_source(&expression.kind) {
            return true;
        }
        push_expression_children(&expression.kind, &mut stack);
    }
    false
}

/// Append operand IDs without allocating an expression copy.
pub(super) fn push_expression_children(kind: &HirExprKind, stack: &mut Vec<ExprId>) {
    match kind {
        HirExprKind::Binary { left, right, .. } => stack.extend([*left, *right]),
        HirExprKind::Unary { operand, .. } | HirExprKind::ArrayIndex { operand, .. } => {
            stack.push(*operand)
        }
        HirExprKind::Conditional {
            condition,
            then_expr,
            else_expr,
        } => stack.extend([*condition, *then_expr, *else_expr]),
        HirExprKind::Call { args, .. }
        | HirExprKind::SystemFunction { args, .. }
        | HirExprKind::ArrayLiteral { elements: args, .. } => stack.extend(args.iter().copied()),
        HirExprKind::ArrayAccess { index, packed, .. } => {
            stack.push(*index);
            stack.extend(packed.iter().map(|packed| packed.bit));
        }
        HirExprKind::AnalogOperator { op } => push_analog_children(op, stack),
        HirExprKind::NullArgument
        | HirExprKind::Number { .. }
        | HirExprKind::StringLiteral { .. }
        | HirExprKind::Identifier { .. }
        | HirExprKind::BranchAccess { .. }
        | HirExprKind::NamedBranchAccess { .. } => {}
        HirExprKind::NoiseSource { operands, .. } => stack.extend(operands.iter().copied()),
    }
}

pub(super) fn is_noise_call(name: &str) -> bool {
    matches!(
        name.trim_start_matches('$'),
        "white_noise" | "flicker_noise" | "noise_table" | "noise_table_log"
    )
}

/// The Xyce mechanism name, `<kind>_<pos>_<neg>[_<label>]`, of a noise
/// source on the branch between `pos` and `neg`.
#[cfg(feature = "rust-codegen")]
pub(crate) fn branch_mechanism(
    mir: &MirModel,
    kind: CanonicalNoiseSourceKind,
    pos: Option<NodeId>,
    neg: Option<NodeId>,
    label: Option<&str>,
) -> SmolStr {
    canonical_mechanism(kind, &endpoint(mir, pos), &endpoint(mir, neg), label)
}

/// [`branch_mechanism`] of a branch named by its endpoints as the source
/// writes them, `[pos, neg]` with ground spelled `0`.
#[cfg(feature = "rust-codegen")]
pub(crate) fn authored_branch_mechanism(
    kind: CanonicalNoiseSourceKind,
    [pos, neg]: &[SmolStr; 2],
    label: Option<&str>,
) -> SmolStr {
    compose_mechanism(
        kind,
        (pos != "0").then_some(pos.as_str()),
        (neg != "0").then_some(neg.as_str()),
        label,
    )
}

fn canonical_mechanism(
    kind: CanonicalNoiseSourceKind,
    pos: &CanonicalNoiseEndpoint,
    neg: &CanonicalNoiseEndpoint,
    label: Option<&str>,
) -> SmolStr {
    compose_mechanism(
        kind,
        pos.node.map(|_| pos.name.as_str()),
        neg.node.map(|_| neg.name.as_str()),
        label,
    )
}

/// `<kind>_<pos>_<neg>[_<label>]`, where a `None` endpoint is ground.
fn compose_mechanism(
    kind: CanonicalNoiseSourceKind,
    pos: Option<&str>,
    neg: Option<&str>,
    label: Option<&str>,
) -> SmolStr {
    let kind = match kind {
        CanonicalNoiseSourceKind::White => "WHITE",
        CanonicalNoiseSourceKind::Flicker => "FLICKER",
        CanonicalNoiseSourceKind::Table => "TABLE",
    };
    let identifier = |node: Option<&str>| canonical_identifier(node.unwrap_or(""), node.is_none());
    let mut mechanism = format!("{kind}_{}_{}", identifier(pos), identifier(neg));
    if let Some(label) = label {
        let label = canonical_identifier(label, false);
        if !label.is_empty() {
            mechanism.push('_');
            mechanism.push_str(&label);
        }
    }
    mechanism.into()
}

fn canonical_identifier(value: &str, ground: bool) -> String {
    if ground {
        return "GND".to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut separator = false;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '#') {
            if separator && !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            separator = false;
            out.push(character.to_ascii_uppercase());
        } else {
            separator = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

pub(super) fn string_literal(hir: &HirModel, id: ExprId) -> Option<SmolStr> {
    match &hir.expressions[usize::from(id)].kind {
        HirExprKind::StringLiteral { value } => Some(value.clone()),
        _ => None,
    }
}

pub(crate) fn push_analog_children(op: &HirAnalogOperator, stack: &mut Vec<ExprId>) {
    match op {
        HirAnalogOperator::Limit {
            proposed,
            candidate,
            type_metadata,
            ..
        } => {
            stack.extend([*proposed, *candidate]);
            stack.extend(type_metadata.iter().copied());
        }
        HirAnalogOperator::LimiterArgument { .. } => {}
    }
}

#[cfg(test)]
mod mechanism_tests {
    use super::*;

    fn endpoint(name: &str, ground: bool) -> CanonicalNoiseEndpoint {
        CanonicalNoiseEndpoint {
            node: (!ground).then(|| NodeId::new(0)),
            name: name.into(),
            is_internal: false,
        }
    }

    /// A composed mechanism reaches a saved result as the name of a ranked
    /// contributor row, and the engine's reader accepts a mechanism by shape:
    /// non-empty ASCII drawn from alphanumerics, `_`, `-` and `#`. Node and
    /// label names come out of arbitrary Verilog-A source, so it is this
    /// sanitizer, not the model author, that has to keep that true.
    #[test]
    fn a_composed_mechanism_stays_inside_the_persistable_character_class() {
        let sources = [
            ("d", "s", Some("channel thermal")),
            ("net 1", "net.2", Some("shot/noise")),
            ("\\weird$name", "gnd!", Some("émigré")),
            ("d#int", "s", None),
            ("+++", "***", Some("---")),
            ("", "", Some("")),
        ];

        for (positive, negative, label) in sources {
            for kind in [
                CanonicalNoiseSourceKind::White,
                CanonicalNoiseSourceKind::Flicker,
                CanonicalNoiseSourceKind::Table,
            ] {
                let mechanism = canonical_mechanism(
                    kind,
                    &endpoint(positive, false),
                    &endpoint(negative, false),
                    label,
                );
                assert!(
                    !mechanism.is_empty()
                        && mechanism.bytes().all(|byte| byte.is_ascii_alphanumeric()
                            || matches!(byte, b'_' | b'-' | b'#')),
                    "'{positive}'/'{negative}'/{label:?} composes '{mechanism}', \
                     which no result can be written with"
                );
            }
        }
    }

    /// Grounded endpoints are named rather than left blank, so the kind prefix
    /// is never the whole mechanism and two sources on different rails stay
    /// distinguishable.
    #[test]
    fn a_grounded_endpoint_is_named() {
        let mechanism = canonical_mechanism(
            CanonicalNoiseSourceKind::White,
            &endpoint("p", false),
            &endpoint("0", true),
            Some("thermal"),
        );
        assert_eq!(mechanism, "WHITE_P_GND_THERMAL");
    }
}
