//! Expression Converter for Verilog-A
//!
//! Converts AST expressions to IR expressions for code generation.
//! This module handles:
//! - Node name to terminal index mapping
//! - Parameter and variable resolution
//! - System function conversion ($vt, $temperature)
//! - Analog operator translation (ddt, idt, limexp)

use crate::ast::AccessKind;
use crate::ast::{
    AnalogOperator, ArrayLiteralElement, BinaryOp, BranchAccess, CallExpr, Expression, Identifier,
    LimiterArgument, NumberLit, SystemFunction,
};
use crate::branch_identity::BranchIdentity;
use crate::codegen::{TableControl, TableExtrapolation, TableInterpolation};
use crate::error::{CodeGenError, CodeGenErrorKind, CompileResult};
use crate::ir::arena::{
    ExprArena, Heavy, IndexedRead, IrUnaryOp, Node, TableData, ZiPolynomial, pack_index,
};
use crate::ir::{DdxAxis, IrFunction, NodeId};
use crate::semantic::AnalyzedModule;
use smol_str::SmolStr;
use std::collections::HashMap;
pub(crate) mod table;

/// Constant-fold an arena expression (used for filter coefficients and
/// constant direction arguments)
fn autodiff_fold(arena: &mut ExprArena, expr: NodeId) -> NodeId {
    crate::ir::autodiff::simplify(arena, expr)
}

/// The value of a node that folded to a constant, if it did.
fn constant(arena: &ExprArena, expr: NodeId) -> Option<f64> {
    match *arena.node(expr) {
        Node::Const(value) => Some(value),
        _ => None,
    }
}

fn zi_polynomial_is_wholly_constant(arena: &ExprArena, definition: &ZiPolynomial) -> bool {
    match definition {
        ZiPolynomial::Coefficients(values) => {
            values.iter().all(|value| constant(arena, *value).is_some())
        }
        ZiPolynomial::Roots(values) => values.iter().all(|(real, imaginary)| {
            constant(arena, *real).is_some() && constant(arena, *imaginary).is_some()
        }),
    }
}

fn zi_polynomial_scalar_count(
    definition: &ZiPolynomial,
) -> Result<usize, crate::zfilter::ZiFilterError> {
    match definition {
        ZiPolynomial::Coefficients(values) => Ok(values.len()),
        ZiPolynomial::Roots(values) => values.len().checked_mul(2).ok_or_else(|| {
            crate::zfilter::ZiFilterError::InvalidDefinition(
                "Zi complex-root scalar count overflows usize".into(),
            )
        }),
    }
}

fn validate_zi_polynomial_budget(
    operator: &str,
    numerator: &ZiPolynomial,
    denominator: &ZiPolynomial,
) -> CompileResult<()> {
    let numerator = zi_polynomial_scalar_count(numerator).map_err(|error| {
        CodeGenError::new(CodeGenErrorKind::InvalidExpression(error.to_string()))
    })?;
    let denominator = zi_polynomial_scalar_count(denominator).map_err(|error| {
        CodeGenError::new(CodeGenErrorKind::InvalidExpression(error.to_string()))
    })?;
    crate::zfilter::validate_zi_runtime_operand_budget(operator, numerator, denominator)
        .map(|_| ())
        .map_err(|error| {
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(error.to_string())).into()
        })
}

fn expand_constant_zi_polynomial(
    arena: &ExprArena,
    definition: &ZiPolynomial,
) -> Result<Vec<f64>, String> {
    match definition {
        ZiPolynomial::Coefficients(values) => Ok(values
            .iter()
            .map(|value| {
                constant(arena, *value)
                    .ok_or_else(|| "Zi coefficient unexpectedly remained dynamic".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?),
        ZiPolynomial::Roots(values) => {
            let roots = values
                .iter()
                .map(|(real, imaginary)| {
                    match (constant(arena, *real), constant(arena, *imaginary)) {
                        (Some(real), Some(imaginary)) => Ok((real, imaginary)),
                        _ => Err("Zi root unexpectedly remained dynamic".to_string()),
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            crate::zfilter::z_roots_to_coefficients(&roots)
        }
    }
}

/// Eagerly validate a Zi definition only when every frozen argument is known
/// at compile time. Any parameter-, variable-, or circuit-dependent operand
/// remains deferred to the per-instance analysis-start freeze.
fn validate_wholly_constant_zi_definition(
    arena: &ExprArena,
    operator: &str,
    numerator: &ZiPolynomial,
    denominator: &ZiPolynomial,
    period: NodeId,
    first_transition: NodeId,
) -> CompileResult<()> {
    let (Some(period), Some(first_transition)) =
        (constant(arena, period), constant(arena, first_transition))
    else {
        return Ok(());
    };
    if !zi_polynomial_is_wholly_constant(arena, numerator)
        || !zi_polynomial_is_wholly_constant(arena, denominator)
    {
        return Ok(());
    }
    let numerator = expand_constant_zi_polynomial(arena, numerator).map_err(|error| {
        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
            "The numerator of {operator} is not a valid coefficient list: {error}"
        )))
    })?;
    let denominator = expand_constant_zi_polynomial(arena, denominator).map_err(|error| {
        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
            "The denominator of {operator} is not a valid coefficient list: {error}"
        )))
    })?;
    crate::zfilter::ZiFilter::new_with_timing(numerator, denominator, period, first_transition)
        .map(|_| ())
        .map_err(|error| {
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                "The coefficients of {operator} are not valid: {error}"
            )))
            .into()
        })
}

fn laplace_error(
    operator: &str,
    error: crate::laplace::LaplaceError,
) -> crate::error::CompileError {
    CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
        "The coefficients of {operator} are not valid: {error}"
    )))
    .into()
}

fn validate_laplace_coefficients(
    operator: &str,
    numerator_ascending: &[f64],
    denominator_ascending: &[f64],
) -> CompileResult<()> {
    let mut numerator = numerator_ascending.to_vec();
    numerator.reverse();
    let mut denominator = denominator_ascending.to_vec();
    denominator.reverse();
    crate::laplace::StateSpaceFilter::from_transfer_function(&numerator, &denominator)
        .map(|_| ())
        .map_err(|error| laplace_error(operator, error))
}

fn laplace_tolerance(call: &CallExpr) -> CompileResult<Option<f64>> {
    validate_arg_range(&call.name, call.args.len(), 3, Some(4))?;
    match call.args.get(3) {
        None => Ok(None),
        Some(Expression::Number(n)) if n.value.is_finite() && n.value > 0.0 => Ok(Some(n.value)),
        Some(_) => Err(
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                "unresolved {} tolerance",
                call.name
            )))
            .into(),
        ),
    }
}

fn transition_tolerance(args: &[Expression]) -> CompileResult<Option<f64>> {
    match args.get(4) {
        None => Ok(None),
        Some(Expression::Number(n)) if n.value.is_finite() && n.value >= 0.0 => Ok(Some(n.value)),
        Some(_) => Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
            "unresolved transition time_tol".into(),
        ))
        .into()),
    }
}

fn validate_arg_range(
    name: &str,
    actual: usize,
    min: usize,
    max: Option<usize>,
) -> CompileResult<()> {
    let too_many = match max {
        Some(max) => actual > max,
        None => false,
    };
    if actual < min || too_many {
        let expected = match max {
            Some(max) if min == max => min.to_string(),
            Some(max) => format!("{min}..{max}"),
            None => format!("{min}+"),
        };
        return Err(
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                "{name} takes {expected} argument(s), but this call gives {actual}."
            )))
            .into(),
        );
    }
    Ok(())
}

fn validate_event_argument_dependencies(name: &str, args: &[Expression]) -> CompileResult<()> {
    let defined = |index: usize| {
        args.get(index)
            .is_some_and(|argument| !matches!(argument, Expression::NullArgument(_)))
    };
    match name {
        "cross" => {
            if (defined(2) || defined(3)) && !defined(1) {
                return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                    "A tolerance of cross() needs a direction; give -1, 0 or +1 before the \
                     tolerances."
                        .into(),
                ))
                .into());
            }
            if defined(3) && !defined(2) {
                return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                    "cross() takes an expression tolerance only together with a time tolerance; \
                     give both."
                        .into(),
                ))
                .into());
            }
        }
        "above" if defined(2) && !defined(1) => {
            return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                "above() takes an expression tolerance only together with a time tolerance; give \
                 both."
                    .into(),
            ))
            .into());
        }
        _ => {}
    }
    Ok(())
}

fn normalize_analysis_name(name: &str) -> Option<String> {
    rspice_veriloga_runtime::analysis_query_id(name)
        .and_then(rspice_veriloga_runtime::analysis_query_name)
        .map(str::to_string)
}

fn analysis_expression(
    arena: &mut ExprArena,
    name: &str,
    args: &[Expression],
) -> CompileResult<NodeId> {
    validate_arg_range(name, args.len(), 1, None)?;
    let query = |arena: &mut ExprArena, arg: &Expression| -> CompileResult<NodeId> {
        let Expression::StringLit(value) = arg else {
            return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                "Each argument of analysis() must be a string literal, such as \"tran\".".into(),
            ))
            .into());
        };
        Ok(match normalize_analysis_name(value.value.as_str()) {
            Some(name) => {
                let name = arena.intern(&name);
                arena.push(Node::Analysis(name))
            }
            None => arena.push(Node::Const(0.0)),
        })
    };
    let Some(first) = args.first() else {
        return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
            "analysis() needs at least one analysis name, such as \"tran\".".into(),
        ))
        .into());
    };
    let mut expression = query(arena, first)?;
    for arg in &args[1..] {
        let next = query(arena, arg)?;
        expression = arena.push(Node::Binary(BinaryOp::Or, expression, next));
    }
    Ok(expression)
}

fn optional_string_arg(
    function_name: &str,
    arg: Option<&Expression>,
    role: &str,
) -> CompileResult<Option<String>> {
    match arg {
        None => Ok(None),
        Some(Expression::StringLit(s)) => Ok(Some(s.value.to_string())),
        Some(_) => Err(
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                "The {role} argument of {function_name} must be a string literal."
            )))
            .into(),
        ),
    }
}

/// Sentinel node index for the global reference (ground) node.
///
/// `V(a)` measures the potential of `a` against this reference, never
/// against terminal 0.
///
/// It is `u32::MAX` on every target, not `usize::MAX`. A compiled model is
/// sealed as JSON on one machine and read on another, and the browser worker
/// that reads it is 32-bit: `usize::MAX` would be written 18446744073709551615
/// by a 64-bit host and 4294967295 by the worker, so a natively sealed model
/// would neither decode there nor keep its digest. No model has four billion
/// nodes, so no real index reaches this value.
pub const GROUND_NODE: usize = u32::MAX as usize;

/// The bare identifiers [`ExprConverter`] reads as built-in constants.
///
/// Semantic analysis reports any other identifier that names no declaration,
/// so this list and `convert_identifier` change together (pinned by
/// `every_builtin_constant_name_converts`).
pub(crate) const BUILTIN_CONSTANT_NAMES: &[&str] = &[
    "M_PI", "P_PI", "M_E", "P_E", "M_LN2", "M_LN10", "M_LOG2E", "M_LOG10E", "M_SQRT2", "inf",
];

/// Every function name [`ExprConverter`] lowers from a plain call.
///
/// Semantic analysis reports any other call that is neither an analog
/// function nor an access function as an unknown function, so this list and
/// `convert_call`/`convert_analog_call` change together (pinned by
/// `every_lowered_call_name_reaches_its_lowering`).
pub(crate) const LOWERED_CALL_NAMES: &[&str] = &[
    "abs",
    "sqrt",
    "exp",
    "__rspice_limited_exp",
    "ln",
    "log",
    "log10",
    "sin",
    "cos",
    "tan",
    "sinh",
    "cosh",
    "tanh",
    "asin",
    "acos",
    "atan",
    "asinh",
    "acosh",
    "atanh",
    "expm1",
    "ln1p",
    "atan2",
    "hypot",
    "floor",
    "ceil",
    "min",
    "max",
    "pow",
    "limexp",
    "ddt",
    "idt",
    "idtmod",
    "ddx",
    "absdelay",
    "transition",
    "slew",
    "cross",
    "above",
    "timer",
    "last_crossing",
    "analysis",
    "white_noise",
    "flicker_noise",
    "noise_table",
    "noise_table_log",
    "laplace_nd",
    "laplace_zp",
    "laplace_zd",
    "laplace_np",
    "zi_nd",
    "zi_zp",
    "zi_zd",
    "zi_np",
];

/// Every `$` system function [`ExprConverter`] lowers. Semantic analysis
/// refuses any other one it lowers, by name (pinned by
/// `every_lowered_call_name_reaches_its_lowering`).
pub(crate) const LOWERED_SYSTEM_FUNCTION_NAMES: &[&str] = &[
    "$vt",
    "$thermal_vt",
    "$temperature",
    "$abstime",
    "$mfactor",
    "$simparam",
    "$param_given",
    "$port_connected",
    "$limit",
    "$table_model",
    "$white_noise",
    "$flicker_noise",
    "$noise_table",
    "$noise_table_log",
];

/// The site a materialized system-function call names, and its other
/// arguments.
fn system_site(func: &SystemFunction) -> CompileResult<(u32, &[Expression])> {
    match func.args.split_first() {
        Some((Expression::Number(site), operands))
            if site.value >= 0.0
                && site.value.fract() == 0.0
                && site.value <= f64::from(u32::MAX) =>
        {
            Ok((site.value as u32, operands))
        }
        _ => Err(CodeGenError::new(CodeGenErrorKind::Internal(
            "a materialized system-function call names no site".into(),
        ))
        .into()),
    }
}

/// The refusal for a call [`ExprConverter`] has no lowering for. Semantic
/// analysis reports unknown functions first, so reaching it is a bug.
const UNLOWERED_CALL: &str = "RSpice cannot compute a call to";

