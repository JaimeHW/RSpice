//! Behavioral expression preprocessing shared by flattening and circuit build.
//!
//! User-defined `.FUNC` calls and scalar `.PARAM` references are expanded here,
//! while circuit-state probes such as `V(...)` and `I(...)` remain symbolic for
//! the behavioral compiler and final circuit binding pass. A `.FUNC` formal
//! written as a probe operand reads as the deck's simulator reads it (see
//! [`FunctionProbeOperands`]).

use super::{
    BinOpKind, Expr as NetExpr, ParamContext, ParameterResolutionError, ParameterResolver,
    ParseExpressionWithAbortError as NetExpressionParseWithAbortError, UnaryOpKind,
    parse_expression as parse_net_expr,
};
use crate::{
    Value,
    abort_signal::{AbortSignal, NoAbort},
};
use std::collections::{HashMap, HashSet};

/// Analysis quantities whose value is supplied by the active solver point.
/// This spelling table is shared by retention, dependency inspection, and
/// behavioral expansion so a live quantity cannot be frozen by one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeSpecialQuantity {
    Time,
    Frequency,
    Temperature,
    ThermalVoltage,
    Gmin,
}

pub fn runtime_special_quantity(name: &str) -> Option<RuntimeSpecialQuantity> {
    match name.to_ascii_uppercase().as_str() {
        "TIME" => Some(RuntimeSpecialQuantity::Time),
        "FREQ" | "HERTZ" => Some(RuntimeSpecialQuantity::Frequency),
        "TEMP" | "TEMPER" => Some(RuntimeSpecialQuantity::Temperature),
        "VT" => Some(RuntimeSpecialQuantity::ThermalVoltage),
        "GMIN" => Some(RuntimeSpecialQuantity::Gmin),
        _ => None,
    }
}

/// Circuit-solution dependency class found in a parameter expression.
///
/// Xyce separates direct branch-bearing device currents (`V`, `E`, `H`, and
/// `L` designators) from lead currents on all other device classes. Behavioral
/// (`B`) sources enter both of Xyce's internal vectors, so lead-current
/// precedence classifies them as lead currents. The distinction is
/// diagnostic-only here: every class is invalid in `.PARAM`, `.CSPARAM`, and
/// `.GLOBAL_PARAM` expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterCircuitProbeKind {
    NodeVoltage,
    DeviceCurrent,
    LeadCurrent,
}

impl ParameterCircuitProbeKind {
    pub fn diagnostic_label(self) -> &'static str {
        match self {
            Self::NodeVoltage => "Node Voltage",
            Self::DeviceCurrent => "Device Current",
            Self::LeadCurrent => "Lead Current",
        }
    }

    fn precedence(self) -> u8 {
        match self {
            Self::NodeVoltage => 0,
            Self::DeviceCurrent => 1,
            Self::LeadCurrent => 2,
        }
    }
}

/// Typed circuit probe retained from a parsed parameter expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterCircuitProbe {
    pub kind: ParameterCircuitProbeKind,
    pub reference: String,
}

/// Classify a circuit probe in a parameter expression without evaluating it.
///
/// The expression is parsed through RSpice's strict behavioral grammar first
/// and the netlist parameter grammar second. No textual or path allowlist is
/// involved. If several probe classes occur, Xyce's diagnostic precedence is
/// retained: lead current, then device current, then node voltage.
pub fn parameter_expression_circuit_probe(expression: &str) -> Option<ParameterCircuitProbe> {
    if let Ok(expression) = crate::expr::parse_expression_strict(expression) {
        return strict_parameter_circuit_probe(&expression);
    }
    parse_net_expr(expression)
        .ok()
        .and_then(|expression| net_parameter_circuit_probe(&expression))
}

fn preferred_parameter_probe(
    current: Option<ParameterCircuitProbe>,
    candidate: Option<ParameterCircuitProbe>,
) -> Option<ParameterCircuitProbe> {
    match (current, candidate) {
        (None, candidate) => candidate,
        (current, None) => current,
        (Some(current), Some(candidate))
            if candidate.kind.precedence() > current.kind.precedence() =>
        {
            Some(candidate)
        }
        (Some(current), Some(_)) => Some(current),
    }
}

fn strict_parameter_circuit_probe(expression: &crate::expr::Expr) -> Option<ParameterCircuitProbe> {
    match expression {
        crate::expr::Expr::NodeVoltage(node) => {
            canonical_node_probe_reference(node).map(|reference| ParameterCircuitProbe {
                kind: ParameterCircuitProbeKind::NodeVoltage,
                reference: format!("V({reference})"),
            })
        }
        crate::expr::Expr::BranchCurrent(device) => {
            canonical_device_probe_reference(device).map(|reference| ParameterCircuitProbe {
                kind: parameter_current_probe_kind(&reference),
                reference: format!("I({reference})"),
            })
        }
        crate::expr::Expr::Unary { operand, .. } => strict_parameter_circuit_probe(operand),
        crate::expr::Expr::Binary { left, right, .. } => preferred_parameter_probe(
            strict_parameter_circuit_probe(left),
            strict_parameter_circuit_probe(right),
        ),
        crate::expr::Expr::Function { args, .. } => args.iter().fold(None, |current, argument| {
            preferred_parameter_probe(current, strict_parameter_circuit_probe(argument))
        }),
        crate::expr::Expr::LookupTable { input, .. } => strict_parameter_circuit_probe(input),
        crate::expr::Expr::Const(_)
        | crate::expr::Expr::StringLiteral(_)
        | crate::expr::Expr::Time
        | crate::expr::Expr::Frequency
        | crate::expr::Expr::Temperature
        | crate::expr::Expr::ThermalVoltage
        | crate::expr::Expr::Gmin => None,
    }
}

fn net_parameter_circuit_probe(expression: &NetExpr) -> Option<ParameterCircuitProbe> {
    match expression {
        NetExpr::UnaryOp { operand, .. } => net_parameter_circuit_probe(operand),
        NetExpr::BinOp { left, right, .. } => preferred_parameter_probe(
            net_parameter_circuit_probe(left),
            net_parameter_circuit_probe(right),
        ),
        NetExpr::FnCall { name, args } if name.eq_ignore_ascii_case("V") => {
            let references = args
                .iter()
                .map(net_atomic_node_reference)
                .collect::<Option<Vec<_>>>()?;
            if !matches!(references.len(), 1 | 2) {
                return None;
            }
            Some(ParameterCircuitProbe {
                kind: ParameterCircuitProbeKind::NodeVoltage,
                reference: format!("V({})", references.join(",").to_ascii_uppercase()),
            })
        }
        NetExpr::FnCall { name, args } if name.eq_ignore_ascii_case("I") => {
            let [target] = args.as_slice() else {
                return None;
            };
            let target = net_atomic_device_reference(target)?.to_ascii_uppercase();
            Some(ParameterCircuitProbe {
                kind: parameter_current_probe_kind(&target),
                reference: format!("I({target})"),
            })
        }
        NetExpr::FnCall { args, .. } => args.iter().fold(None, |current, argument| {
            preferred_parameter_probe(current, net_parameter_circuit_probe(argument))
        }),
        NetExpr::Number(_)
        | NetExpr::ComplexNumber(_)
        | NetExpr::StringLiteral(_)
        | NetExpr::Param(_) => None,
    }
}

fn net_atomic_node_reference(expression: &NetExpr) -> Option<String> {
    match expression {
        NetExpr::Param(name) => canonical_atomic_node_reference(name),
        NetExpr::Number(value) if value.is_finite() => Some(serialize_expr(expression)),
        _ => None,
    }
}

fn net_atomic_device_reference(expression: &NetExpr) -> Option<String> {
    let NetExpr::Param(name) = expression else {
        return None;
    };
    if !is_atomic_probe_reference_token(name) {
        return None;
    }
    let local_name = name.rsplit(':').next().unwrap_or(name);
    local_name
        .chars()
        .next()
        .is_some_and(|designator| designator.is_ascii_alphabetic())
        .then(|| name.clone())
}

fn is_atomic_probe_reference_token(reference: &str) -> bool {
    !reference.is_empty()
        && reference.split(':').all(|segment| !segment.is_empty())
        && reference.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '_' | '.' | '#' | ':' | '$' | '!')
        })
}

fn canonical_atomic_node_reference(reference: &str) -> Option<String> {
    if is_atomic_probe_reference_token(reference) {
        return Some(reference.to_ascii_uppercase());
    }
    match crate::expr::parse_expression_strict(reference) {
        Ok(crate::expr::Expr::Const(value)) if value.is_finite() => {
            Some(reference.to_ascii_uppercase())
        }
        _ => None,
    }
}

fn canonical_node_probe_reference(reference: &str) -> Option<String> {
    let references = reference
        .split(',')
        .map(str::trim)
        .map(canonical_atomic_node_reference)
        .collect::<Option<Vec<_>>>()?;
    if !matches!(references.len(), 1 | 2) {
        return None;
    }
    Some(references.join(","))
}

fn canonical_device_probe_reference(reference: &str) -> Option<String> {
    if !is_atomic_probe_reference_token(reference) {
        return None;
    }
    let local_name = reference.rsplit(':').next().unwrap_or(reference);
    local_name
        .chars()
        .next()
        .is_some_and(|designator| designator.is_ascii_alphabetic())
        .then(|| reference.to_ascii_uppercase())
}

fn parameter_current_probe_kind(device: &str) -> ParameterCircuitProbeKind {
    let device = device.trim_start();
    let local_name = if device.starts_with('X') || device.starts_with('x') {
        device.rsplit(':').next().unwrap_or(device)
    } else {
        device
    };
    match local_name
        .chars()
        .next()
        .map(|designator| designator.to_ascii_uppercase())
    {
        Some('V' | 'E' | 'H' | 'L') => ParameterCircuitProbeKind::DeviceCurrent,
        _ => ParameterCircuitProbeKind::LeadCurrent,
    }
}

/// Match the evaluator's production recursion guard. Expansion depth counts
/// named `.FUNC` and `.GLOBAL_PARAM` dependencies only; ordinary AST shape is
/// not recursion and must not consume this budget.
const MAX_NAMED_EXPANSION_DEPTH: usize = 4096;
const MAX_EXPANDED_EXPRESSION_NODES: usize = 1_000_000;
const STACK_SAFE_CONSTANT_FOLD_DEPTH: usize = 256;
const LARGE_FUNCTION_GRAPH_THRESHOLD: usize = 64;

/// Prepare a behavioral source expression for strict compilation.
///
/// - Expands user-defined `.FUNC` calls recursively.
/// - Substitutes scoped `.PARAM` identifiers when available.
/// - Leaves non-user function calls and circuit probes untouched.
pub fn prepare_behavioral_expression(
    expression: &str,
    params: &ParamContext,
) -> Result<String, String> {
    match prepare_behavioral_expression_impl(expression, params, false, None, false, &NoAbort) {
        Ok(expression) => Ok(expression),
        Err(BehavioralPreparationError::Semantic(error)) => Err(error),
        Err(BehavioralPreparationError::Aborted) => {
            unreachable!("NoAbort cannot cancel behavioral preparation")
        }
    }
}

/// Expand scoped definitions while keeping selected parameter identities as
/// AST leaves. Numerical placeholders are unsafe here: constant folding can
/// consume their value or select a branch before the real coordinate is bound.
pub(crate) fn prepare_behavioral_expression_preserving_parameters_with_abort(
    expression: &str,
    params: &ParamContext,
    preserved_parameters: &HashSet<String>,
    abort: &dyn AbortSignal,
) -> Result<String, BehavioralPreparationError> {
    prepare_behavioral_expression_impl(
        expression,
        params,
        false,
        Some(preserved_parameters),
        false,
        abort,
    )
}

/// Prepare one tree of an output expression for checking: parameters fold
/// as [`prepare_behavioral_expression`] folds them, but the formals of the
/// body it is stay as written and a call to a user function stays a call,
/// since each body the expression reaches is checked once as its own tree.
pub(crate) fn prepare_output_tree_with_abort(
    expression: &str,
    params: &ParamContext,
    formals: &HashSet<String>,
    abort: &dyn AbortSignal,
) -> Result<String, BehavioralPreparationError> {
    prepare_behavioral_expression_impl(expression, params, false, Some(formals), true, abort)
}

/// Prepare a behavioral expression while retaining its original spelling when
/// expansion leaves the parsed AST unchanged.
///
/// This is intended for element metadata whose textual representation is part
/// of the flattened-netlist contract. Expressions that actually expand a
/// parameter or user function still receive the normal canonical serialization.
pub(crate) fn prepare_behavioral_expression_preserving_spelling_with_abort(
    expression: &str,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<String, BehavioralPreparationError> {
    prepare_behavioral_expression_impl(expression, params, true, None, false, abort)
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum BehavioralPreparationError {
    Aborted,
    Semantic(String),
}

impl From<String> for BehavioralPreparationError {
    fn from(error: String) -> Self {
        Self::Semantic(error)
    }
}

#[doc(hidden)]
pub fn prepare_behavioral_expression_with_abort(
    expression: &str,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<String, BehavioralPreparationError> {
    prepare_behavioral_expression_impl(expression, params, false, None, false, abort)
}

/// Expand `.FUNC` calls while preserving ordinary and global parameter leaves.
///
/// Output-only operators such as Xyce `DDX` need the authored differentiation
/// target to survive function substitution. Ordinary behavioral preparation
/// intentionally folds numeric parameters, so output evaluation uses this
/// narrower expansion before applying its typed probe/operator rewrites.
pub fn expand_output_user_functions(
    expression: &str,
    params: &ParamContext,
) -> Result<String, String> {
    let protected_identifiers = params
        .all_params()
        .into_iter()
        .map(|(name, _)| name.to_ascii_uppercase())
        .collect();
    match expand_output_user_functions_with_abort(
        expression,
        params,
        &protected_identifiers,
        &NoAbort,
    ) {
        Ok(expression) => Ok(expression),
        Err(BehavioralPreparationError::Semantic(error)) => Err(error),
        Err(BehavioralPreparationError::Aborted) => {
            unreachable!("NoAbort cannot cancel output function expansion")
        }
    }
}

#[doc(hidden)]
pub fn expand_output_user_functions_with_abort(
    expression: &str,
    params: &ParamContext,
    protected_identifiers: &HashSet<String>,
    abort: &dyn AbortSignal,
) -> Result<String, BehavioralPreparationError> {
    if abort.is_aborted() {
        return Err(BehavioralPreparationError::Aborted);
    }
    if !references_defined_function_with_abort(expression, params, abort)? {
        return Ok(expression.to_string());
    }
    let expression = expand_spice_poly_expression(expression, abort)?;
    let mut probe_protector = ProbeProtector::with_protected_identifiers(protected_identifiers);
    let protected_expression = probe_protector.protect_with_abort(&expression, abort)?;
    let parsed = match params.parse_expression_with_abort(&protected_expression, abort) {
        Ok(expression) => expression,
        Err(NetExpressionParseWithAbortError::Aborted) => {
            return Err(BehavioralPreparationError::Aborted);
        }
        Err(NetExpressionParseWithAbortError::Parse(error)) => {
            return Err(BehavioralPreparationError::Semantic(error.to_string()));
        }
    };
    let expanded = {
        let mut expander =
            FunctionExpander::new_preserving_parameters(params, &mut probe_protector, abort);
        expander.expand_expr(&parsed, 0)?
    };
    if abort.is_aborted() {
        return Err(BehavioralPreparationError::Aborted);
    }
    probe_protector.restore_with_abort(&serialize_expr(&expanded), abort)
}

fn references_defined_function_with_abort(
    expression: &str,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<bool, BehavioralPreparationError> {
    if params.function_count() == 0 {
        return Ok(false);
    }
    any_expression_identifier_with_abort(expression, abort, |name, is_call| {
        is_call && params.has_function(name)
    })
}

/// Visit identifiers in expressions or complete source lines, excluding quoted
/// strings. The call flag distinguishes function and parameter namespaces.
pub(super) fn any_expression_identifier_with_abort(
    expression: &str,
    abort: &dyn AbortSignal,
    mut predicate: impl FnMut(&str, bool) -> bool,
) -> Result<bool, BehavioralPreparationError> {
    let chars = expression.chars().collect::<Vec<_>>();
    let mut index = 0usize;
    while index < chars.len() {
        if index.is_multiple_of(64) && abort.is_aborted() {
            return Err(BehavioralPreparationError::Aborted);
        }
        if chars[index] == '"' {
            // A string runs to the next quote; a backslash in it is text.
            index += 1;
            while index < chars.len() {
                if index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(BehavioralPreparationError::Aborted);
                }
                let character = chars[index];
                index += 1;
                if character == '"' {
                    break;
                }
            }
            continue;
        }
        if !is_ident_start(chars[index]) {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < chars.len() && is_ident_continue(chars[index]) {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(BehavioralPreparationError::Aborted);
            }
            index += 1;
        }
        let name = chars[start..index].iter().collect::<String>();
        while index < chars.len() && chars[index].is_whitespace() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(BehavioralPreparationError::Aborted);
            }
            index += 1;
        }
        if predicate(&name, chars.get(index) == Some(&'(')) {
            return Ok(true);
        }
    }
    if abort.is_aborted() {
        return Err(BehavioralPreparationError::Aborted);
    }
    Ok(false)
}

fn prepare_behavioral_expression_impl(
    expression: &str,
    params: &ParamContext,
    preserve_unchanged_spelling: bool,
    preserved_parameters: Option<&HashSet<String>>,
    keep_user_calls: bool,
    abort: &dyn AbortSignal,
) -> Result<String, BehavioralPreparationError> {
    if abort.is_aborted() {
        return Err(BehavioralPreparationError::Aborted);
    }
    let expression = expand_spice_poly_expression(expression, abort)?;
    let mut probe_protector = ProbeProtector::default();
    let protected_expression = probe_protector.protect_with_abort(&expression, abort)?;

    // The strict behavioral compiler reads canonical operators. Preserve
    // grouping and lower XOR even when no parameters or functions changed.
    use super::parser::OperatorSyntax;
    let lower_operators = match params.operator_syntax() {
        OperatorSyntax::Spice => false,
        OperatorSyntax::Qspice => {
            protected_expression.contains('^') || protected_expression.contains("**")
        }
        OperatorSyntax::Ltspice | OperatorSyntax::Xyce => {
            protected_expression.contains(['^', '&', '|', '~'])
                || (params.ltspice_operators() && protected_expression.contains('!'))
                || protected_expression.contains("**")
        }
    };

    // Keep legacy behavior when the permissive parser cannot parse a
    // non-standard expression; strict parser will still validate later.
    let parsed = match params.parse_expression_with_abort(&protected_expression, abort) {
        Ok(expr) => expr,
        Err(NetExpressionParseWithAbortError::Aborted) => {
            return Err(BehavioralPreparationError::Aborted);
        }
        Err(NetExpressionParseWithAbortError::Parse(error)) if lower_operators => {
            return Err(BehavioralPreparationError::Semantic(error.to_string()));
        }
        Err(NetExpressionParseWithAbortError::Parse(_)) => return Ok(expression),
    };
    let canonical_original =
        (preserve_unchanged_spelling && !lower_operators).then(|| serialize_expr(&parsed));

    let expanded = {
        let mut expander = FunctionExpander::new(params, &mut probe_protector, abort);
        expander.preserved_parameters = preserved_parameters;
        expander.keep_user_calls = keep_user_calls;
        expander.expand_expr(&parsed, 0)?
    };
    if abort.is_aborted() {
        return Err(BehavioralPreparationError::Aborted);
    }
    let canonical_expanded = serialize_expr(&expanded);
    if canonical_original
        .as_ref()
        .is_some_and(|original| canonical_expanded == *original)
    {
        // Preparation is an expansion step, not a formatting pass. Preserving
        // the caller's spelling when the AST is unchanged keeps flattened
        // element metadata stable and avoids needless textual churn.
        Ok(expression)
    } else {
        probe_protector.restore_with_abort(&canonical_expanded, abort)
    }
}

/// Draw each random call of `prepared` once and put its number in its place.
///
/// `prepared` is a value kept as text, because it waits for the temperature
/// or for the circuit's state and is worked out again whenever they change; a
/// random value is drawn once, where it is written. A call whose own
/// arguments wait stays as it is. `None` when nothing was drawn.
#[doc(hidden)]
pub fn draw_random_calls(
    prepared: &str,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<Option<String>, BehavioralPreparationError> {
    let upper = prepared.to_ascii_uppercase();
    if !["GAUSS", "UNIF", "MC", "FLAT", "RAND", "LIMIT"]
        .iter()
        .any(|name| upper.contains(name))
    {
        return Ok(None);
    }
    let mut probe_protector = ProbeProtector::default();
    let protected = probe_protector.protect_with_abort(prepared, abort)?;
    let mut parsed = match params.parse_expression_with_abort(&protected, abort) {
        Ok(parsed) => parsed,
        Err(NetExpressionParseWithAbortError::Aborted) => {
            return Err(BehavioralPreparationError::Aborted);
        }
        Err(NetExpressionParseWithAbortError::Parse(_)) => return Ok(None),
    };
    if !draw_calls(&mut parsed, params, abort)? {
        return Ok(None);
    }
    probe_protector
        .restore_with_abort(&serialize_expr(&parsed), abort)
        .map(Some)
}

fn draw_calls(
    expression: &mut NetExpr,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<bool, BehavioralPreparationError> {
    let drawn = match expression {
        NetExpr::Number(_)
        | NetExpr::ComplexNumber(_)
        | NetExpr::StringLiteral(_)
        | NetExpr::Param(_) => return Ok(false),
        NetExpr::UnaryOp { operand, .. } => return draw_calls(operand, params, abort),
        NetExpr::BinOp { left, right, .. } => {
            let left = draw_calls(left, params, abort)?;
            return Ok(draw_calls(right, params, abort)? || left);
        }
        NetExpr::FnCall { name, args } => {
            if !super::draws_random_sample(&name.to_ascii_uppercase(), args.len())
                || args.iter().any(net_expr_references_runtime_quantity)
            {
                let mut drew = false;
                for argument in args {
                    drew |= draw_calls(argument, params, abort)?;
                }
                return Ok(drew);
            }
            super::evaluate_complex_with_functions_and_abort(
                expression,
                params,
                &mut |_| Ok(None),
                &mut |_, _| Ok(None),
                abort,
            )
        }
    };
    let value = drawn.map_err(|error| match error {
        super::ExpressionEvaluationError::Aborted => BehavioralPreparationError::Aborted,
        super::ExpressionEvaluationError::Expression(error) => error.to_string().into(),
    })?;
    *expression = NetExpr::Number(value.re);
    Ok(true)
}

/// [`draw_random_calls`] for a model parameter that waits for the
/// temperature, in the scope of its card.
pub(crate) fn draw_waiting_model_expression(
    expression: &str,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<Option<String>, BehavioralPreparationError> {
    if !params.random_values_in(expression, |_| false).contains("") {
        return Ok(None);
    }
    let waiting = super::MODEL_TEMPERATURE_PARAMETERS
        .into_iter()
        .filter(|name| params.is_model_temperature(name))
        .map(str::to_string)
        .collect();
    let prepared = prepare_behavioral_expression_preserving_parameters_with_abort(
        expression, params, &waiting, abort,
    )?;
    draw_random_calls(&prepared, params, abort)
}

/// Return whether a prepared behavioral expression depends on a quantity that
/// changes with the active analysis point. This shared classifier keeps
/// flattening and circuit construction from making different static/runtime
/// decisions for nested global-parameter expressions.
pub fn behavioral_expression_references_runtime_quantity(expression: &str) -> bool {
    match parse_net_expr(expression) {
        Ok(expression) => net_expr_references_runtime_quantity(&expression),
        Err(_) => match crate::expr::parse_expression_strict(expression) {
            Ok(expression) => strict_expr_references_runtime_quantity(&expression),
            Err(_) => {
                let upper = expression.to_ascii_uppercase();
                upper.contains("V(")
                    || upper.contains("I(")
                    || contains_runtime_identifier(expression)
            }
        },
    }
}

/// Validate a prepared behavioral expression and return its first ordinary
/// identifier that remains unresolved after parameter expansion.
///
/// Runtime quantities and circuit-probe operands are not parameter
/// dependencies. Callers use this after [`prepare_behavioral_expression`] to
/// ensure that the presence of `TIME`, `FREQ`, or a probe cannot mask an
/// unrelated undefined parameter in the same retained runtime expression.
pub(crate) fn validate_prepared_behavioral_runtime_expression(
    expression: &str,
) -> Result<Option<String>, String> {
    let parsed = parse_net_expr(expression).map_err(|error| error.to_string())?;
    if let Some(identifier) = first_unresolved_behavioral_identifier(&parsed) {
        return Ok(Some(identifier.to_ascii_uppercase()));
    }
    crate::expr::parse_expression_strict(expression).map_err(|error| error.to_string())?;
    Ok(None)
}

/// Return whether an expression depends specifically on the active AC
/// frequency. Unlike textual scans, this ignores quoted text, function formal
/// names, and parameter-definition left-hand sides.
#[cfg(test)]
pub fn behavioral_expression_references_frequency(expression: &str) -> bool {
    if let Ok(expression) = parse_net_expr(expression) {
        return net_expr_references_frequency(&expression);
    }
    crate::expr::parse_expression_strict(expression)
        .ok()
        .is_some_and(|expression| strict_expr_references_frequency(&expression))
}

/// Return whether an expression contains an AC frequency symbol that is not
/// explicitly bound in the supplied parameter scope.
///
/// Parsing the permissive parameter AST first preserves the distinction
/// between `FREQ` and `HERTZ` so user-defined constants can shadow either
/// spelling without freezing genuinely runtime-dependent globals.
pub fn behavioral_expression_references_unbound_frequency(
    expression: &str,
    params: &ParamContext,
) -> bool {
    if let Ok(expression) = parse_net_expr(expression) {
        return net_expr_references_unbound_frequency(&expression, params);
    }
    crate::expr::parse_expression_strict(expression)
        .ok()
        .is_some_and(|expression| strict_expr_references_frequency(&expression))
}

fn strict_expr_references_runtime_quantity(expression: &crate::expr::Expr) -> bool {
    match expression {
        crate::expr::Expr::NodeVoltage(_)
        | crate::expr::Expr::BranchCurrent(_)
        | crate::expr::Expr::Time
        | crate::expr::Expr::Frequency
        | crate::expr::Expr::Temperature
        | crate::expr::Expr::ThermalVoltage
        | crate::expr::Expr::Gmin => true,
        crate::expr::Expr::Unary { operand, .. } => {
            strict_expr_references_runtime_quantity(operand)
        }
        crate::expr::Expr::Binary { left, right, .. } => {
            strict_expr_references_runtime_quantity(left)
                || strict_expr_references_runtime_quantity(right)
        }
        crate::expr::Expr::Function { func, args } => {
            *func == crate::expr::Function::SmallSig
                || strict_file_table_function(*func, args)
                || args.iter().any(strict_expr_references_runtime_quantity)
        }
        crate::expr::Expr::LookupTable { input, .. } => {
            strict_expr_references_runtime_quantity(input)
        }
        crate::expr::Expr::Const(_) | crate::expr::Expr::StringLiteral(_) => false,
    }
}

fn strict_expr_references_frequency(expression: &crate::expr::Expr) -> bool {
    match expression {
        crate::expr::Expr::Frequency => true,
        crate::expr::Expr::Unary { operand, .. } => strict_expr_references_frequency(operand),
        crate::expr::Expr::Binary { left, right, .. } => {
            strict_expr_references_frequency(left) || strict_expr_references_frequency(right)
        }
        crate::expr::Expr::Function { args, .. } => {
            args.iter().any(strict_expr_references_frequency)
        }
        crate::expr::Expr::LookupTable { input, .. } => strict_expr_references_frequency(input),
        crate::expr::Expr::Const(_)
        | crate::expr::Expr::StringLiteral(_)
        | crate::expr::Expr::NodeVoltage(_)
        | crate::expr::Expr::BranchCurrent(_)
        | crate::expr::Expr::Time
        | crate::expr::Expr::Temperature
        | crate::expr::Expr::ThermalVoltage
        | crate::expr::Expr::Gmin => false,
    }
}

/// Validate every retained `.GLOBAL_PARAM` expression after the complete
/// top-level scope has been parsed. This provides declaration-order-
/// independent dependency resolution while rejecting cycles, undefined
/// symbols, and circuit probes that Xyce does not permit in global parameters.
pub fn validate_global_parameter_expressions(params: &ParamContext) -> Result<(), String> {
    let mut definitions = params.all_global_expressions();
    definitions.sort_by(|left, right| left.0.cmp(&right.0));
    validate_parameter_expression_definitions(params, &definitions, ParameterExpressionKind::Global)
}

/// Validate every retained ordinary and global parameter expression after a
/// parser scope is complete. Ordinary runtime expressions use the same
/// dependency graph safety as `.GLOBAL_PARAM` while retaining their distinct
/// shadowing and settable semantics.
pub fn validate_parameter_expressions(params: &ParamContext) -> Result<(), String> {
    let mut ordinary = params.all_parameter_expressions();
    ordinary.sort_by(|left, right| left.0.cmp(&right.0));
    validate_parameter_expression_definitions(
        params,
        &ordinary,
        ParameterExpressionKind::Ordinary,
    )?;
    validate_global_parameter_expressions(params)
}

/// Validate retained expressions, then collapse declaration-order-dependent
/// ordinary expressions that become static once the complete scope is known.
/// Static globals receive numeric projections while retaining their bodies.
/// Xyce definitions that still reference `TIME` or `FREQ` remain symbolic
/// for device binding at the active analysis point.
#[cfg(any(test, feature = "test-support"))]
pub fn finalize_parameter_expressions(params: &mut ParamContext) -> Result<(), String> {
    finalize_parameter_expressions_with_abort(params, &NoAbort).map_err(|error| error.to_string())
}

pub(crate) fn finalize_parameter_expressions_with_abort(
    params: &mut ParamContext,
    abort: &dyn AbortSignal,
) -> Result<(), ParameterResolutionError> {
    if abort.is_aborted() {
        return Err(ParameterResolutionError::Aborted);
    }
    validate_parameter_expressions(params).map_err(ParameterResolutionError::Definition)?;
    let mut resolver = ParameterResolver::default();
    let mut definitions = params.all_parameter_expressions();
    definitions.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, expression) in definitions {
        if abort.is_aborted() {
            return Err(ParameterResolutionError::Aborted);
        }
        let prepared = prepare_behavioral_expression(&name, params).map_err(|error| {
            ParameterResolutionError::Definition(parameter_error_with_origin(
                params,
                &name,
                false,
                format!("Unable to resolve parameter {name}: {error}"),
            ))
        })?;
        if params.expression_dialect() == crate::config::ExpressionDialect::Xyce
            && behavioral_expression_references_runtime_quantity(&prepared)
        {
            continue;
        }
        let value = resolver
            .resolve(&name, &expression, params, abort)
            .map_err(|error| match error {
                ParameterResolutionError::Aborted => ParameterResolutionError::Aborted,
                error => ParameterResolutionError::Definition(parameter_error_with_origin(
                    params,
                    &name,
                    false,
                    format!("Unable to resolve parameter {name}: {error}"),
                )),
            })?;
        params.set_complex(&name, value);
    }
    let mut globals = params.all_global_expressions();
    globals.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, expression) in globals {
        if abort.is_aborted() {
            return Err(ParameterResolutionError::Aborted);
        }
        let root = if params.has_parameter_binding(&name) {
            expression.as_str()
        } else {
            name.as_str()
        };
        let resolved = (|| {
            let prepared = prepare_behavioral_expression(root, params)
                .map_err(ParameterResolutionError::Definition)?;
            if !behavioral_expression_references_runtime_quantity(&prepared) {
                resolver.resolve_global(&name, &expression, params, abort)?;
            }
            Ok(())
        })();
        resolved.map_err(|error| match error {
            ParameterResolutionError::Aborted => ParameterResolutionError::Aborted,
            error => ParameterResolutionError::Definition(parameter_error_with_origin(
                params,
                &name,
                true,
                format!("Unable to resolve global parameter {name}: {error}"),
            )),
        })?;
    }
    resolver.materialize_into(params);
    Ok(())
}

/// Resolve every retained parameter expression whose runtime quantities are
/// already bound in `params`.
///
/// The caller supplies the active analysis context (for example TEMP, VT,
/// GMIN, TIME, or FREQ). Expressions that still depend on an unbound runtime
/// quantity remain symbolic. Values are written back to their original
/// ordinary/global namespace so ordinary-parameter shadowing remains intact.
pub fn materialize_available_parameter_expressions(params: &mut ParamContext) -> usize {
    materialize_available_parameter_expressions_with_abort(params, &NoAbort)
        .expect("NoAbort cannot cancel parameter materialization")
}

#[doc(hidden)]
pub fn materialize_available_parameter_expressions_with_abort(
    params: &mut ParamContext,
    abort: &dyn AbortSignal,
) -> Result<usize, ParameterResolutionError> {
    let mut resolved = 0usize;
    let mut resolver = ParameterResolver::default();

    let mut ordinary = params.all_parameter_expressions();
    ordinary.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, expression) in ordinary {
        let prepared = match prepare_behavioral_expression_with_abort(&name, params, abort) {
            Ok(prepared) => prepared,
            Err(BehavioralPreparationError::Aborted) => {
                return Err(ParameterResolutionError::Aborted);
            }
            Err(BehavioralPreparationError::Semantic(_)) => continue,
        };
        if behavioral_expression_references_runtime_quantity(&prepared) {
            continue;
        }
        let value = match resolver.resolve(&name, &expression, params, abort) {
            Ok(value) => value,
            Err(ParameterResolutionError::Aborted) => {
                return Err(ParameterResolutionError::Aborted);
            }
            Err(_) => continue,
        };
        params.set_complex(&name, value);
        resolved += 1;
    }

    let mut globals = params.all_global_expressions();
    globals.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, expression) in globals {
        let root = if params.has_parameter_binding(&name) {
            expression.as_str()
        } else {
            name.as_str()
        };
        let prepared = match prepare_behavioral_expression_with_abort(root, params, abort) {
            Ok(prepared) => prepared,
            Err(BehavioralPreparationError::Aborted) => {
                return Err(ParameterResolutionError::Aborted);
            }
            Err(BehavioralPreparationError::Semantic(_)) => continue,
        };
        if behavioral_expression_references_runtime_quantity(&prepared) {
            continue;
        }
        let value = match resolver.resolve_global(&name, &expression, params, abort) {
            Ok(value) => value,
            Err(ParameterResolutionError::Aborted) => {
                return Err(ParameterResolutionError::Aborted);
            }
            Err(_) => continue,
        };
        params.set_global_complex(&name, value);
        resolved += 1;
    }

    Ok(resolved)
}