/// Context for expression conversion
///
/// Maintains mappings from names to indices for efficient IR generation.
/// Nodes occupy a unified index space: ports first (0..num_terminals),
/// then internal nodes (num_terminals..num_terminals+num_internal).
/// Ground nets map to [`GROUND_NODE`].
#[derive(Debug)]
pub struct ConversionContext {
    /// Map from node name (port or internal) to unified node index
    node_map: HashMap<SmolStr, usize>,
    /// Map from named branch to its (pos, neg) node indices
    branch_map: HashMap<SmolStr, (usize, usize)>,
    /// Normalized branch pairs carrying solver-owned current unknowns, mapped
    /// to (ordinal, authored positive endpoint).
    branch_current_map: HashMap<BranchIdentity<usize>, (usize, usize)>,
    /// Map from parameter name to index
    param_map: HashMap<SmolStr, usize>,
    /// Map from variable name to index
    var_map: HashMap<SmolStr, usize>,
    /// Array layouts: name -> (base, lower, len)
    arrays: HashMap<SmolStr, (usize, i64, usize)>,
    table_resources: Option<std::sync::Arc<crate::noise_spectrum::Resources>>,
    /// Number of external terminals (ports)
    num_terminals: usize,
    /// Number of internal nodes
    num_internal: usize,
    /// Effective file-scoped default transition time in seconds.
    default_transition: f64,
}

impl ConversionContext {
    /// Create a new conversion context from an analyzed module
    pub fn from_module(module: &AnalyzedModule) -> Self {
        let mut node_map = HashMap::new();
        let mut param_map = HashMap::new();
        let mut var_map = HashMap::new();

        // Ports occupy node indices 0..P
        let num_terminals = module.ports.len();
        for (idx, port) in module.ports.iter().enumerate() {
            node_map.insert(port.name.clone(), idx);
        }

        // Internal nodes follow at P..P+N
        let num_internal = module.internal_nodes.len();
        for node in &module.internal_nodes {
            node_map.insert(node.name.clone(), num_terminals + node.index);
        }

        node_map.insert(SmolStr::from("0"), GROUND_NODE);

        // Ground nets reference the global ground sentinel
        for name in &module.ground_nodes {
            node_map.insert(name.clone(), GROUND_NODE);
        }

        // Named branches resolve to node pairs
        let mut branch_map = HashMap::new();
        for branch in &module.branches {
            let pos = node_map.get(&branch.pos_node).copied();
            let neg = if branch.neg_node.is_empty() {
                Some(GROUND_NODE)
            } else {
                node_map.get(&branch.neg_node).copied()
            };
            if let (Some(pos), Some(neg)) = (pos, neg) {
                branch_map.insert(branch.name.clone(), (pos, neg));
            }
        }

        let mut branch_current_map = HashMap::new();
        for contribution in &module.contributions {
            if contribution.is_current && !contribution.indirect {
                continue;
            }
            let mut endpoints = contribution.branch.split(',').map(str::trim);
            let Some(pos) = endpoints
                .next()
                .and_then(|name| node_map.get(name).copied())
            else {
                continue;
            };
            let Some(neg) = endpoints
                .next()
                .map(|name| node_map.get(name).copied())
                .unwrap_or(Some(GROUND_NODE))
            else {
                continue;
            };
            let key = BranchIdentity::new(contribution.declared_branch.as_ref(), pos, neg);
            if !branch_current_map.contains_key(&key) {
                let ordinal = branch_current_map.len();
                branch_current_map.insert(key, (ordinal, pos));
            }
        }

        // Map parameter names to indices
        for (idx, param) in module.parameters.iter().enumerate() {
            param_map.insert(param.name.clone(), idx);
        }

        // Map variable names to indices
        for (idx, var) in module.variables.iter().enumerate() {
            var_map.insert(var.name.clone(), idx);
        }

        // Array layouts (elements occupy contiguous variable slots)
        let mut arrays = HashMap::new();
        for (name, layout) in &module.arrays {
            arrays.insert(name.clone(), (layout.base, layout.lower, layout.len));
        }

        Self {
            node_map,
            branch_map,
            branch_current_map,
            param_map,
            var_map,
            arrays,
            num_terminals,
            num_internal,
            default_transition: module.default_transition,
            table_resources: module.table_resources.clone(),
        }
    }

    /// Get unified node index by name (port, internal node, or ground net)
    pub fn node_index(&self, name: &str) -> Option<usize> {
        self.node_map.get(name).copied()
    }

    /// Resolve a named branch to its (pos, neg) node indices
    pub fn branch_nodes(&self, name: &str) -> Option<(usize, usize)> {
        self.branch_map.get(name).copied()
    }

    fn branch_current_axis(
        &self,
        name: Option<&SmolStr>,
        pos: usize,
        neg: usize,
    ) -> Option<(usize, bool)> {
        let key = BranchIdentity::new(name, pos, neg);
        self.branch_current_map
            .get(&key)
            .map(|(ordinal, authored_pos)| (*ordinal, pos != *authored_pos))
    }

    /// Get parameter index by name
    pub fn param_index(&self, name: &str) -> Option<usize> {
        self.param_map.get(name).copied()
    }

    /// Get variable index by name
    pub fn var_index(&self, name: &str) -> Option<usize> {
        self.var_map.get(name).copied()
    }

    /// Get an array layout (base, lower, len) by name
    pub fn array(&self, name: &str) -> Option<(usize, i64, usize)> {
        self.arrays.get(name).copied()
    }

    /// Global ground (reference) node index
    pub fn ground(&self) -> usize {
        GROUND_NODE
    }

    /// Number of external terminals
    pub fn num_terminals(&self) -> usize {
        self.num_terminals
    }

    /// Total number of nodes carrying unknowns (terminals + internal)
    pub fn num_nodes(&self) -> usize {
        self.num_terminals + self.num_internal
    }

    pub fn default_transition(&self) -> f64 {
        self.default_transition
    }
}

/// Expression converter
///
/// Converts AST expressions to IR expressions using the provided context.
pub struct ExprConverter<'a> {
    ctx: &'a ConversionContext,
    direct_zi_assignment: bool,
    /// Oriented proposals of the named limiters whose bodies are being
    /// converted, innermost last. A limiter body reads its implicit arguments
    /// from the enclosing call, and nested limiters accumulate, so the
    /// conversion carries the enclosing proposals rather than a single one.
    limiters: std::cell::RefCell<Vec<(NodeId, NodeId)>>,
}