fn validate_parameter_expression_definitions(
    params: &ParamContext,
    definitions: &[(String, String)],
    kind: ParameterExpressionKind,
) -> Result<(), String> {
    let description = match kind {
        ParameterExpressionKind::Ordinary => "parameter",
        ParameterExpressionKind::Global => "global parameter",
    };
    let mut static_context = None;
    let mut static_resolver = ParameterResolver::default();
    for (name, expression) in definitions {
        let result = (|| -> Result<(), String> {
            // Expand the definition body itself. Looking up the root by name
            // would select a same-name ordinary binding while validating the
            // independent global namespace.
            let root =
                if kind == ParameterExpressionKind::Global && params.has_parameter_binding(name) {
                    expression.as_str()
                } else {
                    name.as_str()
                };
            let prepared = prepare_behavioral_expression(root, params)
                .map_err(|error| format!("Unable to resolve {description} {name}: {error}"))?;
            let parsed = parse_net_expr(&prepared)
                .map_err(|error| format!("Unable to resolve {description} {name}: {error}"))?;
            if kind == ParameterExpressionKind::Global
                && net_expr_references_special(&parsed, RuntimeSpecialQuantity::Gmin)
            {
                return Err(format!("Global parameter {name} may not reference GMIN"));
            }
            if net_expr_contains_circuit_probe(&parsed) {
                return Err(format!(
                    "{} {name} may not reference node voltages or branch currents",
                    if kind == ParameterExpressionKind::Global {
                        "Global parameter"
                    } else {
                        "Parameter"
                    }
                ));
            }
            if (kind == ParameterExpressionKind::Global
                || params.expression_dialect() == crate::config::ExpressionDialect::Xyce)
                && net_expr_references_runtime_quantity(&parsed)
            {
                if let Some(identifier) = first_unresolved_global_identifier(&parsed) {
                    return Err(format!(
                        "Unable to resolve {description} {name}: Undefined parameter: {identifier}"
                    ));
                }
                crate::expr::parse_expression_strict(&prepared)
                    .map_err(|error| format!("Unable to resolve {description} {name}: {error}"))?;
            } else {
                // Static definitions use the complex numeric language, which has
                // functions (such as IMG) that the real runtime compiler lacks.
                // Validation must not consume the authored statistical stream.
                let isolated = static_context.get_or_insert_with(|| params.isolated_random_clone());
                let result = match kind {
                    ParameterExpressionKind::Ordinary => {
                        static_resolver.resolve(name, expression, isolated, &NoAbort)
                    }
                    ParameterExpressionKind::Global => {
                        static_resolver.resolve_global(name, expression, isolated, &NoAbort)
                    }
                };
                result
                    .map_err(|error| format!("Unable to resolve {description} {name}: {error}"))?;
            }
            Ok(())
        })();
        result.map_err(|error| {
            parameter_error_with_origin(
                params,
                name,
                kind == ParameterExpressionKind::Global,
                error,
            )
        })?;
    }
    Ok(())
}

fn parameter_error_with_origin(
    params: &ParamContext,
    name: &str,
    global: bool,
    message: String,
) -> String {
    match params.expression_origin(name, global) {
        Some(origin) => format!("{origin}: {message}"),
        None => message,
    }
}

fn net_expr_references_special(expression: &NetExpr, special: RuntimeSpecialQuantity) -> bool {
    match expression {
        NetExpr::Param(name) => runtime_special_quantity(name) == Some(special),
        NetExpr::UnaryOp { operand, .. } => net_expr_references_special(operand, special),
        NetExpr::BinOp { left, right, .. } => {
            net_expr_references_special(left, special)
                || net_expr_references_special(right, special)
        }
        NetExpr::FnCall { args, .. } => args
            .iter()
            .any(|argument| net_expr_references_special(argument, special)),
        NetExpr::Number(_) | NetExpr::ComplexNumber(_) | NetExpr::StringLiteral(_) => false,
    }
}

fn net_expr_references_runtime_quantity(expression: &NetExpr) -> bool {
    match expression {
        NetExpr::Param(name) => runtime_special_quantity(name).is_some(),
        NetExpr::UnaryOp { operand, .. } => net_expr_references_runtime_quantity(operand),
        NetExpr::BinOp { left, right, .. } => {
            net_expr_references_runtime_quantity(left)
                || net_expr_references_runtime_quantity(right)
        }
        NetExpr::FnCall { name, args } => {
            is_circuit_probe(name)
                || name.eq_ignore_ascii_case("SMALLSIG")
                || is_file_table_call(name, args)
                || args.iter().any(net_expr_references_runtime_quantity)
        }
        NetExpr::Number(_) | NetExpr::ComplexNumber(_) | NetExpr::StringLiteral(_) => false,
    }
}

fn strict_file_table_function(function: crate::expr::Function, args: &[crate::expr::Expr]) -> bool {
    let file_capable = matches!(
        function,
        crate::expr::Function::Table
            | crate::expr::Function::TableFile
            | crate::expr::Function::FastTable
            | crate::expr::Function::FastTableFile
            | crate::expr::Function::Cubic
            | crate::expr::Function::CubicFile
            | crate::expr::Function::Akima
            | crate::expr::Function::AkimaFile
            | crate::expr::Function::Wodicka
            | crate::expr::Function::WodickaFile
            | crate::expr::Function::Barycentric
            | crate::expr::Function::BarycentricFile
    );
    file_capable && matches!(args.first(), Some(crate::expr::Expr::StringLiteral(_)))
}

fn is_file_table_call(name: &str, args: &[NetExpr]) -> bool {
    let file_capable = matches!(
        name.to_ascii_uppercase().as_str(),
        "TABLE"
            | "TABLEFILE"
            | "FASTTABLE"
            | "FASTTABLEFILE"
            | "CUBIC"
            | "CUBICFILE"
            | "AKIMA"
            | "AKIMAFILE"
            | "SPLINE"
            | "SPLINEFILE"
            | "WODICKA"
            | "WODICKAFILE"
            | "BLI"
            | "BLIFILE"
    );
    file_capable && matches!(args.first(), Some(NetExpr::StringLiteral(_)))
}

#[cfg(test)]
fn net_expr_references_frequency(expression: &NetExpr) -> bool {
    match expression {
        NetExpr::Param(name) => matches!(name.to_ascii_uppercase().as_str(), "FREQ" | "HERTZ"),
        NetExpr::UnaryOp { operand, .. } => net_expr_references_frequency(operand),
        NetExpr::BinOp { left, right, .. } => {
            net_expr_references_frequency(left) || net_expr_references_frequency(right)
        }
        NetExpr::FnCall { name, .. } if is_circuit_probe(name) => false,
        NetExpr::FnCall { args, .. } => args.iter().any(net_expr_references_frequency),
        NetExpr::Number(_) | NetExpr::ComplexNumber(_) | NetExpr::StringLiteral(_) => false,
    }
}

fn net_expr_references_unbound_frequency(expression: &NetExpr, params: &ParamContext) -> bool {
    match expression {
        NetExpr::Param(name) if name.eq_ignore_ascii_case("FREQ") => params.get("FREQ").is_none(),
        NetExpr::Param(name) if name.eq_ignore_ascii_case("HERTZ") => params.get("HERTZ").is_none(),
        NetExpr::Param(_) => false,
        NetExpr::UnaryOp { operand, .. } => net_expr_references_unbound_frequency(operand, params),
        NetExpr::BinOp { left, right, .. } => {
            net_expr_references_unbound_frequency(left, params)
                || net_expr_references_unbound_frequency(right, params)
        }
        NetExpr::FnCall { name, .. } if is_circuit_probe(name) => false,
        NetExpr::FnCall { args, .. } => args
            .iter()
            .any(|argument| net_expr_references_unbound_frequency(argument, params)),
        NetExpr::Number(_) | NetExpr::ComplexNumber(_) | NetExpr::StringLiteral(_) => false,
    }
}

fn net_expr_contains_circuit_probe(expression: &NetExpr) -> bool {
    match expression {
        NetExpr::UnaryOp { operand, .. } => net_expr_contains_circuit_probe(operand),
        NetExpr::BinOp { left, right, .. } => {
            net_expr_contains_circuit_probe(left) || net_expr_contains_circuit_probe(right)
        }
        NetExpr::FnCall { name, args } => {
            is_circuit_probe(name) || args.iter().any(net_expr_contains_circuit_probe)
        }
        NetExpr::Number(_)
        | NetExpr::ComplexNumber(_)
        | NetExpr::StringLiteral(_)
        | NetExpr::Param(_) => false,
    }
}

fn first_unresolved_global_identifier(expression: &NetExpr) -> Option<&str> {
    match expression {
        NetExpr::Param(name) if is_behavioral_runtime_symbol(name) => None,
        NetExpr::Param(name) => Some(name.as_str()),
        NetExpr::UnaryOp { operand, .. } => first_unresolved_global_identifier(operand),
        NetExpr::BinOp { left, right, .. } => first_unresolved_global_identifier(left)
            .or_else(|| first_unresolved_global_identifier(right)),
        NetExpr::FnCall { args, .. } => args.iter().find_map(first_unresolved_global_identifier),
        NetExpr::Number(_) | NetExpr::ComplexNumber(_) | NetExpr::StringLiteral(_) => None,
    }
}

fn first_unresolved_behavioral_identifier(expression: &NetExpr) -> Option<&str> {
    match expression {
        NetExpr::Param(name) if is_behavioral_runtime_symbol(name) => None,
        NetExpr::Param(name) => Some(name.as_str()),
        NetExpr::UnaryOp { operand, .. } => first_unresolved_behavioral_identifier(operand),
        NetExpr::BinOp { left, right, .. } => first_unresolved_behavioral_identifier(left)
            .or_else(|| first_unresolved_behavioral_identifier(right)),
        NetExpr::FnCall { name, .. } if is_circuit_probe(name) => None,
        NetExpr::FnCall { args, .. } => {
            args.iter().find_map(first_unresolved_behavioral_identifier)
        }
        NetExpr::Number(_) | NetExpr::ComplexNumber(_) | NetExpr::StringLiteral(_) => None,
    }
}

pub(super) fn contains_runtime_identifier(expression: &str) -> bool {
    expression
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .any(|token| runtime_special_quantity(token).is_some())
}

pub(super) fn captures_static_statistical_value(expression: &str, params: &ParamContext) -> bool {
    if !expression.contains('(') {
        return false;
    }
    let compile = |expression: &str| {
        parse_net_expr(expression)
            .and_then(|parsed| super::PreparedExpression::compile(&parsed, params))
    };
    let Ok(program) = compile(expression) else {
        return false;
    };
    if !program.captures_static_statistical_value() {
        return false;
    }
    // A later definition can make a previously scalar dependency live. A
    // numeric projection must not hide TIME/FREQ inside that retained graph.
    let mut pending = Vec::new();
    program.visit_runtime_parameters(|name| pending.push(name.to_owned()));
    let mut visited = HashSet::new();
    while let Some(name) = pending.pop() {
        if runtime_special_quantity(&name).is_some() {
            return false;
        }
        if !visited.insert(name.clone()) {
            continue;
        }
        let retained = if params.has_parameter_binding(&name) {
            params.get_parameter_expression(&name)
        } else {
            params.get_global_expression(&name)
        };
        if let Some(expression) = retained {
            let Ok(program) = compile(expression) else {
                return false;
            };
            program.visit_runtime_parameters(|name| pending.push(name.to_owned()));
        }
    }
    true
}

struct FunctionExpander<'a, 'p> {
    params: &'a ParamContext,
    probe_protector: &'p mut ProbeProtector,
    body_cache: HashMap<String, NetExpr>,
    call_stack: Vec<String>,
    parameter_body_cache: HashMap<String, NetExpr>,
    parameter_stack: Vec<(String, ParameterExpressionKind)>,
    fold_static_function_graph: bool,
    expand_parameter_bindings: bool,
    preserved_parameters: Option<&'a HashSet<String>>,
    /// Leave calls to user functions as calls rather than writing them out.
    keep_user_calls: bool,
    abort: &'a dyn AbortSignal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParameterExpressionKind {
    Ordinary,
    Global,
}