impl<'a> ExprConverter<'a> {
    /// Create a new expression converter
    pub fn new(ctx: &'a ConversionContext) -> Self {
        Self {
            ctx,
            direct_zi_assignment: false,
            limiters: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Convert the complete right-hand side of an analog contribution.
    /// Every Zi node in this expression tree is subject to the VAMS-2023
    /// section 4.5.12 strictly-positive transition-time rule.
    pub(crate) fn convert_contribution(
        &self,
        arena: &mut ExprArena,
        expr: &Expression,
    ) -> CompileResult<NodeId> {
        Self {
            ctx: self.ctx,
            direct_zi_assignment: true,
            limiters: std::cell::RefCell::new(Vec::new()),
        }
        .convert(arena, expr)
    }

    /// Array layout (base, lower, len) by name
    pub fn array_layout(&self, name: &str) -> Option<(usize, i64, usize)> {
        self.ctx.array(name)
    }

    fn cross_direction_argument(
        &self,
        arena: &mut ExprArena,
        arg: &Expression,
        name: &str,
    ) -> CompileResult<NodeId> {
        let converted = self.convert(arena, arg)?;
        let folded = autodiff_fold(arena, converted);
        match constant(arena, folded) {
            Some(v) if matches!(v, -1.0 | 0.0 | 1.0) => Ok(folded),
            Some(v) => Err(
                CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                    "The direction of {name} must be -1, 0 or 1, but it is {v}."
                )))
                .into(),
            ),
            None => Ok(converted),
        }
    }

    fn convert_optional_argument(
        &self,
        arena: &mut ExprArena,
        args: &[Expression],
        index: usize,
    ) -> CompileResult<Option<NodeId>> {
        match args.get(index) {
            None | Some(Expression::NullArgument(_)) => Ok(None),
            Some(expression) => self.convert(arena, expression).map(Some),
        }
    }

    /// Resolve the independent solver quantity named by a `ddx` probe. A flow
    /// is legal only when topology gives it a branch-current unknown; inferred
    /// contribution and terminal currents are dependent values, not axes.
    fn convert_ddx_probe(&self, probe: &BranchAccess) -> CompileResult<DdxAxis> {
        let kind = Self::resolved_access_kind(probe)?;
        let unknown_node = |name: &str| {
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                "'{name}' is not a node of this module."
            )))
        };
        let unknown_branch_or_node = |name: &str| {
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                "'{name}' is not a branch or a node of this module."
            )))
        };
        match probe {
            BranchAccess::Nodes { pos, neg, .. } => {
                let (pos_node, neg_node) = if neg.is_none()
                    && let Some((pos_node, neg_node)) = self.ctx.branch_nodes(pos)
                {
                    (pos_node, neg_node)
                } else {
                    let pos_node = self.ctx.node_index(pos).ok_or_else(|| unknown_node(pos))?;
                    let neg_node = neg
                        .as_ref()
                        .map(|node| self.ctx.node_index(node).ok_or_else(|| unknown_node(node)))
                        .transpose()?
                        .unwrap_or_else(|| self.ctx.ground());
                    (pos_node, neg_node)
                };
                if kind == AccessKind::Flow {
                    let Some((ordinal, reversed)) = self.ctx.branch_current_axis(
                        (neg.is_none() && self.ctx.branch_nodes(pos).is_some()).then_some(pos),
                        pos_node,
                        neg_node,
                    ) else {
                        return Err(CodeGenError::new(CodeGenErrorKind::UnsupportedFeature(
                            "ddx() can differentiate by a flow only where a potential or indirect \
                             contribution gives the branch its own current; contribute to the \
                             branch with V(...) <+ first."
                                .into(),
                        ))
                        .into());
                    };
                    Ok(DdxAxis::BranchCurrent { ordinal, reversed })
                } else {
                    Ok(DdxAxis::Potential {
                        pos: (pos_node != self.ctx.ground()).then_some(pos_node),
                        neg: (neg_node != self.ctx.ground()).then_some(neg_node),
                    })
                }
            }
            BranchAccess::Branch { name, .. } => {
                let (pos_node, neg_node) = if let Some(nodes) = self.ctx.branch_nodes(name) {
                    nodes
                } else {
                    (
                        self.ctx
                            .node_index(name)
                            .ok_or_else(|| unknown_branch_or_node(name))?,
                        self.ctx.ground(),
                    )
                };
                if kind == AccessKind::Flow {
                    let Some((ordinal, reversed)) = self.ctx.branch_current_axis(
                        self.ctx.branch_nodes(name).is_some().then_some(name),
                        pos_node,
                        neg_node,
                    ) else {
                        return Err(CodeGenError::new(CodeGenErrorKind::UnsupportedFeature(
                            format!(
                                "ddx() can differentiate by I(<{name}>) only where a potential or \
                                 indirect contribution gives the branch its own current; \
                                 contribute to it with V(...) <+ first."
                            ),
                        ))
                        .into());
                    };
                    Ok(DdxAxis::BranchCurrent { ordinal, reversed })
                } else {
                    Ok(DdxAxis::Potential {
                        pos: (pos_node != self.ctx.ground()).then_some(pos_node),
                        neg: (neg_node != self.ctx.ground()).then_some(neg_node),
                    })
                }
            }
        }
    }

    /// Convert an AST expression to an IR expression
    pub fn convert(&self, arena: &mut ExprArena, expr: &Expression) -> CompileResult<NodeId> {
        self.convert_inner(arena, expr).map_err(|mut error| {
            // The deepest failing expression owns the location. Helpers that
            // already identify a narrower operand retain their exact span.
            if let crate::CompileError::CodeGen(error) = &mut error {
                let span = expr.span();
                if !span.is_empty() {
                    error.span.get_or_insert(span);
                }
            }
            error
        })
    }

    fn convert_inner(&self, arena: &mut ExprArena, expr: &Expression) -> CompileResult<NodeId> {
        match expr {
            Expression::Number(num) => self.convert_number(arena, num),
            Expression::StringLit(_) => {
                Err(CodeGenError::new(CodeGenErrorKind::UnsupportedFeature(
                    "A string literal has no numeric value; \
                                                      compare it with a string, or pass it to a \
                                                      function that takes one."
                        .into(),
                ))
                .into())
            }
            // Semantic analysis refuses a discrete-domain expression in a
            // continuous-domain position, so this arm is unreachable through
            // the compiler's own pipeline and exists so that no other route
            // can turn one into a number.
            Expression::Digital(digital) => Err(CodeGenError::new(
                CodeGenErrorKind::UnsupportedFeature(format!(
                    "{} has no value in analog code; read it in a digital or event context \
                     instead.",
                    digital.described()
                )),
            )
            .into()),
            Expression::Identifier(ident) => self.convert_identifier(arena, ident),
            Expression::SystemFunction(func) => self.convert_system_function(arena, func),
            Expression::Binary(binary) => self.convert_binary(arena, binary),
            Expression::Unary(unary) => self.convert_unary(arena, unary),
            Expression::Conditional(cond) => self.convert_conditional(arena, cond),
            Expression::Call(call) => self.convert_call(arena, call),
            Expression::NullArgument(_) => {
                Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                    "An empty argument (two commas in a row) is not allowed here; give a value."
                        .into(),
                ))
                .into())
            }
            Expression::BranchAccess(access) => self.convert_branch_access(arena, access),
            Expression::ArrayAccess(access) => {
                let Some((base, lower, len)) = self.ctx.array(&access.array) else {
                    return Err(
                        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                            "'{}' is not an array variable of this module.",
                            access.array
                        )))
                        .into(),
                    );
                };
                let index = self.convert(arena, &access.index)?;
                let array = arena.intern(&access.array);
                let discrete_validity = access
                    .discrete_validity
                    .as_ref()
                    .map(|name| {
                        let (validity_base, validity_lower, validity_len) =
                            self.ctx.array(name).ok_or_else(|| {
                                CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                                    "The discrete array '{name}' has no record of which elements \
                                     hold a value."
                                )))
                            })?;
                        if (lower, len) != (validity_lower, validity_len) {
                            return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                                "The discrete array's values and its record of valid elements have \
                                 different shapes.".into(),
                            )));
                        }
                        Ok((arena.intern(name), validity_base))
                    })
                    .transpose()?;
                let bit = access
                    .packed
                    .as_ref()
                    .map(|packed| self.convert(arena, &packed.bit))
                    .transpose()?;
                let payload = arena.push_indexed(IndexedRead {
                    packed: access.packed.as_ref().map(|packed| packed.layout),
                    discrete_validity,
                    array,
                    base,
                    len,
                    lower,
                });
                Ok(arena.push(match bit {
                    Some(bit) => Node::VarPackedIndexed {
                        payload,
                        index,
                        bit,
                    },
                    None => Node::VarIndexed { payload, index },
                }))
            }
            Expression::ArrayLiteral(_) => {
                Err(CodeGenError::new(CodeGenErrorKind::UnsupportedFeature(
                    "An array literal can stand only as the coefficient list of an analog filter \
                     such as laplace_nd(); use separate variables elsewhere."
                        .into(),
                ))
                .into())
            }
            Expression::AnalogOperator(op) => self.convert_analog_operator(arena, op),
            Expression::NoiseSource(noise) => self.convert_noise_source(arena, noise),
        }
    }

    /// Convert a number literal
    fn convert_number(&self, arena: &mut ExprArena, num: &NumberLit) -> CompileResult<NodeId> {
        Ok(arena.push(Node::Const(num.value)))
    }

    /// Convert an identifier reference
    fn convert_identifier(
        &self,
        arena: &mut ExprArena,
        ident: &Identifier,
    ) -> CompileResult<NodeId> {
        let name = &ident.name;

        // Check if it's a parameter
        if self.ctx.param_map.contains_key(name) {
            let name = arena.intern(name);
            return Ok(arena.push(Node::Param(name)));
        }

        // Check if it's a variable
        if self.ctx.var_map.contains_key(name) {
            let name = arena.intern(name);
            return Ok(arena.push(Node::Var(name)));
        }

        // Check for built-in constants (keep `BUILTIN_CONSTANT_NAMES` in step)
        match name.as_str() {
            "M_PI" | "P_PI" => Ok(arena.push(Node::Const(std::f64::consts::PI))),
            "M_E" | "P_E" => Ok(arena.push(Node::Const(std::f64::consts::E))),
            "M_LN2" => Ok(arena.push(Node::Const(std::f64::consts::LN_2))),
            "M_LN10" => Ok(arena.push(Node::Const(std::f64::consts::LN_10))),
            "M_LOG2E" => Ok(arena.push(Node::Const(std::f64::consts::LOG2_E))),
            "M_LOG10E" => Ok(arena.push(Node::Const(std::f64::consts::LOG10_E))),
            "M_SQRT2" => Ok(arena.push(Node::Const(std::f64::consts::SQRT_2))),
            "inf" => Ok(arena.push(Node::Const(f64::INFINITY))),
            _ => Err(
                CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                    "'{}' is not declared in this module.",
                    name
                )))
                .into(),
            ),
        }
    }

    /// Convert a system function call
    fn convert_system_function(
        &self,
        arena: &mut ExprArena,
        func: &SystemFunction,
    ) -> CompileResult<NodeId> {
        match func.name.as_str() {
            crate::analog_tasks::SYSTEM_CALL => {
                let (site, operands) = system_site(func)?;
                let operands = operands
                    .iter()
                    .map(|operand| self.convert(arena, operand))
                    .collect::<CompileResult<Vec<_>>>()?;
                Ok(arena.push_system_call(site, &operands))
            }
            crate::analog_tasks::SYSTEM_OUTPUT => {
                let (site, operands) = system_site(func)?;
                let [Expression::Number(index), fallback] = operands else {
                    return Err(CodeGenError::new(CodeGenErrorKind::Internal(
                        "a system-function output read takes its index and its target".into(),
                    ))
                    .into());
                };
                let fallback = self.convert(arena, fallback)?;
                Ok(arena.push(Node::SystemOutput {
                    site,
                    index: index.value as u32,
                    fallback,
                }))
            }
            "$vt" | "$thermal_vt" => {
                validate_arg_range(&func.name, func.args.len(), 0, Some(1))?;
                if func.args.is_empty() {
                    // $vt() = kT/q at nominal temperature
                    Ok(arena.push(Node::Vt))
                } else {
                    // $vt(temp) = temp * k/q, with the k/q the run's dialect
                    // gives Verilog-A.
                    let temp_expr = self.convert(arena, &func.args[0])?;
                    let scale = arena.push(Node::VtPerKelvin);
                    Ok(arena.push(Node::Binary(BinaryOp::Mul, temp_expr, scale)))
                }
            }
            "$temperature" => {
                validate_arg_range(&func.name, func.args.len(), 0, Some(0))?;
                Ok(arena.push(Node::Temperature))
            }
            // `$abstime` and nothing else. `$realtime` is a count of the
            // declaring module's time units, and semantic analysis rewrites it
            // into `$abstime` over that unit while the unit is still in scope —
            // the only place it is. Taking the spelling here as a synonym would
            // answer in seconds, which is the right number divided by the time
            // unit, so an unrewritten one falls through to the
            // unsupported-system-function refusal and is loud instead of wrong.
            // Pinned by `module_timing.rs`,
            // `every_lowering_route_reads_realtime_through_the_module_time_unit`.
            "$abstime" => {
                validate_arg_range(&func.name, func.args.len(), 0, Some(0))?;
                Ok(arena.push(Node::Time))
            }
            "$mfactor" => {
                validate_arg_range(&func.name, func.args.len(), 0, Some(0))?;
                Ok(arena.push(Node::Mfactor))
            }
            "$simparam" => {
                validate_arg_range(&func.name, func.args.len(), 1, Some(2))?;
                let name = match func.args.first() {
                    Some(Expression::StringLit(s)) => s.value.as_str(),
                    _ => {
                        return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                            "The first argument of $simparam must be a string literal or string \
                             parameter naming the simulator value, such as \"gmin\"."
                                .into(),
                        ))
                        .into());
                    }
                };
                let Some(parameter) = rspice_veriloga_runtime::SimulationParameter::from_name(name)
                else {
                    if let Some(fallback) = func.args.get(1) {
                        return self.convert(arena, fallback);
                    }
                    return Err(
                        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                            "The simulator has no value named '{name}'; give $simparam a default \
                             as its second argument."
                        )))
                        .into(),
                    );
                };
                let value = arena.push(Node::SimParamValue(parameter));
                if let Some(fallback) = func.args.get(1) {
                    let present = arena.push(Node::SimParamPresent(parameter));
                    let fallback = self.convert(arena, fallback)?;
                    Ok(arena.push(Node::Conditional(present, value, fallback)))
                } else {
                    Ok(value)
                }
            }
            "$param_given" => {
                validate_arg_range(&func.name, func.args.len(), 1, Some(1))?;
                // $param_given(name) - whether the instance explicitly set
                // the parameter
                match func.args.first() {
                    Some(Expression::Identifier(id))
                        if self.ctx.param_index(&id.name).is_some() =>
                    {
                        let name = arena.intern(&id.name);
                        Ok(arena.push(Node::ParamGiven(name)))
                    }
                    _ => Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                        "$param_given takes the name of a parameter of this module.".into(),
                    ))
                    .into()),
                }
            }
            "$port_connected" => {
                validate_arg_range(&func.name, func.args.len(), 1, Some(1))?;
                let port_name = match func.args.first() {
                    Some(Expression::Identifier(id)) => id.name.as_str(),
                    _ => {
                        return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                            "$port_connected takes the name of a port of this module.".into(),
                        ))
                        .into());
                    }
                };
                let Some(index) = self.ctx.node_index(port_name) else {
                    return Err(
                        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                            "'{port_name}' is not a port of this module, so $port_connected cannot \
                             ask about it."
                        )))
                        .into(),
                    );
                };
                if index >= self.ctx.num_terminals() {
                    return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                        "'{port_name}' is an internal node, not a port; $port_connected asks only \
                         about ports."
                    )))
                    .into());
                }
                Ok(arena.push(Node::PortConnected(pack_index(index))))
            }
            "$limit" => {
                validate_arg_range(&func.name, func.args.len(), 1, Some(2))?;
                // $limit(expr) or $limit(expr, step)
                // Bounds expression change per Newton iteration for convergence
                let inner = self.convert(arena, &func.args[0])?;
                let step = if func.args.len() > 1 {
                    Some(self.convert(arena, &func.args[1])?)
                } else {
                    None
                };
                Ok(arena.push(Node::Limit(inner, step)))
            }
            "$table_model" => {
                validate_arg_range(&func.name, func.args.len(), 2, None)?;
                self.convert_table(arena, func)
            }
            "absdelay" => {
                validate_arg_range(&func.name, func.args.len(), 2, Some(3))?;
                let expr = self.convert(arena, &func.args[0])?;
                let delay_time = self.convert(arena, &func.args[1])?;
                let max_delay = match func.args.get(2) {
                    Some(value) => Some(self.convert(arena, value)?),
                    None => None,
                };
                Ok(arena.push_heavy(Heavy::AbsDelay {
                    site: crate::ir::AbsDelaySiteId::from_span(func.span),
                    expr,
                    delay_time,
                    max_delay,
                }))
            }
            "transition" => {
                // transition(expr, delay, rise_time, fall_time)
                if func.args.is_empty() {
                    return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                        "transition() needs at least the value to follow as its argument.".into(),
                    ))
                    .into());
                }
                let expr = self.convert(arena, &func.args[0])?;
                let delay = if func.args.len() > 1 {
                    Some(self.convert(arena, &func.args[1])?)
                } else {
                    None
                };
                let rise_time = if func.args.len() > 2 {
                    Some(self.convert(arena, &func.args[2])?)
                } else {
                    None
                };
                let fall_time = if func.args.len() > 3 {
                    Some(self.convert(arena, &func.args[3])?)
                } else {
                    None
                };
                Ok(arena.push_heavy(Heavy::Transition {
                    site: crate::ir::TransitionSiteId::from_span(func.span),
                    time_tol: transition_tolerance(&func.args)?,
                    expr,
                    delay,
                    rise_time,
                    fall_time,
                }))
            }
            "slew" => {
                // slew(expr, max_pos_slew, max_neg_slew)
                if func.args.is_empty() {
                    return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                        "slew() needs at least the value to follow as its argument.".into(),
                    ))
                    .into());
                }
                let expr = self.convert(arena, &func.args[0])?;
                let max_pos_slew = if func.args.len() > 1 {
                    Some(self.convert(arena, &func.args[1])?)
                } else {
                    None
                };
                let max_neg_slew = if func.args.len() > 2 {
                    Some(self.convert(arena, &func.args[2])?)
                } else {
                    None
                };
                Ok(arena.push_heavy(Heavy::Slew {
                    site: crate::ir::SlewSiteId::from_span(func.span),
                    expr,
                    max_pos_slew,
                    max_neg_slew,
                }))
            }
            "cross" => {
                // cross(expr [, direction [, time_tol [, expr_tol [, enable]]]])
                validate_arg_range(&func.name, func.args.len(), 1, Some(5))?;
                validate_event_argument_dependencies("cross", &func.args)?;
                let expr = self.convert(arena, &func.args[0])?;
                let direction = self.convert_optional_argument(arena, &func.args, 1)?;
                let time_tol = self.convert_optional_argument(arena, &func.args, 2)?;
                let expr_tol = self.convert_optional_argument(arena, &func.args, 3)?;
                let enable = self.convert_optional_argument(arena, &func.args, 4)?;
                Ok(arena.push_heavy(Heavy::Cross {
                    expr,
                    direction,
                    time_tol,
                    expr_tol,
                    enable,
                }))
            }
            "$white_noise" | "white_noise" => {
                validate_arg_range(&func.name, func.args.len(), 1, Some(2))?;
                // $white_noise(power, name)
                let power = self.convert(arena, &func.args[0])?;
                let name = optional_string_arg(&func.name, func.args.get(1), "name")?;
                Ok(arena.push_heavy(Heavy::WhiteNoise {
                    site: crate::ir::NoiseSiteId::from_span(func.span),
                    power,
                    name,
                }))
            }
            "$flicker_noise" | "flicker_noise" => {
                validate_arg_range(&func.name, func.args.len(), 2, Some(3))?;
                // $flicker_noise(power, exponent, name)
                let power = self.convert(arena, &func.args[0])?;
                let exponent = self.convert(arena, &func.args[1])?;
                let name = optional_string_arg(&func.name, func.args.get(2), "name")?;
                Ok(arena.push_heavy(Heavy::FlickerNoise {
                    site: crate::ir::NoiseSiteId::from_span(func.span),
                    power,
                    exponent,
                    name,
                }))
            }
            "$noise_table" | "noise_table" | "$noise_table_log" | "noise_table_log" => {
                validate_arg_range(&func.name, func.args.len(), 1, Some(2))?;
                let log_interp = func.name.contains("log");
                let name = optional_string_arg(&func.name, func.args.get(1), "name")?;
                let points = self.noise_table_points(arena, &func.args[0], log_interp)?;
                Ok(arena.push_heavy(Heavy::NoiseTable {
                    site: crate::ir::NoiseSiteId::from_span(func.span),
                    points,
                    log_interp,
                    name,
                }))
            }
            "analysis" => analysis_expression(arena, &func.name, &func.args),
            "above" => {
                validate_arg_range(&func.name, func.args.len(), 1, Some(4))?;
                validate_event_argument_dependencies("above", &func.args)?;
                let expr = self.convert(arena, &func.args[0])?;
                let time_tol = self.convert_optional_argument(arena, &func.args, 1)?;
                let expr_tol = self.convert_optional_argument(arena, &func.args, 2)?;
                let enable = self.convert_optional_argument(arena, &func.args, 3)?;
                Ok(arena.push_heavy(Heavy::Above {
                    expr,
                    time_tol,
                    expr_tol,
                    enable,
                }))
            }
            "timer" => {
                // timer(start_time [, period [, time_tol [, enable]]])
                validate_arg_range(&func.name, func.args.len(), 1, Some(4))?;
                let start_time = self.convert(arena, &func.args[0])?;
                let optional = |arena: &mut ExprArena, index: usize| match func.args.get(index) {
                    Some(expr) => self.convert(arena, expr).map(Some),
                    None => Ok(None),
                };
                let period = optional(arena, 1)?;
                let time_tol = optional(arena, 2)?;
                let enable = optional(arena, 3)?;
                Ok(arena.push_heavy(Heavy::Timer {
                    start_time,
                    period,
                    time_tol,
                    enable,
                }))
            }
            // The IR models real zeros/poles and numerator/denominator
            // coefficients, but this converter never parsed the coefficient
            // arrays: it discarded them and emitted a unity passthrough, so a
            // filtered contribution silently evaluated as if unfiltered.
            // Refuse instead, matching the `Node::Ddx` precedent in
            // codegen/generator.rs, until the arrays are actually lowered.
            "laplace_zp" | "laplace_nd" => Err(CodeGenError::new(
                CodeGenErrorKind::UnsupportedFeature(format!(
                    "{}(): analog filter operators are not lowered; the transfer \
                     function would be silently ignored",
                    func.name
                )),
            )
            .into()),
            _ if func.name.starts_with('$') => {
                Err(CodeGenError::new(CodeGenErrorKind::UnsupportedFeature(
                    crate::analog_tasks::system_name_refusal(&func.name, "function"),
                ))
                .into())
            }
            _ => Err(
                CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                    "{UNLOWERED_CALL} '{}' in compiled code; this is a fault in RSpice, \
                     please report it with this file",
                    func.name
                )))
                .into(),
            ),
        }
    }

    /// Convert a binary expression
    fn convert_binary(
        &self,
        arena: &mut ExprArena,
        binary: &crate::ast::BinaryExpr,
    ) -> CompileResult<NodeId> {
        let left = self.convert(arena, &binary.left)?;
        let right = self.convert(arena, &binary.right)?;

        Ok(arena.push(Node::Binary(binary.op, left, right)))
    }

    /// Convert a unary expression
    fn convert_unary(
        &self,
        arena: &mut ExprArena,
        unary: &crate::ast::UnaryExpr,
    ) -> CompileResult<NodeId> {
        let operand = self.convert(arena, &unary.operand)?;
        if unary.op == crate::ast::UnaryOp::ToReal {
            // Continuous runtime values already occupy binary64 slots. The
            // conversion has served its purpose in semantic operator typing.
            return Ok(operand);
        }
        if unary.op == crate::ast::UnaryOp::ToInteger {
            // The IR already has a checked integer identity, with a zero
            // tangent and an IntegerCast specialization in the JITs.
            let zero = arena.push(Node::Const(0.0));
            return Ok(arena.push(Node::Binary(BinaryOp::BitOr, operand, zero)));
        }
        Ok(match unary.op {
            crate::ast::UnaryOp::ArrayIndex { lower, len } => {
                arena.push_array_index(operand, lower, len)
            }
            op => {
                let op =
                    IrUnaryOp::from_ast(op).expect("every other unary operator is a node operator");
                arena.push(Node::Unary(op, operand))
            }
        })
    }

    /// Convert a conditional expression
    ///
    /// A right-nested chain converts in a loop, pushing the same nodes in the
    /// same order as converting each arm's else-branch in turn would: every
    /// arm's condition and then-branch, the last else-branch, then one
    /// conditional node per arm from the innermost out.
    fn convert_conditional(
        &self,
        arena: &mut ExprArena,
        cond: &crate::ast::ConditionalExpr,
    ) -> CompileResult<NodeId> {
        let (arms, tail) = cond.chain();
        let mut converted = Vec::with_capacity(arms.len());
        for (index, arm) in arms.iter().enumerate() {
            let operands = self
                .convert(arena, &arm.condition)
                .and_then(|condition| Ok((condition, self.convert(arena, &arm.then_expr)?)));
            match operands {
                Ok(operands) => converted.push(operands),
                Err(error) => return Err(Self::locate_in_chain(error, &arms[1..=index])),
            }
        }
        let mut else_expr = self
            .convert(arena, tail)
            .map_err(|error| Self::locate_in_chain(error, &arms[1..]))?;
        for (condition, then_expr) in converted.into_iter().rev() {
            else_expr = arena.push(Node::Conditional(condition, then_expr, else_expr));
        }
        Ok(else_expr)
    }

    /// The location [`Self::convert`] gives an error from inside `arms`, the
    /// nested arms of a chain (outermost first) around the failing operand:
    /// the innermost of them with a span, when the operand had none.
    fn locate_in_chain(
        mut error: crate::CompileError,
        arms: &[&crate::ast::ConditionalExpr],
    ) -> crate::CompileError {
        if let crate::CompileError::CodeGen(error) = &mut error
            && let Some(arm) = arms.iter().rev().find(|arm| !arm.span.is_empty())
        {
            error.span.get_or_insert(arm.span);
        }
        error
    }

    /// Convert a function call
    fn convert_call(&self, arena: &mut ExprArena, call: &CallExpr) -> CompileResult<NodeId> {
        let ir_func = match IrFunction::from_call_name(call.name.as_str()) {
            Some(function) => function,
            None if call.name == "limexp" => {
                // limexp is a special analog operator
                if call.args.is_empty() {
                    return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                        "limexp() needs the exponent as its argument.".into(),
                    ))
                    .into());
                }
                let arg = self.convert(arena, &call.args[0])?;
                return Ok(arena.push(Node::Limexp(arg)));
            }
            // Analog operators, noise sources, filters, and event functions
            // arrive as plain calls; route them to their IR forms.
            _ => return self.convert_analog_call(arena, call),
        };

        let mut args = Vec::with_capacity(call.args.len());
        for argument in &call.args {
            args.push(self.convert(arena, argument)?);
        }

        Ok(arena.push_call(ir_func, &args))
    }

    /// Convert analog operators, filters, noise sources, and event functions
    fn convert_analog_call(&self, arena: &mut ExprArena, call: &CallExpr) -> CompileResult<NodeId> {
        let require_arg = |n: usize| -> CompileResult<&Expression> {
            call.args.get(n).ok_or_else(|| {
                CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                    "{} needs at least {} argument(s).",
                    call.name,
                    n + 1
                )))
                .into()
            })
        };

        match call.name.as_str() {
            "ddt" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(1))?;
                let inner = self.convert(arena, require_arg(0)?)?;
                Ok(arena.push(Node::Ddt(inner)))
            }
            "idt" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(2))?;
                let inner = self.convert(arena, require_arg(0)?)?;
                let ic = match call.args.get(1) {
                    Some(expr) => Some(self.convert(arena, expr)?),
                    None => None,
                };
                Ok(arena.push(Node::Idt(inner, ic)))
            }
            "idtmod" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(4))?;
                // idtmod(expr [, ic [, modulus [, offset]]]) - without a
                // modulus it degenerates to idt
                let inner = self.convert(arena, require_arg(0)?)?;
                let ic = match call.args.get(1) {
                    Some(expr) => Some(self.convert(arena, expr)?),
                    None => None,
                };
                match call.args.get(2) {
                    Some(modulus) => {
                        let modulus = self.convert(arena, modulus)?;
                        let offset = match call.args.get(3) {
                            Some(expr) => Some(self.convert(arena, expr)?),
                            None => None,
                        };
                        let payload = arena.push_optional_pair((ic, offset));
                        Ok(arena.push(Node::IdtMod {
                            expr: inner,
                            modulus,
                            payload,
                        }))
                    }
                    None => Ok(arena.push(Node::Idt(inner, ic))),
                }
            }
            "ddx" => {
                validate_arg_range(&call.name, call.args.len(), 2, Some(2))?;
                let inner = self.convert(arena, require_arg(0)?)?;
                let probe = require_arg(1)?;
                let axis = match probe {
                    Expression::BranchAccess(probe) => self.convert_ddx_probe(probe)?,
                    _ => {
                        return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                            "ddx() differentiates by a branch access such as V(node), V(a, b), \
                             V(<branch>) or I(<branch>) of a branch with its own current; give one \
                             of those as its second argument."
                                .into(),
                        ))
                        .into());
                    }
                };
                let axis = arena.push_ddx_axis(axis);
                Ok(arena.push(Node::Ddx { expr: inner, axis }))
            }
            "absdelay" => {
                validate_arg_range(&call.name, call.args.len(), 2, Some(3))?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let delay_time = self.convert(arena, require_arg(1)?)?;
                let max_delay = match call.args.get(2) {
                    Some(value) => Some(self.convert(arena, value)?),
                    None => None,
                };
                Ok(arena.push_heavy(Heavy::AbsDelay {
                    site: crate::ir::AbsDelaySiteId::from_span(call.span),
                    expr,
                    delay_time,
                    max_delay,
                }))
            }
            "transition" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(5))?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let opt = |arena: &mut ExprArena, n: usize| match call.args.get(n) {
                    Some(e) => self.convert(arena, e).map(Some),
                    None => Ok(None),
                };
                let delay = opt(arena, 1)?;
                let rise_time = opt(arena, 2)?;
                let fall_time = opt(arena, 3)?;
                Ok(arena.push_heavy(Heavy::Transition {
                    site: crate::ir::TransitionSiteId::from_span(call.span),
                    time_tol: transition_tolerance(&call.args)?,
                    expr,
                    delay,
                    rise_time,
                    fall_time,
                }))
            }
            "slew" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(3))?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let opt = |arena: &mut ExprArena, n: usize| match call.args.get(n) {
                    Some(e) => self.convert(arena, e).map(Some),
                    None => Ok(None),
                };
                let max_pos_slew = opt(arena, 1)?;
                let max_neg_slew = opt(arena, 2)?;
                Ok(arena.push_heavy(Heavy::Slew {
                    site: crate::ir::SlewSiteId::from_span(call.span),
                    expr,
                    max_pos_slew,
                    max_neg_slew,
                }))
            }
            "cross" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(5))?;
                validate_event_argument_dependencies("cross", &call.args)?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let direction = self.convert_optional_argument(arena, &call.args, 1)?;
                let time_tol = self.convert_optional_argument(arena, &call.args, 2)?;
                let expr_tol = self.convert_optional_argument(arena, &call.args, 3)?;
                let enable = self.convert_optional_argument(arena, &call.args, 4)?;
                Ok(arena.push_heavy(Heavy::Cross {
                    expr,
                    direction,
                    time_tol,
                    expr_tol,
                    enable,
                }))
            }
            "above" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(4))?;
                validate_event_argument_dependencies("above", &call.args)?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let time_tol = self.convert_optional_argument(arena, &call.args, 1)?;
                let expr_tol = self.convert_optional_argument(arena, &call.args, 2)?;
                let enable = self.convert_optional_argument(arena, &call.args, 3)?;
                Ok(arena.push_heavy(Heavy::Above {
                    expr,
                    time_tol,
                    expr_tol,
                    enable,
                }))
            }
            "timer" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(4))?;
                let start_time = self.convert(arena, require_arg(0)?)?;
                let optional = |arena: &mut ExprArena, index: usize| match call.args.get(index) {
                    Some(expr) => self.convert(arena, expr).map(Some),
                    None => Ok(None),
                };
                let period = optional(arena, 1)?;
                let time_tol = optional(arena, 2)?;
                let enable = optional(arena, 3)?;
                Ok(arena.push_heavy(Heavy::Timer {
                    start_time,
                    period,
                    time_tol,
                    enable,
                }))
            }
            "last_crossing" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(2))?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let direction = match call.args.get(1) {
                    Some(arg) => {
                        Some(self.cross_direction_argument(arena, arg, "last_crossing")?)
                    }
                    None => None,
                };
                Ok(arena.push(Node::LastCrossing { expr, direction }))
            }
            "analysis" => analysis_expression(arena, &call.name, &call.args),
            "white_noise" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(2))?;
                let power = self.convert(arena, require_arg(0)?)?;
                let name = optional_string_arg(&call.name, call.args.get(1), "name")?;
                Ok(arena.push_heavy(Heavy::WhiteNoise {
                    site: crate::ir::NoiseSiteId::from_span(call.span),
                    power,
                    name,
                }))
            }
            "flicker_noise" => {
                validate_arg_range(&call.name, call.args.len(), 2, Some(3))?;
                let power = self.convert(arena, require_arg(0)?)?;
                let exponent = self.convert(arena, require_arg(1)?)?;
                let name = optional_string_arg(&call.name, call.args.get(2), "name")?;
                Ok(arena.push_heavy(Heavy::FlickerNoise {
                    site: crate::ir::NoiseSiteId::from_span(call.span),
                    power,
                    exponent,
                    name,
                }))
            }
            "noise_table" | "noise_table_log" => {
                validate_arg_range(&call.name, call.args.len(), 1, Some(2))?;
                let log_interp = call.name.ends_with("log");
                let name = optional_string_arg(&call.name, call.args.get(1), "name")?;
                let points = self.noise_table_points(arena, require_arg(0)?, log_interp)?;
                Ok(arena.push_heavy(Heavy::NoiseTable {
                    site: crate::ir::NoiseSiteId::from_span(call.span),
                    points,
                    log_interp,
                    name,
                }))
            }
            "laplace_nd" => {
                let abstol = laplace_tolerance(call)?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let numerator = self.const_filter_real_array(
                    arena,
                    require_arg(1)?,
                    "laplace_nd",
                    "numerator",
                    false,
                )?;
                let denominator = self.const_filter_real_array(
                    arena,
                    require_arg(2)?,
                    "laplace_nd",
                    "denominator",
                    false,
                )?;
                validate_laplace_coefficients("laplace_nd", &numerator, &denominator)?;
                Ok(arena.push_heavy(Heavy::LaplaceND {
                    site: crate::ir::LaplaceSiteId::from_span(call.span),
                    abstol,
                    expr,
                    numerator,
                    denominator,
                }))
            }
            "laplace_zp" => {
                let abstol = laplace_tolerance(call)?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let zeros =
                    self.const_complex_pairs(arena, require_arg(1)?, "laplace_zp", "zeros", true)?;
                let poles =
                    self.const_complex_pairs(arena, require_arg(2)?, "laplace_zp", "poles", false)?;
                let numerator = crate::laplace::laplace_roots_to_polynomial(&zeros)
                    .map_err(|error| laplace_error("laplace_zp zeros", error))?;
                let denominator = crate::laplace::laplace_roots_to_polynomial(&poles)
                    .map_err(|error| laplace_error("laplace_zp poles", error))?;
                validate_laplace_coefficients("laplace_zp", &numerator, &denominator)?;
                Ok(arena.push_heavy(Heavy::LaplaceND {
                    site: crate::ir::LaplaceSiteId::from_span(call.span),
                    abstol,
                    expr,
                    numerator,
                    denominator,
                }))
            }
            "laplace_zd" => {
                let abstol = laplace_tolerance(call)?;
                // zeros (pairs) + denominator coefficients: expand the
                // zeros into a numerator polynomial
                let expr = self.convert(arena, require_arg(0)?)?;
                let zeros =
                    self.const_complex_pairs(arena, require_arg(1)?, "laplace_zd", "zeros", true)?;
                let denominator = self.const_filter_real_array(
                    arena,
                    require_arg(2)?,
                    "laplace_zd",
                    "denominator",
                    false,
                )?;
                let numerator =
                    crate::laplace::laplace_roots_to_polynomial(&zeros).map_err(|e| {
                        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                            "The zeros of laplace_zd are not valid: {}",
                            e
                        )))
                    })?;
                validate_laplace_coefficients("laplace_zd", &numerator, &denominator)?;
                Ok(arena.push_heavy(Heavy::LaplaceND {
                    site: crate::ir::LaplaceSiteId::from_span(call.span),
                    abstol,
                    expr,
                    numerator,
                    denominator,
                }))
            }
            "laplace_np" => {
                let abstol = laplace_tolerance(call)?;
                // numerator coefficients + poles (pairs)
                let expr = self.convert(arena, require_arg(0)?)?;
                let numerator = self.const_filter_real_array(
                    arena,
                    require_arg(1)?,
                    "laplace_np",
                    "numerator",
                    false,
                )?;
                let poles =
                    self.const_complex_pairs(arena, require_arg(2)?, "laplace_np", "poles", false)?;
                let denominator =
                    crate::laplace::laplace_roots_to_polynomial(&poles).map_err(|e| {
                        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                            "The poles of laplace_np are not valid: {}",
                            e
                        )))
                    })?;
                validate_laplace_coefficients("laplace_np", &numerator, &denominator)?;
                Ok(arena.push_heavy(Heavy::LaplaceND {
                    site: crate::ir::LaplaceSiteId::from_span(call.span),
                    abstol,
                    expr,
                    numerator,
                    denominator,
                }))
            }
            // Z-domain filters. Constant arguments are retained as programs
            // and frozen per instance at the beginning of each analysis.
            "zi_nd" | "zi_zp" | "zi_zd" | "zi_np" => {
                validate_arg_range(&call.name, call.args.len(), 4, Some(6))?;
                self.validate_raw_zi_operand_budget(&call.name, require_arg(1)?, require_arg(2)?)?;
                let expr = self.convert(arena, require_arg(0)?)?;
                let (numerator, denominator) = match call.name.as_str() {
                    "zi_nd" => (
                        ZiPolynomial::Coefficients(self.zi_real_array(
                            arena,
                            require_arg(1)?,
                            "zi_nd",
                            "numerator",
                            false,
                        )?),
                        ZiPolynomial::Coefficients(self.zi_real_array(
                            arena,
                            require_arg(2)?,
                            "zi_nd",
                            "denominator",
                            false,
                        )?),
                    ),
                    "zi_zp" => (
                        ZiPolynomial::Roots(self.zi_complex_pairs(
                            arena,
                            require_arg(1)?,
                            "zi_zp",
                            "zeros",
                            true,
                        )?),
                        ZiPolynomial::Roots(self.zi_complex_pairs(
                            arena,
                            require_arg(2)?,
                            "zi_zp",
                            "poles",
                            false,
                        )?),
                    ),
                    "zi_zd" => (
                        ZiPolynomial::Roots(self.zi_complex_pairs(
                            arena,
                            require_arg(1)?,
                            "zi_zd",
                            "zeros",
                            true,
                        )?),
                        ZiPolynomial::Coefficients(self.zi_real_array(
                            arena,
                            require_arg(2)?,
                            "zi_zd",
                            "denominator",
                            false,
                        )?),
                    ),
                    _ => (
                        ZiPolynomial::Coefficients(self.zi_real_array(
                            arena,
                            require_arg(1)?,
                            "zi_np",
                            "numerator",
                            false,
                        )?),
                        ZiPolynomial::Roots(self.zi_complex_pairs(
                            arena,
                            require_arg(2)?,
                            "zi_np",
                            "poles",
                            false,
                        )?),
                    ),
                };
                validate_zi_polynomial_budget(&call.name, &numerator, &denominator)?;
                let period =
                    self.zi_definition_arg(arena, require_arg(3)?, &call.name, "sample period")?;
                let transition = match call.args.get(4) {
                    Some(Expression::NullArgument(_)) => {
                        return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                            format!(
                                "The transition-time argument of {} cannot be left empty; give \
                                     a value or leave the argument out.",
                                call.name
                            ),
                        ))
                        .into());
                    }
                    Some(value) => self.convert(arena, value)?,
                    None => arena.push(Node::Const(self.ctx.default_transition())),
                };
                let first_transition = match call.args.get(5) {
                    Some(value) => {
                        self.zi_definition_arg(arena, value, &call.name, "first transition time")?
                    }
                    None => arena.push(Node::Const(0.0)),
                };
                validate_wholly_constant_zi_definition(
                    arena,
                    &call.name,
                    &numerator,
                    &denominator,
                    period,
                    first_transition,
                )?;
                Ok(arena.push_heavy(Heavy::ZiFilter {
                    site: crate::ir::ZiSiteId::from_span(call.span),
                    expr,
                    numerator,
                    denominator,
                    period,
                    transition,
                    first_transition,
                    direct_assignment: self.direct_zi_assignment,
                }))
            }
            _ => Err(
                CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                    "{UNLOWERED_CALL} '{}' in compiled code; this is a fault in RSpice, \
                     please report it with this file",
                    call.name
                )))
                .into(),
            ),
        }
    }

    /// The front end closes file references and parameter arrays at elaboration.
    fn noise_table_points(
        &self,
        arena: &mut ExprArena,
        arg: &Expression,
        log_interp: bool,
    ) -> CompileResult<Vec<(f64, f64)>> {
        let flat = self.const_real_array(arena, arg)?;
        crate::noise_spectrum::validate(&flat, log_interp).map_err(|message| {
            CodeGenError::with_span(CodeGenErrorKind::InvalidExpression(message), arg.span()).into()
        })
    }

    /// Evaluate an array-literal argument to constant reals
    fn const_real_array(
        &self,
        arena: &mut ExprArena,
        expr: &Expression,
    ) -> CompileResult<Vec<f64>> {
        let elements: Vec<&Expression> = match expr {
            Expression::ArrayLiteral(arr) => arr
                .elements
                .iter()
                .map(|element| match element {
                    ArrayLiteralElement::Value(expression) => Ok(expression),
                    ArrayLiteralElement::Replication(replication) => Err(CodeGenError::with_span(
                        CodeGenErrorKind::UnsupportedFeature(
                            "A replication cannot stand in an analog filter's coefficient list; \
                             write the coefficients out."
                                .into(),
                        ),
                        replication.span,
                    )
                    .into()),
                })
                .collect::<CompileResult<Vec<_>>>()?,
            other => vec![other],
        };

        elements
            .into_iter()
            .map(|e| {
                let argument = self.convert(arena, e)?;
                let converted = autodiff_fold(arena, argument);
                match constant(arena, converted) {
                    Some(v) => Ok(v),
                    None => Err(CodeGenError::new(CodeGenErrorKind::UnsupportedFeature(
                        "The coefficients of an analog filter must be fixed when the module compiles; a \
                         coefficient that reads a parameter is not supported yet, so write its value"
                            .into(),
                    ))
                    .into()),
                }
            })
            .collect()
    }

    /// Return the flat expressions in a Verilog-AMS filter vector without
    /// treating a concatenation or scalar expression as an unpacked array.
    fn filter_vector_elements<'expr>(
        &self,
        arena: &mut ExprArena,
        expression: &'expr Expression,
        operator: &str,
        role: &str,
        allow_null: bool,
    ) -> CompileResult<Vec<&'expr Expression>> {
        match expression {
            Expression::NullArgument(_) if allow_null => Ok(Vec::new()),
            Expression::NullArgument(span) => Err(CodeGenError::with_span(
                CodeGenErrorKind::InvalidExpression(format!(
                    "The {role} of {operator} cannot be left empty; give a coefficient list."
                )),
                *span,
            )
            .into()),
            Expression::ArrayLiteral(array) if !array.assignment_pattern => {
                Err(CodeGenError::with_span(
                    CodeGenErrorKind::InvalidExpression(format!(
                        "The {role} of {operator} must be an assignment pattern opened with `'{{` \
                         or the name of an array; a plain `{{...}}` is a concatenation, not an \
                         array value."
                    )),
                    array.span,
                )
                .into())
            }
            Expression::ArrayLiteral(array) => {
                let mut materialized = Vec::new();
                self.append_filter_vector_elements(
                    arena,
                    &array.elements,
                    operator,
                    role,
                    &mut materialized,
                    0,
                )?;
                Ok(materialized)
            }
            Expression::Identifier(identifier) if self.ctx.array(&identifier.name).is_some() => {
                Err(CodeGenError::with_span(
                    CodeGenErrorKind::UnsupportedFeature(format!(
                        "The {role} of {operator} names array '{}', which is valid Verilog-AMS, \
                         but RSpice cannot yet run a filter whose coefficients come from an array \
                         variable; write the coefficients as `'{{...}}`.",
                        identifier.name
                    )),
                    identifier.span,
                )
                .into())
            }
            other => Err(CodeGenError::with_span(
                CodeGenErrorKind::InvalidExpression(format!(
                    "The {role} of {operator} must be an assignment pattern opened with `'{{` or \
                     the name of an array, not a single value."
                )),
                other.span(),
            )
            .into()),
        }
    }

    fn append_filter_vector_elements<'expr>(
        &self,
        arena: &mut ExprArena,
        elements: &'expr [ArrayLiteralElement],
        operator: &str,
        role: &str,
        output: &mut Vec<&'expr Expression>,
        depth: usize,
    ) -> CompileResult<()> {
        const MAX_DEPTH: usize = 128;
        const MAX_ELEMENTS: usize =
            crate::zfilter::MAX_ZI_RUNTIME_OPERANDS - crate::zfilter::ZI_FIXED_RUNTIME_OPERANDS;

        if depth >= MAX_DEPTH {
            let Some(first) = elements.first() else {
                return Ok(());
            };
            return Err(CodeGenError::with_span(
                CodeGenErrorKind::UnsupportedFeature(format!(
                    "The {role} of {operator} nests replications more than {MAX_DEPTH} deep; write \
                     the coefficients out."
                )),
                first.span(),
            )
            .into());
        }

        for element in elements {
            match element {
                ArrayLiteralElement::Value(expression) => {
                    if output.len() == MAX_ELEMENTS {
                        return Err(CodeGenError::with_span(
                            CodeGenErrorKind::InvalidExpression(format!(
                                "The {role} of {operator} has more than {MAX_ELEMENTS} \
                                 coefficients; use a lower-order filter."
                            )),
                            expression.span(),
                        )
                        .into());
                    }
                    output.push(expression);
                }
                ArrayLiteralElement::Replication(replication) => {
                    if replication.elements.is_empty() {
                        return Err(CodeGenError::with_span(
                            CodeGenErrorKind::InvalidExpression(format!(
                                "A replication in the {role} of {operator} must hold at least one \
                                 element."
                            )),
                            replication.span,
                        )
                        .into());
                    }
                    let count =
                        self.filter_replication_count(arena, replication, operator, role)?;
                    let mut body = Vec::new();
                    self.append_filter_vector_elements(
                        arena,
                        &replication.elements,
                        operator,
                        role,
                        &mut body,
                        depth + 1,
                    )?;
                    let additional = count.checked_mul(body.len()).ok_or_else(|| {
                        CodeGenError::with_span(
                            CodeGenErrorKind::InvalidExpression(format!(
                                "The replication in the {role} of {operator} gives more elements \
                                 than this computer can count; use a smaller count."
                            )),
                            replication.span,
                        )
                    })?;
                    let projected = output.len().checked_add(additional).ok_or_else(|| {
                        CodeGenError::with_span(
                            CodeGenErrorKind::InvalidExpression(format!(
                                "The {role} of {operator} has more elements than this computer can \
                                 count; use fewer."
                            )),
                            replication.span,
                        )
                    })?;
                    if projected > MAX_ELEMENTS {
                        return Err(CodeGenError::with_span(
                            CodeGenErrorKind::InvalidExpression(format!(
                                "The replication in the {role} of {operator} gives {projected} \
                                 coefficients, more than the {MAX_ELEMENTS} allowed; use a smaller \
                                 count."
                            )),
                            replication.span,
                        )
                        .into());
                    }
                    output.try_reserve(additional).map_err(|_| {
                        CodeGenError::with_span(
                            CodeGenErrorKind::UnsupportedFeature(format!(
                                "The replication in the {role} of {operator} needs storage for \
                                 {additional} elements, which could not be found; use a smaller \
                                 count."
                            )),
                            replication.span,
                        )
                    })?;
                    for _ in 0..count {
                        output.extend(body.iter().copied());
                    }
                }
            }
        }
        Ok(())
    }

    fn filter_replication_count(
        &self,
        arena: &mut ExprArena,
        replication: &crate::ast::ReplicationExpr,
        operator: &str,
        role: &str,
    ) -> CompileResult<usize> {
        let converted = self.convert(arena, &replication.count)?;
        let folded = autodiff_fold(arena, converted);
        let value = match constant(arena, folded) {
            Some(value) => value,
            None => {
                return Err(CodeGenError::with_span(
                    CodeGenErrorKind::InvalidExpression(format!(
                        "The replication count in the {role} of {operator} must be an integer \
                         constant that is the same for every instance."
                    )),
                    replication.count.span(),
                )
                .into());
            }
        };
        if !value.is_finite() || value.fract() != 0.0 {
            return Err(CodeGenError::with_span(
                CodeGenErrorKind::InvalidExpression(format!(
                    "The replication count in the {role} of {operator} must be a whole number, but \
                     it is {value}."
                )),
                replication.count.span(),
            )
            .into());
        }
        if value < 0.0 {
            return Err(CodeGenError::with_span(
                CodeGenErrorKind::InvalidExpression(format!(
                    "The replication count in the {role} of {operator} cannot be negative, but it \
                     is {value}."
                )),
                replication.count.span(),
            )
            .into());
        }
        if value > usize::MAX as f64 {
            return Err(CodeGenError::with_span(
                CodeGenErrorKind::InvalidExpression(format!(
                    "The replication count {value} in the {role} of {operator} is too large for \
                     this computer."
                )),
                replication.count.span(),
            )
            .into());
        }
        Ok(value as usize)
    }

    fn const_filter_real_array(
        &self,
        arena: &mut ExprArena,
        expression: &Expression,
        operator: &str,
        role: &str,
        allow_null: bool,
    ) -> CompileResult<Vec<f64>> {
        let elements =
            self.filter_vector_elements(arena, expression, operator, role, allow_null)?;
        let mut values = Vec::with_capacity(elements.len());
        for element in elements {
            let converted = self.convert(arena, element)?;
            let folded = autodiff_fold(arena, converted);
            match constant(arena, folded) {
                Some(value) => values.push(value),
                None => {
                    return Err(CodeGenError::with_span(
                        CodeGenErrorKind::UnsupportedFeature(format!(
                            "The {role} of {operator} must be fixed for each instance: literals, \
                             parameters, localparams, parameter arrays, or a variable assigned \
                             only from those before the filter, not other variables or probes."
                        )),
                        element.span(),
                    )
                    .into());
                }
            }
        }
        Ok(values)
    }

    fn zi_definition_arg(
        &self,
        arena: &mut ExprArena,
        expression: &Expression,
        operator: &str,
        role: &str,
    ) -> CompileResult<NodeId> {
        if matches!(expression, Expression::NullArgument(_)) {
            return Err(
                CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                    "The {role} argument of {operator} cannot be left empty."
                )))
                .into(),
            );
        }
        // VAMS-2023 §4.5.14 freezes a dynamic expression passed to a
        // constant argument at analysis start. Preserve the complete safe
        // runtime program here; lifecycle initialization evaluates it once.
        let converted = self.convert(arena, expression)?;
        Ok(autodiff_fold(arena, converted))
    }

    fn validate_raw_zi_operand_budget(
        &self,
        operator: &str,
        numerator: &Expression,
        denominator: &Expression,
    ) -> CompileResult<()> {
        let scalar_count = |expression: &Expression| match expression {
            Expression::NullArgument(_) => 0,
            Expression::ArrayLiteral(array) => array.elements.len(),
            _ => 1,
        };
        crate::zfilter::validate_zi_runtime_operand_budget(
            operator,
            scalar_count(numerator),
            scalar_count(denominator),
        )
        .map(|_| ())
        .map_err(|error| {
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(error.to_string())).into()
        })
    }

    fn zi_real_array(
        &self,
        arena: &mut ExprArena,
        expression: &Expression,
        operator: &str,
        role: &str,
        allow_null: bool,
    ) -> CompileResult<Vec<NodeId>> {
        let elements =
            self.filter_vector_elements(arena, expression, operator, role, allow_null)?;
        let mut values = Vec::with_capacity(elements.len());
        for element in elements {
            values.push(self.zi_definition_arg(arena, element, operator, role)?);
        }
        Ok(values)
    }

    fn zi_complex_pairs(
        &self,
        arena: &mut ExprArena,
        expression: &Expression,
        operator: &str,
        role: &str,
        allow_null: bool,
    ) -> CompileResult<Vec<(NodeId, NodeId)>> {
        let values = self.zi_real_array(arena, expression, operator, role, allow_null)?;
        if !values.len().is_multiple_of(2) {
            return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                "The pole and zero lists of a zi_ filter must hold (real, imaginary) pairs, so \
                 each needs an even number of entries."
                    .into(),
            ))
            .into());
        }
        Ok(values
            .chunks_exact(2)
            .map(|pair| (pair[0], pair[1]))
            .collect())
    }

    /// Evaluate an array-literal argument to constant (re, im) pairs
    fn const_complex_pairs(
        &self,
        arena: &mut ExprArena,
        expression: &Expression,
        operator: &str,
        role: &str,
        allow_null: bool,
    ) -> CompileResult<Vec<(f64, f64)>> {
        let values = self.const_filter_real_array(arena, expression, operator, role, allow_null)?;
        if !values.len().is_multiple_of(2) {
            return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                "A pole or zero list must hold (real, imaginary) pairs, so it needs an even number \
                 of entries.".into(),
            ))
            .into());
        }
        Ok(values.chunks_exact(2).map(|p| (p[0], p[1])).collect())
    }

    /// Convert a branch access expression
    fn convert_branch_access(
        &self,
        arena: &mut ExprArena,
        access: &BranchAccess,
    ) -> CompileResult<NodeId> {
        let kind = Self::resolved_access_kind(access)?;
        match access {
            BranchAccess::Nodes { pos, neg, .. } => {
                // A single-name access may refer to a declared named branch
                if neg.is_none()
                    && let Some((pos_idx, neg_idx)) = self.ctx.branch_nodes(pos)
                {
                    return self.access_to_ir(arena, kind, Some(pos), pos_idx, neg_idx);
                }

                let pos_idx = self.ctx.node_index(pos).ok_or_else(|| {
                    CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                        "'{}' is not a node of this module.",
                        pos
                    )))
                })?;

                let neg_idx = neg
                    .as_ref()
                    .map(|n| {
                        self.ctx.node_index(n).ok_or_else(|| {
                            CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                                "'{}' is not a node of this module.",
                                n
                            )))
                        })
                    })
                    .transpose()?
                    .unwrap_or(self.ctx.ground());

                self.access_to_ir(arena, kind, None, pos_idx, neg_idx)
            }
            BranchAccess::Branch { name, .. } => {
                let (pos_idx, neg_idx) = if let Some(nodes) = self.ctx.branch_nodes(name) {
                    nodes
                } else {
                    let pos_idx = self.ctx.node_index(name).ok_or_else(|| {
                        CodeGenError::new(CodeGenErrorKind::InvalidExpression(format!(
                            "'{}' is not a branch or a node of this module.",
                            name
                        )))
                    })?;
                    (pos_idx, self.ctx.ground())
                };
                self.access_to_ir(
                    arena,
                    kind,
                    self.ctx.branch_nodes(name).is_some().then_some(name),
                    pos_idx,
                    neg_idx,
                )
            }
        }
    }

    /// Map an access function and node pair to the IR quantity.
    ///
    /// Potential accesses (V, Temp, Pos, ...) read the node-pair potential;
    /// flow accesses (I, Pwr, ...) read the branch flow.
    fn access_to_ir(
        &self,
        arena: &mut ExprArena,
        kind: AccessKind,
        name: Option<&SmolStr>,
        pos: usize,
        neg: usize,
    ) -> CompileResult<NodeId> {
        match kind {
            AccessKind::Flow => {
                if let Some((ordinal, reversed)) = self.ctx.branch_current_axis(name, pos, neg) {
                    let current = arena.push(Node::BranchCurrent(pack_index(ordinal)));
                    Ok(if reversed {
                        arena.push(Node::Unary(IrUnaryOp::Neg, current))
                    } else {
                        current
                    })
                } else {
                    Ok(arena.push(Node::Current(pack_index(pos), pack_index(neg))))
                }
            }
            AccessKind::Potential => {
                Ok(arena.push(Node::Voltage(pack_index(pos), pack_index(neg))))
            }
        }
    }

    fn resolved_access_kind(access: &BranchAccess) -> CompileResult<AccessKind> {
        access.kind().ok_or_else(|| {
            CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                "A branch access could not be resolved to a branch; this is a fault in RSpice, \
                 please report it with this file."
                    .into(),
            ))
            .into()
        })
    }

    /// Convert an analog operator
    fn convert_analog_operator(
        &self,
        arena: &mut ExprArena,
        op: &AnalogOperator,
    ) -> CompileResult<NodeId> {
        match op {
            AnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                selector,
                ..
            } => {
                // The limiter body is the operator's value, so the bytecode
                // carries it: every lowering applies the same limiting
                // function during Newton, and none of them drops it.
                let proposed = self.convert(arena, proposed)?;
                let proposed = if let Some(polarity) = type_metadata {
                    let polarity = self.convert(arena, polarity)?;
                    arena.push(Node::Binary(BinaryOp::Mul, polarity, proposed))
                } else {
                    proposed
                };
                // The body's implicit arguments resolve against this call, so
                // the enclosing operator has to be on the stack while it is
                // converted.
                let initial = if selector.as_str() == crate::semantic::LIMEXP_LIMITER {
                    arena.push(Node::Const(0.0))
                } else {
                    proposed
                };
                self.limiters.borrow_mut().push((proposed, initial));
                let candidate = self.convert(arena, candidate);
                self.limiters.borrow_mut().pop();
                let candidate = candidate?;
                Ok(arena.push(Node::NamedLimit {
                    proposed,
                    candidate,
                }))
            }
            AnalogOperator::LimiterArgument { argument, .. } => {
                let Some((proposed, initial)) = self.limiters.borrow().last().copied() else {
                    return Err(CodeGenError::new(CodeGenErrorKind::InvalidExpression(
                        "An implicit argument of $limit was read outside its limiting function; \
                         this is a fault in RSpice, please report it with this file."
                            .into(),
                    ))
                    .into());
                };
                Ok(match argument {
                    LimiterArgument::Proposed => proposed,
                    LimiterArgument::Previous => arena.push(Node::LimiterPrevious(initial)),
                })
            }
        }
    }

    /// Convert a noise source
    fn convert_noise_source(
        &self,
        arena: &mut ExprArena,
        noise: &crate::ast::NoiseSource,
    ) -> CompileResult<NodeId> {
        use crate::ast::NoiseSource;
        let process_id = match noise {
            NoiseSource::White { process_id, .. }
            | NoiseSource::Flicker { process_id, .. }
            | NoiseSource::Table { process_id, .. } => process_id.ok_or_else(|| {
                CodeGenError::new(CodeGenErrorKind::Internal(
                    "analyzed noise source is missing its semantic process identity".into(),
                ))
            })?,
        };
        match noise {
            NoiseSource::White {
                process_id: _,
                power,
                name,
                span,
            } => {
                let power = self.convert(arena, power)?;
                Ok(arena.push_heavy(Heavy::WhiteNoise {
                    site: crate::ir::NoiseSiteId {
                        ordinal: process_id,
                        ..crate::ir::NoiseSiteId::from_span(*span)
                    },
                    power,
                    name: name.as_ref().map(ToString::to_string),
                }))
            }
            NoiseSource::Flicker {
                process_id: _,
                power,
                exponent,
                name,
                span,
            } => {
                let power = self.convert(arena, power)?;
                let exponent = self.convert(arena, exponent)?;
                Ok(arena.push_heavy(Heavy::FlickerNoise {
                    site: crate::ir::NoiseSiteId {
                        ordinal: process_id,
                        ..crate::ir::NoiseSiteId::from_span(*span)
                    },
                    power,
                    exponent,
                    name: name.as_ref().map(ToString::to_string),
                }))
            }
            NoiseSource::Table {
                process_id: _,
                data,
                log_interp,
                name,
                span,
            } => {
                let mut flat = Vec::with_capacity(data.len());
                for value in data {
                    let converted = self.convert(arena, value)?;
                    let folded = autodiff_fold(arena, converted);
                    match constant(arena, folded) {
                        Some(value) => flat.push(value),
                        None => {
                            return Err(CodeGenError::with_span(
                                CodeGenErrorKind::UnsupportedFeature(
                                    "Every noise_table entry must be a constant fixed when the \
                                     module compiles."
                                        .into(),
                                ),
                                *span,
                            )
                            .into());
                        }
                    }
                }
                let points =
                    crate::noise_spectrum::validate(&flat, *log_interp).map_err(|message| {
                        CodeGenError::with_span(CodeGenErrorKind::InvalidExpression(message), *span)
                    })?;
                Ok(arena.push_heavy(Heavy::NoiseTable {
                    site: crate::ir::NoiseSiteId {
                        ordinal: process_id,
                        ..crate::ir::NoiseSiteId::from_span(*span)
                    },
                    points,
                    log_interp: *log_interp,
                    name: name.as_ref().map(ToString::to_string),
                }))
            }
        }
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        ArrayLiteralExpr, BinaryExpr, CallExpr, ConditionalExpr, NumberLit, ReplicationExpr,
        SystemFunction,
    };
    use crate::source::Span;

    fn number(value: f64) -> Expression {
        Expression::Number(NumberLit {
            value,
            raw: value.to_string().into(),
            span: Span::dummy(),
        })
    }

    /// Semantic analysis refuses a call whose name is not in
    /// `LOWERED_CALL_NAMES` / `LOWERED_SYSTEM_FUNCTION_NAMES`, so every listed
    /// name must reach a lowering of its own, whatever its arity, and a name
    /// outside the lists must not.
    #[test]
    fn every_lowered_call_name_reaches_its_lowering() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let fell_through = |expression: &Expression| {
            let arena = &mut ExprArena::new();
            converter
                .convert(arena, expression)
                .err()
                .map(|error| error.to_string())
                .is_some_and(|message| {
                    message.contains(UNLOWERED_CALL)
                        || message.contains("Unknown system function")
                        || message.contains("cannot be used in analog code")
                })
        };
        let call = |name: &str, arity: usize| {
            Expression::Call(CallExpr {
                resolved_builtin: false,
                name: name.into(),
                args: (0..arity).map(|index| number(index as f64 + 1.0)).collect(),
                span: Span::dummy(),
            })
        };
        let system = |name: &str, arity: usize| {
            Expression::SystemFunction(SystemFunction {
                name: name.into(),
                args: (0..arity).map(|index| number(index as f64 + 1.0)).collect(),
                span: Span::dummy(),
            })
        };
        for arity in 0..=6 {
            for name in LOWERED_CALL_NAMES {
                assert!(!fell_through(&call(name, arity)), "{name}/{arity}");
            }
            for name in LOWERED_SYSTEM_FUNCTION_NAMES {
                assert!(!fell_through(&system(name, arity)), "{name}/{arity}");
            }
        }
        assert!(fell_through(&call("myfunc", 1)));
        assert!(fell_through(&system("$foobar", 1)));
    }

    #[test]
    fn every_builtin_constant_name_converts() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        for name in BUILTIN_CONSTANT_NAMES {
            let arena = &mut ExprArena::new();
            let identifier = Expression::Identifier(crate::ast::Identifier {
                name: (*name).into(),
                span: Span::dummy(),
            });
            converter
                .convert(arena, &identifier)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
        }
    }

    fn empty_context() -> ConversionContext {
        ConversionContext {
            node_map: HashMap::new(),
            branch_map: HashMap::new(),
            branch_current_map: HashMap::new(),
            param_map: HashMap::new(),
            var_map: HashMap::new(),
            arrays: HashMap::new(),
            table_resources: None,
            num_terminals: 0,
            num_internal: 0,
            default_transition: 1.0e-9,
        }
    }

    fn vector(values: &[f64], assignment_pattern: bool) -> Expression {
        Expression::ArrayLiteral(ArrayLiteralExpr {
            elements: values
                .iter()
                .copied()
                .map(number)
                .map(ArrayLiteralElement::Value)
                .collect(),
            keys: None,
            assignment_pattern,
            span: Span::dummy(),
        })
    }

    fn replicated_vector(count: i64, elements: Vec<ArrayLiteralElement>) -> Expression {
        Expression::ArrayLiteral(ArrayLiteralExpr {
            elements: vec![ArrayLiteralElement::Replication(ReplicationExpr {
                count: Box::new(number(count as f64)),
                elements,
                span: Span::dummy(),
            })],
            keys: None,
            assignment_pattern: true,
            span: Span::dummy(),
        })
    }

    fn inline_noise_table(name: &str, values: &[f64]) -> Expression {
        let args = vec![vector(values, true)];
        if name.starts_with('$') {
            Expression::SystemFunction(SystemFunction {
                name: name.into(),
                args,
                span: Span::dummy(),
            })
        } else {
            Expression::Call(CallExpr {
                resolved_builtin: false,
                name: name.into(),
                args,
                span: Span::dummy(),
            })
        }
    }

    /// The axis a `ddx` node names, for a fixture that asserts on one.
    fn ddx_axis_of(arena: &ExprArena, id: NodeId) -> DdxAxis {
        match *arena.node(id) {
            Node::Ddx { axis, .. } => arena.ddx_axis(axis),
            other => panic!("expected a ddx node, found {other:?}"),
        }
    }

    /// The heavy payload a node carries, for a fixture that asserts on one.
    fn heavy_of(arena: &ExprArena, id: NodeId) -> Heavy {
        match *arena.node(id) {
            Node::Heavy(_, heavy) => arena.heavy(heavy).clone(),
            other => panic!("expected a heavy operator, found {other:?}"),
        }
    }

    fn converted_noise_table(
        converter: &ExprConverter<'_>,
        name: &str,
        values: &[f64],
    ) -> CompileResult<(Vec<(f64, f64)>, bool)> {
        let arena = &mut ExprArena::new();
        let converted = converter.convert(arena, &inline_noise_table(name, values))?;
        let Heavy::NoiseTable {
            points, log_interp, ..
        } = heavy_of(arena, converted)
        else {
            panic!("{name} did not lower to a noise table");
        };
        Ok((points, log_interp))
    }

    #[test]
    fn inline_noise_tables_accept_finite_boundaries_and_sort_by_frequency() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);

        for name in ["noise_table", "$noise_table"] {
            let (points, log_interp) =
                converted_noise_table(&converter, name, &[f64::MAX, 0.0, 0.0, f64::MAX, 10.0, 1.0])
                    .unwrap_or_else(|error| panic!("{name} rejected valid linear points: {error}"));
            assert!(!log_interp);
            assert_eq!(points, vec![(0.0, f64::MAX), (10.0, 1.0), (f64::MAX, 0.0)]);
        }

        for name in ["noise_table_log", "$noise_table_log"] {
            let (points, log_interp) = converted_noise_table(
                &converter,
                name,
                &[
                    f64::MAX,
                    f64::MIN_POSITIVE,
                    f64::MIN_POSITIVE,
                    f64::MAX,
                    10.0,
                    1.0,
                ],
            )
            .unwrap_or_else(|error| panic!("{name} rejected valid log points: {error}"));
            assert!(log_interp);
            assert_eq!(
                points,
                vec![
                    (f64::MIN_POSITIVE, f64::MAX),
                    (10.0, 1.0),
                    (f64::MAX, f64::MIN_POSITIVE),
                ]
            );
        }
    }

    #[test]
    fn inline_noise_tables_reject_nonfinite_frequency_or_power() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let invalid = [
            [f64::NAN, 1.0],
            [1.0, f64::NAN],
            [f64::INFINITY, 1.0],
            [1.0, f64::NEG_INFINITY],
        ];

        for name in [
            "noise_table",
            "$noise_table",
            "noise_table_log",
            "$noise_table_log",
        ] {
            for values in invalid {
                let error = converter
                    .convert(arena, &inline_noise_table(name, &values))
                    .expect_err("nonfinite noise-table point must fail")
                    .to_string();
                assert!(
                    error.contains("frequencies and powers must be finite"),
                    "unexpected {name} diagnostic: {error}"
                );
            }
        }
    }

    #[test]
    fn inline_noise_tables_enforce_linear_and_log_domains() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();

        for name in ["noise_table", "$noise_table"] {
            for values in [[-1.0, 1.0], [1.0, -1.0]] {
                let error = converter
                    .convert(arena, &inline_noise_table(name, &values))
                    .expect_err("negative linear noise-table point must fail")
                    .to_string();
                assert!(
                    error.contains("requires non-negative frequencies and powers"),
                    "unexpected {name} diagnostic: {error}"
                );
            }
        }

        for name in ["noise_table_log", "$noise_table_log"] {
            for values in [[0.0, 1.0], [1.0, 0.0], [-1.0, 1.0], [1.0, -1.0]] {
                let error = converter
                    .convert(arena, &inline_noise_table(name, &values))
                    .expect_err("nonpositive log noise-table point must fail")
                    .to_string();
                assert!(
                    error.contains("requires strictly positive frequencies and powers"),
                    "unexpected {name} diagnostic: {error}"
                );
            }
        }
    }

    #[test]
    fn inline_noise_tables_reject_duplicate_frequencies_after_sorting() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();

        for name in [
            "noise_table",
            "$noise_table",
            "noise_table_log",
            "$noise_table_log",
        ] {
            let error = converter
                .convert(
                    arena,
                    &inline_noise_table(name, &[10.0, 1.0, 1.0, 2.0, 10.0, 3.0]),
                )
                .expect_err("duplicate noise-table frequencies must fail")
                .to_string();
            assert!(
                error.contains("frequency points must be unique; duplicate frequency 10"),
                "unexpected {name} diagnostic: {error}"
            );
        }

        for name in ["noise_table", "$noise_table"] {
            let error = converter
                .convert(arena, &inline_noise_table(name, &[-0.0, 1.0, 0.0, 2.0]))
                .expect_err("signed zero frequencies are the same linear knot")
                .to_string();
            assert!(
                error.contains("frequency points must be unique"),
                "unexpected {name} signed-zero diagnostic: {error}"
            );
        }
    }

    #[test]
    fn transition_call_retains_a_site_correlated_derivative_carrier() {
        let mut context = empty_context();
        context.node_map.insert("p".into(), 0);
        context.node_map.insert("n".into(), 1);
        context.num_terminals = 2;
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let expression = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "transition".into(),
            args: vec![
                Expression::BranchAccess(BranchAccess::Nodes {
                    pos_indices: Vec::new(),
                    neg_indices: Vec::new(),
                    access: "V".into(),
                    kind: Some(AccessKind::Potential),
                    pos: "p".into(),
                    neg: Some("n".into()),
                    span: Span::dummy(),
                }),
                number(1.0e-9),
                number(2.0e-9),
                number(3.0e-9),
            ],
            span: Span::dummy(),
        });
        let primal = converter
            .convert(arena, &expression)
            .expect("a transition call must convert to its dynamic operator");
        let mut next = 0;
        let primal = crate::ir::autodiff::assign_transition_site_ordinals(arena, primal, &mut next);
        let derivative = crate::ir::autodiff::differentiate(
            arena,
            primal,
            &crate::ir::DerivativeWrt::Voltage(0),
        );

        let Heavy::Transition {
            site: primal_site, ..
        } = heavy_of(arena, primal)
        else {
            panic!("a transition call must remain a primal transition carrier");
        };
        let Heavy::TransitionDerivative {
            site,
            input_derivative,
            delay,
            rise_time,
            fall_time,
            ..
        } = heavy_of(arena, derivative)
        else {
            panic!("transition derivative must remain a runtime carrier");
        };
        assert_eq!(site, primal_site);
        assert_eq!(site.ordinal, 0);
        assert!(matches!(*arena.node(input_derivative), Node::Const(1.0)));
        assert!(delay.is_some() && rise_time.is_some() && fall_time.is_some());
    }

    #[test]
    fn source_filter_calls_do_not_scalarize_concatenations_or_scalars() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let call = |numerator: Expression| {
            Expression::Call(CallExpr {
                resolved_builtin: false,
                name: "laplace_nd".into(),
                args: vec![number(1.0), numerator, vector(&[1.0, 1.0], true)],
                span: Span::dummy(),
            })
        };

        let error = converter
            .convert(arena, &call(vector(&[1.0], false)))
            .expect_err("concatenation is not a coefficient vector")
            .to_string();
        assert!(
            error.contains("a plain `{...}` is a concatenation"),
            "got: {error}"
        );
        assert!(error.contains("assignment pattern"), "got: {error}");

        let error = converter
            .convert(arena, &call(number(1.0)))
            .expect_err("scalar is not a coefficient vector")
            .to_string();
        assert!(error.contains("not a single value"), "got: {error}");

        let id = converter
            .convert(arena, &call(vector(&[1.0], true)))
            .expect("assignment pattern is a coefficient vector");
        assert!(matches!(heavy_of(arena, id), Heavy::LaplaceND { .. }));
    }

    #[test]
    fn source_filter_codegen_materializes_bounded_nested_replication() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let inner = ArrayLiteralElement::Replication(ReplicationExpr {
            count: Box::new(number(2.0)),
            elements: vec![ArrayLiteralElement::Value(number(1.0))],
            span: Span::dummy(),
        });
        let expression = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "laplace_nd".into(),
            args: vec![
                number(1.0),
                replicated_vector(2, vec![inner]),
                vector(&[1.0, 1.0, 1.0, 1.0], true),
            ],
            span: Span::dummy(),
        });
        let id = converter
            .convert(arena, &expression)
            .expect("nested replication lowers defensively at codegen");
        let Heavy::LaplaceND { numerator, .. } = heavy_of(arena, id) else {
            panic!("expected a Laplace operator");
        };
        assert_eq!(numerator, vec![1.0; 4]);

        let oversized = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "laplace_nd".into(),
            args: vec![
                number(1.0),
                replicated_vector(1021, vec![ArrayLiteralElement::Value(number(1.0))]),
                vector(&[1.0], true),
            ],
            span: Span::dummy(),
        });
        let error = converter
            .convert(arena, &oversized)
            .expect_err("oversized replication fails before allocation")
            .to_string();
        assert!(error.contains("more than the 1020 allowed"), "{error}");
    }

    #[test]
    fn idtmod_retains_all_four_wrapping_operands() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let expression = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "idtmod".into(),
            args: vec![number(1.25), number(2.5), number(3.75), number(-4.0)],
            span: Span::dummy(),
        });

        let id = converter
            .convert(arena, &expression)
            .expect("idtmod with a modulus must retain modulo integration");
        let Node::IdtMod {
            expr,
            modulus,
            payload,
        } = *arena.node(id)
        else {
            panic!("idtmod was not lowered to a wrapping integral");
        };
        let (Some(ic), Some(offset)) = arena.optional_pair(payload) else {
            panic!("idtmod must retain its initial condition and offset");
        };
        let value = |id| match *arena.node(id) {
            Node::Const(value) => value,
            other => panic!("expected a constant, found {other:?}"),
        };
        assert_eq!(value(expr), 1.25);
        assert_eq!(value(ic), 2.5);
        assert_eq!(value(modulus), 3.75);
        assert_eq!(value(offset), -4.0);
    }

    #[test]
    fn ddx_retains_a_symbolic_derivative_instead_of_its_operand() {
        let mut context = empty_context();
        context.node_map.insert("p".into(), 0);
        context.node_map.insert("n".into(), 1);
        context.num_terminals = 2;
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let voltage = || {
            Expression::BranchAccess(BranchAccess::Nodes {
                pos_indices: Vec::new(),
                neg_indices: Vec::new(),
                access: "V".into(),
                kind: Some(AccessKind::Potential),
                pos: "p".into(),
                neg: Some("n".into()),
                span: Span::dummy(),
            })
        };
        let expression = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "ddx".into(),
            args: vec![
                Expression::Binary(BinaryExpr {
                    op: BinaryOp::Mul,
                    left: Box::new(voltage()),
                    right: Box::new(voltage()),
                    span: Span::dummy(),
                }),
                voltage(),
            ],
            span: Span::dummy(),
        });

        let converted = converter
            .convert(arena, &expression)
            .expect("ddx potential probe must lower symbolically");
        assert!(matches!(
            ddx_axis_of(arena, converted),
            DdxAxis::Potential {
                pos: Some(0),
                neg: Some(1),
            }
        ));
    }

    #[test]
    fn ddx_fails_closed_for_an_unrepresentable_flow_axis() {
        let mut context = empty_context();
        context.node_map.insert("p".into(), 0);
        context.node_map.insert("n".into(), 1);
        context.num_terminals = 2;
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let expression = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "ddx".into(),
            args: vec![
                number(1.0),
                Expression::BranchAccess(BranchAccess::Nodes {
                    pos_indices: Vec::new(),
                    neg_indices: Vec::new(),
                    access: "I".into(),
                    kind: Some(AccessKind::Flow),
                    pos: "p".into(),
                    neg: Some("n".into()),
                    span: Span::dummy(),
                }),
            ],
            span: Span::dummy(),
        });

        let error = converter
            .convert(arena, &expression)
            .expect_err("dependent flow must not become a ddx axis")
            .to_string();
        assert!(
            error.contains("can differentiate by a flow only where"),
            "{error}"
        );
        assert!(!error.contains("Unknown node"), "{error}");
    }

    #[test]
    fn ddx_retains_a_valid_branch_current_axis() {
        let mut context = empty_context();
        context.node_map.insert("p".into(), 0);
        context.node_map.insert("n".into(), 1);
        context
            .branch_current_map
            .insert(BranchIdentity::Nodes(0, 1), (0, 0));
        context.num_terminals = 2;
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let current = || {
            Expression::BranchAccess(BranchAccess::Nodes {
                pos_indices: Vec::new(),
                neg_indices: Vec::new(),
                access: "I".into(),
                kind: Some(AccessKind::Flow),
                pos: "p".into(),
                neg: Some("n".into()),
                span: Span::dummy(),
            })
        };
        let expression = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "ddx".into(),
            args: vec![current(), current()],
            span: Span::dummy(),
        });

        let id = converter
            .convert(arena, &expression)
            .expect("solver branch flow is a valid ddx axis");
        assert!(matches!(
            ddx_axis_of(arena, id),
            DdxAxis::BranchCurrent {
                ordinal: 0,
                reversed: false,
            }
        ));
    }

    #[test]
    fn ddx_preserves_resolved_magnetic_access_roles() {
        let mut context = empty_context();
        context.node_map.insert("p".into(), 0);
        context.node_map.insert("n".into(), 1);
        context
            .branch_current_map
            .insert(BranchIdentity::Nodes(0, 1), (0, 0));
        context.num_terminals = 2;
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let ddx = |access: &str| {
            Expression::Call(CallExpr {
                resolved_builtin: false,
                name: "ddx".into(),
                args: vec![
                    number(1.0),
                    Expression::BranchAccess(BranchAccess::Nodes {
                        pos_indices: Vec::new(),
                        neg_indices: Vec::new(),
                        access: access.into(),
                        kind: Some(if access == "Phi" {
                            AccessKind::Flow
                        } else {
                            AccessKind::Potential
                        }),
                        pos: "p".into(),
                        neg: Some("n".into()),
                        span: Span::dummy(),
                    }),
                ],
                span: Span::dummy(),
            })
        };

        let mmf = converter
            .convert(arena, &ddx("MMF"))
            .expect("MMF is a potential");
        assert!(matches!(ddx_axis_of(arena, mmf), DdxAxis::Potential { .. }));
        let phi = converter
            .convert(arena, &ddx("Phi"))
            .expect("Phi is a solver-owned magnetic flow");
        assert!(matches!(
            ddx_axis_of(arena, phi),
            DdxAxis::BranchCurrent { .. }
        ));
    }

    #[test]
    fn laplace_refuses_improper_and_nonconjugate_definitions() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let improper = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "laplace_nd".into(),
            args: vec![number(1.0), vector(&[1.0, 2.0], true), vector(&[0.5], true)],
            span: Span::dummy(),
        });
        let error = converter
            .convert(arena, &improper)
            .expect_err("laplace_nd must enforce proper transfer shape");
        assert!(error.to_string().contains("improper transfer function"));

        let nonconjugate = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "laplace_zp".into(),
            args: vec![
                number(1.0),
                vector(&[1.0, 2.0, 3.0, -2.0], true),
                vector(&[-1.0, 0.0, -2.0, 0.0], true),
            ],
            span: Span::dummy(),
        });
        let error = converter
            .convert(arena, &nonconjugate)
            .expect_err("laplace_zp must validate conjugate roots");
        assert!(error.to_string().contains("no conjugate partner"));
    }

    #[test]
    fn zi_lowers_only_a_definition_that_passes_validation() {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let valid = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "zi_nd".into(),
            args: vec![
                number(2.0),
                vector(&[0.25], true),
                vector(&[1.0, -0.75], true),
                number(1.0e-6),
            ],
            span: Span::dummy(),
        });
        let id = converter
            .convert(arena, &valid)
            .expect("valid zi_nd definition");
        assert!(matches!(heavy_of(arena, id), Heavy::ZiFilter { .. }));

        let invalid = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "zi_nd".into(),
            args: vec![
                number(1.0),
                vector(&[1.0], true),
                vector(&[0.0], true),
                number(1.0e-6),
            ],
            span: Span::dummy(),
        });
        let error = converter
            .convert(arena, &invalid)
            .expect_err("zi_nd must reject zero a0");
        assert!(error.to_string().contains("a0 must be nonzero"));
    }

    #[test]
    fn zi_nodes_with_dummy_spans_receive_distinct_site_ordinals() {
        let unit_zi = |input| {
            Expression::Call(CallExpr {
                resolved_builtin: false,
                name: "zi_nd".into(),
                args: vec![
                    number(input),
                    vector(&[1.0], true),
                    vector(&[1.0], true),
                    number(1.0e-6),
                    number(0.0),
                ],
                span: Span::dummy(),
            })
        };
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let assignment = converter
            .convert(arena, &unit_zi(3.0))
            .expect("assignment Zi lowers independently");
        let Heavy::ZiFilter {
            direct_assignment: assignment_direct,
            ..
        } = heavy_of(arena, assignment)
        else {
            panic!("assignment expression must remain Zi");
        };
        assert!(!assignment_direct);

        let wrapped = Expression::Conditional(ConditionalExpr {
            condition: Box::new(number(1.0)),
            then_expr: Box::new(Expression::Binary(BinaryExpr {
                op: BinaryOp::Mul,
                left: Box::new(number(2.0)),
                right: Box::new(unit_zi(4.0)),
                span: Span::dummy(),
            })),
            else_expr: Box::new(number(0.0)),
            span: Span::dummy(),
        });
        let contribution = converter
            .convert_contribution(arena, &wrapped)
            .expect("wrapped contribution Zi lowers independently");
        let Node::Conditional(_, then_expr, _) = *arena.node(contribution) else {
            panic!("contribution wrapper must remain conditional");
        };
        let Node::Binary(_, _, contribution_zi) = *arena.node(then_expr) else {
            panic!("contribution then-arm must remain arithmetic");
        };
        let Heavy::ZiFilter {
            direct_assignment: contribution_direct,
            ..
        } = heavy_of(arena, contribution_zi)
        else {
            panic!("wrapped contribution operand must remain Zi");
        };
        assert!(contribution_direct);

        let expression = Expression::Binary(BinaryExpr {
            op: BinaryOp::Add,
            left: Box::new(unit_zi(1.0)),
            right: Box::new(unit_zi(2.0)),
            span: Span::dummy(),
        });
        let converted = converter
            .convert(arena, &expression)
            .expect("independent zi_nd calls lower");
        let mut next = 0;
        let converted = crate::ir::autodiff::assign_zi_site_ordinals(arena, converted, &mut next);

        let Node::Binary(_, left, right) = *arena.node(converted) else {
            panic!("binary expression must remain binary");
        };
        let Heavy::ZiFilter { site: left, .. } = heavy_of(arena, left) else {
            panic!("left operand must remain Zi");
        };
        let Heavy::ZiFilter { site: right, .. } = heavy_of(arena, right) else {
            panic!("right operand must remain Zi");
        };
        assert_ne!(left, right, "equal/dummy spans must not alias Zi state");
        assert_eq!(left.ordinal, 0);
        assert_eq!(right.ordinal, 1);
    }

    fn converted_table(args: Vec<Expression>) -> CompileResult<TableData> {
        let context = empty_context();
        let converter = ExprConverter::new(&context);
        let arena = &mut ExprArena::new();
        let call = Expression::SystemFunction(SystemFunction {
            name: "$table_model".into(),
            args,
            span: Span::dummy(),
        });
        let converted = converter.convert(arena, &call)?;
        let Node::TableLookup { table, .. } = *arena.node(converted) else {
            panic!("$table_model did not lower to a table lookup");
        };
        Ok(arena.table(table).clone())
    }

    fn text(value: &str) -> Expression {
        Expression::StringLit(crate::ast::StringLit {
            value: value.into(),
            span: Span::dummy(),
        })
    }

    /// LRM 2.4 section 9.21: one field per data column ahead of the output,
    /// an interpolation character and up to two extrapolation characters
    /// (lower then upper), or `I` to skip a column.
    #[test]
    fn table_model_control_string_reaches_the_table_or_names_its_mistake() {
        let squares = || text("0 0; 1 1; 2 4");
        let table = converted_table(vec![number(1.0), squares(), text("3CE")]).unwrap();
        assert_eq!(
            table.control,
            TableControl {
                interpolation: TableInterpolation::Cubic,
                below: TableExtrapolation::Clamp,
                above: TableExtrapolation::Error,
            }
        );
        let table = converted_table(vec![number(1.0), squares(), text("D")]).unwrap();
        assert_eq!(table.control.interpolation, TableInterpolation::Discrete);
        assert_eq!(table.control.below, TableExtrapolation::Linear);
        // Inline pairs take a trailing control string too.
        let pairs = [0.0, 0.0, 1.0, 1.0].map(number).to_vec();
        let mut args = vec![number(1.0)];
        args.extend(pairs);
        args.push(text("1C"));
        let table = converted_table(args).unwrap();
        assert_eq!(table.control.above, TableExtrapolation::Clamp);
        // `I` skips a data column: x is the second column, y the last.
        let table =
            converted_table(vec![number(1.0), text("9 0 0; 9 1 10"), text("I,1L")]).unwrap();
        assert_eq!((table.x, table.y), (vec![0.0, 1.0], vec![0.0, 10.0]));

        for (args, expected) in [
            (
                vec![number(1.0), number(2.0), text("tbl2d.dat"), text("1L,1L")],
                "file 'tbl2d.dat' was not supplied",
            ),
            (
                vec![number(1.0), squares(), text("1L,1L")],
                "2 active columns for 1 input",
            ),
            (
                vec![number(1.0), squares(), text("4")],
                "unknown interpolation '4'",
            ),
            (
                vec![number(1.0), squares(), text("1X")],
                "unknown extrapolation 'X'",
            ),
            (
                vec![number(1.0), squares(), text("1CLE")],
                "at most two extrapolation characters",
            ),
            (
                vec![number(1.0), squares(), text("I")],
                "ignores every input column",
            ),
            (
                vec![number(1.0), squares(), text("1"), text("x")],
                "takes nothing after its control string",
            ),
            (
                vec![number(1.0), squares(), number(3.0)],
                "control string must be a string literal",
            ),
        ] {
            let error = converted_table(args).expect_err(expected).to_string();
            assert!(error.contains(expected), "{expected}: {error}");
        }
    }
}