impl ParameterExpressionKind {
    fn directive(self) -> &'static str {
        match self {
            Self::Ordinary => ".PARAM",
            Self::Global => ".GLOBAL_PARAM",
        }
    }
}

impl<'a, 'p> FunctionExpander<'a, 'p> {
    fn new(
        params: &'a ParamContext,
        probe_protector: &'p mut ProbeProtector,
        abort: &'a dyn AbortSignal,
    ) -> Self {
        Self {
            params,
            probe_protector,
            body_cache: HashMap::new(),
            call_stack: Vec::new(),
            parameter_body_cache: HashMap::new(),
            parameter_stack: Vec::new(),
            fold_static_function_graph: params.function_count() > LARGE_FUNCTION_GRAPH_THRESHOLD,
            expand_parameter_bindings: true,
            preserved_parameters: None,
            keep_user_calls: false,
            abort,
        }
    }

    fn new_preserving_parameters(
        params: &'a ParamContext,
        probe_protector: &'p mut ProbeProtector,
        abort: &'a dyn AbortSignal,
    ) -> Self {
        let mut expander = Self::new(params, probe_protector, abort);
        expander.expand_parameter_bindings = false;
        expander
    }

    fn expand_expr(
        &mut self,
        expr: &NetExpr,
        named_depth: usize,
    ) -> Result<NetExpr, BehavioralPreparationError> {
        enum Task {
            Expand(NetExpr, usize),
            FinishUnary(UnaryOpKind, usize),
            FinishBinary(BinOpKind, usize),
            ApplyFunction(String, usize, usize),
            ExitFunction(String),
            ExitParameter(String, ParameterExpressionKind),
        }

        expr.ensure_stack_safe_depth()
            .map_err(|error| error.to_string())?;
        let mut tasks = vec![Task::Expand(expr.clone(), named_depth)];
        let mut values = ExpandedValues::default();
        let mut expanded_nodes = 0usize;

        while let Some(task) = tasks.pop() {
            if expanded_nodes.is_multiple_of(64) && self.abort.is_aborted() {
                return Err(BehavioralPreparationError::Aborted);
            }
            match task {
                Task::Expand(expr, depth) => {
                    if depth > MAX_NAMED_EXPANSION_DEPTH {
                        return Err(format!(
                            "Behavioral expression exceeded named dependency expansion depth (>{})",
                            MAX_NAMED_EXPANSION_DEPTH
                        )
                        .into());
                    }
                    expanded_nodes += 1;
                    if expanded_nodes > MAX_EXPANDED_EXPRESSION_NODES {
                        return Err(format!(
                            "Behavioral expression expansion exceeded {} nodes",
                            MAX_EXPANDED_EXPRESSION_NODES
                        )
                        .into());
                    }
                    match expr {
                        NetExpr::Number(value) => values.push_leaf(NetExpr::Number(value))?,
                        NetExpr::ComplexNumber(value) => {
                            values.push_leaf(NetExpr::Number(value.re))?;
                        }
                        NetExpr::StringLiteral(value) => {
                            values.push_leaf(NetExpr::StringLiteral(value))?;
                        }
                        NetExpr::Param(name)
                            if is_behavioral_runtime_symbol(&name)
                                && !self.params.has_parameter_binding(&name) =>
                        {
                            values.push_leaf(NetExpr::Param(name))?;
                        }
                        NetExpr::Param(name)
                            if !self.expand_parameter_bindings
                                || self.preserved_parameters.is_some_and(|parameters| {
                                    parameters.contains(&name.to_ascii_uppercase())
                                }) =>
                        {
                            values.push_leaf(NetExpr::Param(name))?;
                        }
                        NetExpr::Param(name) => {
                            let parameter_expression = if self.params.has_parameter_binding(&name) {
                                self.params
                                    .get_parameter_expression(&name)
                                    .map(|expression| {
                                        (expression, ParameterExpressionKind::Ordinary)
                                    })
                            } else {
                                self.params
                                    .get_global_expression(&name)
                                    .map(|expression| (expression, ParameterExpressionKind::Global))
                            };
                            if let Some((expression, expression_kind)) = parameter_expression {
                                if let Some(value) = self.params.get_complex(&name)
                                    && captures_static_statistical_value(expression, self.params)
                                {
                                    values.push_leaf(NetExpr::Number(value.re))?;
                                    continue;
                                }
                                let key = name.to_ascii_uppercase();
                                if self
                                    .parameter_stack
                                    .iter()
                                    .any(|(active, _)| active == &key)
                                {
                                    let mut cycle = self
                                        .parameter_stack
                                        .iter()
                                        .map(|(active, _)| active.clone())
                                        .collect::<Vec<_>>();
                                    cycle.push(key);
                                    let cycle_kind = if expression_kind
                                        == ParameterExpressionKind::Global
                                        && self.parameter_stack.iter().all(|(_, kind)| {
                                            *kind == ParameterExpressionKind::Global
                                        }) {
                                        ParameterExpressionKind::Global
                                    } else {
                                        ParameterExpressionKind::Ordinary
                                    };
                                    return Err(format!(
                                        "Detected cyclic {} dependency: {}",
                                        cycle_kind.directive(),
                                        cycle.join(" -> ")
                                    )
                                    .into());
                                }
                                let parsed =
                                    if let Some(cached) = self.parameter_body_cache.get(&key) {
                                        cached.clone()
                                    } else {
                                        let protected = self
                                            .probe_protector
                                            .protect_with_abort(expression, self.abort)?;
                                        let parsed = match self
                                            .params
                                            .parse_expression_with_abort(&protected, self.abort)
                                        {
                                            Ok(parsed) => parsed,
                                            Err(NetExpressionParseWithAbortError::Aborted) => {
                                                return Err(BehavioralPreparationError::Aborted);
                                            }
                                            Err(NetExpressionParseWithAbortError::Parse(error)) => {
                                                return Err(format!(
                                                    "Failed to parse {} {} expression '{}': {}",
                                                    expression_kind.directive(),
                                                    name,
                                                    expression,
                                                    error
                                                )
                                                .into());
                                            }
                                        };
                                        self.parameter_body_cache
                                            .insert(key.clone(), parsed.clone());
                                        parsed
                                    };
                                self.parameter_stack.push((key.clone(), expression_kind));
                                tasks.push(Task::ExitParameter(key, expression_kind));
                                tasks.push(Task::Expand(parsed, depth + 1));
                            } else if let Some(value) = self.params.get(&name) {
                                values.push_leaf(NetExpr::Number(value))?;
                            } else {
                                values.push_leaf(NetExpr::Param(name))?;
                            }
                        }
                        NetExpr::UnaryOp { op, operand } => {
                            tasks.push(Task::FinishUnary(op, depth));
                            tasks.push(Task::Expand(*operand, depth));
                        }
                        NetExpr::BinOp { op, left, right } => {
                            tasks.push(Task::FinishBinary(op, depth));
                            tasks.push(Task::Expand(*right, depth));
                            tasks.push(Task::Expand(*left, depth));
                        }
                        NetExpr::FnCall { name, args } if is_circuit_probe(&name) => {
                            let probe = NetExpr::FnCall { name, args };
                            let probe_depth = net_expr_depth(&probe);
                            values.push(probe, probe_depth)?;
                        }
                        NetExpr::FnCall { name, args } => {
                            let arg_count = args.len();
                            tasks.push(Task::ApplyFunction(name, arg_count, depth));
                            for arg in args.into_iter().rev() {
                                tasks.push(Task::Expand(arg, depth));
                            }
                        }
                    }
                }
                Task::FinishUnary(op, depth) => {
                    let (operand, operand_depth) = values.pop().ok_or_else(|| {
                        "Internal behavioral expansion stack underflow".to_string()
                    })?;
                    if let NetExpr::Number(value) = &operand
                        && (self.fold_static_function_graph
                            || depth >= STACK_SAFE_CONSTANT_FOLD_DEPTH
                            || matches!(op, UnaryOpKind::Not))
                    {
                        values.push_leaf(NetExpr::Number(match op {
                            UnaryOpKind::Neg => -*value,
                            UnaryOpKind::Not => f64::from(*value == 0.0),
                        }))?;
                    } else {
                        values.push(
                            NetExpr::UnaryOp {
                                op,
                                operand: Box::new(operand),
                            },
                            operand_depth + 1,
                        )?;
                    }
                }
                Task::FinishBinary(op, depth) => {
                    let (right, right_depth) = values.pop().ok_or_else(|| {
                        "Internal behavioral expansion stack underflow".to_string()
                    })?;
                    let (left, left_depth) = values.pop().ok_or_else(|| {
                        "Internal behavioral expansion stack underflow".to_string()
                    })?;
                    if let (NetExpr::Number(left_value), NetExpr::Number(right_value)) =
                        (&left, &right)
                        && let Some(value) = fold_real_binary(
                            op,
                            *left_value,
                            *right_value,
                            self.fold_static_function_graph
                                || depth >= STACK_SAFE_CONSTANT_FOLD_DEPTH,
                        )
                    {
                        values.push_leaf(NetExpr::Number(value))?;
                    } else {
                        values.push(
                            NetExpr::BinOp {
                                op,
                                left: Box::new(left),
                                right: Box::new(right),
                            },
                            left_depth.max(right_depth) + 1,
                        )?;
                    }
                }
                Task::ApplyFunction(mut name, arg_count, depth) => {
                    if values.len() < arg_count {
                        return Err("Internal behavioral argument stack underflow"
                            .to_string()
                            .into());
                    }
                    let (mut expanded_args, arg_depths) =
                        values.split_off(values.len() - arg_count);
                    let user_function = if self.keep_user_calls {
                        None
                    } else {
                        self.params.get_function(&name)
                    };
                    let Some(func_def) = user_function else {
                        // LTspice 26.1.1 and QSPICE64 use magnitude PWR
                        // in B sources. ngspice 46 uses signed magnitude
                        // here, even though all read .PARAM as magnitude.
                        if self.params.qspice_operators {
                            bind_soft_limit(&mut name, self.params);
                        }
                        if (self.params.ltspice_operators() || self.params.qspice_operators)
                            && name == "PWR"
                            && arg_count == 2
                            && !self.params.has_function("PWR")
                        {
                            let [base, exponent]: [NetExpr; 2] =
                                expanded_args.try_into().expect("checked arity");
                            values.push(
                                magnitude_power(base, exponent),
                                (arg_depths[0] + 2).max(arg_depths[1] + 1),
                            )?;
                            continue;
                        }
                        if let Some(index) = fold_condition_branch(&name, &expanded_args) {
                            values.push(expanded_args.swap_remove(index), arg_depths[index])?;
                            continue;
                        }
                        let call_depth = arg_depths.iter().max().map_or(1, |depth| depth + 1);
                        values.push(
                            NetExpr::FnCall {
                                name,
                                args: expanded_args,
                            },
                            call_depth,
                        )?;
                        continue;
                    };
                    if expanded_args.len() != func_def.args.len() {
                        return Err(format!(
                            "Function '{}' expects {} args but got {}",
                            name,
                            func_def.args.len(),
                            expanded_args.len()
                        )
                        .into());
                    }
                    let func_name = func_def.name.clone();
                    if self.call_stack.iter().any(|active| active == &func_name) {
                        return Err(format!(
                            "Detected recursive .FUNC expansion for '{}'",
                            func_name
                        )
                        .into());
                    }
                    let body_ast = if let Some(cached) = self.body_cache.get(&func_name) {
                        cached.clone()
                    } else {
                        let expanded_body =
                            expand_spice_poly_expression(&func_def.body, self.abort)?;
                        let protected_body = self
                            .probe_protector
                            .protect_with_abort(&expanded_body, self.abort)?;
                        let parsed_body = match self
                            .params
                            .parse_expression_with_abort(&protected_body, self.abort)
                        {
                            Ok(parsed) => parsed,
                            Err(NetExpressionParseWithAbortError::Aborted) => {
                                return Err(BehavioralPreparationError::Aborted);
                            }
                            Err(NetExpressionParseWithAbortError::Parse(error)) => {
                                return Err(format!(
                                    "Failed to parse .FUNC {} body '{}': {}",
                                    func_name, func_def.body, error
                                )
                                .into());
                            }
                        };
                        self.body_cache
                            .insert(func_name.clone(), parsed_body.clone());
                        parsed_body
                    };
                    let mut bindings = HashMap::with_capacity(func_def.args.len());
                    for (arg_name, arg_value) in func_def.args.iter().zip(expanded_args) {
                        bindings.insert(arg_name.to_ascii_uppercase(), arg_value);
                    }
                    ensure_function_substitution_fits(
                        &body_ast,
                        &bindings,
                        MAX_EXPANDED_EXPRESSION_NODES - expanded_nodes,
                        self.abort,
                    )?;
                    let mut probe_operands = ProbeOperandBinder {
                        function: &func_name,
                        bindings: &bindings,
                        probe_protector: self.probe_protector,
                        params: self.params,
                        abort: self.abort,
                    };
                    let substituted = substitute_function_args(&body_ast, &mut probe_operands)?;
                    substituted
                        .ensure_stack_safe_depth()
                        .map_err(|error| error.to_string())?;
                    self.call_stack.push(func_name.clone());
                    tasks.push(Task::ExitFunction(func_name));
                    tasks.push(Task::Expand(substituted, depth + 1));
                }
                Task::ExitFunction(name) => {
                    debug_assert_eq!(self.call_stack.last(), Some(&name));
                    self.call_stack.pop();
                }
                Task::ExitParameter(name, kind) => {
                    debug_assert_eq!(self.parameter_stack.last(), Some(&(name, kind)));
                    self.parameter_stack.pop();
                }
            }
        }

        if values.len() != 1 {
            return Err(format!(
                "Internal behavioral expansion produced {} results",
                values.len()
            )
            .into());
        }
        values.pop().map(|(value, _)| value).ok_or_else(|| {
            BehavioralPreparationError::Semantic(
                "Internal behavioral expansion produced no result".to_string(),
            )
        })
    }
}

/// The expansion's finished operands, each with its tree depth. Every new node
/// is held to the stack safety limit from its children's depths as it is
/// pushed; walking each finished tree again instead made expanding nested
/// `.FUNC` calls quadratic in the expanded size.
#[derive(Default)]
struct ExpandedValues {
    values: Vec<NetExpr>,
    depths: Vec<usize>,
}

impl ExpandedValues {
    fn len(&self) -> usize {
        self.values.len()
    }

    fn push(&mut self, value: NetExpr, depth: usize) -> Result<(), BehavioralPreparationError> {
        super::ensure_stack_safe_level(depth).map_err(|error| error.to_string())?;
        self.values.push(value);
        self.depths.push(depth);
        Ok(())
    }

    fn push_leaf(&mut self, value: NetExpr) -> Result<(), BehavioralPreparationError> {
        self.push(value, 1)
    }

    fn pop(&mut self) -> Option<(NetExpr, usize)> {
        Some((self.values.pop()?, self.depths.pop()?))
    }

    fn split_off(&mut self, at: usize) -> (Vec<NetExpr>, Vec<usize>) {
        (self.values.split_off(at), self.depths.split_off(at))
    }
}

/// The number of levels in `expr`'s tree, its root being level 1.
fn net_expr_depth(expr: &NetExpr) -> usize {
    let mut deepest = 0;
    let mut pending = vec![(expr, 1)];
    while let Some((node, depth)) = pending.pop() {
        deepest = deepest.max(depth);
        match node {
            NetExpr::BinOp { left, right, .. } => {
                pending.push((right, depth + 1));
                pending.push((left, depth + 1));
            }
            NetExpr::UnaryOp { operand, .. } => pending.push((operand, depth + 1)),
            NetExpr::FnCall { args, .. } => {
                pending.extend(args.iter().map(|arg| (arg, depth + 1)));
            }
            _ => {}
        }
    }
    deepest
}

fn fold_real_binary(
    op: BinOpKind,
    left: Value,
    right: Value,
    allow_arithmetic: bool,
) -> Option<Value> {
    let value = match op {
        BinOpKind::Add if allow_arithmetic => left + right,
        BinOpKind::Sub if allow_arithmetic => left - right,
        BinOpKind::Mul if allow_arithmetic => left * right,
        BinOpKind::Div if allow_arithmetic && right != 0.0 => left / right,
        BinOpKind::Mod if allow_arithmetic && right != 0.0 => left % right,
        BinOpKind::Pow if allow_arithmetic => left.powf(right),
        BinOpKind::Gt => f64::from(left > right),
        BinOpKind::Lt => f64::from(left < right),
        BinOpKind::Ge => f64::from(left >= right),
        BinOpKind::Le => f64::from(left <= right),
        BinOpKind::Eq => f64::from((left - right).abs() < 1e-12),
        BinOpKind::Ne => f64::from((left - right).abs() >= 1e-12),
        BinOpKind::And => f64::from(left != 0.0 && right != 0.0),
        BinOpKind::Or => f64::from(left != 0.0 || right != 0.0),
        BinOpKind::Add
        | BinOpKind::Sub
        | BinOpKind::Mul
        | BinOpKind::Div
        | BinOpKind::Mod
        | BinOpKind::Pow => return None,
    };
    value.is_finite().then_some(value)
}

/// The argument a constant-condition `IF` or ternary reduces to.
fn fold_condition_branch(name: &str, args: &[NetExpr]) -> Option<usize> {
    if !(name.eq_ignore_ascii_case("IF") || name.eq_ignore_ascii_case("TERNARY_FCN"))
        || args.len() != 3
    {
        return None;
    }
    let NetExpr::Number(condition) = &args[0] else {
        return None;
    };
    Some(if *condition != 0.0 { 1 } else { 2 })
}

fn is_behavioral_runtime_symbol(name: &str) -> bool {
    runtime_special_quantity(name).is_some()
}

pub(super) fn is_circuit_probe(name: &str) -> bool {
    name.eq_ignore_ascii_case("V") || name.eq_ignore_ascii_case("I")
}

#[derive(Debug, Default)]
struct ProbeProtector {
    replacements: Vec<(String, String)>,
    protected_identifiers: HashSet<String>,
}

impl ProbeProtector {
    fn with_protected_identifiers(identifiers: &HashSet<String>) -> Self {
        Self {
            replacements: Vec::new(),
            protected_identifiers: identifiers.clone(),
        }
    }

    fn protect_with_abort(
        &mut self,
        expression: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, BehavioralPreparationError> {
        let chars: Vec<char> = expression.chars().collect();
        let mut out = String::with_capacity(expression.len());
        let mut i = 0usize;

        while i < chars.len() {
            if i.is_multiple_of(64) && abort.is_aborted() {
                return Err(BehavioralPreparationError::Aborted);
            }
            let c = chars[i];
            if c == '"' {
                let start = i;
                i += 1;
                while i < chars.len() {
                    if i.is_multiple_of(64) && abort.is_aborted() {
                        return Err(BehavioralPreparationError::Aborted);
                    }
                    let current = chars[i];
                    i += 1;
                    if current == '"' {
                        break;
                    }
                }
                let original: String = chars[start..i].iter().collect();
                out.push_str(&self.placeholder_for_literal(&original));
                continue;
            }
            if is_ident_start(c) {
                let ident_start = i;
                i += 1;
                while i < chars.len() && is_ident_continue(chars[i]) {
                    if i.is_multiple_of(64) && abort.is_aborted() {
                        return Err(BehavioralPreparationError::Aborted);
                    }
                    i += 1;
                }
                while i < chars.len() && chars[i] == ':' {
                    let segment_start = i + 1;
                    if segment_start >= chars.len() || !is_ident_start(chars[segment_start]) {
                        break;
                    }
                    i = segment_start + 1;
                    while i < chars.len() && is_ident_continue(chars[i]) {
                        if i.is_multiple_of(64) && abort.is_aborted() {
                            return Err(BehavioralPreparationError::Aborted);
                        }
                        i += 1;
                    }
                }
                let ident: String = chars[ident_start..i].iter().collect();

                if ident.contains(':')
                    && self
                        .protected_identifiers
                        .contains(&ident.replace(':', ".").to_ascii_uppercase())
                {
                    out.push_str(&self.placeholder_for(&ident));
                    continue;
                }

                let mut ws_idx = i;
                while ws_idx < chars.len() && chars[ws_idx].is_whitespace() {
                    if ws_idx.is_multiple_of(64) && abort.is_aborted() {
                        return Err(BehavioralPreparationError::Aborted);
                    }
                    ws_idx += 1;
                }

                if is_circuit_probe(&ident)
                    && ws_idx < chars.len()
                    && chars[ws_idx] == '('
                    && let Some((inner, end_idx)) =
                        extract_parenthesized_with_abort(&chars, ws_idx, abort)?
                    && let Some(protected_inner) = self.protect_probe_inner(&inner)
                {
                    out.push_str(&ident);
                    out.push('(');
                    out.push_str(&protected_inner);
                    out.push(')');
                    i = end_idx + 1;
                    continue;
                }

                out.push_str(&ident);
                continue;
            }

            out.push(c);
            i += 1;
        }

        if abort.is_aborted() {
            return Err(BehavioralPreparationError::Aborted);
        }
        Ok(out)
    }

    fn protect_probe_inner(&mut self, inner: &str) -> Option<String> {
        let parts = split_probe_args(inner)?;
        if parts.is_empty() || parts.len() > 2 || parts.iter().any(|part| part.is_empty()) {
            return None;
        }

        let mut protected = Vec::with_capacity(parts.len());
        for part in parts {
            if !is_simple_probe_reference(part) {
                return None;
            }
            protected.push(self.placeholder_for(part));
        }
        Some(protected.join(","))
    }

    /// The text a probe placeholder stands for.
    fn original(&self, placeholder: &str) -> Option<&str> {
        let index = placeholder
            .strip_prefix("__RSPICE_PROBE_REF_")?
            .strip_suffix("__")?
            .parse::<usize>()
            .ok()?;
        self.replacements
            .get(index)
            .filter(|(stored, _)| stored == placeholder)
            .map(|(_, original)| original.as_str())
    }

    fn placeholder_for(&mut self, original: &str) -> String {
        let placeholder = format!("__RSPICE_PROBE_REF_{}__", self.replacements.len());
        self.replacements
            .push((placeholder.clone(), original.trim().to_string()));
        placeholder
    }

    fn placeholder_for_literal(&mut self, original: &str) -> String {
        let placeholder = format!("__RSPICE_STRING_LITERAL_{}__", self.replacements.len());
        self.replacements
            .push((placeholder.clone(), original.to_string()));
        placeholder
    }

    fn restore_with_abort(
        &self,
        expression: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, BehavioralPreparationError> {
        let replacements: std::collections::HashMap<&str, &str> = self
            .replacements
            .iter()
            .map(|(placeholder, original)| (placeholder.as_str(), original.as_str()))
            .collect();
        let mut output = String::with_capacity(expression.len());
        let mut index = 0usize;
        while index < expression.len() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(BehavioralPreparationError::Aborted);
            }
            if expression[index..].starts_with("__RSPICE_")
                && let Some(end) = expression[index..].find("__").and_then(|relative| {
                    let after = index + relative + 2;
                    expression[after..].find("__").map(|tail| after + tail + 2)
                })
                && let Some(original) = replacements.get(&expression[index..end])
            {
                output.push_str(original);
                index = end;
                continue;
            }
            let character = expression[index..]
                .chars()
                .next()
                .expect("valid char boundary");
            output.push(character);
            index += character.len_utf8();
        }
        Ok(output)
    }
}

fn extract_parenthesized_with_abort(
    chars: &[char],
    open_idx: usize,
    abort: &dyn AbortSignal,
) -> Result<Option<(String, usize)>, BehavioralPreparationError> {
    if chars.get(open_idx) != Some(&'(') {
        return Ok(None);
    }
    let mut depth = 0usize;
    let mut quote = None;
    for index in open_idx..chars.len() {
        if index % 64 == 0 && abort.is_aborted() {
            return Err(BehavioralPreparationError::Aborted);
        }
        let character = chars[index];
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            continue;
        }
        if character == '"' {
            quote = Some(character);
        } else if character == '(' {
            depth += 1;
        } else if character == ')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Ok(Some((chars[open_idx + 1..index].iter().collect(), index)));
            }
        }
    }
    Ok(None)
}

fn split_probe_args(inner: &str) -> Option<Vec<&str>> {
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;

    for (idx, c) in inner.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                args.push(inner[start..idx].trim());
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    args.push(inner[start..].trim());
    Some(args)
}

pub(super) fn is_simple_probe_reference(raw: &str) -> bool {
    !raw.is_empty()
        && raw.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    '_' | '.' | '#' | ':' | '$' | '@' | '/' | '\\' | '|' | '+' | '-' | '!'
                )
        })
}

pub(super) fn expand_spice_poly_expression(
    expression: &str,
    abort: &dyn AbortSignal,
) -> Result<String, BehavioralPreparationError> {
    let Some((dimension, tail)) = parse_spice_poly_header(expression)? else {
        return Ok(expression.to_string());
    };

    let items = split_spice_poly_tail(tail, abort)?;
    if items.len() <= dimension {
        return Err(format!(
            "POLY({dimension}) requires {dimension} controlling expression(s) and at least one coefficient"
        ).into());
    }

    use crate::netlist::polynomial::{
        PolynomialExpansionError, PolynomialOrdering, expand_polynomial,
    };
    expand_polynomial(
        &items[..dimension],
        &items[dimension..],
        PolynomialOrdering::Ordered,
        abort,
    )
    .map_err(|error| match error {
        PolynomialExpansionError::Aborted => BehavioralPreparationError::Aborted,
        other => BehavioralPreparationError::Semantic(other.to_string()),
    })
}

fn parse_spice_poly_header(expression: &str) -> Result<Option<(usize, &str)>, String> {
    let trimmed = expression.trim();
    let Some(keyword) = trimmed.get(..4) else {
        return Ok(None);
    };
    if !keyword.eq_ignore_ascii_case("POLY") {
        return Ok(None);
    }

    let after_keyword = trimmed[4..].trim_start();
    if !after_keyword.starts_with('(') {
        return Ok(None);
    }

    let Some(close_idx) = after_keyword.find(')') else {
        return Err("POLY expression is missing ')' after dimension".to_string());
    };
    let dimension = after_keyword[1..close_idx]
        .trim()
        .parse::<usize>()
        .map_err(|_| "POLY dimension must be a positive integer".to_string())?;
    if dimension == 0 {
        return Err("POLY dimension must be greater than zero".to_string());
    }

    Ok(Some((
        dimension,
        after_keyword[close_idx + 1..].trim_start(),
    )))
}

fn split_spice_poly_tail(
    tail: &str,
    abort: &dyn AbortSignal,
) -> Result<Vec<String>, BehavioralPreparationError> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;

    for (index, c) in tail.chars().enumerate() {
        if index.is_multiple_of(256) && abort.is_aborted() {
            return Err(BehavioralPreparationError::Aborted);
        }
        match c {
            '(' | '[' | '{' => {
                depth += 1;
                current.push(c);
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' if depth == 0 => {
                push_poly_item(&mut items, &mut current);
            }
            c if c.is_whitespace() && depth == 0 => {
                push_poly_item(&mut items, &mut current);
            }
            _ => current.push(c),
        }
    }
    push_poly_item(&mut items, &mut current);

    Ok(merge_sign_tokens(items))
}

fn push_poly_item(items: &mut Vec<String>, current: &mut String) {
    let item = current.trim();
    if !item.is_empty() {
        items.push(item.to_string());
    }
    current.clear();
}

fn merge_sign_tokens(items: Vec<String>) -> Vec<String> {
    let mut merged = Vec::with_capacity(items.len());
    let mut iter = items.into_iter().peekable();
    while let Some(item) = iter.next() {
        if (item == "+" || item == "-") && iter.peek().is_some() {
            let next = iter.next().expect("peeked item exists");
            if item == "-" {
                merged.push(format!("-{next}"));
            } else {
                merged.push(next);
            }
        } else {
            merged.push(item);
        }
    }
    merged
}

/// The expression parser's identifier alphabet, non-ASCII letters included.
fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '_' | '`' | '@' | '#' | '$')
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '`' | '@' | '#' | '$')
}

/// Check the resulting tree before substitution clones repeated arguments.
/// A small function body can otherwise multiply an already-expanded argument
/// past the node budget before the expansion loop has a chance to count it.
fn ensure_function_substitution_fits(
    expr: &NetExpr,
    args: &HashMap<String, NetExpr>,
    remaining_nodes: usize,
    abort: &dyn AbortSignal,
) -> Result<(), BehavioralPreparationError> {
    let mut pending = vec![(expr, 1, true)];
    let mut visited = 0usize;
    while let Some((node, depth, substitute)) = pending.pop() {
        if visited.is_multiple_of(64) && abort.is_aborted() {
            return Err(BehavioralPreparationError::Aborted);
        }
        if depth > crate::resource::MAX_EXPRESSION_TREE_DEPTH {
            return Err(format!(
                "Expression tree exceeds the stack safety limit of {}",
                crate::resource::MAX_EXPRESSION_TREE_DEPTH,
            )
            .into());
        }
        if substitute
            && let NetExpr::Param(name) = node
            && let Some(argument) = args.get(&name.to_ascii_uppercase())
        {
            // Formal bindings apply once; names within the actual argument
            // remain in the caller's scope, including probe operands.
            pending.push((argument, depth, false));
            continue;
        }
        if visited == remaining_nodes {
            return Err(format!(
                "Behavioral expression expansion exceeded {} nodes",
                MAX_EXPANDED_EXPRESSION_NODES,
            )
            .into());
        }
        visited += 1;
        match node {
            NetExpr::UnaryOp { operand, .. } => pending.push((operand, depth + 1, substitute)),
            NetExpr::BinOp { left, right, .. } => {
                pending.push((right, depth + 1, substitute));
                pending.push((left, depth + 1, substitute));
            }
            NetExpr::FnCall { name, args } => {
                let substitute = substitute && !is_circuit_probe(name);
                // Every pending child needs at least one retained node.
                if args.len() > remaining_nodes - visited {
                    return Err(format!(
                        "Behavioral expression expansion exceeded {} nodes",
                        MAX_EXPANDED_EXPRESSION_NODES,
                    )
                    .into());
                }
                pending.extend(args.iter().map(|arg| (arg, depth + 1, substitute)));
            }
            _ => {}
        }
    }
    Ok(())
}

/// How a `.FUNC` formal written as the operand of `V()` or `I()` in the
/// function's body reads. The simulators disagree, so a deck reads it as the
/// simulator it was written for does: `.func fv(x) {v(x)}` called as
/// `fv(n1)` reads `V(n1)` in LTspice and `V(x)` in ngspice and Xyce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum FunctionProbeOperands {
    /// The formal names the node or device the call passes, as LTspice 17.2.4
    /// reads it. The default: QSPICE's reading is not established, and LTspice
    /// ranks next.
    #[default]
    Bound,
    /// The formal is the node or device literally named after it. ngspice-46
    /// leaves a formal inside `v()` or `i()` unsubstituted (inpcom.c
    /// `inp_do_macro_param_replace`: "exclude v(nn, parameter), v(parameter,
    /// nn), v(parameter), and i(parameter)"). Xyce 7.10 builds the probe on the
    /// name as written (ExpressionParser.yxx `createVoltageOp`, and the
    /// `currentOp` on the device name) and binds a formal only where it is a
    /// parameter operand (newExpression.C, `functionArgStringVec_`).
    Literal,
}

impl FunctionProbeOperands {
    /// The reading for a deck read in `dialect` with `expression` functions,
    /// written for `source` (`.options rspice_source=`). The program a deck
    /// came from outranks the dialect, as it does for source defaults; a
    /// QSPICE deck reads as the default does, since QSPICE's reading is not
    /// established.
    pub(crate) fn for_deck(
        dialect: crate::config::SpiceDialect,
        expression: crate::config::ExpressionDialect,
        source: Option<crate::netlist::SourceSimulator>,
    ) -> Self {
        use crate::config::{ExpressionDialect, SpiceDialect};
        match (source, dialect, expression) {
            (Some(_), _, _) => Self::Bound,
            (None, SpiceDialect::Ngspice | SpiceDialect::Xyce, _)
            | (None, _, ExpressionDialect::Xyce) => Self::Literal,
            (None, SpiceDialect::BestAvailable, ExpressionDialect::Ngspice) => Self::Bound,
        }
    }
}

/// The actual arguments of one `.FUNC` call. Where the deck reads a formal
/// written as a probe operand (`V(x)`, `V(x,y)` or `I(x)`) as
/// [`FunctionProbeOperands::Bound`], it binds to the node or device the call
/// names; otherwise the operand is left as written.
///
/// The actual argument names the node by its parameter value when it has one
/// (`.PARAM p=3` makes `f(p)` read `V(3)`), and otherwise by its own spelling.
/// The binding is made once while the call is expanded, so the prepared
/// expression reads the node directly and a call costs no more than writing
/// the probe out. An actual argument that names nothing, such as `1+2`, is
/// refused: reading the formal's own spelling as a node instead would
/// silently read a different node.
struct ProbeOperandBinder<'b> {
    function: &'b str,
    bindings: &'b HashMap<String, NetExpr>,
    probe_protector: &'b mut ProbeProtector,
    params: &'b ParamContext,
    abort: &'b dyn AbortSignal,
}

impl ProbeOperandBinder<'_> {
    fn bind(
        &mut self,
        probe: &str,
        operand: &NetExpr,
    ) -> Result<NetExpr, BehavioralPreparationError> {
        let NetExpr::Param(placeholder) = operand else {
            return Ok(operand.clone());
        };
        if self.params.function_probe_operands() == FunctionProbeOperands::Literal {
            return Ok(operand.clone());
        }
        let Some(formal) = self.probe_protector.original(placeholder) else {
            return Ok(operand.clone());
        };
        let Some(actual) = self.bindings.get(&formal.to_ascii_uppercase()) else {
            return Ok(operand.clone());
        };
        match self.operand_name(actual) {
            Some(name) => Ok(NetExpr::Param(self.probe_protector.placeholder_for(&name))),
            None => {
                let formal = formal.to_string();
                let actual = self
                    .probe_protector
                    .restore_with_abort(&serialize_expr(actual), self.abort)?;
                Err(format!(
                    ".FUNC {function} reads its argument '{formal}' as a node or device name in \
                     {probe}({formal}), but the call passes '{actual}', which names neither",
                    function = self.function,
                )
                .into())
            }
        }
    }

    fn operand_name(&self, actual: &NetExpr) -> Option<String> {
        match actual {
            NetExpr::Param(name) => {
                if let Some(original) = self.probe_protector.original(name) {
                    return Some(original.to_string());
                }
                if let Some(value) = self.params.get(name) {
                    return integral_node_name(value);
                }
                is_simple_probe_reference(name).then(|| name.clone())
            }
            NetExpr::Number(value) => integral_node_name(*value),
            _ => None,
        }
    }
}

/// The node a numeric actual argument names: SPICE node names may be
/// non-negative integers, and no other number spells one.
pub(super) fn integral_node_name(value: Value) -> Option<String> {
    const LARGEST_EXACT_INTEGER: Value = 9_007_199_254_740_992.0;
    (value.is_finite() && value >= 0.0 && value.fract() == 0.0 && value <= LARGEST_EXACT_INTEGER)
        .then(|| format!("{}", value as u64))
}

/// The body with each formal replaced by its actual argument; a formal read
/// as a probe operand is bound by `probe_operands`.
fn substitute_function_args(
    expr: &NetExpr,
    probe_operands: &mut ProbeOperandBinder<'_>,
) -> Result<NetExpr, BehavioralPreparationError> {
    Ok(match expr {
        NetExpr::Number(v) => NetExpr::Number(*v),
        NetExpr::ComplexNumber(v) => NetExpr::Number(v.re),
        NetExpr::StringLiteral(value) => NetExpr::StringLiteral(value.clone()),
        NetExpr::Param(name) => probe_operands
            .bindings
            .get(&name.to_ascii_uppercase())
            .cloned()
            .unwrap_or_else(|| NetExpr::Param(name.clone())),
        NetExpr::UnaryOp { op, operand } => NetExpr::UnaryOp {
            op: *op,
            operand: Box::new(substitute_function_args(operand, probe_operands)?),
        },
        NetExpr::BinOp { op, left, right } => NetExpr::BinOp {
            op: *op,
            left: Box::new(substitute_function_args(left, probe_operands)?),
            right: Box::new(substitute_function_args(right, probe_operands)?),
        },
        NetExpr::FnCall {
            name,
            args: fn_args,
        } => NetExpr::FnCall {
            name: name.clone(),
            args: if is_circuit_probe(name) {
                fn_args
                    .iter()
                    .map(|operand| probe_operands.bind(name, operand))
                    .collect::<Result<_, _>>()?
            } else {
                fn_args
                    .iter()
                    .map(|a| substitute_function_args(a, probe_operands))
                    .collect::<Result<_, _>>()?
            },
        },
    })
}

/// Whether `left (inner) op` reads back as the same tree without parentheses
/// around `left`: both expression parsers fold an operator chain of one
/// precedence level to the left, so `(a+b)-c` is `a+b-c`.
///
/// Parenthesizing such a left operand anyway turns an expanded `.FUNC` sum of
/// n terms into n nested groups, and every group is a level of grammar
/// recursion the reparse counts against its nesting bound, so a deck's
/// flat sums would be refused as deep nesting. The modulo and comparison
/// levels keep their parentheses: the two parsers do not group them alike.
fn folds_left_into(inner: BinOpKind, outer: BinOpKind) -> bool {
    use BinOpKind::{Add, And, Div, Mul, Or, Sub};
    matches!(
        (inner, outer),
        (Add | Sub, Add | Sub) | (Mul | Div, Mul | Div) | (And, And) | (Or, Or)
    )
}

// Carry a behavioral limiter's source law through deferred expression
// parsing, including calls expanded under a different input profile.
fn bind_soft_limit(name: &mut String, params: &ParamContext) -> bool {
    let bound = match (name.as_str(), params.qspice_operators) {
        ("UPLIM", true) => "RSPICE_QUPLIM",
        ("DNLIM", true) => "RSPICE_QDNLIM",
        ("UPLIM", false) => "RSPICE_LTUPLIM",
        ("DNLIM", false) => "RSPICE_LTDNLIM",
        _ => return false,
    };
    if params.has_function(name) {
        return false;
    }
    *name = bound.into();
    true
}

fn magnitude_power(base: NetExpr, exponent: NetExpr) -> NetExpr {
    NetExpr::BinOp {
        op: BinOpKind::Pow,
        left: Box::new(NetExpr::FnCall {
            name: "ABS".into(),
            args: vec![base],
        }),
        right: Box::new(exponent),
    }
}

/// Preserve the operator grouping and the base of LOG when a function
/// crosses a source boundary. Arguments and free parameter leaves remain
/// symbolic. Never expand calls, sample a function or evaluate a branch
/// while recording its definition. Invalid unused bodies stay lazy.
pub(super) fn definition_body(
    name: &str,
    body: &str,
    params: &ParamContext,
    bind_pwr: bool,
) -> Option<String> {
    let operators = body.contains(['^', '&', '|', '~'])
        || (params.ltspice_operators() && body.contains('!'))
        || body.contains("**");
    let logarithm = body
        .as_bytes()
        .windows(3)
        .any(|part| part.eq_ignore_ascii_case(b"log"))
        && !name.eq_ignore_ascii_case("log")
        && !params.has_function("LOG");
    // A behavioral source is compiled in the root's VM. Freeze PWR at a
    // QSPICE boundary so a child never adopts its parent's sign convention.
    let bind_pwr = bind_pwr
        && body
            .as_bytes()
            .windows(3)
            .any(|part| part.eq_ignore_ascii_case(b"pwr"))
        && !params.has_function("PWR");
    let limiter = body
        .as_bytes()
        .windows(5)
        .any(|part| part.eq_ignore_ascii_case(b"uplim") || part.eq_ignore_ascii_case(b"dnlim"));
    if !operators && !logarithm && !bind_pwr && !limiter {
        return None;
    }
    let mut protector = ProbeProtector::default();
    let protected = protector.protect_with_abort(body, &NoAbort).ok()?;
    let mut tree = params.parse_expression(&protected).ok()?;
    let mut changed = operators;
    if logarithm || bind_pwr || limiter {
        let builtin = match params.expression_dialect() {
            crate::config::ExpressionDialect::Xyce => "LOG10",
            crate::config::ExpressionDialect::Ngspice => "LN",
        };
        let mut stack = vec![&mut tree];
        while let Some(node) = stack.pop() {
            if bind_pwr
                && (params.qspice_operators || params.ltspice_operators())
                && let NetExpr::FnCall { name, args } = node
                && name == "PWR"
                && args.len() == 2
            {
                let [base, exponent]: [NetExpr; 2] =
                    std::mem::take(args).try_into().expect("checked arity");
                *node = magnitude_power(base, exponent);
                changed = true;
            }
            match node {
                NetExpr::FnCall { name, args } => {
                    if limiter {
                        changed |= bind_soft_limit(name, params);
                    }
                    if logarithm && name == "LOG" {
                        *name = builtin.to_owned();
                        changed = true;
                    }
                    if bind_pwr && name == "PWR" && args.len() == 2 {
                        changed = true;
                        *name = if params.expression_dialect()
                            == crate::config::ExpressionDialect::Xyce
                        {
                            "POW"
                        } else {
                            "PWRS"
                        }
                        .to_owned();
                    }
                    stack.extend(args);
                }
                NetExpr::BinOp { left, right, .. } => {
                    stack.push(left);
                    stack.push(right);
                }
                NetExpr::UnaryOp { operand, .. } => stack.push(operand),
                _ => {}
            }
        }
    }
    if !changed {
        return None;
    }
    protector
        .restore_with_abort(&serialize_tree(&tree, true), &NoAbort)
        .ok()
}

pub(super) fn serialize_expr(expr: &NetExpr) -> String {
    serialize_tree(expr, false)
}

fn serialize_tree(expr: &NetExpr, preserve_complex: bool) -> String {
    enum Task<'a> {
        Expr(&'a NetExpr),
        /// A binary operation without its enclosing parentheses.
        Operands(BinOpKind, &'a NetExpr, &'a NetExpr),
        Static(&'static str),
        Owned(String),
    }

    let mut output = String::new();
    let mut tasks = vec![Task::Expr(expr)];
    while let Some(task) = tasks.pop() {
        match task {
            Task::Static(text) => output.push_str(text),
            Task::Owned(text) => output.push_str(&text),
            Task::Expr(NetExpr::Number(value)) => {
                if *value < 0.0 {
                    output.push('(');
                    output.push_str(&value.to_string());
                    output.push(')');
                } else {
                    output.push_str(&value.to_string());
                }
            }
            Task::Expr(NetExpr::ComplexNumber(value)) if preserve_complex => {
                // Literal imaginary terms are the only complex leaves in
                // an unexpanded function body.
                debug_assert_eq!(value.re, 0.0);
                output.push_str(&value.im.to_string());
                output.push('j');
            }
            Task::Expr(NetExpr::ComplexNumber(value)) => {
                let projection = value.re;
                if projection < 0.0 {
                    output.push('(');
                    output.push_str(&projection.to_string());
                    output.push(')');
                } else {
                    output.push_str(&projection.to_string());
                }
            }
            Task::Expr(NetExpr::StringLiteral(value)) => {
                // As written: a parsed string holds no `"`, and a backslash
                // in it is text.
                output.push('"');
                output.push_str(value);
                output.push('"');
            }
            Task::Expr(NetExpr::Param(name)) => output.push_str(name),
            Task::Expr(NetExpr::UnaryOp { op, operand }) => {
                tasks.push(Task::Static(")"));
                tasks.push(Task::Expr(operand));
                tasks.push(Task::Static(match op {
                    UnaryOpKind::Neg => "(-",
                    UnaryOpKind::Not => "(!",
                }));
            }
            Task::Expr(NetExpr::BinOp { op, left, right }) => {
                tasks.push(Task::Static(")"));
                tasks.push(Task::Operands(*op, left, right));
                tasks.push(Task::Static("("));
            }
            Task::Operands(op, left, right) => {
                let symbol = match op {
                    BinOpKind::Add => "+",
                    BinOpKind::Sub => "-",
                    BinOpKind::Mul => "*",
                    BinOpKind::Div => "/",
                    BinOpKind::Mod => "%",
                    BinOpKind::Pow => "**",
                    BinOpKind::Gt => ">",
                    BinOpKind::Lt => "<",
                    BinOpKind::Ge => ">=",
                    BinOpKind::Le => "<=",
                    BinOpKind::Eq => "==",
                    BinOpKind::Ne => "!=",
                    BinOpKind::And => "&&",
                    BinOpKind::Or => "||",
                };
                tasks.push(Task::Expr(right));
                tasks.push(Task::Static(symbol));
                match left {
                    NetExpr::BinOp {
                        op: left_op,
                        left: left_left,
                        right: left_right,
                    } if folds_left_into(*left_op, op) => {
                        tasks.push(Task::Operands(*left_op, left_left, left_right));
                    }
                    _ => tasks.push(Task::Expr(left)),
                }
            }
            Task::Expr(NetExpr::FnCall { name, args }) => {
                tasks.push(Task::Static(")"));
                for index in (0..args.len()).rev() {
                    tasks.push(Task::Expr(&args[index]));
                    if index > 0 {
                        tasks.push(Task::Static(","));
                    }
                }
                tasks.push(Task::Static("("));
                tasks.push(Task::Owned(name.to_ascii_uppercase()));
            }
        }
    }
    output
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;

    #[test]
    fn expansion_propagates_cancellation_without_repolling_or_semantic_fallback() {
        let mut params = ParamContext::new();
        params.define_function("F", vec!["X".into()], "X+1");
        params.define_function("G", vec!["X".into()], "F(X)+F(X)");
        params.define_parameter_expression("A", "G(2)", None);
        for source in ["G(3)", "A+G(3)"] {
            for output in [false, true] {
                let mut completed = false;
                for limit in 0..1024 {
                    let abort = crate::abort_signal::CountingAbort::new(limit);
                    let result = if output {
                        expand_output_user_functions_with_abort(
                            source,
                            &params,
                            &HashSet::new(),
                            &abort,
                        )
                    } else {
                        prepare_behavioral_expression_with_abort(source, &params, &abort)
                    };
                    assert_eq!(
                        abort.polls_after_abort(),
                        0,
                        "{source}, output={output}, poll limit {limit}"
                    );
                    match result {
                        Err(BehavioralPreparationError::Aborted) => {}
                        Ok(_) => {
                            completed = true;
                            break;
                        }
                        error => panic!("{source}, output={output}, poll limit {limit}: {error:?}"),
                    }
                }
                assert!(completed);
            }
        }
    }
}
