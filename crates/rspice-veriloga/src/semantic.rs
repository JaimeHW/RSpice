//! Semantic Analyzer for Verilog-A/AMS
//!
//! Provides comprehensive semantic analysis including:
//! - Hierarchical symbol table with nested scopes
//! - Type inference and checking
//! - Discipline validation
//! - Expression validation
//! - Parameter range checking

use crate::analog_tasks::{BOUND_STEP_SLOT, DISCONTINUITY_SLOT};
use crate::ast::*;
use crate::canonical_ir::digital::{AnalogDigitalEvent, DigitalEdge};
use crate::canonical_ir::digital_value::DigitalMathFunction;
use crate::disciplines::{Discipline, DisciplineDb, Domain, Nature};
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::integer_runtime::{IntegerBinaryOperation, integer_binary, real_to_integer};
use crate::numeric_literal::parse_integer_literal;
use crate::source::Span;
use crate::types::{FunctionRegistry, ParameterRange as TypedParameterRange, ValueType};
use rspice_veriloga_runtime::{AnalogSystemFunction, PortableMath as _};
use smol_str::SmolStr;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
pub(crate) use string_values::format_string;

/// Only this compiler-created limiter starts an uninitialized site at
/// zero. A named `$limit` from the source starts at its proposal.
pub(crate) const LIMEXP_LIMITER: &str = "$limexp";
/// Whitespace terminates even escaped identifiers, so source code can
/// never name a condition snapshot or impersonate a single-assignment slot.
pub(crate) const GUARD_PREFIX: &str = "__guard ";
/// The longest `?:` chain whose arms are lowered as nested `if`s; a longer
/// one is lowered flat (see `materialize_conditional_chain`).
const FLAT_CHAIN_ARMS: usize = 256;
pub(crate) const MAX_PARAMETER_ARRAY_RANK: usize = 16;
/// The most elements one array holds: as many as this machine's memory
/// holds.
pub(crate) fn max_array_elements() -> usize {
    crate::compile_stack::array_element_limit()
}
use crate::array_values::MAX_REPLICATION_NESTING;
/// Memory allowed for each syntax-tree item a replication writes out.
const REPLICATION_ITEM_BYTES: u64 = 256;

/// The most syntax-tree items the replications of one value write out: as
/// many as this machine's memory holds.
pub(crate) fn max_replication_work() -> usize {
    crate::compile_stack::machine_count(REPLICATION_ITEM_BYTES)
}
const MAX_ANALOG_FILTER_VECTOR_ELEMENTS: usize =
    crate::zfilter::MAX_ZI_RUNTIME_OPERANDS - crate::zfilter::ZI_FIXED_RUNTIME_OPERANDS;

/// The leaf is still authored syntax; operator operands have already been
/// rewritten. Keeping these cases distinct prevents a second operand walk.
enum OperatorRewrite<'a> {
    Leaf(&'a Expression),
    Binary(BinaryExpr),
    Unary(UnaryExpr),
}

/// Keep source validation even when a literal decides the result. Only a
/// fully lowered operation may discard its unreachable right-hand side.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LogicalPass {
    Preserve,
    Materialize,
    Lower,
}

impl SemanticAnalyzer {
    /// VAMS 2.4 section 4.2.3 exempts expressions containing analog operators.
    /// Scan once per tree, including a long chain with an operator at its head.
    fn logical_pass(&self, expression: &Expression, pass: LogicalPass) -> LogicalPass {
        if self.contains_analog_operator(expression) {
            LogicalPass::Preserve
        } else {
            pass
        }
    }

    fn contains_analog_operator(&self, expression: &Expression) -> bool {
        let mut found = false;
        visit_expression(expression, &mut |value| {
            if found {
                return;
            }
            found = match value {
                Expression::AnalogOperator(_) | Expression::NoiseSource(_) => true,
                Expression::Call(call) if self.user_function_for_call(call).is_none() => {
                    self.functions
                        .get(&call.name)
                        .is_some_and(|f| f.is_analog_operator)
                        // These variable-arity filters have their own argument
                        // checks outside the function registry.
                        || call.name.eq_ignore_ascii_case("transition")
                        || is_zi_operator_name(&call.name)
                        || matches!(
                            call.name.as_str(),
                            "limexp"
                                | "ac_stim"
                                | "white_noise"
                                | "flicker_noise"
                                | "noise_table"
                                | "noise_table_log"
                        )
                }
                Expression::SystemFunction(call) => {
                    matches!(call.name.as_str(), "$limit" | "$table_model")
                }
                _ => false,
            };
        });
        found
    }
}

/// Write a left-associated logical chain as a right-nested conditional.
/// Both conditional paths are already iterative, including long chains
/// containing inout calls. Every evaluated operand is visited exactly once.
fn short_circuit(binary: &BinaryExpr) -> Expression {
    let and = binary.op == BinaryOp::And;
    let mut result =
        SemanticAnalyzer::not_expr(SemanticAnalyzer::not_expr((*binary.right).clone()));
    let mut left = binary.left.as_ref();
    let mut span = binary.span;
    loop {
        let previous = match left {
            Expression::Binary(previous) if previous.op == binary.op => Some(previous),
            _ => None,
        };
        let operand = previous.map_or(left, |b| b.right.as_ref()).clone();
        let condition = if and {
            SemanticAnalyzer::not_expr(operand)
        } else {
            operand
        };
        result = Expression::Conditional(ConditionalExpr {
            condition: Box::new(condition),
            then_expr: Box::new(exact_integer_expression(i64::from(!and), span)),
            else_expr: Box::new(result),
            span,
        });
        let Some(previous) = previous else {
            return result;
        };
        left = &previous.left;
        span = previous.span;
    }
}

/// Share the postorder traversal between function materialization and ordinary
/// lowering. Both preserve association and visit the left operand first.
fn rewrite_operator_tree<S>(
    expr: &Expression,
    mut state: S,
    decide: impl Fn(&S) -> LogicalPass,
    mut rewrite: impl FnMut(&mut S, OperatorRewrite<'_>) -> CompileResult<Expression>,
) -> CompileResult<Expression> {
    // A tree without a logical operator needs no analog-operator scan.
    // Defer the decision until the first logical node, then share it
    // across this traversal, including long chains of operators.
    let mut logical = None;
    let mut pending = vec![(expr, false)];
    let mut values = Vec::new();
    while let Some((expression, children_rewritten)) = pending.pop() {
        let node = match expression {
            // Rewrite before either operand is materialized. The normal
            // conditional lowering gates both a call's prelude and its result.
            Expression::Binary(binary)
                if !children_rewritten
                    && matches!(binary.op, BinaryOp::And | BinaryOp::Or)
                    && *logical.get_or_insert_with(|| decide(&state)) != LogicalPass::Preserve =>
            {
                let mut value = rewrite(&mut state, OperatorRewrite::Leaf(&short_circuit(binary)))?;
                if logical == Some(LogicalPass::Lower)
                    && let Expression::Number(left) = binary.left.as_ref()
                    && (left.value != 0.0) == (binary.op == BinaryOp::Or)
                {
                    value = exact_integer_expression(i64::from(left.value != 0.0), binary.span);
                }
                values.push(value);
                continue;
            }
            Expression::Binary(binary) if !children_rewritten => {
                pending.push((expression, true));
                pending.push((&binary.right, false));
                pending.push((&binary.left, false));
                continue;
            }
            Expression::Unary(unary) if !children_rewritten => {
                pending.push((expression, true));
                pending.push((&unary.operand, false));
                continue;
            }
            Expression::Binary(binary) => {
                let right = values.pop().expect("right operand was rewritten");
                let left = values.pop().expect("left operand was rewritten");
                OperatorRewrite::Binary(BinaryExpr {
                    op: binary.op,
                    left: Box::new(left),
                    right: Box::new(right),
                    span: binary.span,
                })
            }
            Expression::Unary(unary) => OperatorRewrite::Unary(UnaryExpr {
                op: unary.op,
                operand: Box::new(values.pop().expect("unary operand was rewritten")),
                span: unary.span,
            }),
            expression => OperatorRewrite::Leaf(expression),
        };
        values.push(rewrite(&mut state, node)?);
    }
    debug_assert_eq!(values.len(), 1);
    Ok(values.pop().expect("root expression was rewritten"))
}

/// Resolve each operator while its operand types are still available. The
/// postorder type stack makes long arithmetic chains linear to lower.
/// `authored` says the operands are as written, so a string compared with
/// anything but a string by `==` or `!=` is refused; a lowered expression
/// holds a string's index in the string table in its place.
fn resolve_integer_operator_tree<S>(
    expr: &Expression,
    authored: bool,
    state: S,
    decide: impl Fn(&S) -> LogicalPass,
    mut leaf: impl FnMut(&mut S, &Expression) -> CompileResult<(Expression, ValueType)>,
) -> CompileResult<Expression> {
    let mut types: Vec<(ValueType, bool)> = Vec::new();
    rewrite_operator_tree(expr, state, decide, |state, node| {
        let (expression, value_type, wide) = match node {
            OperatorRewrite::Leaf(expression) => {
                let (expression, value_type) = leaf(state, expression)?;
                let wide = wide_integer_value(&expression);
                (expression, value_type, wide)
            }
            OperatorRewrite::Binary(mut binary) => {
                let (right, right_wide) = types.pop().expect("right operand typed");
                let (left, left_wide) = types.pop().expect("left operand typed");
                // A string is compared, by its index in the string table,
                // and only with another string.
                if authored
                    && (left == ValueType::String || right == ValueType::String)
                    && (left != right || !matches!(binary.op, BinaryOp::Eq | BinaryOp::Ne))
                {
                    let found = if left == right {
                        "two strings joined by an operator other than == or !="
                    } else {
                        "a string compared with a number"
                    };
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::TypeMismatch {
                            expected: "a string compared with another string by == or !=".into(),
                            found: found.into(),
                            context: "a comparison".into(),
                        },
                        binary.span,
                    )));
                }
                let common = left.common_type(right);
                let wide = left_wide || right_wide;
                let arithmetic = match binary.op {
                    BinaryOp::Add => Some(BinaryOp::IntAdd),
                    BinaryOp::Sub => Some(BinaryOp::IntSub),
                    BinaryOp::Mul => Some(BinaryOp::IntMul),
                    BinaryOp::Div => Some(BinaryOp::IntDiv),
                    BinaryOp::Mod => Some(BinaryOp::IntMod),
                    BinaryOp::Pow => Some(BinaryOp::IntPow),
                    _ => None,
                };
                let integer = matches!(common, ValueType::Integer | ValueType::Boolean);
                if let Some(op) = arithmetic
                    && integer
                    && !wide
                {
                    binary.op = op;
                }
                let value_type = match binary.op {
                    BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge
                    | BinaryOp::And
                    | BinaryOp::Or => ValueType::Boolean,
                    BinaryOp::BitAnd
                    | BinaryOp::BitOr
                    | BinaryOp::BitXor
                    | BinaryOp::Shl
                    | BinaryOp::Shr => {
                        SemanticAnalyzer::validate_integer_operator_operand(
                            left,
                            "left operand of bitwise or shift operator",
                            binary.left.span(),
                        )?;
                        SemanticAnalyzer::validate_integer_operator_operand(
                            right,
                            "right operand of bitwise or shift operator",
                            binary.right.span(),
                        )?;
                        ValueType::Integer
                    }
                    BinaryOp::IntAdd
                    | BinaryOp::IntSub
                    | BinaryOp::IntMul
                    | BinaryOp::IntDiv
                    | BinaryOp::IntMod
                    | BinaryOp::IntPow => ValueType::Integer,
                    _ => common,
                };
                let expression = Expression::Binary(binary);
                if wide && integer {
                    // Retain exact wide constant arithmetic until it has
                    // collapsed, including comparisons above f64's precision.
                    // The runtime's integer storage is explicitly signed-32.
                    let Some(ConstantValue::Integer(value)) =
                        SemanticAnalyzer::eval_const_value_with(&expression, &HashMap::new())
                    else {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::UnsupportedFeature(
                                "Integer arithmetic in analog code works on 32-bit integers; this \
                                 value needs more bits, so compute it as a real instead."
                                    .into(),
                            ),
                            expression.span(),
                        )));
                    };
                    let expression = folded_integer_expression(value, &expression, value_type)?;
                    let wide = wide_integer_value(&expression);
                    (expression, value_type, wide)
                } else {
                    (expression, value_type, wide && integer)
                }
            }
            OperatorRewrite::Unary(unary) => {
                let (operand_type, wide) = types.pop().expect("unary operand typed");
                let value_type = match unary.op {
                    UnaryOp::ToInteger | UnaryOp::BitNot => ValueType::Integer,
                    UnaryOp::ToReal | UnaryOp::ArrayIndex { .. } => ValueType::Real,
                    UnaryOp::Not => ValueType::Boolean,
                    _ => operand_type,
                };
                if unary.op == UnaryOp::BitNot {
                    SemanticAnalyzer::validate_integer_operator_operand(
                        operand_type,
                        "operand of bitwise complement",
                        unary.operand.span(),
                    )?;
                }
                if unary.op == UnaryOp::Neg
                    && matches!(operand_type, ValueType::Integer | ValueType::Boolean)
                    && !wide
                {
                    let span = unary.span;
                    (
                        Expression::Binary(BinaryExpr {
                            op: BinaryOp::IntSub,
                            left: Box::new(exact_integer_expression(0, span)),
                            right: unary.operand,
                            span,
                        }),
                        ValueType::Integer,
                        false,
                    )
                } else if wide && matches!(unary.op, UnaryOp::Neg | UnaryOp::Pos) {
                    let expression = Expression::Unary(unary);
                    let Some(ConstantValue::Integer(value)) =
                        SemanticAnalyzer::eval_const_value_with(&expression, &HashMap::new())
                    else {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::UnsupportedFeature(
                                "Integer arithmetic in analog code works on 32-bit integers; this \
                                 value needs more bits, so compute it as a real instead."
                                    .into(),
                            ),
                            expression.span(),
                        )));
                    };
                    let expression = folded_integer_expression(value, &expression, value_type)?;
                    let wide = wide_integer_value(&expression);
                    (expression, value_type, wide)
                } else {
                    (Expression::Unary(unary), value_type, false)
                }
            }
        };
        types.push((value_type, wide));
        // Fold only successful literal arithmetic. Failed operations remain
        // executable so an untaken branch does not acquire a compile error.
        if let Expression::Binary(binary) = &expression
            && let Some(op) = binary.op.integer_arithmetic()
            && let (Expression::Number(left), Expression::Number(right)) =
                (&*binary.left, &*binary.right)
            && let Ok(value) =
                crate::integer_runtime::integer_arithmetic(op, left.value, right.value)
        {
            return Ok(exact_integer_expression(value as i64, binary.span));
        }
        Ok(expression)
    })
}

fn exact_integer_expression(value: i64, span: Span) -> Expression {
    Expression::Number(NumberLit {
        value: value as f64,
        raw: value.to_string().into(),
        span,
    })
}

fn wide_integer_value(expression: &Expression) -> bool {
    if explicit_integer_shape(expression).is_some_and(|(width, _)| width > 32) {
        return true;
    }
    match expression {
        Expression::Number(number) => SemanticAnalyzer::integer_literal_value(number)
            .is_some_and(|v| i32::try_from(v).is_err()),
        Expression::Conditional(conditional) => {
            let (arms, tail) = conditional.chain();
            arms.iter().any(|arm| wide_integer_value(&arm.then_expr)) || wide_integer_value(tail)
        }
        _ => false,
    }
}

/// Retain explicit wide-literal sizing when a constant subtree collapses.
/// Replacing `64'sd1 + 1` by an unsized `2` would narrow its parent's operation.
fn folded_integer_expression(
    value: i64,
    expression: &Expression,
    value_type: ValueType,
) -> CompileResult<Expression> {
    let shape = (value_type == ValueType::Integer)
        .then(|| explicit_integer_shape(expression))
        .flatten();
    let Some((width, signed)) = shape.filter(|(width, _)| *width > 32) else {
        return Ok(exact_integer_expression(value, expression.span()));
    };
    let bits = if width == 64 {
        value as u64
    } else {
        (value as u64) & ((1_u64 << width) - 1)
    };
    let raw = format!("{width}'{}h{bits:x}", if signed { "s" } else { "" });
    let value = parse_integer_literal(&raw)
        .map_err(|message| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(message),
                expression.span(),
            ))
        })?
        .expect("integer syntax");
    Ok(Expression::Number(NumberLit {
        value: value as f64,
        raw: raw.into(),
        span: expression.span(),
    }))
}

fn explicit_integer_shape(expression: &Expression) -> Option<(u32, bool)> {
    match expression {
        Expression::Number(number) => {
            if let Some((width, digits)) = number.raw.split_once('\'') {
                let width = width.replace('_', "").parse().ok()?;
                Some((width, digits.starts_with(['s', 'S'])))
            } else {
                let value = SemanticAnalyzer::integer_literal_value(number)?;
                let width = crate::numeric_literal::unsized_integer_width(value);
                // Preserve a wider unsized operand after folding, even if an
                // intermediate result happens to fit in a 32-bit integer.
                (width > 32).then_some((width, true))
            }
        }
        Expression::Unary(unary) if matches!(unary.op, UnaryOp::Neg | UnaryOp::Pos) => {
            explicit_integer_shape(&unary.operand)
        }
        Expression::Binary(binary) => {
            let left = explicit_integer_shape(&binary.left);
            let right = explicit_integer_shape(&binary.right);
            match (left, right) {
                (Some((lw, ls)), Some((rw, rs))) => Some((lw.max(rw), ls && rs)),
                (Some(shape), None) | (None, Some(shape)) => Some(shape),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Numeric value retained by compile-time evaluation.
///
/// Verilog-AMS arithmetic is type-sensitive: notably, `1 / 2` is integer
/// division while `1 / 2.0` is real division. Keeping only an `f64` here
/// silently erased that distinction before defaults, bounds, and loop limits
/// were validated.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ConstantValue {
    Integer(i64),
    Real(f64),
}

impl ConstantValue {
    fn numeric_order(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Integer(left), Self::Integer(right)) => Some(left.cmp(&right)),
            _ => self.as_f64().partial_cmp(&other.as_f64()),
        }
    }

    fn as_exact_i64(self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(value),
            Self::Real(value) => SemanticAnalyzer::exact_const_i64(value),
        }
    }

    fn as_f64(self) -> f64 {
        match self {
            Self::Integer(value) => value as f64,
            Self::Real(value) => value,
        }
    }

    fn is_real(self) -> bool {
        matches!(self, Self::Real(_))
    }

    fn is_truthy(self) -> bool {
        self.as_f64() != 0.0
    }

    fn literal(self, span: Span) -> Expression {
        match self {
            Self::Integer(value) => exact_integer_expression(value, span),
            Self::Real(value) => SemanticAnalyzer::number_expr(value, span),
        }
    }
}

/// Diagnostic code for a system task that parses and is then discarded.
const NO_EFFECT_SYSTEM_TASK_CODE: &str = "VA-SEM-NO-EFFECT-SYSTEM-TASK";

/// Analysis names other simulators answer and RSpice's models are not asked
/// (Spectre's periodic, harmonic-balance and S-parameter families among
/// them). A model written for those simulators asks with these, so they
/// compile, and `analysis()` is false for each.
const FOREIGN_ANALYSIS_NAMES: [&str; 22] = [
    "acmatch", "dcmatch", "envlp", "hb", "hbac", "hbnoise", "hbsp", "hbstb", "hbxf", "pac",
    "pdisto", "pnoise", "psp", "pss", "pstb", "pxf", "qpac", "qpnoise", "qpss", "sp", "stb", "xf",
];

/// Diagnostic code for `posedge`/`negedge` lowered to an analog `cross`.
const EDGE_EVENT_AS_CROSS_CODE: &str = "VA-SEM-EDGE-EVENT-AS-CROSS";

/// Diagnostic code for a module with variables some path reads before
/// assigning, which therefore carry their values from the last accepted
/// point. One finding per module lists them all.
const RETAINED_VARIABLE_CODE: &str = "VA-SEM-RETAINED-VARIABLE";

/// How deeply the analysis is nested as a statement starts, so that a
/// mistake in the statement leaves the next one read at the same depth.
struct StatementState {
    guards: usize,
    regions: usize,
    substitutions: usize,
    shadows: usize,
    scopes: usize,
    initial_step_guards: usize,
    operator_guard_depth: usize,
    runtime_loop_depth: usize,
    event_depth: usize,
    operand_depth: usize,
}

/// Diagnostic code for a variable read and never assigned.
const NEVER_ASSIGNED_CODE: &str = "VA-SEM-NEVER-ASSIGNED";

/// Diagnostic code for a function that never assigns its result.
const NO_FUNCTION_RESULT_CODE: &str = "VA-SEM-NO-FUNCTION-RESULT";

/// Diagnostic code for a port declared with no direction.
const PORT_WITHOUT_DIRECTION_CODE: &str = "VA-SEM-PORT-NO-DIRECTION";

/// Diagnostic code for a parameter whose default is outside its range.
const DEFAULT_OUTSIDE_RANGE_CODE: &str = "VA-SEM-DEFAULT-OUTSIDE-RANGE";

/// One limit for packed literals, operands, and the signal that holds them.
/// The width is a bit count, independent of physical lanes or array depth.
pub(crate) const MAX_DIGITAL_VECTOR_WIDTH: u32 = crate::four_state::MAX_FOUR_STATE_WIDTH;

pub(crate) mod ac_stimulus;
mod analog_bitwise;
mod analog_events;
mod analyzed;
mod inline_noise;
mod source_warnings;
pub use analog_events::AnalogEventBinding;
mod array_coordinates;
pub(crate) mod bits;
mod block_parameters;
mod bounded_loop;
mod branch_equations;
mod builtin_limiters;
mod constant_calls;
mod interconnect;
mod loop_contributions;
mod monitors;
use builtin_limiters::{BUILTIN_LIMITER_NAMES, BuiltinLimiter};
mod concatenation_operands;
mod constant_dependencies;
mod declaration_rules;
mod default_discipline;
pub(crate) mod defparam;
mod digital;
mod digital_elaborate;
pub(crate) mod digital_routines;
mod digital_walk;
mod discrete_left_limit;
mod discrete_projection;
mod elaboration;
mod flow_probes;
mod hierarchy_connections;
pub(crate) mod library_binding;
mod net_types;
mod node_aliases;
mod node_vectors;
pub(crate) mod packages;
mod parameter_arrays;
mod port_attributes;
mod table_arrays;
pub(crate) fn visit_expression(expression: &Expression, visit: &mut impl FnMut(&Expression)) {
    flow_probes::visit_expression(expression, visit);
}
mod function_arrays;
mod function_effects;
mod implicit_integrator;
mod implicit_laplace;
mod instance_parameters;
pub(crate) use instance_parameters::close_instance_override as close_parameter_override;
mod noise_operands;
mod packed_parameters;
mod parameter_assignments;
mod parameter_constants;
mod parameter_defaults;
pub(crate) mod parameter_given;
mod parameter_only_values;
mod resettable_integral;
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) use resettable_integral::is_integral_rebase_input;
pub(crate) use resettable_integral::{integral_temporaries, is_integral_origin};
mod retained_inputs;
pub(crate) const EVENT_CONTINUATION: &str = "$rspice$event_continuation";
pub(crate) mod source_references;
mod string_parameters;
mod string_values;
mod string_variables;
mod switch_branches;
mod symbols;
mod system_calls;
mod unreached_nodes;

pub use analyzed::*;
pub(crate) use branch_equations::merge_branch_contributions;
pub use digital::*;
pub use digital_routines::AnalyzedDigitalRoutine;
pub(crate) use elaboration::elaborate_executable_module;
pub(crate) use flow_probes::lower as lower_flow_probes;
pub(crate) use packed_parameters::retain_packed_parameters;
pub use symbols::*;
pub(crate) use unreached_nodes::lower as tie_unreached_nodes;

// ============================================================================
// Semantic Analyzer
// ============================================================================

/// Semantic analyzer for Verilog-A modules
pub struct SemanticAnalyzer {
    physical_nodes: node_vectors::PhysicalNodes,
    analog_genvar_iterations: usize,
    physical_selectors: std::cell::RefCell<Vec<Expression>>,
    disciplines: DisciplineDb,
    functions: FunctionRegistry,
    symbols: SymbolTable,
    errors: Vec<SemanticError>,
    /// Compile output tasks as warned no-ops
    /// ([`crate::CompilerOptions::discard_output_tasks`]).
    discard_output_tasks: bool,
    icarus_extensions: bool,
    recursive_module_limit: Option<u32>,
    limexp: crate::LimexpMode,
    /// Names whose declaration was refused: a use of one is not reported
    /// again as an undeclared symbol.
    refused_declarations: HashSet<SmolStr>,
    /// User-defined analog functions of the module under analysis
    user_functions: HashMap<SmolStr, FunctionDef>,
    ordered_functions: function_effects::OrderedFunctions,
    /// The arrays each called function declares.
    function_arrays: HashMap<SmolStr, std::sync::Arc<function_arrays::FunctionArrays>>,
    /// The parameters those arrays' bounds read, until the module takes them.
    function_array_dependencies: constant_dependencies::BoundDependencies,
    /// Stack of active guard conditions (innermost last)
    guard_stack: Vec<Expression>,
    /// Structured regions being built, innermost last.
    ///
    /// Runs alongside `guard_stack` and records the shape the guards are about
    /// to erase. The bottom frame is the module's analog block; each nested
    /// construct pushes a frame and pops it into an [`AnalyzedRegion`].
    region_stack: Vec<Vec<AnalyzedRegion>>,
    /// Named block declarations discovered while lowering the analog body.
    block_initializers: Vec<AnalyzedAssignment>,
    /// A procedural loop revisits the same declarations when unrolled.
    /// Genvar iterations and function activations have independent scopes.
    unrolled_locals: Option<HashMap<(Span, SmolStr), SmolStr>>,
    /// Stack of identifier substitution frames (innermost last). Used for
    /// hoisted block locals, unrolled loop variables, and inlined function
    /// locals.
    subst_stack: Vec<HashMap<SmolStr, Expression>>,
    /// Caller-visible assignments produced by analog function output/inout
    /// arguments while expression lowering is in progress.
    function_side_effects: Vec<AssignmentStmt>,
    /// Active inout formals paired with the private slot recording whether
    /// the current call assigned them, including through a nested call.
    inout_writes: Vec<(SmolStr, usize)>,
    /// Counter for generating unique hoisted local names
    local_counter: usize,
    /// Next [`AnalogSiteId`] to mint.
    ///
    /// One id names one analog-block step, and it is stamped on *both* the
    /// structured region and the guard-folded statement the analyzer records
    /// for that step, so canonical lowering can pair the two lowerings of the
    /// module without reconstructing the correspondence.
    next_analog_site: u32,
    in_analog_initial: bool,
    /// The `$analog_node_alias`/`$analog_port_alias` calls of the module's
    /// `analog initial`, in call order, with where each was written.
    node_aliases: Vec<(crate::canonical_ir::HirNodeAlias, Span)>,
    assignment_events: analog_events::AssignmentEvents,
    /// Source targets with a write in an analog event body. An ordinary
    /// write to the same variable may consume an earlier event's value.
    mixed_event_writes: HashSet<SmolStr>,
    mixed_replay: bool,
    occurrence_source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
    /// Constant parameter default values (compile-time diagnostics only:
    /// instances may override parameters, so these must never influence
    /// generated code)
    param_consts: HashMap<SmolStr, ConstantValue>,
    /// The module's string parameters and the values they closed to when it
    /// was elaborated.
    string_parameter_values: HashMap<SmolStr, SmolStr>,
    noise_resources: Option<std::sync::Arc<crate::noise_spectrum::Resources>>,
    noise_file_error: Option<Box<(String, Span)>>,
    /// Every text each string variable can hold.
    string_texts: string_values::StringTexts,
    /// The string variables that can hold a text only the run knows.
    run_time_strings: std::collections::BTreeSet<SmolStr>,
    /// Every string the module's string variables can hold. A string
    /// variable's slot holds the index of its string here, so a variable that
    /// was never assigned holds the empty string.
    string_table: Vec<SmolStr>,
    /// Private parameter name and whether any string operand reads it.
    instance_string_slot: Option<(SmolStr, bool)>,
    /// External parameter queries resolve aliases and ASCII case once.
    external_parameter_names: HashMap<String, SmolStr>,
    /// Immutable packed parameters and closed local literals. Public numeric
    /// slots never enter this environment; they remain instance-dependent.
    exact_parameter_constants: parameter_constants::ExactParameterConstants,
    /// Values that cannot vary per instance (localparams derived purely
    /// from literals). Safe for loop unrolling and code folding.
    invariant_consts: HashMap<SmolStr, ConstantValue>,
    /// Authored constants for typed digital select validation in this module.
    digital_selector_constants: digital::DigitalConstants,
    array_bound_shadows: Vec<HashSet<SmolStr>>,
    /// Active analog functions and the first substitution frame each can see.
    inline_stack: Vec<(SmolStr, usize)>,
    /// Nesting depth of runtime-bounded loops. Contributions inside them
    /// add into one total per branch (`loop_contributions`).
    runtime_loop_depth: usize,
    /// The per-branch contribution totals of the outermost runtime loop being
    /// analyzed.
    loop_contributions: Option<loop_contributions::LoopContributions>,
    /// Typed values of scalar variables fixed by parameters at this point.
    parameter_only_values: HashMap<SmolStr, parameter_only_values::StoredValue>,
    /// Materialized declaration order for indexed constant reads, on demand.
    parameter_only_arrays: std::cell::RefCell<HashMap<SmolStr, parameter_only_values::ArrayValues>>,
    /// Numeric parameter defaults that depend on unpacked array elements.
    array_derived_scalars: HashMap<SmolStr, parameter_only_values::ArrayScalar>,
    /// Whether the identifier being lowered is a whole argument of a system
    /// function, which may name a net (`$port_connected(p)`) rather than
    /// read a value.
    name_argument: bool,
    /// Nesting depth of control flow whose selector can change during an
    /// analysis. Stateful analog operators must execute on every Newton
    /// iteration and are therefore illegal beneath such a guard (VAMS-2023
    /// section 4.5.15).
    dynamic_analog_operator_guard_depth: usize,
    varying_guard: Option<Span>,
    /// Lowering a declaration's constant expression, where IEEE 1364-2005
    /// section 17.11's constant system functions are legal; analog behavior
    /// keeps refusing them.
    lowering_declaration_constant: bool,
    current_default_transition: f64,
    current_time_scale: crate::time_scale::ModuleTimeScale,
    /// Array variables of the module under analysis (name -> layout)
    arrays: HashMap<SmolStr, AnalyzedArray>,
    /// Source identifiers that can spell array cells in this module.
    escaped_cells: std::collections::BTreeSet<SmolStr>,
    discrete_validity: HashMap<SmolStr, SmolStr>,
    /// Ports that declare nothing and only join discrete ports below them,
    /// by module; see [`interconnect`].
    implicit_discrete_ports: HashMap<SmolStr, HashSet<SmolStr>>,
    /// The connect modules the source defines: only their processes may use
    /// the driver access functions (Verilog-AMS LRM 2.4 section 9.22).
    connect_modules: HashSet<SmolStr>,
    /// Whether the module under analysis is one of `connect_modules`.
    in_connect_module: bool,
    /// Analog reads of discrete signals so far (`AnalyzedModule::discrete_reads`).
    discrete_reads: Vec<(SmolStr, Span)>,
    discrete_projection: discrete_projection::ProjectionBuilder,
    /// Digital events the module's analog event controls wait on, as (flag
    /// name, signal, event). Storage is allocated after the body's locals.
    digital_edges: Vec<(SmolStr, SmolStr, AnalogDigitalEvent)>,
    /// Integer output ports the module's analog body writes and no discrete
    /// process does: the analog variable drives the port's discrete net.
    analog_owned_ports: HashSet<SmolStr>,
    /// Discrete reads inside analog event bodies, rewritten to twins the host
    /// samples from the settled state. Storage is allocated after the body's
    /// locals.
    event_reads: Vec<discrete_left_limit::EventRead>,
    /// Public parameter-array declarations. Until element lowering is wired
    /// through every backend, these names must never acquire scalar semantics.
    parameter_arrays: HashSet<SmolStr>,
    /// Hidden system-task variables ($bound_step, $discontinuity)
    /// registered on first use
    task_vars: HashMap<SmolStr, usize>,
    /// Resets belong to the evaluation prologue even when first used in a loop.
    task_resets: Vec<AnalyzedAssignment>,
    monitors: monitors::Monitors,
    has_output_strings: bool,
    /// Snapshotted guards for enclosing unfiltered `initial_step` events.
    unfiltered_initial_step_guards: Vec<SmolStr>,
    /// The `reg` variables of the module under analysis, which its analog
    /// code cannot contribute to.
    module_regs: HashSet<SmolStr>,
    /// SV input variables have an implicit incoming assignment, including
    /// when the analyzed module is a top-level design.
    input_variables: HashSet<SmolStr>,
    /// Non-fatal findings for the whole file under analysis, deduplicated by
    /// code and span so a construct inside a statically unrolled loop is
    /// reported once per source site rather than once per iteration.
    warnings: Vec<SemanticWarning>,
    /// Declarative regions of the digital process being analyzed, innermost
    /// last (IEEE 1364-2005 section 9.8.1).
    ///
    /// Empty everywhere except inside one process's statement walk. It is a
    /// stack rather than a parameter for the same reason `guard_stack` is: the
    /// walk is recursive over a dozen statement and expression forms, and
    /// threading a scope through every one of them would put the same argument
    /// in every signature to be used by three.
    digital_scopes: Vec<Vec<digital::AnalyzedProcessLocal>>,
    /// Traditional mathematical function names are intrinsic to Verilog-AMS only.
    module_language: SourceLanguage,
    /// Explicit per-module opt-in to the 2023 live tolerance operands.
    live_event_tolerances: bool,
    /// The module's tasks and functions by name, while its digital content
    /// is analyzed (IEEE 1364-2005 section 10).
    digital_routines: HashMap<SmolStr, digital_routines::RoutineSignature>,
    /// Enum bindings in the outermost local scope of the current routine.
    routine_enums: Option<(SmolStr, std::sync::Arc<crate::ast::RoutineEnums>)>,
    /// Typedefs in the module being analyzed. Keep their defining scope.
    sv_types: Option<std::sync::Arc<crate::ast::SvTypes>>,
    modport_inputs: Option<std::sync::Arc<crate::ast::ModportInputs>>,
    sv_word_layouts: std::collections::HashMap<
        SmolStr,
        std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>,
    >,
    /// The module's digital functions, which a parameter may call as
    /// constant functions (IEEE 1364-2005 section 10.4.5) before its digital
    /// content is analyzed.
    digital_function_names: HashSet<SmolStr>,
    /// What a `disable` in this module may name: its named blocks and tasks.
    digital_scope_names: HashSet<SmolStr>,
    digital_has_sdf: bool,
    /// Dense identity assigned once, before an analyzed expression is cloned
    /// into the flat compatibility stream and the structured CFG body.
    next_noise_process: u32,
    ac_stimuli: std::collections::BTreeMap<u32, AcQuadrature>,
    implicit_integrators: Vec<implicit_integrator::ImplicitIntegrator>,
}

/// How an event expression lowers into the dataflow representation
enum EventLowering {
    /// Body executes when this runtime guard is nonzero
    Guard(Expression),
}

impl Default for SemanticAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticAnalyzer {
    pub const SIMULATOR_DEFAULT_TRANSITION: f64 = 1.0e-9;

    pub fn new() -> Self {
        Self {
            physical_nodes: Default::default(),
            analog_genvar_iterations: 0,
            physical_selectors: Default::default(),
            disciplines: DisciplineDb::with_standard(),
            functions: FunctionRegistry::new(),
            symbols: SymbolTable::new(),
            errors: Vec::new(),
            refused_declarations: HashSet::new(),
            user_functions: HashMap::new(),
            ordered_functions: Default::default(),
            function_arrays: HashMap::new(),
            function_array_dependencies: Vec::new(),
            guard_stack: Vec::new(),
            region_stack: vec![Vec::new()],
            block_initializers: Vec::new(),
            unrolled_locals: None,
            subst_stack: Vec::new(),
            function_side_effects: Vec::new(),
            inout_writes: Vec::new(),
            discard_output_tasks: false,
            icarus_extensions: false,
            recursive_module_limit: None,
            limexp: crate::LimexpMode::default(),
            local_counter: 0,
            next_analog_site: 0,
            in_analog_initial: false,
            node_aliases: Vec::new(),
            assignment_events: Default::default(),
            mixed_event_writes: HashSet::new(),
            mixed_replay: false,
            occurrence_source: None,
            param_consts: HashMap::new(),
            string_parameter_values: HashMap::new(),
            noise_resources: None,
            noise_file_error: None,
            string_texts: Default::default(),
            run_time_strings: Default::default(),
            string_table: vec![SmolStr::default()],
            instance_string_slot: None,
            external_parameter_names: HashMap::new(),
            exact_parameter_constants: Default::default(),
            invariant_consts: HashMap::new(),
            digital_selector_constants: Default::default(),
            array_bound_shadows: Vec::new(),
            inline_stack: Vec::new(),
            runtime_loop_depth: 0,
            loop_contributions: None,
            parameter_only_values: HashMap::new(),
            parameter_only_arrays: Default::default(),
            array_derived_scalars: Default::default(),
            name_argument: false,
            dynamic_analog_operator_guard_depth: 0,
            varying_guard: None,
            lowering_declaration_constant: false,
            current_default_transition: Self::SIMULATOR_DEFAULT_TRANSITION,
            current_time_scale: crate::time_scale::ModuleTimeScale::default(),
            arrays: HashMap::new(),
            escaped_cells: Default::default(),
            discrete_validity: HashMap::new(),
            implicit_discrete_ports: HashMap::new(),
            connect_modules: HashSet::new(),
            in_connect_module: false,
            discrete_reads: Vec::new(),
            discrete_projection: Default::default(),
            digital_edges: Vec::new(),
            analog_owned_ports: HashSet::new(),
            event_reads: Vec::new(),
            parameter_arrays: HashSet::new(),
            task_vars: HashMap::new(),
            task_resets: Vec::new(),
            monitors: monitors::Monitors::default(),
            has_output_strings: false,
            unfiltered_initial_step_guards: Vec::new(),
            module_regs: HashSet::new(),
            input_variables: HashSet::new(),
            warnings: Vec::new(),
            digital_scopes: Vec::new(),
            digital_routines: HashMap::new(),
            routine_enums: None,
            sv_types: None,
            modport_inputs: None,
            sv_word_layouts: Default::default(),
            module_language: SourceLanguage::default(),
            live_event_tolerances: false,
            digital_function_names: HashSet::new(),
            digital_scope_names: HashSet::new(),
            digital_has_sdf: false,
            next_noise_process: 0,
            ac_stimuli: Default::default(),
            implicit_integrators: Vec::new(),
        }
    }

    /// Compile output tasks as warned no-ops when `discard` is set.
    pub(crate) fn discarding_output_tasks(mut self, discard: bool) -> Self {
        self.discard_output_tasks = discard;
        self
    }

    pub(crate) fn allowing_icarus_extensions(mut self, enabled: bool) -> Self {
        self.icarus_extensions = enabled;
        self
    }

    pub(crate) fn with_recursive_module_limit(mut self, limit: Option<u32>) -> Self {
        self.recursive_module_limit = limit;
        self
    }

    pub(crate) fn with_limexp(mut self, mode: crate::LimexpMode) -> Self {
        self.limexp = mode;
        self
    }

    pub fn analyze(&mut self, source: &SourceFile) -> CompileResult<AnalyzedFile> {
        self.analyze_selected(source, None)
    }

    /// Freeze declarations when body semantics need a root the caller has not
    /// selected yet. Reuse the parsed closure for concrete analysis at selection.
    pub(crate) fn prepare_source(&mut self, source: &SourceFile) -> CompileResult<AnalyzedFile> {
        let ordinary = source
            .items
            .iter()
            .filter(|item| matches!(item, Item::Module(module) if !module.is_interface))
            .count();
        let hierarchical = source.items.iter().any(|item| match item {
            Item::Module(module) | Item::ConnectModule(module) => {
                !module.pending_hierarchical_references.is_empty()
                    || !module.interface_ports.is_empty()
                    || module.missing_parameter_value().is_some()
                    || (ordinary > 1 && module.has_elaboration_tasks())
            }
            _ => false,
        });
        let has_connections = source
            .items
            .iter()
            .any(|item| matches!(item, Item::ConnectModule(_)));
        if !hierarchical || (ordinary == 1 && !has_connections) {
            return self.analyze(source);
        }
        let (disciplines, connect_rules) = Self::new().connection_definitions(source)?;
        Ok(AnalyzedFile {
            source: source.clone(),
            selected_root: None,
            deferred_hierarchy: true,
            source_specialization: Vec::new(),
            disciplines,
            connect_rules,
            modules: HashMap::new(),
            warnings: Vec::new(),
            connection_configuration: None,
            discard_output_tasks: self.discard_output_tasks,
            icarus_extensions: self.icarus_extensions,
            recursive_module_limit: self.recursive_module_limit,
            limexp: self.limexp,
            terminal_charges: false,
            discipline_resolution: Default::default(),
        })
    }

    pub(crate) fn analyze_selected(
        &mut self,
        source: &SourceFile,
        selected: Option<&str>,
    ) -> CompileResult<AnalyzedFile> {
        let ordinary: Vec<_> = source
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Module(module) if !module.is_interface => Some(module.name.as_str()),
                _ => None,
            })
            .collect();
        let selected = selected.or_else(|| (ordinary.len() == 1).then(|| ordinary[0]));
        self.register_physical_definitions(source)?;
        self.analyze_prepared(source, selected, false)
    }

    fn analyze_prepared(
        &mut self,
        input: &SourceFile,
        selected: Option<&str>,
        require_instances: bool,
    ) -> CompileResult<AnalyzedFile> {
        let prepared =
            source_references::prepare(input, &self.disciplines, selected, require_instances)?;
        let source = prepared.as_ref();
        let mut modules = HashMap::new();
        let mut module_spans = HashMap::new();
        self.warnings.clear();
        self.implicit_discrete_ports =
            interconnect::implicitly_discrete_ports(source, &self.disciplines);
        let defaulted = default_discipline::declare_default_disciplines(
            source,
            &self.disciplines,
            &self.implicit_discrete_ports,
        );
        let source = defaulted.as_ref().unwrap_or(source);
        // Elaboration flattens all analog bodies into one evaluation. A
        // digital edge in one child also replays its parent and siblings.
        self.mixed_replay = source.items.iter().any(|item| match item {
            Item::Module(module) | Item::ConnectModule(module) => module.has_digital_content(),
            _ => false,
        });
        self.connect_modules = source
            .items
            .iter()
            .filter_map(|item| match item {
                Item::ConnectModule(module) => Some(module.name.clone()),
                _ => None,
            })
            .collect();

        // Second pass: analyze modules in declaration order while applying
        // the file-scoped default-transition and default-discipline settings.
        let mut default_transition = Self::SIMULATOR_DEFAULT_TRANSITION;
        let mut default_discipline: Option<SmolStr> = None;
        for item in &source.items {
            if let Item::DefaultDiscipline(directive) = item {
                // The discrete default the mixed-signal ports take: a
                // continuous directive replaces it with none, so a `reg`
                // port falls back to `logic`.
                if directive.qualifier.is_none() {
                    default_discipline = directive.discipline.clone();
                }
                if let Some(name) = &directive.discipline {
                    match self.disciplines.get_discipline(name) {
                        None => {
                            return Err(CompileError::Semantic(SemanticError::new(
                                SemanticErrorKind::UndefinedDiscipline(name.to_string()),
                                directive.span,
                            )));
                        }
                        Some(discipline)
                            if discipline.domain != crate::disciplines::Domain::Discrete =>
                        {
                            if directive.qualifier.is_some() {
                                return Err(CompileError::Semantic(SemanticError::new(
                                    SemanticErrorKind::InvalidExpression(format!(
                                        "qualified `default_discipline requires a discrete discipline, found '{name}'"
                                    )),
                                    directive.span,
                                )));
                            }
                            default_discipline = None;
                        }
                        Some(_) => {}
                    }
                }
            } else if let Item::DefaultTransition(directive) = item {
                let Some(value) = Self::eval_const_with(&directive.value, &HashMap::new()) else {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidAnalogOperator(
                            "`default_transition` requires a numeric constant expression".into(),
                        ),
                        directive.span,
                    )));
                };
                if !value.is_finite() || value < 0.0 {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidAnalogOperator(format!(
                            "`default_transition` must be finite and non-negative, got {value}"
                        )),
                        directive.span,
                    )));
                }
                default_transition = value;
            } else if let Item::Module(module) = item {
                if let Some(first_defined) = module_spans.insert(module.name.clone(), module.span) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::DuplicateSymbol {
                            name: module.name.clone(),
                            first_defined,
                        },
                        module.span,
                    )));
                }
                if module
                    .reference_sources
                    .as_ref()
                    .is_some_and(|sources| sources.design.is_some())
                    && module.reference_context.is_none()
                {
                    continue;
                }
                self.symbols = SymbolTable::new();
                self.errors.clear();
                self.refused_declarations.clear();
                self.user_functions.clear();
                self.guard_stack.clear();
                self.region_stack.clear();
                self.region_stack.push(Vec::new());
                self.subst_stack.clear();
                self.function_side_effects.clear();
                self.inout_writes.clear();
                self.local_counter = 0;
                self.next_analog_site = 0;
                self.param_consts.clear();
                self.external_parameter_names.clear();
                self.exact_parameter_constants = Default::default();
                self.invariant_consts.clear();
                self.digital_selector_constants = Default::default();
                self.array_bound_shadows.clear();
                self.inline_stack.clear();
                self.runtime_loop_depth = 0;
                self.loop_contributions = None;
                self.dynamic_analog_operator_guard_depth = 0;
                self.varying_guard = None;
                self.current_default_transition = default_transition;
                self.parameter_arrays.clear();
                self.next_noise_process = 0;
                self.ac_stimuli.clear();

                match self.analyze_module(module, default_transition) {
                    // A default type is not an instance. For example, a
                    // scalar default can be indexed if every active use
                    // supplies a vector. Only pay for a concrete hierarchy
                    // if checking the generic declaration actually failed.
                    Err(_)
                        if !require_instances
                            && (!module.type_parameters.is_empty()
                                || module.has_elaboration_tasks())
                            && module.reference_sources.is_none()
                            && selected.is_some_and(|name| name != module.name.as_str()) =>
                    {
                        return self.analyze_prepared(input, selected, true);
                    }
                    Ok(mut analyzed) => {
                        analyzed.default_discipline = default_discipline.clone();
                        modules.insert(module.name.clone(), analyzed);
                    }
                    // Diagnostics recorded before the error that stopped the
                    // module (an undeclared name, say) come first: the stop
                    // may be their consequence.
                    Err(e) => {
                        let cause = if self.errors.is_empty() {
                            e
                        } else {
                            let mut errors: Vec<CompileError> = std::mem::take(&mut self.errors)
                                .into_iter()
                                .map(CompileError::Semantic)
                                .collect();
                            errors.push(e);
                            CompileError::multiple(errors)
                        };
                        if let Some(root) = selected
                            && (root == module.name || module.reference_context.is_some())
                        {
                            return Err(crate::canonical_ir::digital_lower::with_scope_guards(
                                cause,
                                module,
                                root,
                                module.reference_context.as_deref().unwrap_or_default(),
                            ));
                        }
                        return Err(cause);
                    }
                }
            }
        }

        // Third pass: the clause 7 connect specification. It runs after the
        // discipline database is populated, because every check it makes is
        // against a discipline, and after the modules because a `connect`
        // statement's diagnostics are less useful than a broken module's.
        let connect_rules = crate::connect::build_connect_rule_table(source, &self.disciplines)
            .map_err(|error| {
                let span = error.span().unwrap_or_else(|| connect_rules_span(source));
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::ConnectRules(Box::new(error)),
                    span,
                ))
            })?;

        self.warnings.sort_by_key(|warning| warning.span.start);
        Ok(AnalyzedFile {
            source: source.clone(),
            source_specialization: Vec::new(),
            selected_root: selected.map(Into::into),
            deferred_hierarchy: false,
            disciplines: self.disciplines.clone(),
            modules,
            warnings: std::mem::take(&mut self.warnings),
            connect_rules,
            connection_configuration: None,
            discard_output_tasks: self.discard_output_tasks,
            icarus_extensions: self.icarus_extensions,
            recursive_module_limit: self.recursive_module_limit,
            limexp: self.limexp,
            terminal_charges: false,
            discipline_resolution: Default::default(),
        })
    }

    /// Record a non-fatal finding once per source site.
    ///
    /// Static loop unrolling and analog-function inlining re-walk the same
    /// statements, so a repeat of an identical code and span is the same
    /// construct seen twice, not a second occurrence in the source.
    fn warn(&mut self, code: &'static str, message: String, span: Span) {
        self.warn_listing(code, message, span, Vec::new());
    }

    /// [`Self::warn`], for a finding that lists further sites by name.
    fn warn_listing(
        &mut self,
        code: &'static str,
        message: String,
        span: Span,
        sites: Vec<SemanticWarningSite>,
    ) {
        if self
            .warnings
            .iter()
            .any(|warning| warning.code == code && warning.span == span)
        {
            return;
        }
        self.warnings.push(SemanticWarning {
            code,
            message,
            span,
            sites,
        });
    }

    /// Inspect the physical declaration closure without analyzing module bodies.
    pub(crate) fn physical_definitions(
        mut self,
        source: &SourceFile,
    ) -> CompileResult<DisciplineDb> {
        self.register_physical_definitions(source)?;
        Ok(self.disciplines)
    }

    pub(crate) fn connection_definitions(
        mut self,
        source: &SourceFile,
    ) -> CompileResult<(DisciplineDb, crate::connect::ConnectRuleTable)> {
        self.register_physical_definitions(source)?;
        let rules = crate::connect::build_connect_rule_table(source, &self.disciplines).map_err(
            |error| {
                let span = error.span().unwrap_or_else(|| connect_rules_span(source));
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::ConnectRules(Box::new(error)),
                    span,
                ))
            },
        )?;
        Ok((self.disciplines, rules))
    }

    fn register_physical_definitions(&mut self, source: &SourceFile) -> CompileResult<()> {
        let mut declared = HashSet::new();
        for item in &source.items {
            if let Item::Nature(nature) = item {
                if !declared.insert(nature.name.as_str()) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Nature '{}' is declared twice; remove one declaration or rename it.",
                            nature.name
                        )),
                        nature.span,
                    )));
                }
                self.register_nature(nature)?;
            }
        }
        // Calculus relationships can refer forward, including the reciprocal
        // Current/Charge and Voltage/Flux declarations in disciplines.vams.
        for item in &source.items {
            if let Item::Nature(definition) = item {
                let nature = &self.disciplines.natures[definition.name.as_str()];
                for (attribute, target) in [
                    ("idt_nature", &nature.idt_nature),
                    ("ddt_nature", &nature.ddt_nature),
                ] {
                    if let Some(target) = target
                        && self.disciplines.get_nature(target).is_none()
                    {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::UnsupportedFeature(format!(
                                "The {attribute} of nature '{}' names nature '{target}', which is \
                                 not declared; declare it first.",
                                definition.name
                            )),
                            definition.span,
                        )));
                    }
                }
                if let Some(base) = nature
                    .base
                    .as_deref()
                    .and_then(|name| self.disciplines.get_nature(name))
                {
                    for (attribute, target, inherited) in [
                        ("idt_nature", &nature.idt_nature, &base.idt_nature),
                        ("ddt_nature", &nature.ddt_nature, &base.ddt_nature),
                    ] {
                        let target = target.as_deref().unwrap_or(&nature.name);
                        let inherited = inherited.as_deref().unwrap_or(&base.name);
                        if self.disciplines.nature_base(target)
                            != self.disciplines.nature_base(inherited)
                        {
                            return Err(CompileError::Semantic(SemanticError::new(
                                SemanticErrorKind::UnsupportedFeature(format!(
                                    "The {attribute} of derived nature '{}' must have the same \
                                     base nature as '{inherited}'.",
                                    definition.name
                                )),
                                definition.span,
                            )));
                        }
                    }
                }
            }
        }
        for item in &source.items {
            if let Item::Discipline(discipline) = item {
                self.register_discipline(discipline)?;
            }
        }
        Ok(())
    }

    fn register_nature(&mut self, nature: &NatureDef) -> CompileResult<()> {
        let mut ancestor = nature.base.as_deref();
        let mut depth = 0;
        while let Some(name) = ancestor {
            if name == nature.name || depth >= self.disciplines.natures.len() {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "Nature '{}' derives from itself through its base natures; break the \
                         cycle.",
                        nature.name
                    )),
                    nature.span,
                )));
            }
            depth += 1;
            ancestor = self
                .disciplines
                .get_nature(name)
                .and_then(|nature| nature.base.as_deref());
        }
        let base = nature
            .base
            .as_deref()
            .map(|base| {
                self.disciplines.get_nature(base).ok_or_else(|| {
                    CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Nature '{}' derives from '{}', which is not declared; declare the \
                             base nature first.",
                            nature.name, base
                        )),
                        nature.span,
                    ))
                })
            })
            .transpose()?;

        let access = nature
            .access
            .as_ref()
            .map(|s| s.to_string())
            .or_else(|| base.map(|base| base.access.clone()))
            .ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::MissingAttribute(format!(
                        "access for nature '{}'",
                        nature.name
                    )),
                    nature.span,
                ))
            })?;
        if let Some(base) = base
            && access != base.access
        {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Derived nature '{}' cannot change the access function '{}' it inherits; \
                     declare a new nature instead.",
                    nature.name, base.access
                )),
                nature.span,
            )));
        }
        if base.is_some() && nature.units.is_some() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Derived nature '{}' cannot change the units it inherits; declare a new nature \
                     instead.",
                    nature.name
                )),
                nature.span,
            )));
        }
        let units = nature
            .units
            .as_ref()
            .map(|s| s.to_string())
            .or_else(|| base.map(|base| base.units.clone()))
            .ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::MissingAttribute(format!(
                        "units for nature '{}'",
                        nature.name
                    )),
                    nature.span,
                ))
            })?;
        let abstol = if let Some(expression) = &nature.abstol {
            Self::eval_const_with(expression, &HashMap::new())
                .filter(|value| value.is_finite() && *value >= 0.0)
                .ok_or_else(|| {
                    CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "The abstol of nature '{}' must be a real constant of zero or more.",
                            nature.name
                        )),
                        expression.span(),
                    ))
                })?
        } else {
            base.map(|base| base.abstol).ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::MissingAttribute(format!(
                        "abstol for nature '{}'",
                        nature.name
                    )),
                    nature.span,
                ))
            })?
        };

        let mut attributes = base.map(|base| base.attributes.clone()).unwrap_or_default();
        for (name, value) in &nature.attributes {
            match value {
                // A text attribute has no numeric value to read.
                Expression::StringLit(_) => {}
                value => {
                    let value = Self::eval_const_with(value, &HashMap::new()).ok_or_else(|| {
                        CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidExpression(format!(
                                "The value of attribute '{name}' of nature '{}' must be a \
                                 constant.",
                                nature.name
                            )),
                            value.span(),
                        ))
                    })?;
                    attributes.insert(name.to_string(), value);
                }
            }
        }
        self.disciplines.add_nature(Nature {
            name: nature.name.to_string(),
            base: nature.base.as_ref().map(ToString::to_string),
            units,
            abstol,
            declared_abstol: nature.abstol.is_some() || base.is_some_and(|n| n.declared_abstol),
            attributes,
            access,
            idt_nature: nature
                .idt_nature
                .as_ref()
                .map(|s| s.to_string())
                .or_else(|| base.and_then(|base| base.idt_nature.clone())),
            ddt_nature: nature
                .ddt_nature
                .as_ref()
                .map(|s| s.to_string())
                .or_else(|| base.and_then(|base| base.ddt_nature.clone())),
            span: Some(nature.span),
        });
        Ok(())
    }

    fn register_discipline(&mut self, discipline: &DisciplineDef) -> CompileResult<()> {
        for nature_name in [discipline.potential.as_ref(), discipline.flow.as_ref()]
            .into_iter()
            .flatten()
        {
            if self.disciplines.get_nature(nature_name).is_none() {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UndefinedDiscipline(format!(
                        "discipline '{}' references unknown nature '{}'",
                        discipline.name, nature_name
                    )),
                    discipline.span,
                )));
            }
        }

        let domain = match discipline.domain.unwrap_or(DomainKind::Continuous) {
            DomainKind::Continuous => Domain::Continuous,
            DomainKind::Discrete => Domain::Discrete,
        };
        let potential = self.overridden_nature(discipline, false)?;
        let flow = self.overridden_nature(discipline, true)?;
        self.disciplines.add_discipline(Discipline {
            name: discipline.name.to_string(),
            domain,
            potential,
            flow,
            span: Some(discipline.span),
        });
        Ok(())
    }

    /// The nature `discipline` binds to its flow (or potential). Where the
    /// discipline overrides attributes of it (LRM 2.4 section 3.6.2.5), a
    /// nature derived from the bound one with those attributes, named
    /// `discipline.flow`, so every reader of the discipline's nature sees the
    /// override.
    fn overridden_nature(
        &mut self,
        discipline: &DisciplineDef,
        flow: bool,
    ) -> CompileResult<Option<String>> {
        let (bound, quantity) = if flow {
            (discipline.flow.as_ref(), "flow")
        } else {
            (discipline.potential.as_ref(), "potential")
        };
        let overrides: Vec<_> = discipline
            .overrides
            .iter()
            .filter(|item| item.flow == flow)
            .collect();
        let Some(first) = overrides.first() else {
            return Ok(bound.map(ToString::to_string));
        };
        let refuse = |message: String, span: Span| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(message),
                span,
            ))
        };
        let Some(base) = bound.and_then(|name| self.disciplines.get_nature(name)) else {
            return Err(refuse(
                format!(
                    "Discipline '{}' overrides an attribute of its {quantity} nature, but binds \
                     no {quantity} nature. Bind one with `{quantity} <nature>;` first.",
                    discipline.name
                ),
                first.span,
            ));
        };
        let mut nature = base.clone();
        nature.name = format!("{}.{quantity}", discipline.name);
        nature.base = Some(base.name.clone());
        nature.span = Some(discipline.span);
        for item in overrides {
            match item.attribute.as_str() {
                "access" | "idt_nature" | "ddt_nature" => {
                    return Err(refuse(
                        format!(
                            "A discipline cannot override the {} of a nature. Declare a nature \
                             with the {} you need and bind it instead.",
                            item.attribute, item.attribute
                        ),
                        item.span,
                    ));
                }
                "units" => match &item.value {
                    Expression::StringLit(units) => nature.units = units.value.to_string(),
                    other => {
                        return Err(refuse(
                            "The units of a nature are a string, such as \"V\".".into(),
                            other.span(),
                        ));
                    }
                },
                attribute => {
                    let value = Self::eval_const_with(&item.value, &HashMap::new())
                        .filter(|value| value.is_finite())
                        .ok_or_else(|| {
                            refuse(
                                format!(
                                    "The value discipline '{}' gives {quantity}.{attribute} \
                                     must be a finite constant.",
                                    discipline.name
                                ),
                                item.value.span(),
                            )
                        })?;
                    if attribute == "abstol" {
                        if value < 0.0 {
                            return Err(refuse(
                                format!(
                                    "An abstol cannot be negative, but discipline '{}' sets \
                                     {quantity}.abstol to {value}.",
                                    discipline.name
                                ),
                                item.value.span(),
                            ));
                        }
                        nature.abstol = value;
                        nature.declared_abstol = true;
                    } else {
                        nature.attributes.insert(attribute.to_string(), value);
                    }
                }
            }
        }
        let name = nature.name.clone();
        self.disciplines.add_nature(nature);
        Ok(Some(name))
    }

    /// The value of `net.potential.attribute` or `net.flow.attribute` (LRM
    /// 2.4 section 5.5.3): the attribute of the nature the net's discipline
    /// binds.
    fn nature_attribute_value(&self, call: &SystemFunction) -> CompileResult<Expression> {
        let refuse = |message: String| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(message),
                call.span,
            ))
        };
        let [
            Expression::Identifier(net),
            Expression::StringLit(quantity),
            Expression::StringLit(attribute),
        ] = call.args.as_slice()
        else {
            return Err(refuse("A nature attribute reference is malformed.".into()));
        };
        let resolved = self.resolve_substituted_name(&net.name);
        let discipline = match self.symbols.lookup(&resolved) {
            Some(symbol)
                if matches!(
                    symbol.kind,
                    SymbolKind::Node | SymbolKind::Port | SymbolKind::Branch
                ) =>
            {
                symbol
                    .attrs
                    .discipline
                    .clone()
                    .unwrap_or_else(|| "electrical".into())
            }
            _ => {
                return Err(refuse(format!(
                    "'{}' is not a net or a branch, so it has no {} attributes to read.",
                    net.name, quantity.value
                )));
            }
        };
        let nature = self
            .disciplines
            .get_discipline(&discipline)
            .and_then(|discipline| {
                if quantity.value == "flow" {
                    discipline.flow.as_deref()
                } else {
                    discipline.potential.as_deref()
                }
            })
            .and_then(|name| self.disciplines.get_nature(name))
            .ok_or_else(|| {
                refuse(format!(
                    "The discipline '{discipline}' of '{}' binds no {} nature.",
                    net.name, quantity.value
                ))
            })?;
        let value = match attribute.value.as_str() {
            "abstol" => nature.abstol,
            "access" | "idt_nature" | "ddt_nature" | "units" => {
                return Err(refuse(format!(
                    "The {} of a nature has no numeric value to read; only abstol and the \
                     numeric attributes a nature declares can be read this way.",
                    attribute.value
                )));
            }
            other => *nature.attributes.get(other).ok_or_else(|| {
                refuse(format!(
                    "Nature '{}' has no attribute '{other}'.",
                    nature.name
                ))
            })?,
        };
        Ok(Self::number_expr(value, call.span))
    }

    fn require_discipline(&self, name: &str, span: Span) -> CompileResult<()> {
        if self.disciplines.get_discipline(name).is_none() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UndefinedDiscipline(name.to_string()),
                span,
            )));
        }
        Ok(())
    }

    fn bind_declaration_scope(&mut self, module: &Module) -> HashSet<SmolStr> {
        self.current_time_scale = module.time_scale;
        self.digital_selector_constants = DigitalConstants::from_module(module);
        self.user_functions = module
            .functions
            .iter()
            .map(|f| (f.name.clone(), f.clone()))
            .collect();
        self.ordered_functions = function_effects::ordered_functions(module, self.limexp);
        self.function_arrays.clear();
        self.function_array_dependencies.clear();
        self.module_language = module.language;
        self.live_event_tolerances = module.attributes.iter().any(|attribute| {
            attribute.name == "rspice_vams_2023_event_tolerances" && attribute.value.is_none()
        });
        self.input_variables.clear();
        for port in &module.port_declarations {
            if port.direction == PortDirection::Input
                && matches!(port.net_type, Some(PortNetType::Variable(_)))
            {
                self.input_variables.extend(port.names.iter().cloned());
            }
        }
        self.digital_function_names = module
            .digital_routines
            .iter()
            .filter(|routine| routine.is_function())
            .map(|routine| routine.name.clone())
            .collect();
        let param_names: std::collections::HashSet<SmolStr> =
            module.parameters.iter().map(|p| p.name.clone()).collect();
        self.external_parameter_names.extend(
            module
                .parameters
                .iter()
                .map(|parameter| (parameter.name.to_ascii_lowercase(), parameter.name.clone())),
        );
        for alias in &module.aliasparams {
            if param_names.contains(&alias.target) {
                self.external_parameter_names
                    .insert(alias.alias.to_ascii_lowercase(), alias.target.clone());
            }
        }
        param_names
    }

    fn analyze_module(
        &mut self,
        module: &Module,
        default_transition: f64,
    ) -> CompileResult<AnalyzedModule> {
        crate::compile_stack::reading_module(&module.name, module.span);
        if let Some((span, detail)) = module.typed_packed_error.as_deref() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(detail.clone()),
                *span,
            )));
        }
        self.sv_types = module.sv_types.clone();
        if let Some(types) = &self.sv_types {
            types.check_net_types(module)?;
        }
        self.modport_inputs = module.modport_inputs.clone();
        let enums = crate::canonical_ir::digital_lower::validate_enums(module)?;
        self.sv_word_layouts = packages::aggregates::word_layouts(module, &enums)?;
        let substituted = string_parameters::substituted(module)?;
        let module = substituted.as_ref().unwrap_or(module);
        self.string_parameter_values = string_parameters::closed_values(module)?;
        self.noise_resources.clone_from(&module.noise_resources);
        self.noise_file_error = None;
        self.string_table = vec![SmolStr::default()];
        let original_source = module;
        self.in_connect_module = self.connect_modules.contains(&module.name);
        let (expanded, mut physical_nodes) = node_vectors::declarations(module, &self.disciplines)?;
        for (name, reference) in &module.foreign_physical {
            if matches!(reference.kind, ForeignPhysicalKind::Node { is_port: true }) {
                physical_nodes
                    .external_ports
                    .extend(physical_nodes.reference_lanes(name, false));
            }
        }
        self.physical_nodes = physical_nodes.clone();
        self.physical_selectors.borrow_mut().clear();
        self.analog_genvar_iterations = 0;
        let module = expanded.as_ref();
        let event_lowering = module
            .has_digital_content()
            .then(|| analog_events::lower(module, self.connect_modules.contains(&module.name)))
            .transpose()?;
        self.assignment_events = analog_events::AssignmentEvents::new(event_lowering.as_ref());
        let module = event_lowering
            .as_ref()
            .map_or(module, |lowered| &lowered.module);
        let param_names = self.bind_declaration_scope(module);
        if self.limexp == crate::LimexpMode::Strict {
            for parameter in module.parameters.iter().chain(&module.localparams) {
                self.check_parameter_limexp(parameter)?;
            }
            for instance in &module.instances {
                for assignment in &instance.parameters {
                    self.check_setup_limexp(&assignment.value)?;
                }
            }
        }
        let mut analyzed = AnalyzedModule {
            elaboration_warnings: Vec::new(),
            coupled_laplace_sites: Default::default(),
            physical_nodes,
            hierarchical_connections: false,
            name: module.name.clone(),
            default_transition,
            default_discipline: None,
            qualified_disciplines: None,
            noise_process_count: 0,
            ac_stimuli: Default::default(),
            noise_file_error: None,
            table_resources: module.noise_resources.clone(),
            noise_branches: Default::default(),
            ports: Vec::new(),
            formal_ports: Vec::new(),
            parameters: Vec::new(),
            parameter_locals: Default::default(),
            param_aliases: Vec::new(),
            variables: Vec::new(),
            event_state_variables: Vec::new(),
            analog_system_calls: Vec::new(),
            placed_variables: Default::default(),
            switch_branch_variables: Vec::new(),
            private_switches: Vec::new(),
            branches: Vec::new(),
            contributions: Vec::new(),
            statements: Vec::new(),
            prologue_statements: Vec::new(),
            body: Vec::new(),
            analog_site_count: 0,
            internal_nodes: Vec::new(),
            connected_tolerances: HashMap::new(),
            ground_nodes: Vec::new(),
            external_leaves: Vec::new(),
            hoisted_ports: Vec::new(),
            node_aliases: Vec::new(),
            arrays: HashMap::new(),
            symbol_table: SymbolTable::new(),
            digital: AnalyzedDigital::default(),
            discrete_inputs: Vec::new(),
            discrete_reads: Vec::new(),
            discrete_bindings: HashMap::new(),
            discrete_selections: Vec::new(),
            discrete_edges: Vec::new(),
            analog_drivers: Vec::new(),
            discrete_event_reads: Vec::new(),
            discrete_event_captures: Vec::new(),
        };
        // Evaluation statements accumulate in a local sink so loop bodies
        // can recurse into their own sinks without aliasing the module
        let mut statements: Vec<AnalyzedStatement> = Vec::new();
        self.in_analog_initial = false;
        self.node_aliases.clear();
        self.implicit_integrators.clear();
        self.arrays.clear();
        self.prepare_array_storage_names(module);
        self.discrete_validity.clear();
        self.discrete_reads.clear();
        self.discrete_projection = Default::default();
        self.digital_edges.clear();
        self.mixed_event_writes.clear();
        self.analog_owned_ports.clear();
        self.event_reads.clear();
        self.task_vars.clear();
        self.task_resets.clear();
        self.block_initializers.clear();
        self.monitors = monitors::Monitors::default();
        self.has_output_strings = false;
        self.parameter_only_values.clear();
        self.parameter_only_arrays.get_mut().clear();
        self.array_derived_scalars.clear();
        self.instance_string_slot = None;
        if module.reserved_identifiers.contains("$simparam$str") {
            let mut slot = SmolStr::new_static("$rspice$instance");
            let mut n = 0;
            while module.reserved_identifiers.contains(&slot) {
                n += 1;
                slot = format!("$rspice$instance{n}").into();
            }
            self.define_symbol(Symbol {
                name: slot.clone(),
                kind: SymbolKind::Parameter,
                value_type: ValueType::Integer,
                span: module.span,
                attrs: Default::default(),
            })?;
            self.instance_string_slot = Some((slot, false));
        }

        self.module_regs = module
            .digital_variables
            .iter()
            .filter(|declaration| {
                matches!(
                    declaration.kind,
                    crate::ast::DigitalVariableKind::Reg
                        | crate::ast::DigitalVariableKind::Integral(_)
                )
            })
            .flat_map(|declaration| &declaration.items)
            .map(|item| item.name.clone())
            .collect();

        // Phase 1: Collect port names from module header
        let port_names: Vec<SmolStr> = module.ports.iter().map(|p| p.name.clone()).collect();

        // Phase 2: Process port declarations to get direction and discipline
        let mut port_info: HashMap<SmolStr, (PortDirection, Option<SmolStr>)> = HashMap::new();
        let mut declared_ports: HashMap<SmolStr, Span> = HashMap::new();
        for decl in &module.port_declarations {
            if let Some(discipline) = &decl.discipline {
                self.require_discipline(discipline, decl.span)?;
            }
            for name in &decl.names {
                if let Some(first_defined) = declared_ports.get(name) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::DuplicateSymbol {
                            name: name.clone(),
                            first_defined: *first_defined,
                        },
                        decl.span,
                    )));
                }
                declared_ports.insert(name.clone(), decl.span);
                port_info.insert(name.clone(), (decl.direction, decl.discipline.clone()));
            }
        }

        // Phase 3: Resolve all declarations before allocating nodes. Ground
        // qualifies a net; it must not lose to an earlier discipline declaration
        // or overwrite that declaration with an implicit electrical discipline.
        let mut net_disciplines: HashMap<SmolStr, SmolStr> = port_info
            .iter()
            .filter_map(|(name, (_, discipline))| {
                discipline
                    .clone()
                    .map(|discipline| (name.clone(), discipline))
            })
            .collect();
        let mut ground_names = std::collections::HashSet::new();
        for net in &module.nets {
            if let Some(discipline) = &net.discipline {
                self.require_discipline(discipline, net.span)?;
            }
            for name in &net.names {
                if let Some(discipline) = &net.discipline {
                    if let Some(previous) = net_disciplines.insert(name.clone(), discipline.clone())
                        && previous != *discipline
                    {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::IncompatibleDisciplines(
                                previous.to_string(),
                                discipline.to_string(),
                            ),
                            net.span,
                        )));
                    }
                }
                if net.is_ground {
                    ground_names.insert(name.clone());
                }
            }
        }
        for net in module.digital_nets.iter().filter(|net| net.kind.is_real()) {
            for item in &net.items {
                if let Some(discipline) = net_disciplines.get(&item.name)
                    && self
                        .disciplines
                        .get_discipline(discipline)
                        .is_some_and(|discipline| discipline.domain != Domain::Discrete)
                {
                    return Err(SemanticError::new(
                        SemanticErrorKind::InvalidExpression(format!(
                            "Real net '{}' needs a discrete discipline, but '{}' is continuous; \
                             use a discrete discipline such as `logic`, or declare the net \
                             `wreal`.",
                            item.name, discipline
                        )),
                        item.span,
                    )
                    .into());
                }
            }
        }
        for net in module.nets.iter().filter(|net| net.is_ground) {
            for name in &net.names {
                // Preserve the existing shorthand `ground g;` for undeclared
                // electrical nets, while inheriting every explicit discipline.
                let discipline = net_disciplines
                    .get(name)
                    .map_or("electrical", |d| d.as_str());
                if self
                    .disciplines
                    .get_discipline(discipline)
                    .is_some_and(|discipline| {
                        discipline.domain != crate::disciplines::Domain::Continuous
                    })
                {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidNodeReference {
                            name: name.clone(),
                            kind:
                                "discrete net declared as ground (requires a continuous discipline)"
                                    .into(),
                        },
                        net.span,
                    )));
                }
                if port_names.contains(name) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Port '{name}' is declared ground, which a module port cannot be; \
                             connect the port to ground where the module is instantiated."
                        )),
                        net.span,
                    )));
                }
            }
        }

        // Phase 4: Define ports in symbol table FIRST
        for port_name in &port_names {
            if !port_info.contains_key(port_name) {
                let span = module
                    .ports
                    .iter()
                    .find(|port| &port.name == port_name)
                    .map_or(module.span, |port| port.span);
                self.warn(
                    PORT_WITHOUT_DIRECTION_CODE,
                    format!(
                        "Port '{port_name}' has no direction, so it is read as inout; declare \
                         it input, output or inout"
                    ),
                    span,
                );
            }
            let (direction, discipline) = port_info
                .get(port_name)
                .cloned()
                .unwrap_or((PortDirection::Inout, None));

            let disc_name = net_disciplines
                .get(port_name)
                .cloned()
                .or(discipline)
                .unwrap_or_else(|| "electrical".into());

            let disc = self.disciplines.get_discipline(&disc_name).ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UndefinedDiscipline(disc_name.to_string()),
                    module.span,
                ))
            })?;
            let potential = disc.potential.as_ref().map(|s| SmolStr::from(s.as_str()));
            let flow = disc.flow.as_ref().map(|s| SmolStr::from(s.as_str()));
            let sensitivity = port_attributes::port_sensitivity(module, port_name)?;

            analyzed.ports.push(AnalyzedPort {
                name: port_name.clone(),
                direction,
                discipline: disc_name.clone(),
                nature_potential: potential,
                nature_flow: flow,
                supply_sensitivity: sensitivity.supply,
                ground_sensitivity: sensitivity.ground,
                coerced_from_input: false,
                floating_output: false,
            });

            self.define_symbol(Symbol {
                name: port_name.clone(),
                kind: SymbolKind::Port,
                value_type: ValueType::NatureAccess,
                span: module
                    .ports
                    .iter()
                    .find(|port| &port.name == port_name)
                    .map_or(module.span, |port| port.span),
                attrs: SymbolAttrs {
                    direction: Some(direction),
                    discipline: Some(disc_name),
                    ..Default::default()
                },
            })?;
        }

        // Phase 5: Define internal and ground nodes (nets that aren't ports)
        let mut internal_node_idx = 0usize;
        for net in &module.nets {
            for name in &net.names {
                // Skip if already defined as a port
                if self.symbols.lookup_local(name).is_some() {
                    continue;
                }

                let discipline = net_disciplines
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| "electrical".into());
                if ground_names.contains(name) {
                    // Ground nets reference the global reference node and
                    // must not consume an internal node slot.
                    self.define_symbol(Symbol {
                        name: name.clone(),
                        kind: SymbolKind::Node,
                        value_type: ValueType::NatureAccess,
                        span: net.span,
                        attrs: SymbolAttrs {
                            discipline: Some(discipline.clone()),
                            is_ground: true,
                            ..Default::default()
                        },
                    })?;
                    analyzed.ground_nodes.push(name.clone());
                    continue;
                }

                if self
                    .disciplines
                    .get_discipline(&discipline)
                    .is_some_and(|discipline| discipline.domain == Domain::Discrete)
                {
                    self.define_symbol(Symbol {
                        name: name.clone(),
                        kind: SymbolKind::Node,
                        value_type: ValueType::NatureAccess,
                        span: net.span,
                        attrs: SymbolAttrs {
                            discipline: Some(discipline.clone()),
                            ..Default::default()
                        },
                    })?;
                    continue;
                }

                // Define as internal node
                self.define_symbol(Symbol {
                    name: name.clone(),
                    kind: SymbolKind::Node,
                    value_type: ValueType::NatureAccess,
                    span: net.span,
                    attrs: SymbolAttrs {
                        discipline: Some(discipline.clone()),
                        is_internal: true,
                        ..Default::default()
                    },
                })?;

                // Add to analyzed internal nodes
                analyzed.internal_nodes.push(AnalyzedInternalNode {
                    is_state: false,
                    laplace_abstol: None,
                    name: name.clone(),
                    discipline: discipline.clone(),
                    index: internal_node_idx,
                });
                internal_node_idx += 1;
            }
        }

        // Phase 6: Named branch declarations
        for branch in &module.branches {
            self.validate_node(&branch.pos, branch.span)?;
            if !branch.neg.is_empty() {
                self.validate_node(&branch.neg, branch.span)?;
            }
            self.validate_distinct_branch_nodes(&branch.pos, &branch.neg, branch.span)?;
            let mut terminal_discipline: Option<&str> = None;
            for terminal in [&branch.pos, &branch.neg] {
                if terminal.is_empty()
                    || is_global_ground_name(terminal)
                    || ground_names.contains(terminal)
                {
                    continue;
                }
                let symbol = self
                    .symbols
                    .lookup(terminal)
                    .expect("validated branch terminal");
                let discipline = symbol.attrs.discipline.as_deref().unwrap_or("electrical");
                if symbol.kind == SymbolKind::Branch
                    || self
                        .disciplines
                        .get_discipline(discipline)
                        .is_none_or(|discipline| discipline.domain != Domain::Continuous)
                {
                    return Err(node_vectors::error(
                        "branch terminals must name continuous nets",
                        branch.span,
                    ));
                }
                if terminal_discipline
                    .is_some_and(|previous| !self.disciplines.are_compatible(previous, discipline))
                {
                    return Err(node_vectors::error(
                        "The two terminals of this branch have incompatible disciplines; give \
                         them compatible ones",
                        branch.span,
                    ));
                }
                terminal_discipline = Some(discipline);
            }
            let discipline_node = if ground_names.contains(&branch.pos) {
                &branch.neg
            } else {
                &branch.pos
            };
            let discipline = self
                .symbols
                .lookup(discipline_node)
                .and_then(|s| s.attrs.discipline.clone())
                .unwrap_or_else(|| "electrical".into());

            if !branch.is_port {
                analyzed.branches.push(AnalyzedBranch {
                    name: branch.name.clone(),
                    pos_node: branch.pos.clone(),
                    neg_node: branch.neg.clone(),
                    discipline: discipline.clone(),
                });
            }

            self.define_symbol(Symbol {
                name: branch.name.clone(),
                kind: SymbolKind::Branch,
                value_type: ValueType::NatureAccess,
                span: branch.span,
                attrs: SymbolAttrs {
                    discipline: Some(discipline),
                    ..Default::default()
                },
            })?;
        }

        // Phase 7: Analyze public and local parameters in source declaration order.
        let parameter_scopes: Vec<_> = module
            .parameters
            .iter()
            .map(|parameter| self.parameter_scope(parameter))
            .collect();
        let parameter_also_model: Vec<_> = module
            .parameters
            .iter()
            .zip(&parameter_scopes)
            .map(|(parameter, scope)| self.parameter_also_model(parameter, *scope))
            .collect();
        let mut canonical_model_storage = module
            .parameters
            .iter()
            .zip(&parameter_scopes)
            .zip(&parameter_also_model)
            .map(|((parameter, scope), also_model)| {
                (
                    parameter.name.clone(),
                    *scope == ParameterScope::Model || *also_model,
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        let mut external_model_storage = canonical_model_storage
            .iter()
            .map(|(name, has_model_storage)| (name.to_ascii_lowercase(), *has_model_storage))
            .collect::<std::collections::HashMap<_, _>>();
        for alias in &module.aliasparams {
            if let Some(has_model_storage) = canonical_model_storage.get(&alias.target) {
                external_model_storage.insert(alias.alias.to_ascii_lowercase(), *has_model_storage);
            }
        }
        // Preserve the first case-sensitive declaration so duplicate names do
        // not perturb dependency order before the symbol-table diagnostic.
        // The same table serves scalar defaults and array bounds.
        let parameter_indices = module.parameters.iter().enumerate().fold(
            HashMap::new(),
            |mut indices, (index, parameter)| {
                indices.entry(parameter.name.clone()).or_insert(index);
                indices
            },
        );
        self.parameter_arrays.extend(
            module
                .parameters
                .iter()
                .chain(&module.localparams)
                .filter(|parameter| !parameter.dimensions.is_empty())
                .map(|parameter| parameter.name.clone()),
        );
        let declarations = parameter_defaults::declaration_order(module);
        let ordered: Vec<_> = declarations
            .iter()
            .map(|&(local, index)| {
                if local {
                    &module.localparams[index]
                } else {
                    &module.parameters[index]
                }
            })
            .collect();
        let all_indices =
            ordered
                .iter()
                .enumerate()
                .fold(HashMap::new(), |mut indices, (index, parameter)| {
                    indices.entry(parameter.name.clone()).or_insert(index);
                    indices
                });
        let errors_before = self.errors.len();
        self.validate_parameter_default_dependencies(
            &ordered,
            &module.aliasparams,
            &all_indices,
            &param_names,
        );
        self.check_parameter_concatenations(&ordered);
        if self.errors.len() > errors_before {
            return Err(self.errors.remove(errors_before).into());
        }
        let parameter_assignments = parameter_assignments::ParameterAssignments::analyze(
            module,
            &self.digital_selector_constants,
            &self.digital_function_names,
        )?;
        let mut localparam_types = Vec::with_capacity(module.localparams.len());
        for localparam in &module.localparams {
            let mut effective = localparam.clone();
            parameter_assignments.prepare(&mut effective);
            localparam_types.push(effective.param_type);
        }
        let mut localparam_defaults = vec![None; module.localparams.len()];
        let mut local_defaults = parameter_defaults::LocalDefaults::default();
        let array_reads = if self.parameter_arrays.is_empty() {
            HashSet::new()
        } else {
            parameter_arrays::default_array_reads(module)
        };
        let array_declarations: Vec<_> = if module
            .localparams
            .iter()
            .any(|parameter| !parameter.dimensions.is_empty())
        {
            ordered
                .iter()
                .map(|declaration| (**declaration).clone())
                .collect()
        } else {
            Vec::new()
        };
        let mut local_arrays = Vec::new();
        let mut refused_parameter_array = false;
        // Array elements whose value only an instance can check.
        let mut array_element_checks = Vec::new();
        for (local, parameter_index) in declarations {
            if local {
                let mut localparam = module.localparams[parameter_index].clone();
                parameter_assignments.prepare(&mut localparam);
                // Standalone Verilog local parameters are immutable at this
                // point. Preserve their elaborated packed values, including
                // X/Z function arguments and instance-sized replications.
                // Mixed numeric defaults can depend on mutable analog slots.
                let packed = if module.language == SourceLanguage::Verilog2005 {
                    parameter_assignments.packed_literal(&localparam)
                } else {
                    parameter_assignments.packed_default(&localparam)
                };
                if let Some(default) = packed {
                    localparam.default = Some(default);
                }
                if let Some(default) = &mut localparam.default {
                    local_defaults.expand_array_arguments(default)?;
                }
                let localparam = &localparam;
                if !localparam.dimensions.is_empty() {
                    let local = self.prepare_localparam_array(
                        localparam,
                        &local_defaults,
                        &array_declarations,
                        &all_indices,
                        &param_names,
                        &mut array_element_checks,
                    )?;
                    if array_reads.contains(&localparam.name)
                        && let Some(initializer) = &local.0.init
                    {
                        self.capture_array_default(localparam, initializer, &mut local_defaults)?;
                    }
                    local_arrays.push(local);
                    continue;
                }
                let default = self.prepare_localparam_default(localparam, module)?;
                if localparam.param_type == ParamType::String {
                    local_defaults.insert_string(localparam.name.clone());
                } else if let Some(default) = &default {
                    let converted =
                        if matches!(default, Expression::Digital(DigitalExpr::FourState(_))) {
                            default.clone()
                        } else {
                            let target = if localparam.type_is_explicit {
                                match localparam.param_type {
                                    ParamType::Real => ValueType::Real,
                                    ParamType::Integer => ValueType::Integer,
                                    ParamType::String => ValueType::String,
                                }
                            } else {
                                self.infer_type(default)?
                            };
                            self.coerce_substitution(default.clone(), target)?
                        };
                    local_defaults.insert(localparam.name.clone(), converted);
                }
                localparam_defaults[parameter_index] = default;
                continue;
            }
            let original = &module.parameters[parameter_index];
            let mut expanded = original.clone();
            parameter_assignments.prepare(&mut expanded);
            expanded.default = expanded
                .default
                .as_ref()
                .map(|value| local_defaults.expand(value))
                .transpose()?;
            for dimension in &mut expanded.dimensions {
                dimension.start = local_defaults.expand(&dimension.start)?;
                dimension.end = local_defaults.expand(&dimension.end)?;
            }
            if let Some(range) = &mut expanded.range {
                local_defaults.expand_range(range)?;
                if !expanded.dimensions.is_empty() {
                    self.normalize_range_operands(range)?;
                }
            }
            // Readonly local dependencies become typed expressions over public
            // slots. They never become independently overridable parameters.
            let param = &expanded;
            let scope = parameter_scopes[parameter_index];
            let also_model = parameter_also_model[parameter_index];
            let is_parameter_array = !param.dimensions.is_empty();
            let mut materialized_array_default = if is_parameter_array {
                param
                    .default
                    .as_ref()
                    .map(|default| {
                        self.materialize_replication_expression(
                            default,
                            max_array_elements(),
                            max_replication_work(),
                            &format!("default of parameter array '{}'", param.name),
                            false,
                        )
                    })
                    .transpose()?
            } else {
                None
            };
            if is_parameter_array {
                materialized_array_default = materialized_array_default
                    .map(|expression| {
                        self.normalize_parameter_array_default(expression, param.param_type)
                    })
                    .transpose()?;
                let errors_before = self.errors.len();
                self.validate_parameter_array_declaration(
                    param,
                    materialized_array_default.as_ref(),
                    parameter_index,
                    &module.parameters,
                    &parameter_indices,
                );
                if self.errors.len() > errors_before {
                    refused_parameter_array = true;
                } else if param.param_type == ParamType::Integer {
                    materialized_array_default = materialized_array_default
                        .map(|expression| self.coerce_integer_parameter_array_default(expression))
                        .transpose()?;
                }
                if self.errors.len() == errors_before {
                    self.check_parameter_array_values(
                        param,
                        materialized_array_default.as_ref(),
                        &param_names,
                        &mut array_element_checks,
                    )?;
                    refused_parameter_array |= self.errors.len() > errors_before;
                }
                if self.errors.len() == errors_before
                    && array_reads.contains(&param.name)
                    && let Some(initializer) = &materialized_array_default
                {
                    self.capture_array_default(param, initializer, &mut local_defaults)?;
                    for alias in module
                        .aliasparams
                        .iter()
                        .filter(|alias| alias.target == param.name)
                    {
                        let value = local_defaults.arrays[&param.name].clone();
                        local_defaults.arrays.insert(alias.alias.clone(), value);
                    }
                }
            }
            if scope == ParameterScope::Model || also_model {
                let default_reads_instance = param.default.as_ref().is_some_and(|expression| {
                    Self::references_parameter_without_model_storage(
                        expression,
                        &canonical_model_storage,
                        &external_model_storage,
                    )
                });
                let shape_reads_instance = param.dimensions.iter().any(|dimension| {
                    [&dimension.start, &dimension.end]
                        .into_iter()
                        .any(|expression| {
                            Self::references_parameter_without_model_storage(
                                expression,
                                &canonical_model_storage,
                                &external_model_storage,
                            )
                        })
                });
                // Range bounds are validation expressions, not part of the
                // model-card value. CMC models legitimately constrain a model
                // parameter against instance geometry (for example XGL <= L).
                // Those bounds are evaluated after instance overrides and do
                // not make the model parameter itself instance-owned.
                //
                // A scalar default that reads instance geometry is legal: in
                // the LRM every parameter belongs to the instance, so a card
                // that leaves it unset takes the default each instance
                // computes from its own geometry (BSIM-CMG's LSP is
                // 0.2 * (L + XL)). Every later default that reads it varies
                // per instance too, so it no longer counts as model storage.
                if default_reads_instance && !is_parameter_array {
                    canonical_model_storage.insert(param.name.clone(), false);
                    external_model_storage.insert(param.name.to_ascii_lowercase(), false);
                    for alias in &module.aliasparams {
                        if alias.target == param.name {
                            external_model_storage.insert(alias.alias.to_ascii_lowercase(), false);
                        }
                    }
                } else if default_reads_instance {
                    let storage = if scope == ParameterScope::Model {
                        "model parameter array"
                    } else {
                        "dual-scope parameter-array model fallback"
                    };
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "{storage} '{}' cannot depend on an instance parameter that has no \
                             model storage; give that parameter model storage or use a constant.",
                            param.name,
                        )),
                        param.span,
                    );
                }
                if shape_reads_instance {
                    let storage = if scope == ParameterScope::Model {
                        "model parameter array"
                    } else {
                        "dual-scope parameter-array model fallback"
                    };
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "The dimensions of {storage} '{}' cannot depend on an instance \
                             parameter that has no model storage; use a constant.",
                            param.name,
                        )),
                        param.span,
                    );
                }
            }
            let value_type = match param.param_type {
                ParamType::Real => ValueType::Real,
                ParamType::Integer => ValueType::Integer,
                ParamType::String => ValueType::String,
            };

            // Resolve the declaration-time value for diagnostics even when
            // the executable default must remain symbolic. Keeping those two
            // concerns separate lets a later array bound be checked through a
            // transitive chain without baking overridable values into code.
            let normalized_default =
                if let Some(default) = parameter_assignments.packed_default(param) {
                    Some(default)
                } else {
                    param
                        .default
                        .as_ref()
                        .filter(|_| !is_parameter_array)
                        .map(|expression| {
                            self.normalize_scalar_parameter_default(param, expression, module)
                        })
                        .transpose()?
                };
            self.exact_parameter_constants
                .retain(param, normalized_default.as_ref());
            if let Some(expr) = &normalized_default
                && let Some(span) = Self::invalid_setup_dependency(expr, true)
            {
                return Err(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The default of parameter '{}' must be resolved before analysis and cannot read probes, time or analysis state.",
                        param.name
                    )),
                    span,
                ).into());
            }
            let declared_default_value = normalized_default
                .as_ref()
                .and_then(|expression| self.eval_const_value(expression));
            let declared_default = declared_default_value
                .and_then(|value| Self::constant_for_declared_type(value, param.param_type))
                .map(ConstantValue::as_f64);

            // Remaining references name runtime dependencies. Exact values
            // with no numeric slots can already have closed this expression;
            // those change only through source specialization.
            let default_depends_on_parameters = normalized_default
                .as_ref()
                .is_some_and(|expression| Self::references_identifiers(expression, &param_names));
            let default = if is_parameter_array || default_depends_on_parameters {
                None
            } else {
                declared_default
            };

            if param.param_type == ParamType::Integer
                && !default_depends_on_parameters
                && let Some(default) = param
                    .default
                    .as_ref()
                    .filter(|_| !is_parameter_array)
                    .and_then(|expression| self.real_operand_of_integer_default(param, expression))
                    .or_else(|| declared_default_value.map(ConstantValue::as_f64))
                && real_to_integer(default).is_err()
            {
                self.record_error_at(
                    SemanticErrorKind::TypeMismatch {
                        expected: "32-bit integer".into(),
                        found: default.to_string(),
                        context: format!("default of parameter '{}'", param.name),
                    },
                    param.span,
                );
            }

            // A string parameter's value sets were checked when its value
            // was closed (`string_parameters`); it has no numeric range.
            if !is_parameter_array
                && param.param_type != ParamType::String
                && let Some(declared_range) = &param.range
            {
                if let Some(set) = declared_range.string_sets.first() {
                    self.record_error_at(
                        SemanticErrorKind::TypeMismatch {
                            expected: "a numeric range".into(),
                            found: "a set of strings".into(),
                            context: format!("range of numeric parameter '{}'", param.name),
                        },
                        set.span,
                    );
                }
                let has_unresolved_constraint = declared_range
                    .bounds
                    .iter()
                    .flat_map(|bound| [bound.lower.as_ref(), bound.upper.as_ref()])
                    .flatten()
                    .chain(declared_range.exclude.iter())
                    .any(|expression| {
                        !Self::references_identifiers(expression, &param_names)
                            && self.eval_const(expression).is_none()
                            && Self::direct_parameter_reference(expression, &param_names).is_none()
                    });
                if has_unresolved_constraint {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(
                            "The ends of a parameter range must be constants or expressions of \
                             other parameters."
                                .into(),
                        ),
                        declared_range.span,
                    );
                }
                let own_name = std::collections::HashSet::from([param.name.clone()]);
                let has_self_referential_constraint = declared_range
                    .bounds
                    .iter()
                    .flat_map(|bound| [bound.lower.as_ref(), bound.upper.as_ref()])
                    .flatten()
                    .chain(declared_range.exclude.iter())
                    .any(|expression| Self::references_identifiers(expression, &own_name));
                if has_self_referential_constraint {
                    self.record_error_at(
                        SemanticErrorKind::CircularDependency(format!(
                            "range of parameter '{}'",
                            param.name
                        )),
                        declared_range.span,
                    );
                }
            }

            // Bounds may refer to later parameters. Resolve their operator
            // types after all scalar parameter symbols have been installed.
            let range = None;

            // Declared defaults can be placeholders outside the allowed range.
            // Validate the final instance after its overrides are installed.
            if let Some(value) = declared_default_value
                .and_then(|value| Self::constant_for_declared_type(value, param.param_type))
            {
                self.param_consts.insert(param.name.clone(), value);
            }

            analyzed.parameters.push(AnalyzedParameter {
                instance_string: None,
                is_given: param.is_given,
                name: param.name.clone(),
                is_public: true,
                scope,
                also_model,
                param_type: param.param_type,
                value_type,
                elaboration_value: if matches!(
                    normalized_default,
                    Some(Expression::Digital(DigitalExpr::FourState(_)))
                ) {
                    None
                } else {
                    parameter_assignments.fixed_value(param)?
                },
                elaboration_given: parameter_assignments.fixed_given(param),
                packed_bounds: parameter_assignments.bounds(&param.name),
                dimensions: param
                    .dimensions
                    .iter()
                    .map(|dimension| AnalyzedParameterDimension {
                        left: dimension.start.clone(),
                        right: dimension.end.clone(),
                        span: dimension.span,
                    })
                    .collect(),
                default,
                default_expr: if is_parameter_array {
                    materialized_array_default
                } else {
                    normalized_default
                        .map(|expression| self.scalar_parameter_expression(expression, value_type))
                        .transpose()?
                },
                range: range.clone(),
                units: param.units.clone(),
                description: param.description.clone(),
            });

            self.define_symbol(Symbol {
                name: param.name.clone(),
                kind: SymbolKind::Parameter,
                value_type,
                span: param.span,
                attrs: SymbolAttrs {
                    range,
                    ..Default::default()
                },
            })?;
        }

        for (parameter, analyzed_parameter) in
            module.parameters.iter().zip(&mut analyzed.parameters)
        {
            if parameter.dimensions.is_empty()
                && parameter.param_type != ParamType::String
                && let Some(range) = &parameter.range
            {
                let mut range = range.clone();
                local_defaults.expand_range(&mut range)?;
                self.normalize_range_operands(&mut range)?;
                self.check_range_arithmetic(parameter, &range, &param_names)?;
                let range = self.parse_range(&range, &param_names);
                if let Some((min, max)) = range
                    .min
                    .zip(range.max)
                    .filter(|(lo, hi)| lo >= hi)
                    .or_else(|| {
                        range
                            .intervals
                            .iter()
                            .find_map(|interval| interval.invalid_constants())
                    })
                {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "the range of parameter '{}' holds no value: it runs from {min} \
                             to {max}; write the lower bound first",
                            parameter.name
                        )),
                        parameter.span,
                    );
                } else if let Some(default) = analyzed_parameter.default
                    && !range.contains(default)
                {
                    self.warn(
                        DEFAULT_OUTSIDE_RANGE_CODE,
                        format!(
                            "The default of parameter '{}', {default}, is outside its range, so \
                             every instance must set it",
                            parameter.name
                        ),
                        parameter.span,
                    );
                }
                analyzed_parameter.range = Some(range.clone());
                if let Some(symbol) = self.symbols.lookup_mut(&parameter.name) {
                    symbol.attrs.range = Some(range);
                }
            }
        }

        // Phase 7b: Parameter aliases (aliasparam). The target must be a
        // declared parameter; the alias name must not collide with any
        // other declaration. The alias enters the symbol table only to
        // reserve its name - it is not a parameter, so the module body
        // cannot reference it and it gets no storage or default.
        for decl in &module.aliasparams {
            let Some(target) = analyzed
                .parameters
                .iter()
                .position(|p| p.name == decl.target)
            else {
                self.record_error_at(
                    SemanticErrorKind::UndeclaredSymbol {
                        name: decl.target.clone(),
                    },
                    decl.span,
                );
                continue;
            };

            self.define_symbol(Symbol {
                name: decl.alias.clone(),
                kind: SymbolKind::ParamAlias,
                value_type: analyzed.parameters[target].value_type,
                span: decl.span,
                attrs: Default::default(),
            })?;

            if !analyzed.parameters[target].dimensions.is_empty() {
                self.parameter_arrays.insert(decl.alias.clone());
            }
            analyzed.param_aliases.push(AnalyzedParamAlias {
                alias: decl.alias.clone(),
                target,
            });
        }

        // A parameter array the declaration validator refused has no storage
        // to build, and nothing after this point can analyze a use of one.
        // Report what the validator found rather than whichever generic
        // storage or initializer error its malformed shape would raise next.
        if refused_parameter_array && !self.errors.is_empty() {
            let errors = std::mem::take(&mut self.errors)
                .into_iter()
                .map(CompileError::Semantic)
                .collect();
            return Err(CompileError::multiple(errors));
        }

        // Parameter arrays share checked numeric storage with variables, but
        // retain parameter symbols so source code can never write their cells.
        let mut parameter_arrays = Self::parameter_array_items(&analyzed, module);
        parameter_arrays.extend(local_arrays);
        for (item, var_type) in &parameter_arrays {
            let storage = self.array_storage_name(&item.name);
            if let Some(layout) =
                self.register_array_variable(item, *var_type, &storage, &mut analyzed)
            {
                analyzed.arrays.insert(storage, layout.clone());
                self.arrays.insert(item.name.clone(), layout);
            }
        }

        if !array_reads.is_empty() {
            self.bind_array_derived_scalars(&ordered);
        }
        // The localparams a string may format have their values by now.
        self.intern_assigned_strings(module)?;

        // Phase 8: Analyze variables
        for var_decl in &module.variables {
            let value_type = match var_decl.var_type {
                VarType::Real => ValueType::Real,
                VarType::Integer => ValueType::Integer,
                VarType::String => ValueType::String,
            };

            for item in &var_decl.items {
                let completes_numeric_port = var_decl.var_type != VarType::String
                    && self
                        .symbols
                        .lookup(&item.name)
                        .is_some_and(|symbol| symbol.kind == SymbolKind::Port);
                if completes_numeric_port {
                    if let Some((direction @ (PortDirection::Input | PortDirection::Inout), _)) =
                        port_info.get(&item.name)
                    {
                        return Err(SemanticError::new(
                            SemanticErrorKind::VariableInputPort {
                                name: item.name.clone(),
                                direction: direction.label(),
                                variable: if var_decl.var_type == VarType::Real {
                                    "real"
                                } else {
                                    "integer"
                                },
                            },
                            item.span,
                        )
                        .into());
                    }
                    if !matches!(port_info.get(&item.name), Some((PortDirection::Output, _))) {
                        return Err(SemanticError::new(
                            SemanticErrorKind::PortWithoutDirection {
                                name: item.name.clone(),
                            },
                            item.span,
                        )
                        .into());
                    }
                    if !item.dimensions.is_empty() {
                        return Err(SemanticError::new(
                            SemanticErrorKind::UnpackedPortArray {
                                name: item.name.clone(),
                            },
                            item.span,
                        )
                        .into());
                    }
                }
                if !item.dimensions.is_empty() {
                    let name = item.name.clone();
                    let storage = self.array_storage_name(&name);
                    if let Some(layout) = self.register_array_variable(
                        item,
                        var_decl.var_type,
                        &storage,
                        &mut analyzed,
                    ) {
                        analyzed.arrays.insert(storage, layout.clone());
                        self.arrays.insert(name.clone(), layout);
                        self.define_symbol(Symbol {
                            name,
                            kind: SymbolKind::Variable,
                            value_type,
                            span: var_decl.span,
                            attrs: Default::default(),
                        })?;
                    }
                    continue;
                }

                analyzed.variables.push(AnalyzedVariable {
                    name: item.name.clone(),
                    var_type: var_decl.var_type,
                    value_type,
                    is_state: false,
                    retains_input: false,
                    is_event_controlled: false,
                    // A numeric module variable the source describes is an
                    // operating-point output.
                    output: (var_decl.var_type != VarType::String)
                        .then(|| {
                            crate::canonical_ir::HirOutputVariable::from_attributes(
                                &var_decl.attributes,
                            )
                        })
                        .flatten(),
                });

                if completes_numeric_port {
                    // Complete the header declaration while retaining duplicate-variable
                    // diagnostics on any later declaration of the same name.
                    let symbol = self.symbols.lookup_mut(&item.name).expect("port exists");
                    symbol.kind = SymbolKind::Variable;
                    symbol.value_type = value_type;
                    symbol.span = item.span;
                } else {
                    self.define_symbol(Symbol {
                        name: item.name.clone(),
                        kind: SymbolKind::Variable,
                        value_type,
                        span: var_decl.span,
                        attrs: Default::default(),
                    })?;
                }
            }
        }

        let module_variable_count = analyzed.variables.len();

        for declaration in &module.genvars {
            for name in &declaration.names {
                self.define_symbol(Symbol {
                    name: name.clone(),
                    kind: SymbolKind::LoopVar,
                    value_type: ValueType::Integer,
                    span: declaration.span,
                    attrs: Default::default(),
                })?;
            }
        }

        // Phase 9: Lower localparams to computed variables. Their values may
        // depend on parameters, so they are evaluated at runtime before any
        // analog-block assignment, in declaration order.
        for ((localparam, default), param_type) in module
            .localparams
            .iter()
            .zip(&localparam_defaults)
            .zip(&localparam_types)
        {
            if !localparam.dimensions.is_empty() {
                // Private readonly arrays use the same initialized storage as
                // public parameter arrays, without adding external ABI slots.
                continue;
            }
            let value_type = match param_type {
                ParamType::Real => ValueType::Real,
                ParamType::Integer => ValueType::Integer,
                ParamType::String => ValueType::String,
            };

            let Some(default) = default else {
                self.record_error_at(
                    SemanticErrorKind::MissingAttribute(format!(
                        "localparam '{}' requires a value",
                        localparam.name
                    )),
                    localparam.span,
                );
                continue;
            };

            if let Expression::Digital(DigitalExpr::FourState(literal)) = default {
                if localparam.range.is_some() {
                    return Err(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Packed localparam '{}' cannot be checked against a typed range; \
                             declare it without the packed range.",
                            localparam.name
                        )),
                        localparam.span,
                    )
                    .into());
                }
                // Exact constants are elaboration values, not analog variables
                // initialized with a placeholder. Numeric localparams below
                // still run in the prologue and respond to parameter updates.
                analyzed
                    .digital
                    .elaboration_parameters
                    .push(AnalyzedPackedParameter {
                        is_given: false,
                        name: localparam.name.clone(),
                        aliases: Vec::new(),
                        is_public: false,
                        scope: ParameterScope::Model,
                        also_model: false,
                        value: literal.value.clone(),
                        bounds: parameter_assignments.bounds(&localparam.name),
                    });
                continue;
            }

            let var_index = analyzed.variables.len();
            analyzed.variables.push(AnalyzedVariable {
                name: localparam.name.clone(),
                var_type: match param_type {
                    ParamType::Real => VarType::Real,
                    ParamType::Integer => VarType::Integer,
                    ParamType::String => VarType::String,
                },
                value_type,
                is_state: false,
                retains_input: false,
                is_event_controlled: false,
                output: None,
            });

            // A localparam is a constant expression wherever it is declared,
            // where the constant system functions are legal (IEEE 1364-2005
            // section 17.11); the digital elaboration folds it, and the
            // prologue computes it for analog code. A function it calls is
            // inlined, as in a parameter's value: the prologue is one
            // assignment and runs none of a call's own statements.
            let expression = match self.default_with_function_calls(default)? {
                Some(inlined) => self.normalize_integer_expression_in(&inlined, true)?,
                None => {
                    self.lowering_declaration_constant = true;
                    let expression = self.lower_typed_expression(
                        default,
                        value_type,
                        &mut analyzed,
                        &mut statements,
                    );
                    self.lowering_declaration_constant = false;
                    expression?
                }
            };
            let (expression, expr_type) = self.coerce_storage_assignment(expression, value_type)?;
            // Prologue statements run before the analog block and have no
            // structured counterpart at all: the body starts at the `analog`
            // keyword. They are still stamped, because a site names an
            // executed step whether or not one of the two lowerings elides it.
            let site = self.next_analog_site();
            analyzed.prologue_statements.push(statements.len());
            statements.push(AnalyzedStatement::Assignment(AnalyzedAssignment {
                occurrence_source: None,
                target: localparam.name.clone(),
                var_index,
                index: None,
                expression,
                site,
                expression_guard: AnalogSiteGuard::None,
                expr_type,
                span: localparam.span,
                unfiltered_initial_step_guard: None,
            }));
        }

        // Establish ownership before routing declaration initialization. Numeric
        // declarations do not choose a domain; their procedural writers do.
        self.assignment_events.register_arrays(&analyzed.arrays);
        self.analyze_digital(module, &mut analyzed);
        default_discipline::bind_qualified(module, &mut analyzed);
        if let Some(lowered) = &event_lowering {
            analyzed.digital.analog_events = lowered.bindings.clone();
            analyzed.digital.driver_updates = lowered.driver_updates.clone();
            for (process, inputs) in analyzed
                .digital
                .processes
                .iter_mut()
                .zip(&lowered.local_inputs)
            {
                process.analog_local_inputs = inputs.clone();
            }
        }

        // Phase 10: Module-level variable initializers run before the
        // analog initialization, in declaration order.
        self.in_analog_initial = true;
        // Named block declarations are discovered later. Keep the insertion
        // points after the localparam prologue in both recordings.
        let declaration_index = statements.len();
        let declaration_region = self.region_stack.last().expect("module region").len();
        let declaration_site = self.next_analog_site();
        let mut declaration_statements = Vec::new();
        self.open_region();
        for (item, _) in &parameter_arrays {
            self.initialize_array_storage(item, &mut analyzed, &mut declaration_statements)?;
        }
        for var_decl in &module.variables {
            for item in &var_decl.items {
                let Some(init) = &item.init else { continue };
                if analyzed
                    .digital
                    .signals
                    .iter()
                    .any(|signal| signal.name == item.name)
                {
                    // The digital plan initializes this storage before processes
                    // start. It must never acquire a second analog assignment.
                    continue;
                }
                self.monitors.track_closes |=
                    function_effects::validate_initializer_expression(init, &self.user_functions)?
                        .file_monitor;

                if self.arrays.contains_key(&item.name) {
                    self.initialize_array_storage(
                        item,
                        &mut analyzed,
                        &mut declaration_statements,
                    )?;
                    continue;
                }

                let var_index = analyzed
                    .variables
                    .iter()
                    .position(|v| v.name == item.name)
                    .expect("variable registered above");
                let expression = self.lower_typed_expression(
                    init,
                    analyzed.variables[var_index].value_type,
                    &mut analyzed,
                    &mut declaration_statements,
                )?;
                let (expression, expr_type) = self.coerce_storage_assignment(
                    expression,
                    analyzed.variables[var_index].value_type,
                )?;
                let site = self.next_analog_site();
                let assignment = AnalyzedAssignment {
                    occurrence_source: None,
                    target: item.name.clone(),
                    var_index,
                    index: None,
                    expression,
                    site,
                    expression_guard: AnalogSiteGuard::None,
                    expr_type,
                    span: item.span,
                    unfiltered_initial_step_guard: None,
                };
                self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
                declaration_statements.push(AnalyzedStatement::Assignment(assignment));
            }
        }

        let mut declaration_body = self.close_region();
        self.in_analog_initial = false;
        let declarations = |body| AnalyzedStatement::Initialization {
            phase: AnalogEvaluationPhase::Declarations,
            site: declaration_site,
            body,
            span: module.span,
        };
        if !declaration_statements.is_empty() {
            Self::record_initial_state_variables(
                &declaration_statements,
                &mut analyzed,
                module_variable_count,
            );
            // The first $table_model call inspects preceding writes while
            // lowering the analog body. Module array initializers must already
            // be visible, before any analog initial or initial_step writes.
            statements.push(declarations(declaration_statements));
        }

        // `analog final` parses into its own block and has no consumer: no
        // phase below reads it. Accepting the module would compile a device
        // whose end-of-analysis behavior the author wrote and the simulator
        // never runs, so it is refused by name.
        //
        // Lowering it as `@(final_step)` appended to the analog block was
        // considered and rejected. The analog block's assignments run *before*
        // the contributions on every device evaluation, so a final-block write
        // to a variable that a contribution reads would change the device stamp
        // at the last time point — the silent miscompile this fail-closed pass
        // exists to remove. `analog final` also runs at the end of every
        // analysis, while `final_step` is a per-analysis filtered transient
        // event, so the two are not the same event.
        if let Some(block) = &module.analog_final {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(
                    "`analog final` blocks are not run by RSpice; remove the block or move its work \
                     into the analog block"
                        .to_owned(),
                ),
                block.span,
            );
        }

        // Phase 11: Capture analog initialization independently of the Newton body.
        self.in_analog_initial = true;
        if let Some(block) = &module.analog_initial {
            self.monitors.track_closes |=
                function_effects::validate_initialization(&block.statements, &self.user_functions)?
                    .file_monitor;
            let site = self.next_analog_site();
            let mut initialization = Vec::new();
            self.open_region();
            for stmt in &block.statements {
                self.analyze_statement(stmt, &mut analyzed, &mut initialization)?;
            }
            let body = self.close_region();
            Self::record_initial_state_variables(
                &initialization,
                &mut analyzed,
                module_variable_count,
            );
            statements.push(AnalyzedStatement::Initialization {
                phase: AnalogEvaluationPhase::Initialization,
                site,
                body: initialization,
                span: block.span,
            });
            self.record_region(AnalyzedRegion::Initialization {
                phase: AnalogEvaluationPhase::Initialization,
                body,
                span: block.span,
            });
        }
        self.in_analog_initial = false;
        if let Some(error) = self.ordered_functions.placement_error.take() {
            return Err(CompileError::Semantic(*error));
        }

        // Phase 12: Analyze analog block
        if let Some(block) = &module.analog_block {
            if self.mixed_replay || !analyzed.discrete_inputs.is_empty() {
                // Collect before lowering so an initial_step at the end
                // of the block is equivalent to one at the beginning.
                source_warnings::each_statement(&block.statements, &mut |statement| {
                    if let AnalogStatement::EventControl(event) = statement {
                        source_warnings::each_statement(
                            std::slice::from_ref(&*event.statement),
                            &mut |body| {
                                if let AnalogStatement::Assignment(write) = body {
                                    self.mixed_event_writes.insert(write.target_name().clone());
                                }
                            },
                        );
                    }
                });
            }
            self.monitors.track_closes |=
                function_effects::validate_control_tasks(&block.statements, &self.user_functions)?
                    .file_monitor;
            for stmt in &block.statements {
                let state = self.statement_state();
                if let Err(error) = self.analyze_statement(stmt, &mut analyzed, &mut statements) {
                    // The mistake is noted and the next statement read, at
                    // the depth this one started: every mistake in one pass.
                    self.restore_statement_state(state);
                    self.note_statement_error(error)?;
                }
            }
        }

        self.finish_monitors(&mut analyzed, &mut statements)?;
        self.finish_discrete_projections(&mut analyzed);
        self.finish_digital_edges(&mut analyzed);
        self.finish_discrete_event_reads(&mut analyzed);
        // Unrolling and inlining walk one read more than once.
        let mut reads = std::mem::take(&mut self.discrete_reads);
        reads.sort_by_key(|(name, span)| (span.start, name.clone()));
        reads.dedup();
        analyzed.discrete_reads = reads;
        self.finish_implicit_integrators(&mut analyzed);
        analyzed.statements = statements;
        analyzed.body = self.take_body();
        if !self.block_initializers.is_empty() {
            let mut locals = Vec::with_capacity(self.block_initializers.len());
            for assignment in self.block_initializers.drain(..) {
                declaration_body.push(AnalyzedRegion::Assignment(assignment.clone()));
                locals.push(AnalyzedStatement::Assignment(assignment));
            }
            Self::record_transactional_variables(&locals, &mut analyzed, false);
            match analyzed.statements.get_mut(declaration_index) {
                Some(AnalyzedStatement::Initialization {
                    phase: AnalogEvaluationPhase::Declarations,
                    body,
                    ..
                }) => body.extend(locals),
                _ => analyzed
                    .statements
                    .insert(declaration_index, declarations(locals)),
            }
        }
        if !declaration_body.is_empty() {
            analyzed.body.insert(
                declaration_region,
                AnalyzedRegion::Initialization {
                    phase: AnalogEvaluationPhase::Declarations,
                    body: declaration_body,
                    span: module.span,
                },
            );
        }
        Self::prepend_task_resets(&mut analyzed, std::mem::take(&mut self.task_resets));
        analyzed.analog_site_count = self.next_analog_site;

        // Surface every recorded diagnostic instead of silently succeeding
        if !self.errors.is_empty() {
            let refused = std::mem::take(&mut self.refused_declarations);
            let errors = std::mem::take(&mut self.errors)
                .into_iter()
                .filter(|error| {
                    !matches!(
                        &error.kind,
                        SemanticErrorKind::UndeclaredSymbol { name } if refused.contains(name)
                    )
                })
                .map(CompileError::Semantic)
                .collect();
            return Err(CompileError::multiple(errors));
        }

        self.protect_function_array_bounds(&mut analyzed)?;
        analyzed.symbol_table = self.symbols.clone();
        analyzed.noise_process_count = self.next_noise_process;
        analyzed.ac_stimuli = std::mem::take(&mut self.ac_stimuli);
        analyzed.noise_file_error = self.noise_file_error.take();
        let retained = retained_inputs::record(&mut analyzed);
        if let Some(first) = retained.first() {
            // One finding per module: a released compact model can carry
            // dozens of these, and one row naming them all is what an author
            // can act on.
            let message = match retained.len() {
                1 => format!(
                    "Module `{}` has 1 variable read before it is assigned, so it keeps its \
                     value from the last accepted time point",
                    analyzed.name
                ),
                count => format!(
                    "Module `{}` has {count} variables read before they are assigned, so they \
                     keep their values from the last accepted time point",
                    analyzed.name
                ),
            };
            let span = first.first_read;
            let sites = retained
                .into_iter()
                .map(|variable| SemanticWarningSite {
                    name: variable.name,
                    span: variable.first_read,
                })
                .collect();
            self.warn_listing(RETAINED_VARIABLE_CODE, message, span, sites);
        }
        source_warnings::warn_noise_replacing_potential(self, &analyzed);
        for (name, span) in source_warnings::never_assigned_variables(module) {
            self.warn(
                NEVER_ASSIGNED_CODE,
                format!(
                    "Variable '{name}' is read but never assigned, so it is 0 throughout the run"
                ),
                span,
            );
        }
        for function in &module.functions {
            if !source_warnings::assigns_its_result(function) {
                self.warn(
                    NO_FUNCTION_RESULT_CODE,
                    format!(
                        "Function '{}' never assigns its result, so every call returns 0",
                        function.name
                    ),
                    function.span,
                );
            }
        }
        self.assignment_events.finish(&mut analyzed)?;
        for (item, _) in &parameter_arrays {
            analyzed
                .digital
                .immutable_analog_variables
                .push(item.name.clone());
            if let Some(array) = self.arrays.get(&item.name) {
                analyzed.digital.immutable_analog_variables.extend(
                    analyzed.variables[array.base..array.base + array.len]
                        .iter()
                        .map(|variable| variable.name.clone()),
                );
            }
        }
        if !module
            .instances
            .iter()
            .any(|child| !child.parameters.is_empty())
        {
            local_defaults.arrays.clear();
        }
        analyzed.parameter_locals = std::sync::Arc::new(local_defaults);
        self.close_system_call_strings(&mut analyzed.analog_system_calls);
        self.close_output_strings(&mut analyzed);
        self.protect_physical_parameters(original_source, &mut analyzed)?;
        self.protect_array_derived_scalars(&mut analyzed);
        self.promote_node_aliases(&mut analyzed)?;
        analyzed.parameters.append(&mut array_element_checks);
        // The final table includes texts first seen in later comparisons.
        // No executable backend needs string operations or a model per name.
        if let Some((name, true)) = self.instance_string_slot.take() {
            analyzed.parameters.push(AnalyzedParameter {
                name,
                instance_string: Some(Box::new(crate::types::InstanceString {
                    suffix: SmolStr::default(),
                    values: self.string_table.clone().into_boxed_slice(),
                })),
                is_public: false,
                is_given: false,
                scope: ParameterScope::Instance,
                also_model: false,
                param_type: ParamType::Integer,
                value_type: ValueType::Integer,
                elaboration_value: None,
                elaboration_given: None,
                packed_bounds: None,
                dimensions: Vec::new(),
                default: Some(-1.0),
                default_expr: None,
                range: None,
                units: None,
                description: None,
            });
        }
        analyzed.formal_ports = self.formal_ports(&analyzed);
        if self.disciplines.natures.values().any(|n| n.declared_abstol) {
            let ports = analyzed.ports.iter().map(|p| (&p.name, &p.discipline));
            let internal = analyzed
                .internal_nodes
                .iter()
                .filter(|n| !n.is_state)
                .map(|n| (&n.name, &n.discipline));
            for (name, discipline) in ports.chain(internal) {
                let limits = self.disciplines.node_tolerances(discipline);
                if !limits.is_empty() {
                    analyzed.connected_tolerances.insert(name.clone(), limits);
                }
            }
        }
        Ok(analyzed)
    }

    fn prepend_task_resets(module: &mut AnalyzedModule, resets: Vec<AnalyzedAssignment>) {
        if resets.is_empty() {
            return;
        }
        let sites = resets
            .iter()
            .map(|assignment| assignment.site)
            .collect::<Vec<_>>();
        let remap = Self::prepend_sites(&sites, 0);
        for index in &mut module.prologue_statements {
            *index += resets.len();
        }
        module
            .body
            .splice(0..0, resets.iter().cloned().map(AnalyzedRegion::Assignment));
        module
            .statements
            .splice(0..0, resets.into_iter().map(AnalyzedStatement::Assignment));
        Self::remap_sites(&mut module.statements, &mut module.body, &remap);
        for contribution in &mut module.contributions {
            contribution.site = remap(contribution.site);
        }
    }

    // Reaching definitions rely on site order matching execution order.
    // Move the initializer sites to the front of the affected scope,
    // retaining the relative order of every other site.
    fn prepend_sites(
        sites: &[AnalogSiteId],
        start: u32,
    ) -> impl Fn(AnalogSiteId) -> AnalogSiteId + '_ {
        move |site: AnalogSiteId| match sites.binary_search(&site) {
            Ok(index) => AnalogSiteId(start + index as u32),
            Err(before) => AnalogSiteId(site.0 - before as u32 + sites.len() as u32),
        }
    }

    fn remap_sites(
        flat: &mut [AnalyzedStatement],
        tree: &mut [AnalyzedRegion],
        remap: &impl Fn(AnalogSiteId) -> AnalogSiteId,
    ) {
        fn statements(
            body: &mut [AnalyzedStatement],
            remap: &impl Fn(AnalogSiteId) -> AnalogSiteId,
        ) {
            for statement in body {
                match statement {
                    AnalyzedStatement::Assignment(assignment) => {
                        assignment.site = remap(assignment.site)
                    }
                    AnalyzedStatement::Loop(loop_) => {
                        loop_.site = remap(loop_.site);
                        statements(&mut loop_.body, remap);
                    }
                    AnalyzedStatement::Task(task) => task.site = remap(AnalogSiteId(task.site)).0,
                    AnalyzedStatement::Initialization { site, body, .. } => {
                        *site = remap(*site);
                        statements(body, remap);
                    }
                }
            }
        }
        fn regions(body: &mut [AnalyzedRegion], remap: &impl Fn(AnalogSiteId) -> AnalogSiteId) {
            for region in body {
                match region {
                    AnalyzedRegion::Assignment(assignment) => {
                        assignment.site = remap(assignment.site)
                    }
                    AnalyzedRegion::Contribution(contribution) => {
                        contribution.site = remap(contribution.site)
                    }
                    AnalyzedRegion::Conditional {
                        condition_site,
                        then_body,
                        else_body,
                        ..
                    } => {
                        *condition_site = condition_site.map(remap);
                        regions(then_body, remap);
                        regions(else_body, remap);
                    }
                    AnalyzedRegion::Loop { site, body, .. } => {
                        *site = remap(*site);
                        regions(body, remap);
                    }
                    AnalyzedRegion::Task(task) => task.site = remap(AnalogSiteId(task.site)).0,
                    AnalyzedRegion::Initialization { body, .. } => regions(body, remap),
                }
            }
        }
        statements(flat, remap);
        regions(tree, remap);
    }

    /// Interpret the CMC parameter storage convention without letting backend
    /// policy override what the Verilog-A source declares.
    fn parameter_scope(&mut self, parameter: &ParameterDecl) -> ParameterScope {
        let mut scope = ParameterScope::Model;
        let mut declared = false;
        for attribute in &parameter.attributes {
            if !attribute.name.eq_ignore_ascii_case("type") {
                continue;
            }
            let Some(Expression::StringLit(value)) = &attribute.value else {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "Parameter '{}' gives its type attribute a value that is not a string; \
                         write (* type=\"model\" *) or (* type=\"instance\" *)",
                        parameter.name
                    )),
                    attribute.span,
                );
                continue;
            };
            let parsed = if value.value.eq_ignore_ascii_case("model") {
                Some(ParameterScope::Model)
            } else if value.value.eq_ignore_ascii_case("instance") {
                Some(ParameterScope::Instance)
            } else {
                None
            };
            let Some(parsed) = parsed else {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "Parameter '{}' has the type attribute \"{}\"; write \"model\" or \
                         \"instance\"",
                        parameter.name, value.value
                    )),
                    attribute.span,
                );
                continue;
            };
            if declared && scope != parsed {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "Parameter '{}' is given both the model and the instance type attribute; \
                         keep one.",
                        parameter.name
                    )),
                    attribute.span,
                );
                continue;
            }
            scope = parsed;
            declared = true;
        }
        scope
    }

    /// Interpret Xyce's CMC dual-scope extension. Xyce's ADMS templates gate
    /// this extension on attribute presence and intentionally ignore its value,
    /// so even a bare attribute or `xyceAlsoModel="no"` enables model storage.
    /// An explicit instance value remains independently given and takes
    /// precedence over the model-card fallback.
    fn parameter_also_model(&mut self, parameter: &ParameterDecl, scope: ParameterScope) -> bool {
        let present = parameter
            .attributes
            .iter()
            .any(|attribute| attribute.name.eq_ignore_ascii_case("xyceAlsoModel"));
        if present && scope != ParameterScope::Instance {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Parameter '{}' may use 'xyceAlsoModel' only together with type=\"instance\".",
                    parameter.name
                )),
                parameter.span,
            );
            return false;
        }
        present
    }

    fn define_symbol(&mut self, symbol: Symbol) -> CompileResult<()> {
        if let Err(existing) = self.symbols.define(symbol.clone()) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::DuplicateSymbol {
                    name: symbol.name,
                    first_defined: existing.span,
                },
                symbol.span,
            )));
        }
        Ok(())
    }

    /// Register an array variable: its elements become contiguous storage
    /// slots named by their complete source coordinates. `storage_name`
    /// differs from the declared name for hoisted block locals.
    /// Bounds must fold to instance-invariant constants
    /// (parameter-dependent shapes would make the storage layout vary per
    /// instance).
    fn register_array_variable(
        &mut self,
        item: &VariableItem,
        var_type: VarType,
        storage_name: &SmolStr,
        analyzed: &mut AnalyzedModule,
    ) -> Option<AnalyzedArray> {
        let registered =
            self.array_axes(&item.name, &item.dimensions)
                .and_then(|(axes, dependencies)| {
                    for (dependencies, span) in &dependencies {
                        constant_dependencies::protect(analyzed, dependencies, *span)?;
                    }
                    Self::register_array_storage(
                        &item.name,
                        axes,
                        var_type,
                        storage_name,
                        item.span,
                        analyzed,
                    )
                });
        match registered {
            Ok(array) => Some(array),
            Err(error) => {
                self.errors.push(error);
                None
            }
        }
    }

    /// The bounds an array is declared with, and the parameters they read.
    fn array_axes(
        &self,
        name: &SmolStr,
        dimensions: &[ArrayDimension],
    ) -> Result<(Vec<(i64, i64)>, constant_dependencies::BoundDependencies), SemanticError> {
        let mut axes = Vec::with_capacity(dimensions.len());
        let mut dependencies = Vec::with_capacity(dimensions.len());
        for dim in dimensions {
            // Bind before evaluating so a lexical variable cannot capture a parameter.
            let start = constant_dependencies::bound_expression(self, &dim.start);
            let end = constant_dependencies::bound_expression(self, &dim.end);
            let bounds = [start.as_ref(), end.as_ref()];
            let evaluate = |expression: Option<&Expression>| {
                crate::canonical_ir::digital_lower::elaboration_constant(
                    expression?,
                    &self.digital_selector_constants,
                    self.current_time_scale,
                )
                .map(|value| match value {
                    crate::numeric_literal::NumericLiteralValue::Integer(value) => {
                        ConstantValue::Integer(value)
                    }
                    crate::numeric_literal::NumericLiteralValue::Real(value) => {
                        ConstantValue::Real(value)
                    }
                })
            };
            let (Some(start), Some(end)) = (evaluate(bounds[0]), evaluate(bounds[1])) else {
                return Err(SemanticError::new(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "The bounds of array '{name}' must be constants fixed when the module \
                         compiles."
                    )),
                    dim.span,
                ));
            };
            let end = if dim.by_size {
                let size = match end {
                    ConstantValue::Integer(n) => ArrayDimension::size_bounds(n),
                    ConstantValue::Real(_) => None,
                };
                let Some((_, right)) = size else {
                    return Err(SemanticError::new(
                        SemanticErrorKind::InvalidExpression(format!(
                            "The size of array '{name}' must be a positive integral constant"
                        )),
                        dim.span,
                    ));
                };
                ConstantValue::Integer(right)
            } else {
                end
            };
            let (Some(start), Some(end)) = (start.as_exact_i64(), end.as_exact_i64()) else {
                return Err(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The bounds of array '{name}' must be whole numbers that fit a signed \
                         64-bit integer."
                    )),
                    dim.span,
                ));
            };
            let read = crate::canonical_ir::digital_lower::expression_dependencies(
                &self.digital_selector_constants,
                self.current_time_scale,
                bounds.into_iter().flatten(),
            )
            .map_err(|message| {
                SemanticError::new(SemanticErrorKind::InvalidExpression(message), dim.span)
            })?;
            dependencies.push((read, dim.span));
            axes.push((start, end));
        }
        Ok((axes, dependencies))
    }

    /// Allocate one variable for each element of an array.
    fn register_array_storage(
        name: &SmolStr,
        axes: Vec<(i64, i64)>,
        var_type: VarType,
        storage_name: &SmolStr,
        span: Span,
        analyzed: &mut AnalyzedModule,
    ) -> Result<AnalyzedArray, SemanticError> {
        let shape = function_arrays::array_layout(name, &axes, span)?;
        let len = shape.len();
        let lower = if axes.len() == 1 {
            axes[0].0.min(axes[0].1)
        } else {
            0
        };
        let value_type = match var_type {
            VarType::Real => ValueType::Real,
            VarType::Integer => ValueType::Integer,
            VarType::String => ValueType::String,
        };
        let base = analyzed.variables.len();
        for offset in 0..len {
            let mut name = storage_name.to_string();
            for index in shape.indices(offset).expect("array element") {
                name.push_str(&format!("[{index}]"));
            }
            analyzed.variables.push(AnalyzedVariable {
                name: name.into(),
                var_type,
                value_type,
                is_state: false,
                retains_input: false,
                is_event_controlled: false,
                output: None,
            });
        }
        Ok(AnalyzedArray {
            declared_dimensions: axes.clone(),
            dimensions: if axes.len() > 1 { axes } else { Vec::new() },
            base,
            lower,
            len,
        })
    }

    /// Fold the active guard stack into a single condition expression
    fn current_guard(&self) -> Option<Expression> {
        let mut guards = self.guard_stack.iter();
        let first = guards.next()?.clone();
        Some(guards.fold(first, |acc, g| {
            let span = g.span();
            Expression::Binary(BinaryExpr {
                op: BinaryOp::And,
                left: Box::new(acc),
                right: Box::new(g.clone()),
                span,
            })
        }))
    }

    /// Mint the identity shared by one analog-block step's two recordings.
    ///
    /// Minted once per step and stamped on both copies, which is what makes the
    /// correspondence a fact of construction rather than a reconstruction. The
    /// counter is per module and is reset alongside `local_counter`.
    fn next_analog_site(&mut self) -> AnalogSiteId {
        let site = AnalogSiteId(self.next_analog_site);
        self.next_analog_site = self
            .next_analog_site
            .checked_add(1)
            .expect("analog site ordinal overflow");
        site
    }

    /// The shape [`Self::apply_guard`] will fold around an expression here.
    ///
    /// Asked *before* the fold, because after it an unguarded `a ? b : c` and a
    /// guarded one are indistinguishable.
    fn active_site_guard(&self) -> AnalogSiteGuard {
        if self.guard_stack.is_empty() {
            AnalogSiteGuard::None
        } else {
            AnalogSiteGuard::Select
        }
    }

    /// The shape [`Self::fold_guard_into_condition`] will fold around a loop
    /// condition here.
    fn active_condition_guard(&self) -> AnalogSiteGuard {
        if self.guard_stack.is_empty() {
            AnalogSiteGuard::None
        } else {
            AnalogSiteGuard::Conjunction
        }
    }

    /// Record a step in the innermost open region.
    ///
    /// Called at each point [`Self::apply_guard`] is about to fold a guard into
    /// an expression, with the expression as written.
    fn record_region(&mut self, region: AnalyzedRegion) {
        if let Some(frame) = self.region_stack.last_mut() {
            frame.push(region);
        }
    }

    /// Begin collecting a nested region.
    fn open_region(&mut self) {
        self.region_stack.push(Vec::new());
    }

    /// Finish the innermost region and return what it collected.
    fn close_region(&mut self) -> Vec<AnalyzedRegion> {
        // The bottom frame is the analog block itself and is closed by
        // `take_body`; popping it here would silently discard the module.
        debug_assert!(
            self.region_stack.len() > 1,
            "close_region beyond the analog block frame"
        );
        self.region_stack.pop().unwrap_or_default()
    }

    /// Take the module's structured body, leaving a fresh frame behind.
    fn take_body(&mut self) -> Vec<AnalyzedRegion> {
        debug_assert_eq!(
            self.region_stack.len(),
            1,
            "analog block finished with {} regions still open",
            self.region_stack.len().saturating_sub(1)
        );
        let body = self.region_stack.pop().unwrap_or_default();
        self.region_stack.push(Vec::new());
        body
    }

    /// Build `guard ? value : fallback` under the active guard (or `value`
    /// when unguarded)
    fn apply_guard(&self, value: Expression, fallback: Expression) -> Expression {
        match self.current_guard() {
            Some(guard) => {
                let span = value.span();
                Expression::Conditional(ConditionalExpr {
                    condition: Box::new(guard),
                    then_expr: Box::new(value),
                    else_expr: Box::new(fallback),
                    span,
                })
            }
            None => value,
        }
    }

    fn not_expr(expr: Expression) -> Expression {
        let span = expr.span();
        Expression::Unary(UnaryExpr {
            op: UnaryOp::Not,
            operand: Box::new(expr),
            span,
        })
    }

    fn binary_expr(op: BinaryOp, left: Expression, right: Expression) -> Expression {
        let span = left.span();
        Expression::Binary(BinaryExpr {
            op,
            left: Box::new(left),
            right: Box::new(right),
            span,
        })
    }

    fn number_expr(value: f64, span: Span) -> Expression {
        Expression::Number(NumberLit {
            value,
            raw: SmolStr::default(),
            span,
        })
    }

    fn function_zero(var_type: VarType, span: Span) -> Expression {
        if var_type == VarType::Integer {
            exact_integer_expression(0, span)
        } else {
            Self::number_expr(0.0, span)
        }
    }

    fn value_type_for_var_type(var_type: VarType) -> ValueType {
        match var_type {
            VarType::Real => ValueType::Real,
            VarType::Integer => ValueType::Integer,
            VarType::String => ValueType::String,
        }
    }

    /// Whitespace is outside both simple and escaped identifiers. Keep
    /// temporaries private even in a scope with a matching source prefix.
    fn temporary_name(&mut self, prefix: &str) -> SmolStr {
        self.local_counter += 1;
        format!("{prefix} {}", self.local_counter).into()
    }

    fn register_function_temp(
        &mut self,
        module: &mut AnalyzedModule,
        name: SmolStr,
        var_type: VarType,
        span: Span,
    ) -> CompileResult<()> {
        module.variables.push(AnalyzedVariable {
            name: name.clone(),
            var_type,
            value_type: Self::value_type_for_var_type(var_type),
            is_state: false,
            retains_input: false,
            is_event_controlled: false,
            output: None,
        });
        self.define_symbol(Symbol {
            name,
            kind: SymbolKind::Variable,
            value_type: Self::value_type_for_var_type(var_type),
            span,
            attrs: Default::default(),
        })
    }

    /// Whether a call to this function *must* be lowered at a statement
    /// boundary. An output or inout argument writes a caller variable, which an
    /// expression cannot do.
    fn function_needs_materialization(&self, func: &FunctionDef) -> bool {
        self.ordered_functions.effectful.contains(&func.name)
            || func
                .params
                .iter()
                .any(|param| param.direction != ParamDirection::Input)
    }

    /// Whether a call to this function *should* be lowered at a statement
    /// boundary even when it need not be.
    ///
    /// A body with control flow should, because the alternative —
    /// [`Self::inline_function`] — dissolves that control flow into
    /// `guard ? value : previous` and duplicates the whole tree built so far at
    /// every assignment. Materialising instead runs the body through the
    /// ordinary statement path, where one `if` stays one conditional.
    ///
    /// Measured on `EPFL_HEMT_10a`, whose `core` nests three arms over five
    /// chained locals: 186,444 HIR expressions from an analog block holding 191
    /// assignments.
    fn function_should_materialize(&self, func: &FunctionDef, call: &CallExpr) -> bool {
        if self.function_needs_materialization(func)
            || self.ordered_functions.materialize.contains(&func.name)
            || call.args.iter().any(function_effects::argument_may_check)
        {
            return true;
        }
        func.body.statements.iter().any(Self::statement_branches)
    }

    fn statement_branches(statement: &AnalogStatement) -> bool {
        match statement {
            AnalogStatement::Conditional(_)
            | AnalogStatement::Case(_)
            | AnalogStatement::While(_)
            | AnalogStatement::For(_)
            | AnalogStatement::Repeat(_) => true,
            AnalogStatement::Block(block) => block.statements.iter().any(Self::statement_branches),
            _ => false,
        }
    }

    /// Analyze a statement, lowering control flow into guarded dataflow.
    ///
    /// Assignments and contributions inside conditionals become conditional
    /// expressions (`guard ? value : previous`), so the recorded flat lists
    /// preserve branch semantics exactly. Loops whose bounds do not fold to
    /// compile-time constants lower to runtime loop statements.
    fn block_local_canonical_name_is_taken(&self, module: &AnalyzedModule, name: &SmolStr) -> bool {
        module
            .variables
            .iter()
            .any(|variable| variable.name == *name)
            || module
                .parameters
                .iter()
                .any(|parameter| parameter.name == *name)
            || module
                .param_aliases
                .iter()
                .any(|alias| alias.alias == *name)
            // A discrete-only signal still owns its canonical name. A local
            // must not acquire that identity merely because the signal needs
            // no analog input slot in this module.
            || module.digital.signals.iter().any(|signal| signal.name == *name)
            || module.ports.iter().any(|port| port.name == *name)
            || module.internal_nodes.iter().any(|node| node.name == *name)
            || module.branches.iter().any(|branch| branch.name == *name)
            || module.arrays.contains_key(name)
            || self.arrays.contains_key(name)
            || self.symbols.lookup(name).is_some()
    }

    /// A second Active round recomputes the continuous equations so they
    /// see changed event variables. A task, random draw or file operation
    /// outside an event belongs to the evaluation of the point as a whole.
    /// Guard it in both executable representations and retain the result
    /// and output arguments for later rounds.
    fn ordinary_effect<T>(
        &mut self,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
        effect: impl FnOnce(
            &mut Self,
            &mut AnalyzedModule,
            &mut Vec<AnalyzedStatement>,
        ) -> CompileResult<T>,
    ) -> CompileResult<T> {
        if self.in_analog_initial
            || self.assignment_events.event_depth != 0
            || (!self.mixed_replay && module.discrete_inputs.is_empty())
        {
            return effect(self, module, sink);
        }
        if self.symbols.lookup(EVENT_CONTINUATION).is_none() {
            if !module
                .variables
                .iter()
                .any(|v| v.name == EVENT_CONTINUATION)
            {
                module.event_state_variables.push(module.variables.len());
                module.variables.push(AnalyzedVariable {
                    name: EVENT_CONTINUATION.into(),
                    var_type: VarType::Integer,
                    value_type: ValueType::Integer,
                    is_state: true,
                    retains_input: false,
                    is_event_controlled: true,
                    output: None,
                });
            }
            self.define_symbol(Symbol {
                name: EVENT_CONTINUATION.into(),
                kind: SymbolKind::Variable,
                value_type: ValueType::Integer,
                span,
                attrs: Default::default(),
            })?;
        }
        let condition = Self::not_expr(Expression::Identifier(Identifier {
            name: EVENT_CONTINUATION.into(),
            span,
        }));
        let (guard, condition_site) =
            self.snapshot_guard_with_site(condition.clone(), span, module, sink)?;
        let start = sink.len();
        self.guard_stack.push(guard);
        self.open_region();
        let result = effect(self, module, sink);
        let then_body = self.close_region();
        self.guard_stack.pop();
        Self::record_transactional_variables(&sink[start..], module, true);
        self.record_region(AnalyzedRegion::Conditional {
            condition,
            condition_site,
            then_body,
            else_body: Vec::new(),
            span,
        });
        result
    }

    fn with_unrolled_locals<T>(
        &mut self,
        lower: impl FnOnce(&mut Self) -> CompileResult<T>,
    ) -> CompileResult<T> {
        if self.unrolled_locals.is_some() {
            return lower(self);
        }
        self.unrolled_locals = Some(HashMap::new());
        let result = lower(self);
        self.unrolled_locals = None;
        result
    }

    fn bind_block_local(
        &mut self,
        name: &SmolStr,
        hoisted: &SmolStr,
        value_type: ValueType,
        span: Span,
    ) -> CompileResult<()> {
        self.define_symbol(Symbol {
            name: hoisted.clone(),
            kind: SymbolKind::Variable,
            value_type,
            span,
            attrs: Default::default(),
        })?;
        self.subst_stack.last_mut().unwrap().insert(
            name.clone(),
            Expression::Identifier(Identifier {
                name: hoisted.clone(),
                span,
            }),
        );
        Ok(())
    }

    fn initialize_block_local(
        &mut self,
        init: &Expression,
        var_index: usize,
        span: Span,
        mutable_local: bool,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let value_type = module.variables[var_index].value_type;
        let written = self.lower_typed_expression(init, value_type, module, sink)?;
        let (written, expr_type) = self.coerce_storage_assignment(written, value_type)?;
        let assignment = AnalyzedAssignment {
            occurrence_source: None,
            target: module.variables[var_index].name.clone(),
            var_index,
            index: None,
            expression: written,
            site: self.next_analog_site(),
            expression_guard: AnalogSiteGuard::None,
            expr_type,
            span,
            unfiltered_initial_step_guard: None,
        };
        // LRM 5.3.2. Re-entering a named analog block leaves static
        // storage untouched. Preserve per-call function initializers and
        // the extension for initializers that read a changing signal.
        if mutable_local && self.varying_operand(&assignment.expression).is_none() {
            self.block_initializers.push(assignment);
        } else {
            self.emit_block_initializer(assignment, sink)?;
        }
        Ok(())
    }

    fn emit_block_initializer(
        &mut self,
        mut assignment: AnalyzedAssignment,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        assignment.expression_guard = self.active_site_guard();
        let guarded = self.apply_guard(
            assignment.expression.clone(),
            Self::number_expr(0.0, assignment.span),
        );
        assignment.expr_type = self.infer_type(&guarded)?;
        self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
        assignment.expression = guarded;
        sink.push(AnalyzedStatement::Assignment(assignment));
        Ok(())
    }

    fn analyze_statement(
        &mut self,
        stmt: &AnalogStatement,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        // The flat stream copies its guard onto every assignment. Limit the
        // cost of a long if/else chain by sharing its already evaluated prefix.
        // Only the flat stream needs the temporary. The regions still branch
        // on the original conditions and own all their side effects.
        const GUARD_GROUP: usize = 16;
        if self.guard_stack.len() >= GUARD_GROUP
            && matches!(
                stmt,
                AnalogStatement::Conditional(_) | AnalogStatement::Case(_)
            )
        {
            let prefix = self.current_guard().expect("nonempty guard stack");
            let outer = std::mem::take(&mut self.guard_stack);
            // The prefix consists of literals and frozen conditions. It must
            // be assigned even on an untaken path, where it becomes false.
            let result = self
                .snapshot_guard(prefix, stmt.span(), module, sink)
                .and_then(|active| {
                    self.guard_stack.push(active);
                    self.analyze_statement(stmt, module, sink)
                });
            self.guard_stack = outer;
            return result;
        }

        crate::compile_stack::reading_at(stmt.span());
        if !self.inline_stack.is_empty()
            && matches!(
                stmt,
                AnalogStatement::Contribution(_) | AnalogStatement::EventControl(_)
            )
        {
            return Err(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(
                    "an analog function cannot contribute to a branch or wait on an event".into(),
                ),
                stmt.span(),
            )
            .into());
        }
        match stmt {
            AnalogStatement::Contribution(contrib) => {
                self.analyze_contribution(contrib, module, sink)?;
            }
            AnalogStatement::Assignment(assign) => {
                let checked;
                let assign = if let Some(index) =
                    self.assignment_events.observation_operand(&assign.target)
                    && let Some(value) = self.absdelta_operand(index, &assign.value)?
                {
                    checked = AssignmentStmt {
                        value,
                        ..assign.clone()
                    };
                    &checked
                } else {
                    assign
                };
                let operand =
                    usize::from(self.assignment_events.synthesizes_operand(&assign.target));
                self.assignment_events.operand_depth += operand;
                let result = if self.assignment_events.event_depth == 0
                    && self.mixed_event_writes.contains(assign.target_name())
                    && self.substitution(assign.target_name()).is_none()
                {
                    // The variable carries event writes across rounds. Its
                    // ordinary updates must therefore execute only once.
                    self.ordinary_effect(assign.span, module, sink, |this, module, sink| {
                        this.analyze_assignment(assign, module, sink)
                    })
                } else {
                    self.analyze_assignment(assign, module, sink)
                };
                self.assignment_events.operand_depth -= operand;
                result?;
            }
            // An anonymous block without declarations cannot shadow a name.
            // Stacking empty frames makes every lookup walk all enclosing
            // begin/end pairs in a deeply nested conditional.
            AnalogStatement::Block(block)
                if block.name.is_none()
                    && block.variables.is_empty()
                    && block.parameters.is_empty() =>
            {
                for statement in &block.statements {
                    self.analyze_statement(statement, module, sink)?;
                }
            }
            AnalogStatement::Block(block) => {
                let mut declared: HashMap<&SmolStr, Span> = HashMap::new();
                for item in block
                    .variables
                    .iter()
                    .flat_map(|declaration| &declaration.items)
                {
                    if let Some(first_defined) = declared.insert(&item.name, item.span) {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::DuplicateSymbol {
                                name: item.name.clone(),
                                first_defined,
                            },
                            item.span,
                        )));
                    }
                }
                self.symbols.enter_scope();
                self.subst_stack.push(HashMap::new());
                self.bind_block_parameters(&block.parameters, &mut declared)?;
                self.array_bound_shadows.push(
                    block
                        .variables
                        .iter()
                        .flat_map(|declaration| &declaration.items)
                        .map(|item| item.name.clone())
                        .collect(),
                );

                // Hoist block-local variables to module scope under unique
                // names; expressions are rewritten through the subst frame.
                let mut written_locals = HashSet::new();
                let mut indirect_writes = block.name.is_some() && !self.inline_stack.is_empty();
                if block.name.is_some()
                    && self.inline_stack.is_empty()
                    && (!self.in_analog_initial || self.unrolled_locals.is_some())
                    && block
                        .variables
                        .iter()
                        .flat_map(|decl| &decl.items)
                        .any(|item| item.init.is_some())
                {
                    // Read-only constants need no per-instance state. A
                    // function can write through an inout in a condition
                    // or declaration, outside direct assignment statements.
                    indirect_writes = !self.ordered_functions.effectful.is_empty();
                    if !indirect_writes {
                        source_warnings::written_names(&block.statements, &[], &mut written_locals);
                    }
                }
                for var_decl in &block.variables {
                    let value_type = match var_decl.var_type {
                        VarType::Real => ValueType::Real,
                        VarType::Integer => ValueType::Integer,
                        VarType::String => ValueType::String,
                    };
                    for item in &var_decl.items {
                        let shared = block.name.is_some() && self.unrolled_locals.is_some();
                        if shared
                            && let Some(hoisted) = self
                                .unrolled_locals
                                .as_ref()
                                .and_then(|slots| slots.get(&(item.span, item.name.clone())))
                                .cloned()
                        {
                            self.bind_block_local(&item.name, &hoisted, value_type, item.span)?;
                            continue;
                        }
                        let before = self.block_initializers.len();
                        let keep_storage = indirect_writes || written_locals.contains(&item.name);
                        self.local_counter += 1;
                        let hoisted = if !self.inline_stack.is_empty() {
                            format!("__fn{} @local_{}", self.local_counter, item.name).into()
                        } else if !item.dimensions.is_empty()
                            && self.array_name_conflicts(&item.name)
                        {
                            format!("__array {}", self.local_counter).into()
                        } else if self.block_local_canonical_name_is_taken(module, &item.name) {
                            loop {
                                let candidate: SmolStr =
                                    format!("{}__blk{}", item.name, self.local_counter).into();
                                if !self.block_local_canonical_name_is_taken(module, &candidate) {
                                    break candidate;
                                }
                                self.local_counter += 1;
                            }
                        } else {
                            item.name.clone()
                        };

                        if !item.dimensions.is_empty() {
                            if let Some(layout) = self.register_array_variable(
                                item,
                                var_decl.var_type,
                                &hoisted,
                                module,
                            ) {
                                module.arrays.insert(hoisted.clone(), layout.clone());
                                self.arrays.insert(hoisted.clone(), layout.clone());
                                self.bind_block_local(&item.name, &hoisted, value_type, item.span)?;
                                if item.init.is_some() || !self.inline_stack.is_empty() {
                                    // Each call re-enters this scope, including a call
                                    // inside a loop. Never read the previous invocation's
                                    // cells or their derivatives on an unwritten path.
                                    let zero = Self::function_zero(var_decl.var_type, item.span);
                                    let (values, zeros) = if item.init.is_some() {
                                        (self.array_initializer_values(item, module)?, 0)
                                    } else {
                                        (Vec::new(), layout.len)
                                    };
                                    for (offset, expression) in values
                                        .into_iter()
                                        .chain((0..zeros).map(|offset| (offset, &zero)))
                                    {
                                        self.initialize_block_local(
                                            expression,
                                            layout.base + offset,
                                            item.span,
                                            keep_storage,
                                            module,
                                            sink,
                                        )?;
                                    }
                                }
                                if shared
                                    && (item.init.is_none()
                                        || self.block_initializers.len() - before == layout.len)
                                {
                                    self.unrolled_locals
                                        .as_mut()
                                        .unwrap()
                                        .insert((item.span, item.name.clone()), hoisted);
                                }
                            }
                            continue;
                        }

                        let var_index = module.variables.len();
                        module.variables.push(AnalyzedVariable {
                            name: hoisted.clone(),
                            var_type: var_decl.var_type,
                            value_type,
                            is_state: false,
                            retains_input: false,
                            is_event_controlled: false,
                            output: None,
                        });
                        self.bind_block_local(&item.name, &hoisted, value_type, item.span)?;

                        if item.init.is_some() || !self.inline_stack.is_empty() {
                            let zero = Self::function_zero(var_decl.var_type, item.span);
                            self.initialize_block_local(
                                item.init.as_ref().unwrap_or(&zero),
                                var_index,
                                item.span,
                                keep_storage,
                                module,
                                sink,
                            )?;
                        }
                        if shared && (item.init.is_none() || self.block_initializers.len() > before)
                        {
                            self.unrolled_locals
                                .as_mut()
                                .unwrap()
                                .insert((item.span, item.name.clone()), hoisted);
                        }
                    }
                }

                for s in &block.statements {
                    self.analyze_statement(s, module, sink)?;
                }

                self.subst_stack.pop();
                self.array_bound_shadows.pop();
                self.symbols.exit_scope();
            }
            AnalogStatement::Conditional(cond) => {
                let condition =
                    self.lower_expression_with_side_effects(&cond.condition, module, sink)?;
                let varying = self.varying_operand(&condition);
                let dynamic_condition = varying.is_some();
                let cond_type = self.infer_type(&condition)?;
                if !cond_type.is_condition() {
                    self.record_error_at(
                        SemanticErrorKind::InvalidCondition {
                            found: cond_type.to_string(),
                        },
                        cond.span,
                    );
                }

                // Snapshot the condition into a temporary BEFORE either
                // branch runs: the then-branch may assign variables the
                // condition reads, and a re-evaluated else-guard would then
                // see the mutated state and fire as well.
                //
                // The structured form needs no snapshot and must not use one.
                // Its condition is evaluated once, at the branch, and every read
                // inside an arm resolves against the definitions reaching that
                // arm — so the hazard the snapshot exists for cannot arise, and
                // the snapshot variable's own assignment only ever went into the
                // flat list.
                let unsnapshotted = condition.clone();
                let (condition, condition_site) =
                    self.snapshot_guard_with_site(condition, cond.span, module, sink)?;

                self.guard_stack.push(condition.clone());
                self.open_region();
                if dynamic_condition {
                    self.dynamic_analog_operator_guard_depth += 1;
                }
                let previous = self.varying_guard;
                self.varying_guard = previous.or(varying);
                let then_result = self.analyze_statement(&cond.then_branch, module, sink);
                self.varying_guard = previous;
                if dynamic_condition {
                    self.dynamic_analog_operator_guard_depth -= 1;
                }
                then_result?;
                let then_body = self.close_region();
                self.guard_stack.pop();

                let mut else_body = Vec::new();
                if let Some(else_branch) = &cond.else_branch {
                    self.guard_stack.push(Self::not_expr(condition.clone()));
                    self.open_region();
                    if dynamic_condition {
                        self.dynamic_analog_operator_guard_depth += 1;
                    }
                    let previous = self.varying_guard;
                    self.varying_guard = previous.or(varying);
                    let else_result = self.analyze_statement(else_branch, module, sink);
                    self.varying_guard = previous;
                    if dynamic_condition {
                        self.dynamic_analog_operator_guard_depth -= 1;
                    }
                    else_result?;
                    else_body = self.close_region();
                    self.guard_stack.pop();
                }

                self.record_region(AnalyzedRegion::Conditional {
                    condition: unsnapshotted,
                    condition_site,
                    then_body,
                    else_body,
                    span: cond.span,
                });
            }
            AnalogStatement::Case(case_stmt) => {
                // A selector of discrete storage, or a label holding `x` or
                // `z`, compares the four-state bits as `===` does (IEEE
                // 1364-2005 section 9.5; Verilog-AMS LRM 2.4 section 7.3.2),
                // so an `x` or `z` selector takes its own arm or the default
                // rather than refusing the read.
                let mut bit_labels = self.lower_analog_case_labels(case_stmt)?;
                let compares_bits = bit_labels.is_some();
                let compares_strings = !compares_bits && self.is_string_operand(&case_stmt.expr);
                let mut numeric = if compares_bits || compares_strings {
                    None
                } else {
                    self.size_case_operands(case_stmt)
                };
                let (selector, mut dynamic_case) = if compares_bits {
                    // Analog code cannot write discrete storage.
                    (None, true)
                } else {
                    let selector = if compares_strings {
                        let selector =
                            self.settle_run_time_string(&case_stmt.expr, module, sink)?;
                        self.string_comparison_operand(&selector)?
                    } else {
                        let sized = numeric.as_mut().and_then(Iterator::next);
                        self.lower_expression_with_side_effects(
                            sized.as_ref().unwrap_or(&case_stmt.expr),
                            module,
                            sink,
                        )?
                    };
                    let dynamic = !self.expression_is_simulation_invariant(&selector);
                    let selector = if !dynamic
                        && matches!(selector, Expression::Number(_) | Expression::Identifier(_))
                    {
                        selector
                    } else {
                        // A later label may change the variable being tested.
                        // Both execution forms need the same captured selector.
                        self.capture_case_selector(selector, case_stmt.span, module, sink)?
                    };
                    (Some(selector), dynamic)
                };

                // VAMS 2.4 section 5.8.3 specifies a linear search. The flat
                // stream gates each label's effects and comparison with all
                // earlier misses. The region tree puts that same prelude on
                // the preceding arm's else edge.
                let mut prior_match: Option<Expression> = None;
                let mut labels = Vec::new();
                for item in &case_stmt.items {
                    if let Some(prior) = &prior_match {
                        self.guard_stack.push(Self::not_expr(prior.clone()));
                    }
                    self.open_region();
                    let mut matches = None;
                    for label in &item.matches {
                        let eq = if let Some(selector) = &selector {
                            let operand = if compares_strings {
                                if !self.is_string_operand(label) {
                                    return Err(CompileError::Semantic(SemanticError::new(
                                        SemanticErrorKind::TypeMismatch {
                                            expected: "a string, as the case selector is".into(),
                                            found: "a value that is not a string".into(),
                                            context: "a case item".into(),
                                        },
                                        label.span(),
                                    )));
                                }
                                let label = self.settle_run_time_string(label, module, sink)?;
                                self.string_comparison_operand(&label)?
                            } else {
                                numeric
                                    .as_mut()
                                    .and_then(Iterator::next)
                                    .unwrap_or_else(|| label.clone())
                            };
                            Self::binary_expr(BinaryOp::Eq, selector.clone(), operand)
                        } else {
                            bit_labels
                                .as_mut()
                                .and_then(Iterator::next)
                                .expect("one comparison per case label")
                        };
                        matches = Some(match matches {
                            Some(previous) => Self::binary_expr(BinaryOp::Or, previous, eq),
                            None => eq,
                        });
                    }
                    let condition = matches.expect("a non-default arm has at least one label");
                    // Comma-separated labels use the same short circuit as
                    // logical OR. Bit and string projections are already lowered.
                    let condition = if compares_bits || compares_strings {
                        condition
                    } else {
                        self.lower_expression_with_side_effects(&condition, module, sink)?
                    };
                    dynamic_case |= !self.expression_is_simulation_invariant(&condition);
                    let prelude = self.close_region();
                    let (matched, site) = self.snapshot_guard_with_site(
                        condition.clone(),
                        case_stmt.span,
                        module,
                        sink,
                    )?;
                    if prior_match.is_some() {
                        self.guard_stack.pop();
                    }
                    // A skipped snapshot is false. Accumulating misses in a
                    // separate flat temporary keeps large case statements linear.
                    let guard = match prior_match {
                        Some(prior) => {
                            let guard = Self::binary_expr(
                                BinaryOp::And,
                                matched.clone(),
                                Self::not_expr(prior.clone()),
                            );
                            let either = Self::binary_expr(BinaryOp::Or, prior, matched);
                            prior_match =
                                Some(self.snapshot_guard(either, case_stmt.span, module, sink)?);
                            guard
                        }
                        None => {
                            prior_match = Some(matched.clone());
                            matched
                        }
                    };
                    labels.push((guard, condition, site, prelude));
                }
                let mut arms = Vec::new();
                for (item, (guard, condition, site, prelude)) in case_stmt.items.iter().zip(labels)
                {
                    self.guard_stack.push(guard);
                    self.open_region();
                    if dynamic_case {
                        self.dynamic_analog_operator_guard_depth += 1;
                    }
                    let arm_result = self.analyze_statement(&item.statement, module, sink);
                    if dynamic_case {
                        self.dynamic_analog_operator_guard_depth -= 1;
                    }
                    arm_result?;
                    let body = self.close_region();
                    self.guard_stack.pop();
                    arms.push((condition, site, prelude, body));
                }

                let mut chain: Vec<AnalyzedRegion> = Vec::new();
                if let Some(default) = &case_stmt.default {
                    match prior_match {
                        Some(prior) => {
                            self.guard_stack.push(Self::not_expr(prior));
                            self.open_region();
                            if dynamic_case {
                                self.dynamic_analog_operator_guard_depth += 1;
                            }
                            let default_result = self.analyze_statement(default, module, sink);
                            if dynamic_case {
                                self.dynamic_analog_operator_guard_depth -= 1;
                            }
                            default_result?;
                            chain = self.close_region();
                            self.guard_stack.pop();
                        }
                        None => {
                            self.open_region();
                            if dynamic_case {
                                self.dynamic_analog_operator_guard_depth += 1;
                            }
                            let default_result = self.analyze_statement(default, module, sink);
                            if dynamic_case {
                                self.dynamic_analog_operator_guard_depth -= 1;
                            }
                            default_result?;
                            chain = self.close_region();
                        }
                    }
                }

                for (condition, condition_site, mut prelude, then_body) in arms.into_iter().rev() {
                    prelude.push(AnalyzedRegion::Conditional {
                        condition,
                        condition_site,
                        then_body,
                        else_body: chain,
                        span: case_stmt.span,
                    });
                    chain = prelude;
                }
                for region in chain {
                    self.record_region(region);
                }
            }
            // A genvar loop is unrolled at elaboration: each iteration is
            // straight-line code, so an analog operator in its body runs on
            // every evaluation, as VAMS-2023 section 4.5.15 requires.
            AnalogStatement::For(for_stmt) if self.is_analog_genvar_loop(for_stmt) => {
                let outer = self.unrolled_locals.take();
                let result = self.unroll_analog_genvar(for_stmt, module, sink);
                self.unrolled_locals = outer;
                result?;
            }
            AnalogStatement::For(for_stmt) => {
                self.dynamic_analog_operator_guard_depth += 1;
                let result =
                    self.with_unrolled_locals(|this| this.analyze_for(for_stmt, module, sink));
                self.dynamic_analog_operator_guard_depth -= 1;
                result?;
            }
            AnalogStatement::Repeat(repeat) => {
                self.dynamic_analog_operator_guard_depth += 1;
                let count_expr =
                    self.lower_expression_with_side_effects(&repeat.count, module, sink);
                let result = count_expr.and_then(|count_expr| {
                    // Snapshot once (VAMS 2.4 §5.9.1). Use the same checked
                    // integer conversion (§4.2.1.1) on both sides of unrolling.
                    let count = self
                        .eval_const_invariant(&count_expr)
                        .map(|value| {
                            real_to_integer(value)
                                .map(|n| n.max(0) as usize)
                                .map_err(|error| {
                                    CompileError::Semantic(SemanticError::new(
                                        SemanticErrorKind::InvalidExpression(format!(
                                            "invalid repeat count {value}: {error}"
                                        )),
                                        repeat.count.span(),
                                    ))
                                })
                        })
                        .transpose()?;
                    match count {
                        Some(count) if count <= crate::compile_stack::unroll_limit() => self
                            .with_unrolled_locals(|this| {
                                for _ in 0..count {
                                    this.analyze_statement(&repeat.body, module, sink)?;
                                }
                                Ok(())
                            }),
                        Some(count) => Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidAnalogOperator(format!(
                                "this repeat runs {count} times, more than the {} iterations \
                                 this machine's memory holds once each is unrolled",
                                crate::compile_stack::unroll_limit()
                            )),
                            repeat.span,
                        ))),
                        // Runtime-dependent count: lower to a runtime loop with
                        // a synthesized counter
                        None => self.lower_runtime_repeat(repeat, count_expr, module, sink),
                    }
                });
                self.dynamic_analog_operator_guard_depth -= 1;
                result?;
            }
            AnalogStatement::While(while_stmt) => {
                self.dynamic_analog_operator_guard_depth += 1;
                // A test that extracts a function body or a conversion into
                // statements has to execute those statements at every visit,
                // including the final false test. Emit the same source test
                // at entry and on the sole back edge. Pure expressions keep
                // their direct loop-header representation.
                let mut retest = None;
                let condition =
                    if self.expression_contains_output_function_call(&while_stmt.condition) {
                        let name = self.temporary_name("$rspice$while_test");
                        let span = while_stmt.condition.span();
                        self.register_function_temp(module, name.clone(), VarType::Real, span)?;
                        let update = AnalogStatement::Assignment(AssignmentStmt {
                            target: LValue::Variable {
                                name: name.clone(),
                                span,
                            },
                            value: while_stmt.condition.clone(),
                            span,
                        });
                        let initial = self.analyze_statement(&update, module, sink);
                        retest = Some(update);
                        initial.map(|()| Expression::Identifier(Identifier { name, span }))
                    } else {
                        self.lower_expression_with_side_effects(&while_stmt.condition, module, sink)
                    };
                let result =
                    condition.and_then(|condition| match self.eval_const_invariant(&condition) {
                        Some(0.0) => Ok(()), // statically dead loop
                        Some(_) => Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidAnalogOperator(
                                "while loop condition is constant-true (infinite loop)".into(),
                            ),
                            while_stmt.span,
                        ))),
                        None => {
                            // Runtime condition: lower to a runtime loop
                            let cond_type = self.infer_type(&condition)?;
                            if !cond_type.is_condition() {
                                self.record_error_at(
                                    SemanticErrorKind::InvalidCondition {
                                        found: cond_type.to_string(),
                                    },
                                    while_stmt.span,
                                );
                            }
                            // The structured loop sits inside whatever conditional
                            // region encloses it, so folding the guard in again
                            // would only add a read of a snapshot variable that the
                            // region body never assigns.
                            let unguarded = condition.clone();
                            let site = self.next_analog_site();
                            let condition_guard = self.active_condition_guard();
                            let condition = self.fold_guard_into_condition(condition);
                            let outermost = self.open_loop_contributions();
                            let (body, regions) =
                                self.analyze_loop_body(&while_stmt.body, retest.as_ref(), module)?;
                            let contributions = self.take_loop_contributions(outermost);
                            self.record_region(AnalyzedRegion::Loop {
                                condition: unguarded,
                                site,
                                body: regions,
                                span: while_stmt.span,
                            });
                            sink.push(AnalyzedStatement::Loop(AnalyzedLoop {
                                condition,
                                site,
                                condition_guard,
                                body,
                                span: while_stmt.span,
                            }));
                            self.finish_loop_contributions(contributions, module, sink)
                        }
                    });
                self.dynamic_analog_operator_guard_depth -= 1;
                result?;
            }
            AnalogStatement::EventControl(event_ctrl) => {
                let unfiltered_initial_step = matches!(
                    &event_ctrl.event,
                    EventExpr::InitialStep { analyses, .. } if analyses.is_empty()
                );
                let operand = usize::from(matches!(
                    &*event_ctrl.statement,
                    AnalogStatement::Assignment(assign)
                        if self.assignment_events.synthesizes_operand(&assign.target)
                ));
                self.assignment_events.operand_depth += operand;
                let guard = self.event_guard(&event_ctrl.event, module, sink);
                self.assignment_events.operand_depth -= operand;
                let EventLowering::Guard(mut guard) = guard?;
                // A negative edge flag is internal to the settled pass. Its
                // Active round has already executed this control. Keep the
                // detector in the predicate so it can still schedule its next
                // breakpoint, but don't run the same OR body a second time.
                let mut flags = Vec::new();
                if !self.digital_edges.is_empty() {
                    visit_expression(&guard, &mut |expression| {
                        if let Expression::Identifier(id) = expression
                            && self
                                .digital_edges
                                .iter()
                                .any(|(name, _, _)| *name == id.name)
                            && !flags.contains(&id.name)
                        {
                            flags.push(id.name.clone());
                        }
                    });
                    for name in &flags {
                        let span = event_ctrl.span;
                        let flag = Expression::Identifier(Identifier {
                            name: name.clone(),
                            span,
                        });
                        let zero = Self::number_expr(0.0, span);
                        guard = if matches!(guard, Expression::Identifier(_)) {
                            Self::binary_expr(BinaryOp::Gt, flag, zero)
                        } else {
                            Self::binary_expr(
                                BinaryOp::And,
                                guard,
                                Self::binary_expr(BinaryOp::Ge, flag, zero),
                            )
                        };
                    }
                }
                // The canonical HIR must retain the event predicate as
                // structured control flow. The snapshot below exists only for
                // the legacy flattened assignment stream; recording event-body
                // assignments directly in the enclosing region would make
                // generated backends execute every event unconditionally.
                let unsnapshotted = guard.clone();
                // Snapshot: the body must not perturb its own guard.
                let (guard, condition_site) =
                    self.snapshot_guard_with_site(guard, event_ctrl.span, module, sink)?;
                // The guard snapshot is an evaluation-local implementation
                // detail, not event-controlled procedural state. Start the
                // write set after it has been emitted so only the event body
                // participates in accepted/candidate transactions.
                let body_start = sink.len();
                let initial_guard_name = match &guard {
                    Expression::Identifier(identifier) if unfiltered_initial_step => {
                        Some(identifier.name.clone())
                    }
                    _ => None,
                };
                self.guard_stack.push(guard);
                self.open_region();
                if let Some(name) = initial_guard_name {
                    self.unfiltered_initial_step_guards.push(name);
                }
                self.dynamic_analog_operator_guard_depth += 1;
                // The predicate still names the exact digital flags here.
                // Keep this identity through lowering even when another
                // clock, timer or crossing reads the same discrete signal.
                let depth = self.assignment_events.event_flags.len();
                for name in flags {
                    if !self.assignment_events.event_flags.contains(&name) {
                        self.assignment_events.event_flags.push(name);
                    }
                }
                self.assignment_events.event_depth += 1;
                // Publish all monitored functions from this analog solution
                // together. Otherwise a digital process can rearm between two
                // simultaneous timers or crossings. Authored assignments keep
                // their own source order, including whole-array groups.
                let previous = self.occurrence_source;
                if operand != 0 {
                    let site = condition_site.unwrap_or_else(|| self.next_analog_site()).0;
                    let group = *self.assignment_events.function_group.get_or_insert(site);
                    self.occurrence_source =
                        Some(crate::analog_occurrences::AnalogOccurrenceSource {
                            group,
                            member: site,
                        });
                }
                let body_result = self.analyze_statement(&event_ctrl.statement, module, sink);
                self.occurrence_source = previous;
                self.assignment_events.event_flags.truncate(depth);
                self.assignment_events.event_depth -= 1;
                self.dynamic_analog_operator_guard_depth -= 1;
                body_result?;
                let then_body = self.close_region();
                Self::record_transactional_variables(&sink[body_start..], module, true);
                if unfiltered_initial_step {
                    self.unfiltered_initial_step_guards.pop();
                }
                self.guard_stack.pop();
                self.record_region(AnalyzedRegion::Conditional {
                    condition: unsnapshotted,
                    condition_site,
                    then_body,
                    else_body: Vec::new(),
                    span: event_ctrl.span,
                });
            }
            AnalogStatement::IndirectContribution(stmt) => {
                self.analyze_indirect_contribution(stmt, module, sink)?;
            }
            // $bound_step and $discontinuity steer the transient stepper
            // through hidden per-evaluation variables; the output tasks
            // ($strobe, $display, ...) journal their arguments, and the host
            // prints the calls of accepted evaluations only
            AnalogStatement::Call(call) if Self::string_write_assignment(call).is_some() => {
                let assignment = Self::string_write_assignment(call).expect("checked");
                self.analyze_statement(&AnalogStatement::Assignment(assignment), module, sink)?;
            }
            AnalogStatement::Call(call) => match call.name.as_str() {
                "$finish" | "$stop" => {
                    self.ordinary_effect(call.span, module, sink, |this, module, sink| {
                        this.analyze_control_task(call, module, sink)
                    })?
                }
                "$monitoroff" | "$monitoron" => {
                    self.validate_system_task_arity(call, 0, Some(0))?;
                    self.control_monitor(call, module, sink);
                }
                // Elaboration, not evaluation: the net becomes a hidden
                // terminal, and the statement form discards the value.
                name if node_aliases::is_alias_call(name) => {
                    self.record_node_alias(name, &call.args, call.span)?;
                }
                "$bound_step" => {
                    self.validate_system_task_arity(call, 1, Some(1))?;
                    self.analyze_bound_step(call, module, sink)?;
                }
                "$discontinuity" => {
                    self.validate_system_task_arity(call, 0, Some(1))?;
                    self.analyze_discontinuity(call, module, sink)?;
                }
                name if Self::is_no_effect_system_task(name)
                    || Self::is_descriptor_task(name)
                    || matches!(name, "$debug" | "$fatal") =>
                {
                    self.ordinary_effect(call.span, module, sink, |this, module, sink| {
                        this.analyze_output_task(call, module, sink)
                    })?;
                }
                // Such a call is made for what it reads into its variables
                // or where it moves in the file; its value is discarded.
                name if AnalogSystemFunction::from_name(name)
                    .is_some_and(AnalogSystemFunction::is_statement) =>
                {
                    let function = SystemFunction {
                        name: call.name.clone(),
                        args: call.args.clone(),
                        span: call.span,
                    };
                    self.ordinary_effect(call.span, module, sink, |this, module, sink| {
                        this.materialize_system_value_call(&function, module, sink)
                    })?;
                }
                _ => return Err(Self::unknown_system_task_error(call)),
            },
            AnalogStatement::Disable(_) | AnalogStatement::Null(_) => {}
        }
        Ok(())
    }

    const MAX_STATIC_UNROLL_ITERATIONS: usize = 32;

    fn analyze_control_task(
        &mut self,
        call: &CallStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        use crate::analog_tasks::{AnalogTaskCall, AnalogTaskKind, AnalogTaskOperand};
        self.validate_system_task_arity(call, 0, Some(1))?;
        let task_kind = if call.name == "$stop" {
            // LRM 2.4 section 9.7.2: `$stop` has no meaning before the
            // simulation it suspends exists.
            if self.in_analog_initial {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(
                        "$stop cannot be called in an analog initial block (LRM 2.4 section 9.7.2)"
                            .into(),
                    ),
                    call.span,
                )));
            }
            AnalogTaskKind::Stop
        } else {
            AnalogTaskKind::Finish
        };
        let diagnostic = match call.args.first() {
            Some(argument) => self.lower_expression_with_side_effects(argument, module, sink)?,
            None => Self::number_expr(1.0, call.span),
        };
        let kind = self.infer_type(&diagnostic)?;
        if !kind.is_numeric() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::TypeMismatch {
                    expected: "numeric diagnostic level".into(),
                    found: kind.to_string(),
                    context: call.name.to_string(),
                },
                call.span,
            )));
        }
        let mut task = AnalogTaskCall {
            kind: task_kind,
            site: self.next_analog_site().0,
            instance: SmolStr::default(),
            guard: None,
            arguments: vec![AnalogTaskOperand::Integer(diagnostic)],
            span: call.span,
            initialization: self.in_analog_initial,
        };
        self.record_region(AnalyzedRegion::Task(task.clone()));
        task.guard = self.current_guard();
        sink.push(AnalyzedStatement::Task(task));
        Ok(())
    }
    /// The file output tasks, whose first argument is the descriptor.
    fn is_descriptor_task(name: &str) -> bool {
        matches!(
            name,
            "$fdisplay" | "$fwrite" | "$fstrobe" | "$fmonitor" | "$fdebug" | "$fclose" | "$fflush"
        )
    }

    /// `$strobe`, `$display`, `$write`, `$monitor`, `$debug`, `$info`,
    /// `$warning`, `$error` and `$fatal`, and the file tasks `$fdisplay`,
    /// `$fwrite`, `$fstrobe`, `$fmonitor`, `$fdebug`, `$fclose` and `$fflush`. Fixed strings
    /// stay in the task table. A string variable supplies its text index
    /// when the call runs or when a registered monitor observes a change.
    fn analyze_output_task(
        &mut self,
        call: &CallStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        use crate::analog_tasks::{AnalogTaskCall, AnalogTaskKind, AnalogTaskOperand};
        let control = call.name == "$fatal";
        if self.discard_output_tasks && !control && !Self::is_descriptor_task(&call.name) {
            self.warn_no_effect_system_task(call);
            return Ok(());
        }
        let kind = match call.name.as_str() {
            "$display" => AnalogTaskKind::Display,
            "$write" => AnalogTaskKind::Write,
            "$strobe" => AnalogTaskKind::Strobe,
            "$monitor" => AnalogTaskKind::Monitor,
            "$debug" => AnalogTaskKind::Debug,
            "$info" => AnalogTaskKind::Info,
            "$warning" => AnalogTaskKind::Warning,
            "$error" => AnalogTaskKind::Error,
            "$fatal" => AnalogTaskKind::Fatal,
            "$fdisplay" => AnalogTaskKind::FileDisplay,
            "$fwrite" => AnalogTaskKind::FileWrite,
            "$fstrobe" => AnalogTaskKind::FileStrobe,
            "$fmonitor" => AnalogTaskKind::FileMonitor,
            "$fdebug" => AnalogTaskKind::FileDebug,
            "$fclose" => AnalogTaskKind::FileClose,
            // A write reaches its file when its point is accepted, so
            // flushing every file has nothing left to do.
            "$fflush" if call.args.is_empty() => return Ok(()),
            "$fflush" => AnalogTaskKind::FileFlush,
            _ => return Err(Self::unknown_system_task_error(call)),
        };
        if kind.writes_file() {
            let most =
                matches!(kind, AnalogTaskKind::FileClose | AnalogTaskKind::FileFlush).then_some(1);
            self.validate_system_task_arity(call, 1, most)?;
        }
        let mut arguments = Vec::with_capacity(call.args.len() + 1);
        let mut lowered = Vec::new();
        // `$fatal`'s level: 1 when absent, as `$finish`'s (LRM 2.4 section
        // 9.7.3); the message follows it.
        let mut leading = call.args.as_slice();
        if control {
            let level = match leading.split_first() {
                Some((level, rest)) => {
                    leading = rest;
                    self.lower_expression_with_side_effects(level, module, &mut lowered)?
                }
                None => Self::number_expr(1.0, call.span),
            };
            if let Some(level) = self.eval_const_invariant(&level)
                && !(0.0..=2.0).contains(&level.round())
            {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(format!(
                        "$fatal's finish number must be 0, 1 or 2, got {level}"
                    )),
                    call.span,
                )));
            }
            arguments.push(AnalogTaskOperand::Integer(level));
        }
        for (position, argument) in leading.iter().enumerate() {
            let descriptor = position == 0 && kind.writes_file();
            if !descriptor && let Some(text) = self.fixed_string_text(argument) {
                arguments.push(AnalogTaskOperand::String(text));
                continue;
            }
            if !descriptor && self.is_string_operand(argument) {
                self.has_output_strings = true;
                let argument = self.settle_run_time_string(argument, module, &mut lowered)?;
                let selector = self.string_variable_value(&argument)?;
                let index =
                    self.lower_expression_with_side_effects(&selector, module, &mut lowered)?;
                arguments.push(AnalogTaskOperand::StringIndex {
                    index,
                    values: Default::default(),
                });
                continue;
            }
            let typed = self
                .lower_expression_with_side_effects(argument, module, &mut lowered)
                .and_then(|value| Ok((self.infer_type(&value)?, value)));
            match typed {
                Ok((ValueType::Integer | ValueType::Boolean, value)) => {
                    arguments.push(AnalogTaskOperand::Integer(value));
                }
                Ok((found, value)) if found.is_numeric() && !descriptor => {
                    arguments.push(AnalogTaskOperand::Real(value));
                }
                Ok(_) if descriptor => {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::TypeMismatch {
                            expected: "integer file or multichannel descriptor".into(),
                            found: "a non-integer value".into(),
                            context: call.name.to_string(),
                        },
                        call.span,
                    )));
                }
                _ if control || kind.writes_file() => {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "System task '{}' takes only string literals and numbers here.",
                            call.name
                        )),
                        call.span,
                    )));
                }
                _ => {
                    self.warn(
                        NO_EFFECT_SYSTEM_TASK_CODE,
                        format!(
                            "System task '{}' is parsed and discarded: an argument is neither a string literal nor a number, so the call writes nothing at run time.",
                            call.name
                        ),
                        call.span,
                    );
                    return Ok(());
                }
            }
        }
        sink.append(&mut lowered);
        if matches!(kind, AnalogTaskKind::Monitor | AnalogTaskKind::FileMonitor) {
            self.register_monitor(call, kind, arguments, module, sink);
            return Ok(());
        }
        if kind == AnalogTaskKind::FileClose
            && self.monitors.track_closes
            && let [AnalogTaskOperand::Integer(descriptor)] = arguments.as_mut_slice()
        {
            self.close_monitors(descriptor, call.span, module, sink);
        }
        let mut task = AnalogTaskCall {
            kind,
            site: self.next_analog_site().0,
            instance: SmolStr::default(),
            guard: None,
            arguments,
            span: call.span,
            initialization: self.in_analog_initial,
        };
        self.record_region(AnalyzedRegion::Task(task.clone()));
        task.guard = self.current_guard();
        sink.push(AnalyzedStatement::Task(task));
        Ok(())
    }

    /// Whether `for_stmt` steps a genvar, so elaboration unrolls it.
    fn is_analog_genvar_loop(&self, for_stmt: &ForStmt) -> bool {
        self.symbols
            .lookup(&for_stmt.var)
            .is_some_and(|symbol| symbol.kind == SymbolKind::LoopVar)
    }

    /// Analyze a for loop: statically unroll when the bounds fold to
    /// compile-time constants, otherwise lower to a runtime loop
    fn analyze_for(
        &mut self,
        for_stmt: &ForStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let loop_var = self.resolve_substituted_name(&for_stmt.var);
        let Some(counter) = self.symbols.lookup(&loop_var) else {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UndeclaredSymbol {
                    name: loop_var.clone(),
                },
                for_stmt.span,
            )));
        };
        let counter_type = counter.value_type;

        if *for_stmt.update.target_name() != for_stmt.var {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(
                    "for-loop update must assign the loop variable".into(),
                ),
                for_stmt.span,
            )));
        }

        let sized = self.sized_for_loop(for_stmt, counter_type);
        let for_stmt = sized.as_ref();
        let init = self.lower_expression_without_side_effects(&for_stmt.init, "for-loop init")?;
        let init_value = self.constant_loop_assignment(&init, counter_type);
        if let Some(value) = init_value
            && !function_effects::may_write_variable(
                &for_stmt.body,
                &for_stmt.var,
                &self.user_functions,
            )
            && let Some(iterations) =
                self.static_for_iteration_count(for_stmt, value, counter_type)?
            && (iterations <= Self::MAX_STATIC_UNROLL_ITERATIONS
                || Self::statement_contains_contribution(&for_stmt.body))
        {
            self.unroll_for(for_stmt, value, counter_type, iterations, module, sink)
        } else if let Some(iterations) = self.parameter_bounded_ddx_iterations(for_stmt, init_value)
        {
            self.unroll_guarded_for(for_stmt, iterations, module, sink)
        } else {
            self.lower_runtime_for(for_stmt, module, sink)
        }
    }

    /// Both static trip-count analysis and runtime loop lowering must see the
    /// same widths. Size once before testing the first iteration.
    fn sized_for_loop<'a>(
        &self,
        for_stmt: &'a ForStmt,
        counter_type: ValueType,
    ) -> std::borrow::Cow<'a, ForStmt> {
        let mut sized = std::borrow::Cow::Borrowed(for_stmt);
        if let Some(init) = self.size_analog_operands(&for_stmt.init, counter_type) {
            sized.to_mut().init = init;
        }
        if let Some(condition) = self.size_analog_operands(&for_stmt.condition, ValueType::Unknown)
        {
            sized.to_mut().condition = condition;
        }
        if let Some(update) = self.size_analog_operands(&for_stmt.update.value, counter_type) {
            sized.to_mut().update.value = update;
        }
        sized
    }

    /// Fold a lowered RHS with the same conversion as a write to the counter.
    /// An invalid conversion must remain a runtime check on the path taken.
    fn constant_loop_assignment(
        &self,
        expression: &Expression,
        counter_type: ValueType,
    ) -> Option<ConstantValue> {
        let value = self.eval_const_invariant(expression)?;
        match counter_type {
            ValueType::Integer => Some(ConstantValue::Integer(i64::from(
                real_to_integer(value).ok()?,
            ))),
            ValueType::Real if value.is_finite() => Some(ConstantValue::Real(value)),
            _ => None,
        }
    }

    fn constant_loop_update(
        &mut self,
        for_stmt: &ForStmt,
        counter_type: ValueType,
    ) -> Option<ConstantValue> {
        let update = self
            .lower_expression_without_side_effects(&for_stmt.update.value, "for-loop update")
            .ok()?;
        self.constant_loop_assignment(&update, counter_type)
    }

    /// Prove the entire trip count before emitting any statements. An update
    /// or condition may first read a configurable parameter on a later pass.
    fn static_for_iteration_count(
        &mut self,
        for_stmt: &ForStmt,
        mut value: ConstantValue,
        counter_type: ValueType,
    ) -> CompileResult<Option<usize>> {
        let limit = crate::compile_stack::unroll_limit();
        self.subst_stack.push(HashMap::new());
        let count = (|| {
            for iterations in 0..=limit {
                self.subst_stack
                    .last_mut()
                    .expect("counter frame")
                    .insert(for_stmt.var.clone(), value.literal(for_stmt.span));
                let Some(condition) = self
                    .lower_expression_without_side_effects(
                        &for_stmt.condition,
                        "for-loop condition",
                    )
                    .ok()
                    .and_then(|expr| self.eval_const_invariant_value(&expr))
                else {
                    return Ok(None);
                };
                if !condition.is_truthy() {
                    return Ok(Some(iterations));
                }
                let Some(next) = self.constant_loop_update(for_stmt, counter_type) else {
                    return Ok(None);
                };
                // A real counter's sign at zero can affect its condition.
                if next.as_f64().to_bits() == value.as_f64().to_bits() {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidAnalogOperator(format!(
                            "for-loop update leaves '{}' unchanged at {} while the condition is true",
                            for_stmt.var,
                            value.as_f64()
                        )),
                        for_stmt.update.span,
                    )));
                }
                value = next;
            }
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "this loop runs more than {limit} times, more than this machine's memory \
                     holds once each iteration is unrolled"
                )),
                for_stmt.span,
            )))
        })();
        self.subst_stack.pop();
        count
    }

    fn statement_contains_contribution(stmt: &AnalogStatement) -> bool {
        match stmt {
            AnalogStatement::Contribution(_) | AnalogStatement::IndirectContribution(_) => true,
            AnalogStatement::Block(block) => block
                .statements
                .iter()
                .any(Self::statement_contains_contribution),
            AnalogStatement::Conditional(cond) => {
                Self::statement_contains_contribution(&cond.then_branch)
                    || cond
                        .else_branch
                        .as_deref()
                        .is_some_and(Self::statement_contains_contribution)
            }
            AnalogStatement::Case(case_stmt) => {
                case_stmt
                    .items
                    .iter()
                    .any(|item| Self::statement_contains_contribution(&item.statement))
                    || case_stmt
                        .default
                        .as_deref()
                        .is_some_and(Self::statement_contains_contribution)
            }
            AnalogStatement::For(for_stmt) => Self::statement_contains_contribution(&for_stmt.body),
            AnalogStatement::Repeat(repeat) => Self::statement_contains_contribution(&repeat.body),
            AnalogStatement::While(while_stmt) => {
                Self::statement_contains_contribution(&while_stmt.body)
            }
            AnalogStatement::EventControl(event_ctrl) => {
                Self::statement_contains_contribution(&event_ctrl.statement)
            }
            AnalogStatement::Assignment(_)
            | AnalogStatement::Call(_)
            | AnalogStatement::Disable(_)
            | AnalogStatement::Null(_) => false,
        }
    }

    /// Statically unroll a for loop with compile-time-constant bounds
    fn unroll_for(
        &mut self,
        for_stmt: &ForStmt,
        mut value: ConstantValue,
        counter_type: ValueType,
        iterations: usize,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        self.analyze_assignment(
            &AssignmentStmt {
                target: LValue::Variable {
                    name: for_stmt.var.clone(),
                    span: for_stmt.span,
                },
                value: value.literal(for_stmt.span),
                span: for_stmt.span,
            },
            module,
            sink,
        )?;
        for _ in 0..iterations {
            self.subst_stack.push(HashMap::from([(
                for_stmt.var.clone(),
                value.literal(for_stmt.span),
            )]));
            let next = self.constant_loop_update(for_stmt, counter_type);
            let body = self.analyze_statement(&for_stmt.body, module, sink);
            self.subst_stack.pop();
            body?;
            value = next.ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(
                        "for-loop update stopped folding during unrolling".into(),
                    ),
                    for_stmt.span,
                ))
            })?;
            self.analyze_assignment(
                &AssignmentStmt {
                    target: for_stmt.update.target.clone(),
                    value: value.literal(for_stmt.update.span),
                    span: for_stmt.update.span,
                },
                module,
                sink,
            )?;
        }
        Ok(())
    }

    fn capture_case_selector(
        &mut self,
        selector: Expression,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        Ok(self.capture_guard(selector, span, module, sink, true)?.0)
    }

    /// Materialize a guard expression into a synthesized variable assigned
    /// once at this point in the statement stream.
    ///
    /// Guards must capture the state at evaluation time: branch bodies may
    /// assign variables their own guard reads, and re-evaluating the raw
    /// expression inside each guarded assignment would observe the
    /// mutation (e.g. `if (x == UNSET) x = a; else x = x + b;` must never
    /// run both arms). Only numeric literals pass through.
    fn snapshot_guard(
        &mut self,
        condition: Expression,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        Ok(self
            .snapshot_guard_with_site(condition, span, module, sink)?
            .0)
    }

    /// [`Self::snapshot_guard`], also reporting the site the snapshot statement
    /// was stamped with.
    ///
    /// `None` means the condition passed through unsnapshotted, which happens
    /// for a numeric literal, which cannot own a
    /// state record, so an unpaired condition is a leaf rather than a hole.
    fn snapshot_guard_with_site(
        &mut self,
        condition: Expression,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<(Expression, Option<AnalogSiteId>)> {
        self.capture_guard(condition, span, module, sink, false)
    }

    fn capture_guard(
        &mut self,
        condition: Expression,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
        record_region: bool,
    ) -> CompileResult<(Expression, Option<AnalogSiteId>)> {
        // A variable can be changed by the selected arm. Only literals are
        // intrinsically stable across execution of both flattened guards.
        if matches!(condition, Expression::Number(_)) {
            return Ok((condition, None));
        }

        self.local_counter += 1;
        let name: SmolStr = format!("{GUARD_PREFIX}{}", self.local_counter).into();

        let var_index = module.variables.len();
        module.variables.push(AnalyzedVariable {
            name: name.clone(),
            var_type: VarType::Real,
            value_type: ValueType::Real,
            is_state: false,
            retains_input: false,
            is_event_controlled: false,
            output: None,
        });
        self.define_symbol(Symbol {
            name: name.clone(),
            kind: SymbolKind::Variable,
            value_type: ValueType::Real,
            span,
            attrs: Default::default(),
        })?;

        // The snapshot is evaluated where the source evaluates the condition:
        // under the guards of every block around it, and otherwise holds zero.
        // Every consumer is gated by those same guards, so the fallback is
        // never read; what the gate removes is the evaluation itself. Taken
        // out of its block, a condition reads whatever that block did not
        // write — on a block that never runs, a local nothing ever writes.
        // diode_cmc's `expl` snapshot `abs(-fbbt / Fmaxr) < se05` sits in a
        // juncap block its default parameters never enter, so it divided by
        // that zero: real arithmetic makes the quotient an infinity the
        // comparison discards, and the small-signal replay's complex
        // arithmetic makes it NaN and refuses the device.
        let site = self.next_analog_site();
        let mut assignment = AnalyzedAssignment {
            occurrence_source: None,
            target: name.clone(),
            var_index,
            index: None,
            expression: condition,
            site,
            expression_guard: self.active_site_guard(),
            expr_type: ValueType::Real,
            span,
            unfiltered_initial_step_guard: None,
        };
        if record_region {
            self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
        }
        assignment.expression =
            self.apply_guard(assignment.expression, Self::number_expr(0.0, span));
        sink.push(AnalyzedStatement::Assignment(assignment));

        Ok((
            Expression::Identifier(Identifier { name, span }),
            Some(site),
        ))
    }

    /// Add every variable slot that an event-controlled statement can write.
    ///
    /// Runtime-indexed array writes conservatively cover the array's complete
    /// contiguous storage because the selected element is not known until an
    /// evaluation runs. Loop bodies are recursive assignment streams and are
    /// walked here rather than relying on source-level control-flow shape.
    fn record_transactional_variables(
        statements: &[AnalyzedStatement],
        module: &mut AnalyzedModule,
        event_controlled: bool,
    ) {
        fn collect(
            statements: &[AnalyzedStatement],
            module: &AnalyzedModule,
            slots: &mut Vec<usize>,
        ) {
            for statement in statements {
                match statement {
                    AnalyzedStatement::Task(_) => {}
                    AnalyzedStatement::Assignment(assignment) => {
                        // The evaluator resets solver requests at every
                        // entry and merges them explicitly across events.
                        // Their values and single-use conversion temporaries
                        // are never right-limit state. Retaining them here
                        // can turn a consumed Newton hint into a physical
                        // step or restore an expired bound at acceptance.
                        if crate::analog_tasks::SIMULATOR_CONTROL_TASK_VARIABLES
                            .contains(&assignment.target.as_str())
                            || assignment.target.starts_with("$rspice$conversion_ ")
                        {
                            continue;
                        }
                        if assignment.index.is_some() {
                            if let Some(array) = module.arrays.get(&assignment.target) {
                                slots.extend(array.base..array.base.saturating_add(array.len));
                            } else {
                                // Semantic lowering creates indexed writes
                                // only for registered arrays. If that internal
                                // invariant is ever broken, treating every
                                // slot as transactional is the conservative
                                // behavior and cannot leak speculative state.
                                slots.extend(0..module.variables.len());
                            }
                        } else {
                            slots.push(assignment.var_index);
                        }
                    }
                    AnalyzedStatement::Loop(loop_) => collect(&loop_.body, module, slots),
                    AnalyzedStatement::Initialization { body, .. } => collect(body, module, slots),
                }
            }
        }

        let mut slots = Vec::new();
        collect(statements, module, &mut slots);
        if event_controlled {
            for &slot in &slots {
                if let Some(variable) = module.variables.get_mut(slot) {
                    variable.is_event_controlled = true;
                }
            }
        }
        slots.append(&mut module.event_state_variables);
        slots.sort_unstable();
        slots.dedup();
        for &slot in &slots {
            if let Some(variable) = module.variables.get_mut(slot) {
                variable.is_state = true;
            }
        }
        module.event_state_variables = slots;
    }

    fn record_initial_state_variables(
        statements: &[AnalyzedStatement],
        module: &mut AnalyzedModule,
        module_variable_count: usize,
    ) {
        let previous = module.event_state_variables.clone();
        Self::record_transactional_variables(statements, module, false);
        module
            .event_state_variables
            .retain(|&slot| slot < module_variable_count || previous.binary_search(&slot).is_ok());
        for (slot, variable) in module
            .variables
            .iter_mut()
            .enumerate()
            .skip(module_variable_count)
        {
            variable.is_state = previous.binary_search(&slot).is_ok();
        }
    }

    /// AND the enclosing guard into a runtime loop condition so a guarded
    /// loop runs zero iterations when its guard is inactive
    fn fold_guard_into_condition(&self, condition: Expression) -> Expression {
        match self.current_guard() {
            Some(guard) => Self::binary_expr(BinaryOp::And, guard, condition),
            None => condition,
        }
    }

    /// Analyze loop-body statements into a fresh sink, tracking the
    /// runtime-loop nesting depth (contributions inside are rejected).
    /// An optional trailing statement (the for-loop update) is analyzed
    /// after the body.
    /// Analyze a runtime loop body, returning both forms of it.
    ///
    /// The single funnel for every runtime-bounded loop, which is why the
    /// structured capture lives here rather than at the three record sites.
    fn analyze_loop_body(
        &mut self,
        body: &AnalogStatement,
        trailing: Option<&AnalogStatement>,
        module: &mut AnalyzedModule,
    ) -> CompileResult<(Vec<AnalyzedStatement>, Vec<AnalyzedRegion>)> {
        let mut statements = Vec::new();
        self.runtime_loop_depth += 1;
        self.open_region();
        let result = self
            .analyze_statement(body, module, &mut statements)
            .and_then(|()| match trailing {
                Some(stmt) => self.analyze_statement(stmt, module, &mut statements),
                None => Ok(()),
            });
        let regions = self.close_region();
        self.runtime_loop_depth -= 1;
        result?;
        Ok((statements, regions))
    }

    /// Lower a for loop with runtime-dependent bounds (e.g. iterating to a
    /// parameter like BSIM4's nf finger count) into a runtime loop
    fn lower_runtime_for(
        &mut self,
        for_stmt: &ForStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        // Loop variable initialization through the normal guarded path
        let init_stmt = AssignmentStmt {
            target: LValue::Variable {
                name: for_stmt.var.clone(),
                span: for_stmt.span,
            },
            value: for_stmt.init.clone(),
            span: for_stmt.span,
        };
        self.analyze_assignment(&init_stmt, module, sink)?;

        // Condition re-evaluated each iteration, with the enclosing guard
        // folded in
        let condition =
            self.lower_expression_without_side_effects(&for_stmt.condition, "for-loop condition")?;
        let cond_type = self.infer_type(&condition)?;
        if !cond_type.is_condition() {
            self.record_error_at(
                SemanticErrorKind::InvalidCondition {
                    found: cond_type.to_string(),
                },
                for_stmt.span,
            );
        }
        let unguarded = condition.clone();
        let site = self.next_analog_site();
        let condition_guard = self.active_condition_guard();
        let condition = self.fold_guard_into_condition(condition);

        // Body, then the update assignment, inside the loop sink
        let update_stmt = AnalogStatement::Assignment((*for_stmt.update).clone());
        let outermost = self.open_loop_contributions();
        let (body, regions) = self.analyze_loop_body(&for_stmt.body, Some(&update_stmt), module)?;
        let contributions = self.take_loop_contributions(outermost);

        self.record_region(AnalyzedRegion::Loop {
            condition: unguarded,
            site,
            body: regions,
            span: for_stmt.span,
        });
        sink.push(AnalyzedStatement::Loop(AnalyzedLoop {
            condition,
            site,
            condition_guard,
            body,
            span: for_stmt.span,
        }));
        self.finish_loop_contributions(contributions, module, sink)
    }

    /// Lower a repeat loop with a runtime-dependent count into a runtime
    /// loop over a synthesized counter
    fn lower_runtime_repeat(
        &mut self,
        repeat: &RepeatStmt,
        count_expr: Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let span = repeat.span;

        // Synthesize counter and count-snapshot variables (the LRM
        // evaluates the repeat count once, before iterating)
        self.local_counter += 1;
        let idx_name: SmolStr = format!("__repeat_i {}", self.local_counter).into();
        let cnt_name: SmolStr = format!("__repeat_n {}", self.local_counter).into();
        let idx_index = module.variables.len();
        self.register_function_temp(module, idx_name.clone(), VarType::Real, span)?;
        let cnt_index = module.variables.len();
        self.register_function_temp(module, cnt_name.clone(), VarType::Real, span)?;

        let ident = |name: &SmolStr| {
            Expression::Identifier(Identifier {
                name: name.clone(),
                span,
            })
        };

        // Both lowerings enter the loop with the same count snapshot and
        // fresh index. The region already sits inside the enclosing branch.
        // In the flat form an untaken branch must not evaluate the count.
        for (target, var_index, expression) in [
            (
                cnt_name.clone(),
                cnt_index,
                Expression::Unary(UnaryExpr {
                    op: UnaryOp::ToInteger,
                    span: count_expr.span(),
                    operand: Box::new(count_expr),
                }),
            ),
            (idx_name.clone(), idx_index, Self::number_expr(0.0, span)),
        ] {
            let mut assignment = AnalyzedAssignment {
                occurrence_source: None,
                target,
                var_index,
                index: None,
                expression,
                site: self.next_analog_site(),
                expression_guard: self.active_site_guard(),
                expr_type: ValueType::Real,
                span,
                unfiltered_initial_step_guard: None,
            };
            self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
            assignment.expression =
                self.apply_guard(assignment.expression, Self::number_expr(0.0, span));
            sink.push(AnalyzedStatement::Assignment(assignment));
        }

        // while (guard && idx < cnt) { body; idx = idx + 1; }
        let unguarded = Self::binary_expr(BinaryOp::Lt, ident(&idx_name), ident(&cnt_name));
        let loop_site = self.next_analog_site();
        let condition_guard = self.active_condition_guard();
        let condition = self.fold_guard_into_condition(unguarded.clone());

        let outermost = self.open_loop_contributions();
        let (mut body, mut regions) = self.analyze_loop_body(&repeat.body, None, module)?;
        let contributions = self.take_loop_contributions(outermost);
        // The synthesized counter bump closes the loop in both forms; a
        // structured body without it would describe a loop that never advances.
        // One struct, cloned: the site travels with it, so the two copies of
        // the counter bump are paired without a second stamp.
        let increment = AnalyzedAssignment {
            occurrence_source: None,
            target: idx_name.clone(),
            var_index: idx_index,
            index: None,
            expression: Self::binary_expr(
                BinaryOp::Add,
                ident(&idx_name),
                Self::number_expr(1.0, span),
            ),
            site: self.next_analog_site(),
            expression_guard: AnalogSiteGuard::None,
            expr_type: ValueType::Real,
            span,
            unfiltered_initial_step_guard: None,
        };
        regions.push(AnalyzedRegion::Assignment(increment.clone()));
        body.push(AnalyzedStatement::Assignment(increment));

        self.record_region(AnalyzedRegion::Loop {
            condition: unguarded,
            site: loop_site,
            body: regions,
            span,
        });
        sink.push(AnalyzedStatement::Loop(AnalyzedLoop {
            condition,
            site: loop_site,
            condition_guard,
            body,
            span,
        }));
        self.finish_loop_contributions(contributions, module, sink)
    }

    /// A digital subscription sees every timer occurrence at time zero,
    /// including a periodic timer whose first occurrence predates the run.
    /// An authored analog timer remains transient-only.
    fn digital_timer_startup(&self, args: &[Expression], span: Span) -> Option<Expression> {
        if self.assignment_events.operand_depth == 0 {
            return None;
        }
        let start = &args[0];
        let fixed_start = self.eval_const_invariant(start);
        if fixed_start.is_some_and(|t| t > 0.0) {
            return None;
        }
        let number = |value| Self::number_expr(value, span);
        let fixed_period = args
            .get(1)
            .filter(|p| !matches!(p, Expression::NullArgument(_)))
            .map_or(Some(0.0), |p| self.eval_const_invariant(p));
        if let (Some(t), Some(p)) = (fixed_start, fixed_period) {
            let (due, _) =
                rspice_veriloga_runtime::evaluate_generated_timer(t, p, 0.0, 1.0, 0.0, 0.0);
            return due.then(|| number(1.0));
        }

        let binary = Self::binary_expr;
        let at_zero = binary(BinaryOp::Eq, start.clone(), number(0.0));
        if fixed_start == Some(0.0) || fixed_period.is_some_and(|p| p <= 0.0) {
            return Some(at_zero);
        }
        // Match evaluate_generated_timer's phase and roundoff at zero.
        // Keep the remainder inside the periodic arm for one-shot overrides.
        let period = &args[1];
        let periodic = binary(
            BinaryOp::And,
            binary(BinaryOp::Lt, start.clone(), number(0.0)),
            binary(BinaryOp::Gt, period.clone(), number(0.0)),
        );
        let elapsed = binary(BinaryOp::Sub, number(0.0), start.clone());
        let min = |a, b| {
            Expression::Call(CallExpr {
                resolved_builtin: true,
                name: "min".into(),
                args: vec![a, b],
                span,
            })
        };
        let phase = binary(BinaryOp::Mod, elapsed.clone(), period.clone());
        let remaining = binary(BinaryOp::Sub, period.clone(), phase.clone());
        let aligned = binary(
            BinaryOp::Le,
            min(phase, remaining),
            min(
                binary(BinaryOp::Mul, number(f64::EPSILON), elapsed),
                binary(BinaryOp::Mul, number(0.25), period.clone()),
            ),
        );
        Some(ConditionalExpr::from_arms(
            std::iter::once((periodic, aligned, span)),
            at_zero,
        ))
    }

    /// A VAMS 2.4 tolerance is a constant expression, even when its value
    /// depends on instance parameters. Freeze those dependencies so each
    /// specialization is checked at the source operand before lowering.
    /// A variable assigned a constant earlier in the block is still a variable.
    fn event_tolerance(
        &self,
        operator: &str,
        name: &str,
        expression: &Expression,
    ) -> CompileResult<Option<Expression>> {
        let numeric = !matches!(
            expression,
            Expression::ArrayLiteral(_) | Expression::StringLit(_)
        ) && !matches!(self.infer_type(expression), Ok(ValueType::String));
        let mut variable = false;
        visit_expression(expression, &mut |node| {
            if let Expression::Identifier(id) = node
                && self
                    .symbols
                    .lookup(&id.name)
                    .is_some_and(|s| s.kind == SymbolKind::Variable)
            {
                variable = true;
            }
        });
        if numeric
            && !variable
            && let Some(value) = self.freeze_parameter_only_value(expression, ValueType::Real)
        {
            if value.is_finite() && value >= 0.0 {
                return Ok(Some(Self::number_expr(value, expression.span())));
            }
        } else if numeric
            && self.live_event_tolerances
            && self.varying_operand(expression).is_some()
        {
            return Ok(None);
        }
        let rule = if self.live_event_tolerances {
            "must be finite and nonnegative"
        } else {
            "must be a finite nonnegative constant expression in Verilog-AMS 2.4"
        };
        Err(SemanticError::new(
            SemanticErrorKind::InvalidAnalogOperator(format!("{operator} {name} {rule}")),
            expression.span(),
        )
        .into())
    }

    fn lower_event_tolerance(
        &mut self,
        operator: &str,
        name: &str,
        expression: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        match self.event_tolerance(operator, name, expression)? {
            Some(value) => Ok(value),
            None => self.lower_expression_with_side_effects(expression, module, sink),
        }
    }

    /// A digital wait's clock, direction and enable describe the incoming
    /// interval. An update on its closing tick cannot arm an elapsed timer
    /// or suppress an earlier crossing. Keep these reads on the same bank
    /// as an analog block's. Acceptance refreshes outgoing timer deadlines
    /// from the settled samples.
    fn lower_interval_operand(
        &mut self,
        operator: &str,
        name: &str,
        expression: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        self.validate_event_control(operator, name, expression)?;
        let depth = std::mem::take(&mut self.assignment_events.operand_depth);
        let lowered = self.lower_expression_with_side_effects(expression, module, sink);
        self.assignment_events.operand_depth = depth;
        lowered
    }

    /// VAMS 2.4 5.10.3 distinguishes the monitored expression (which can
    /// use a filter) from timer start/period and selected detector controls.
    fn validate_event_control(
        &self,
        operator: &str,
        name: &str,
        expression: &Expression,
    ) -> CompileResult<()> {
        let error = |rule: &str, span| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!("{operator} {name} {rule}")),
                span,
            ))
        };
        if matches!(
            expression,
            Expression::ArrayLiteral(_) | Expression::StringLit(_)
        ) || matches!(self.infer_type(expression), Ok(ValueType::String))
        {
            return Err(error("must be numeric", expression.span()));
        }
        let integer = matches!(
            (operator, name),
            ("cross", "direction" | "enable") | ("absdelta", "enable")
        );
        if integer || matches!((operator, name), ("timer", "start_time" | "period")) {
            let mut filter = None;
            visit_expression(expression, &mut |node| {
                if let Expression::Call(call) = node
                    && stateful_analog_operator_call_name(&call.name).is_some()
                    && self.user_function_for_call(call).is_none()
                {
                    filter.get_or_insert(call.span);
                }
            });
            if let Some(span) = filter {
                return Err(error(
                    "cannot contain an analog filter in Verilog-AMS 2.4",
                    span,
                ));
            }
        }
        if let Some(value) = self.eval_const_invariant(expression) {
            if !value.is_finite() {
                return Err(error("must be finite", expression.span()));
            }
            if integer && real_to_integer(value).map(f64::from).ok() != Some(value) {
                return Err(error("must evaluate to an integer", expression.span()));
            }
            if (operator, name) == ("absdelta", "delta") && value < 0.0 {
                return Err(error("must be nonnegative", expression.span()));
            }
        }
        Ok(())
    }

    fn absdelta_operand(
        &self,
        index: usize,
        expression: &Expression,
    ) -> CompileResult<Option<Expression>> {
        let name = ["expr", "delta", "time_tol", "expr_tol", "enable"][index];
        if matches!(index, 2 | 3) {
            self.event_tolerance("absdelta", name, expression)
        } else {
            self.validate_event_control("absdelta", name, expression)?;
            Ok(None)
        }
    }

    /// Lower an event expression into a runtime guard
    fn event_guard(
        &mut self,
        event: &EventExpr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<EventLowering> {
        Ok(match event {
            EventExpr::InitialStep { analyses, span } => {
                let phase = Expression::Call(CallExpr {
                    resolved_builtin: false,
                    name: "analysis".into(),
                    args: vec![Expression::StringLit(StringLit {
                        value: "__rspice_initial_step".into(),
                        span: *span,
                    })],
                    span: *span,
                });
                EventLowering::Guard(Self::filter_step_event(
                    phase,
                    analyses,
                    "initial_step",
                    *span,
                )?)
            }
            EventExpr::FinalStep { analyses, span } => {
                let phase = Expression::Call(CallExpr {
                    resolved_builtin: false,
                    name: "analysis".into(),
                    args: vec![Expression::StringLit(StringLit {
                        value: "__rspice_final_step".into(),
                        span: *span,
                    })],
                    span: *span,
                });
                EventLowering::Guard(Self::filter_step_event(
                    phase,
                    analyses,
                    "final_step",
                    *span,
                )?)
            }
            EventExpr::Cross {
                signal,
                direction,
                time_tol,
                expr_tol,
                enable,
                span,
            } => {
                self.validate_stateful_analog_operator_placement("cross", *span)?;
                let signal = self.lower_expression_with_side_effects(signal, module, sink)?;
                let direction = direction
                    .as_deref()
                    .map(|direction| {
                        self.lower_interval_operand("cross", "direction", direction, module, sink)
                    })
                    .transpose()?
                    .unwrap_or_else(|| Self::number_expr(0.0, *span));
                // Any other integer direction disables the detector (5.10.3.1).
                let mut args = vec![signal, direction];
                if let Some(time_tol) = time_tol {
                    args.push(
                        self.lower_event_tolerance("cross", "time_tol", time_tol, module, sink)?,
                    );
                } else if expr_tol.is_some() || enable.is_some() {
                    args.push(Self::number_expr(0.0, *span));
                }
                if let Some(expr_tol) = expr_tol {
                    args.push(
                        self.lower_event_tolerance("cross", "expr_tol", expr_tol, module, sink)?,
                    );
                } else if enable.is_some() {
                    args.push(Self::number_expr(0.0, *span));
                }
                if let Some(enable) = enable {
                    args.push(
                        self.lower_interval_operand("cross", "enable", enable, module, sink)?,
                    );
                }
                EventLowering::Guard(Expression::Call(CallExpr {
                    resolved_builtin: false,
                    name: "cross".into(),
                    args,
                    span: *span,
                }))
            }
            EventExpr::Posedge { signal, span } | EventExpr::Negedge { signal, span } => {
                let (edge, direction) = match event {
                    EventExpr::Posedge { .. } => (DigitalEdge::Posedge, 1.0),
                    _ => (DigitalEdge::Negedge, -1.0),
                };
                if let Some(flag) = self.qualify_edge_event_operand(edge, signal, *span, module)? {
                    return Ok(EventLowering::Guard(flag));
                }
                // A continuous edge lowers to cross and has its stateful
                // placement rules. Digital edge subscriptions have no filter.
                self.validate_stateful_analog_operator_placement("cross", *span)?;
                let signal = self.lower_expression_with_side_effects(signal, module, sink)?;
                EventLowering::Guard(Expression::Call(CallExpr {
                    resolved_builtin: false,
                    name: "cross".into(),
                    args: vec![signal, Self::number_expr(direction, *span)],
                    span: *span,
                }))
            }
            EventExpr::Change { signal, span } => {
                // `@(absdelta(...))` parses as a bare event expression here.
                if let Expression::Call(call) = signal
                    && call.name == "absdelta"
                {
                    return Err(absdelta_outside_digital_event(call.span, true));
                }
                EventLowering::Guard(self.change_event_flag(signal, *span, module)?)
            }
            EventExpr::Above {
                signal,
                time_tol,
                expr_tol,
                enable,
                span,
            } => {
                self.validate_stateful_analog_operator_placement("above", *span)?;
                let signal = self.lower_expression_with_side_effects(signal, module, sink)?;
                let mut args = vec![signal];
                if let Some(time_tol) = time_tol {
                    args.push(
                        self.lower_event_tolerance("above", "time_tol", time_tol, module, sink)?,
                    );
                } else if expr_tol.is_some() || enable.is_some() {
                    args.push(Self::number_expr(0.0, *span));
                }
                if let Some(expr_tol) = expr_tol {
                    args.push(
                        self.lower_event_tolerance("above", "expr_tol", expr_tol, module, sink)?,
                    );
                } else if enable.is_some() {
                    args.push(Self::number_expr(0.0, *span));
                }
                if let Some(enable) = enable {
                    args.push(
                        self.lower_interval_operand("above", "enable", enable, module, sink)?,
                    );
                }
                EventLowering::Guard(Expression::Call(CallExpr {
                    resolved_builtin: false,
                    name: "above".into(),
                    args,
                    span: *span,
                }))
            }
            EventExpr::Timer {
                start,
                period,
                time_tol,
                enable,
                span,
            } => {
                let mut args = vec![self.lower_interval_operand(
                    "timer",
                    "start_time",
                    start,
                    module,
                    sink,
                )?];
                if let Some(period) = period {
                    args.push(
                        self.lower_interval_operand("timer", "period", period, module, sink)?,
                    );
                } else if time_tol.is_some() || enable.is_some() {
                    args.push(Expression::NullArgument(*span));
                }
                if let Some(time_tol) = time_tol {
                    args.push(
                        self.lower_event_tolerance("timer", "time_tol", time_tol, module, sink)?,
                    );
                } else if enable.is_some() {
                    args.push(Expression::NullArgument(*span));
                }
                if let Some(enable) = enable {
                    args.push(
                        self.lower_interval_operand("timer", "enable", enable, module, sink)?,
                    );
                }
                // Use physical step filters: transient startup is already
                // served by the timer, even when analysis("ic") is true.
                let startup = if let Some(at_zero) = self.digital_timer_startup(&args, *span) {
                    let initial = EventExpr::InitialStep {
                        analyses: ["dc", "ac", "noise", "ic"]
                            .map(|name| StringLit {
                                value: name.into(),
                                span: *span,
                            })
                            .into(),
                        span: *span,
                    };
                    let EventLowering::Guard(first) = self.event_guard(&initial, module, sink)?;
                    let mut due = Self::binary_expr(BinaryOp::And, first, at_zero);
                    if let Some(enable) = args.get(3) {
                        due = Self::binary_expr(BinaryOp::And, due, enable.clone());
                    }
                    Some(due)
                } else {
                    None
                };
                let timer = Expression::Call(CallExpr {
                    resolved_builtin: false,
                    name: "timer".into(),
                    args,
                    span: *span,
                });
                EventLowering::Guard(match startup {
                    Some(due) => Self::binary_expr(BinaryOp::Or, timer, due),
                    None => timer,
                })
            }
            EventExpr::Or { left, right, .. } => {
                let left = self.event_guard(left, module, sink)?;
                let right = self.event_guard(right, module, sink)?;
                match (left, right) {
                    (EventLowering::Guard(l), EventLowering::Guard(r)) => {
                        EventLowering::Guard(Self::binary_expr(BinaryOp::Or, l, r))
                    }
                }
            }
        })
    }

    /// Decide what a `posedge`/`negedge` operand means before it is lowered.
    ///
    /// In a *Verilog-A* module there is no discrete domain, so an edge event
    /// can only be the analog `cross` operator — a continuous zero-crossing
    /// detector on the *value* of the operand. That approximation is the
    /// conventional Verilog-A reading of `@(posedge expr)` and is kept, but it
    /// is not silent: an accepted edge event records why the source now means
    /// something else.
    ///
    /// On a discrete-discipline signal it is simply wrong, and the wrongness
    /// is not a matter of degree. Verilog-AMS LRM 2.4 section 7.3.4 makes
    /// `@(posedge clk1 or cross(V(clk2), 1))` inside an `analog` block legal —
    /// its `analog_event_expression` production lists `posedge expression`
    /// beside the analog event functions, and its worked example declares
    /// `clk1` a `wire` — and section 7.3.6.2 fixes when the guarded statement
    /// runs: "at the time corresponding to a real promotion of the digital
    /// time". So the construct means something specific, and `cross` on a
    /// four-state net's absent continuous value is not it: `cross` would stamp
    /// a detector on a quantity the solver never integrates and the event would
    /// never fire at all.
    ///
    /// So an edge on a discrete signal of this module's digital half lowers to
    /// a digital edge event: the guard is an integer flag the mixed host raises
    /// for the coupled trial whose digital settle produced the edge (an
    /// IEEE 1364-2005 section 9.7.2 edge on the signal's least significant
    /// bit), which the engine lands on the edge's tick. Returns that guard, or
    /// `None` when the operand is continuous and the `cross` reading applies.
    ///
    /// A computed operand is observed in the digital domain. Only a bit
    /// result has edges, a restriction checked after digital expression sizing.
    fn qualify_edge_event_operand(
        &mut self,
        edge: DigitalEdge,
        signal: &Expression,
        span: Span,
        module: &mut AnalyzedModule,
    ) -> CompileResult<Option<Expression>> {
        let keyword = edge.keyword();
        let refuse = |detail: String| {
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(detail),
                span,
            )))
        };
        let declared = |name: &str| {
            module
                .digital
                .signals
                .iter()
                .find(|declared| declared.name == name)
        };
        if let Expression::Identifier(identifier) = signal {
            if let Some(declared) = declared(&identifier.name) {
                if declared.class.is_real() {
                    return refuse(format!(
                        "`{keyword} {}` in an analog event control names a real-valued discrete \
                         signal, which has no edges; Verilog-AMS LRM 2.4 section 3.7 gives a real \
                         net value changes only",
                        identifier.name
                    ));
                }
                return self
                    .digital_edge_flag(edge.into(), &identifier.name, span)
                    .map(Some);
            }
            if let Some(net) = self.discrete_net_operand(signal) {
                return refuse(format!(
                    "`{keyword} {net}` in an analog event control is a digital edge event on a \
                     discrete-discipline signal that has no digital storage in this module; \
                     declare it as a net or variable of the module's discrete half, or use the \
                     analog `cross` operator on a continuous quantity"
                ));
            }
        } else if self.has_discrete_operand(signal, module) {
            return self
                .expression_event_flag(edge.into(), signal, span, module)
                .map(Some);
        }
        self.warn(
            EDGE_EVENT_AS_CROSS_CODE,
            format!(
                "`{keyword}` is compiled as `cross(...)` for Verilog-A compatibility: it fires on \
                 a continuous zero crossing of the operand, not on a digital signal edge."
            ),
            span,
        );
        Ok(None)
    }

    /// `@(signal)` in an analog event control: a change of a discrete signal's
    /// value. Verilog-AMS LRM 2.4 section 5.10.5 makes analog behaviour
    /// sensitive to digital "state change events", and section 7.3.4 puts the
    /// operand of a discrete event in the discrete context, so the event is
    /// IEEE 1364-2005 section 9.7.1's: any change of the value, into or out of
    /// `x` or `z` included, and of a real net's value (LRM section 3.7). A
    /// named event's storage toggles at each trigger, so `@(ev)` waits on its
    /// triggers (LRM section 5.10.4). The guard is a flag the mixed host raises
    /// for the coupled trial whose digital settle changed the value, as for an
    /// edge.
    ///
    /// Refused: a continuous operand, which none of section 5.10's analog
    /// events (global, monitored, named) or section 5.10.5's digital ones
    /// describes — a continuous quantity is watched through `cross`, `above` or
    /// `timer`, and a discrete-discipline net with no digital storage here.
    fn change_event_flag(
        &mut self,
        signal: &Expression,
        span: Span,
        module: &mut AnalyzedModule,
    ) -> CompileResult<Expression> {
        let refuse = |detail: String| {
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(detail),
                span,
            )))
        };
        let declared = |name: &str| {
            module
                .digital
                .signals
                .iter()
                .any(|declared| declared.name == name)
        };
        if let Expression::Identifier(identifier) = signal {
            if declared(&identifier.name) {
                return self.digital_edge_flag(AnalogDigitalEvent::Change, &identifier.name, span);
            }
            if let Some(net) = self.discrete_net_operand(signal) {
                return refuse(format!(
                    "`@({net})` in an analog event control waits on a change of a discrete \
                     signal, and `{net}` has a discrete discipline but no digital storage in \
                     this module; declare it as a net or variable of the module's discrete half"
                ));
            }
        }
        if self.has_discrete_operand(signal, module) {
            return self.expression_event_flag(AnalogDigitalEvent::Change, signal, span, module);
        }
        refuse(
            "`@(...)` in an analog event control with a bare operand waits on a change of a \
             discrete signal (Verilog-AMS LRM 2.4 sections 5.10.5 and 7.3.4), and this operand \
             is continuous: section 5.10's analog events are the global `initial_step` and \
             `final_step`, the monitored `cross`, `above` and `timer`, and named events, none \
             of which is a bare continuous expression; watch it with `cross`, `above` or \
             `timer`"
                .into(),
        )
    }

    fn has_discrete_operand(&self, signal: &Expression, module: &AnalyzedModule) -> bool {
        let mut found = false;
        visit_expression(signal, &mut |expression| {
            let name = match expression {
                Expression::Identifier(identifier) => &identifier.name,
                Expression::ArrayAccess(access) => &access.array,
                Expression::Digital(DigitalExpr::PartSelect(select)) => &select.name,
                Expression::Digital(DigitalExpr::IndexedPartSelect(select)) => &select.name,
                Expression::Digital(DigitalExpr::ArraySelect(select)) => &select.name,
                Expression::Call(call) => {
                    // A digital function can read a net even when every
                    // argument is constant. Resolve its actual reads after
                    // the instance's routine table has been built.
                    found |= module
                        .digital
                        .routines
                        .iter()
                        .any(|r| r.routine.name == call.name)
                        || (module.digital.routine_names.contains_key(&call.name)
                            && !self.user_functions.contains_key(&call.name))
                        || module
                            .digital
                            .top_level_references
                            .get(&call.name)
                            .is_some_and(|r| r.routine.is_some());
                    return;
                }
                _ => return,
            };
            found |= module
                .digital
                .signals
                .iter()
                .any(|declared| declared.name == *name)
                || self.is_discrete_net(name);
        });
        found
    }

    /// Give the latch a private address in the ordinary signal map. No process
    /// drives this slot. Lower the operand in its instance's digital scope, so
    /// selects use the declared bit order and every index is a dependency.
    fn expression_event_flag(
        &mut self,
        event: AnalogDigitalEvent,
        operand: &Expression,
        span: Span,
        module: &mut AnalyzedModule,
    ) -> CompileResult<Expression> {
        let mut suffix = module.digital.signals.len();
        let name: SmolStr = loop {
            let candidate = format!("__rspice_event_expression_{suffix}");
            if self.symbols.lookup(&candidate).is_none()
                && !module.digital.signals.iter().any(|s| s.name == candidate)
            {
                break candidate.into();
            }
            suffix += 1;
        };
        module.digital.signals.push(AnalyzedDigitalSignal {
            is_const: false,
            input_variable: false,
            sv_word: false,
            sv_layout: None,
            synthetic: true,
            event_expression: Some((Box::new(operand.clone()), event)),
            name: name.clone(),
            class: DigitalSignalClass::Variable(DigitalVariableKind::Reg),
            width: 1,
            range: None,
            signedness: Signedness::Unsigned,
            element_alias: None,
            initializer: None,
            delay: None,
            unpacked: None,
            dimensions: Vec::new(),
            redeclares_port: false,
            span,
        });
        self.digital_edge_flag(event, &name, span)
    }

    /// The flag an analog event control on `edge` of `signal` reads, shared by
    /// every control on the same event of the same signal. Its storage — the
    /// flag and the validity lane every discrete input carries — is allocated
    /// by [`Self::finish_digital_edges`] after the body's locals.
    fn digital_edge_flag(
        &mut self,
        edge: AnalogDigitalEvent,
        signal: &SmolStr,
        span: Span,
    ) -> CompileResult<Expression> {
        let existing = self
            .digital_edges
            .iter()
            .find(|(_, watched, kind)| watched == signal && *kind == edge)
            .map(|(name, _, _)| name.clone());
        let name = match existing {
            Some(name) => name,
            None => {
                let mut suffix = self.digital_edges.len();
                let name: SmolStr = loop {
                    let name = format!("__rspice_digital_edge_{suffix}");
                    if self.symbols.lookup(&name).is_none()
                        && self.symbols.lookup(&format!("{name}_valid")).is_none()
                    {
                        break name.into();
                    }
                    suffix += 1;
                };
                self.digital_edges
                    .push((name.clone(), signal.clone(), edge));
                name
            }
        };
        // Storage is module-owned; a control first met in a nested block whose
        // symbol scope has since closed defines the names again.
        for symbol in [name.clone(), format!("{name}_valid").into()] {
            if self.symbols.lookup(&symbol).is_none() {
                self.define_symbol(Symbol {
                    name: symbol,
                    kind: SymbolKind::Variable,
                    value_type: ValueType::Integer,
                    span,
                    attrs: Default::default(),
                })?;
            }
        }
        Ok(Expression::Identifier(Identifier { name, span }))
    }

    /// Allocate each digital edge flag as a discrete input bound to the signal
    /// it watches, with the edge it watches for.
    fn finish_digital_edges(&mut self, module: &mut AnalyzedModule) {
        for (name, signal, edge) in std::mem::take(&mut self.digital_edges) {
            let value = module.variables.len();
            for variable in [name.clone(), format!("{name}_valid").into()] {
                module.variables.push(AnalyzedVariable {
                    name: variable,
                    var_type: VarType::Integer,
                    value_type: ValueType::Integer,
                    is_state: true,
                    retains_input: false,
                    is_event_controlled: true,
                    output: None,
                });
            }
            module.event_state_variables.extend([value, value + 1]);
            module.discrete_inputs.push((value, value + 1));
            module.discrete_bindings.insert(value, signal.clone());
            module.discrete_edges.push(AnalyzedDiscreteEdge {
                value,
                signal,
                edge,
            });
        }
        module.event_state_variables.sort_unstable();
        module.event_state_variables.dedup();
    }

    /// The name of the operand when it is a net or port of a discrete-domain
    /// discipline (the built-in `logic`, or any user discipline declared
    /// `domain discrete`).
    fn discrete_net_operand(&self, signal: &Expression) -> Option<SmolStr> {
        let Expression::Identifier(identifier) = signal else {
            return None;
        };
        self.is_discrete_net(&identifier.name)
            .then(|| identifier.name.clone())
    }

    /// Why `name` cannot be read as a value, when it names a continuous net
    /// or a branch: those are read through an access function.
    fn signal_read_as_value(&self, name: &SmolStr) -> Option<String> {
        if self.substitution(name).is_some() {
            return None;
        }
        let symbol = self.symbols.lookup(name)?;
        match symbol.kind {
            SymbolKind::Port | SymbolKind::Node
                if symbol
                    .attrs
                    .discipline
                    .as_deref()
                    .and_then(|discipline| self.disciplines.get_discipline(discipline))
                    .is_some_and(|discipline| discipline.domain != Domain::Discrete) =>
            {
                Some(format!(
                    "'{name}' is a net and has no value of its own; read it through an access \
                     function, for example V({name})"
                ))
            }
            SymbolKind::Branch => Some(format!(
                "'{name}' is a branch and has no value of its own; read it through an access \
                 function, for example V({name}) or I({name})"
            )),
            _ => None,
        }
    }

    fn is_discrete_net(&self, name: &str) -> bool {
        let Some(symbol) = self.symbols.lookup(name) else {
            return false;
        };
        // A discrete net or port that analog code reads is rebound as a
        // `Variable` carrying the projected value (`bind_discrete_read_symbol`),
        // and keeps its discipline. It is still the discrete signal, so an edge
        // on it is still a digital edge. An ordinary variable has no discipline.
        matches!(
            symbol.kind,
            SymbolKind::Node | SymbolKind::Port | SymbolKind::Variable
        ) && symbol
            .attrs
            .discipline
            .as_deref()
            .and_then(|discipline| self.disciplines.get_discipline(discipline))
            .is_some_and(|discipline| discipline.domain == Domain::Discrete)
    }

    /// `phase`, the step `event` (`initial_step` or `final_step`) marks,
    /// filtered to `analyses`.
    fn filter_step_event(
        phase: Expression,
        analyses: &[StringLit],
        event: &str,
        span: Span,
    ) -> CompileResult<Expression> {
        if analyses.is_empty() {
            return Ok(phase);
        }
        let args = analyses
            .iter()
            .map(|analysis| {
                Self::check_analysis_name(&analysis.value, event, analysis.span)?;
                // The physical analysis, not its solver phase, where the name
                // has one; "static", "nodeset" and the small-signal names
                // hold wherever `analysis()` holds them.
                let scoped = format!("__rspice_scope_{}", analysis.value);
                let value = if rspice_veriloga_runtime::analysis_query_id(&scoped).is_some() {
                    scoped.into()
                } else {
                    analysis.value.clone()
                };
                Ok(Expression::StringLit(StringLit {
                    value,
                    span: analysis.span,
                }))
            })
            .collect::<CompileResult<Vec<_>>>()?;
        let analysis_filter = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "analysis".into(),
            args,
            span,
        });
        Ok(Self::binary_expr(BinaryOp::And, phase, analysis_filter))
    }

    /// Refuse `name` unless it names an analysis that `context` knows.
    fn check_analysis_name(name: &str, context: &str, span: Span) -> CompileResult<()> {
        if rspice_veriloga_runtime::analysis_query_id(name).is_some()
            || FOREIGN_ANALYSIS_NAMES
                .iter()
                .any(|foreign| foreign.eq_ignore_ascii_case(name))
        {
            return Ok(());
        }
        let mut known = rspice_veriloga_runtime::active_analysis_query_names(u32::MAX)
            .filter(|known| !known.starts_with("__rspice"))
            .map(|known| format!("\"{known}\""))
            .collect::<Vec<_>>();
        known.sort();
        let last = known.pop().unwrap_or_default();
        Err(CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::InvalidExpression(format!(
                "\"{name}\" names no analysis; {context} accepts {} and {last}",
                known.join(", ")
            )),
            span,
        )))
    }

    fn analyze_contribution(
        &mut self,
        contrib: &ContributionStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        // VAMS-2023 section 5.10: an event statement holds no contribution.
        if self.assignment_events.event_depth > 0 {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidContribution(
                    "a contribution cannot be inside an event statement such as \
                     @(cross(...)) or @(initial_step), where it would add to the branch only \
                     at the event; assign a variable in the event and contribute it outside"
                        .into(),
                ),
                contrib.span,
            )));
        }
        if let crate::ast::BranchAccess::Nodes { pos, neg, .. } = &contrib.target
            && let Some(reg) = std::iter::once(pos)
                .chain(neg)
                .find(|node| self.module_regs.contains(*node))
        {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidContribution(format!(
                    "'{reg}' is declared reg, a variable digital code drives, so the analog \
                     block cannot contribute to it; declare it electrical instead"
                )),
                contrib.span,
            )));
        }
        // A stamp is a fixed program, so a contribution a runtime loop repeats
        // adds into its branch's total, contributed once after the loop.
        if self.runtime_loop_depth > 0 {
            return self.accumulate_loop_contribution(contrib, module, sink);
        }

        let (branch_name, is_current, declared_branch) =
            self.resolve_contribution_target(&contrib.target, module, contrib.span)?;

        self.validate_direct_zi_contribution(&contrib.value, contrib.span)?;

        let first_process = self.next_noise_process;
        let mut expression =
            self.lower_typed_expression(&contrib.value, ValueType::Real, module, sink)?;
        if self.next_noise_process != first_process {
            self.materialize_inline_noise(&mut expression, module, sink)?;
        }
        let expr_type = self.infer_type(&expression)?;
        if !expr_type.is_numeric() && expr_type != ValueType::Unknown {
            self.record_error_at(
                SemanticErrorKind::TypeMismatch {
                    expected: "numeric".to_string(),
                    found: expr_type.to_string(),
                    context: "contribution expression".to_string(),
                },
                contrib.span,
            );
        }

        let site = self.next_analog_site();
        let expression_guard = self.active_site_guard();
        self.record_region(AnalyzedRegion::Contribution(AnalyzedContribution {
            branch: branch_name.clone(),
            declared_branch: declared_branch.clone(),
            is_current,
            indirect: false,
            equation_abstol: None,
            expression: expression.clone(),
            site,
            expression_guard,
            expr_type,
            span: contrib.span,
            members: Vec::new(),
        }));
        // A guarded contribution contributes zero when inactive
        let expression = self.apply_guard(expression, Self::number_expr(0.0, contrib.span));

        module.contributions.push(AnalyzedContribution {
            branch: branch_name,
            declared_branch,
            is_current,
            indirect: false,
            equation_abstol: None,
            expression,
            site,
            expression_guard,
            expr_type,
            span: contrib.span,
            members: Vec::new(),
        });

        Ok(())
    }

    fn validate_direct_zi_contribution(
        &self,
        expression: &Expression,
        span: Span,
    ) -> CompileResult<()> {
        enum Pending<'a> {
            Expression(&'a Expression),
            Element(&'a ArrayLiteralElement),
        }
        let mut pending = Vec::new();
        let mut next = Some(Pending::Expression(expression));
        while let Some(node) = next {
            match node {
                Pending::Expression(expression) => match expression {
                    Expression::Digital(digital) => {
                        pending.extend(
                            digital
                                .children()
                                .into_iter()
                                .rev()
                                .map(Pending::Expression),
                        );
                    }
                    Expression::Call(call) => {
                        if is_zi_operator_name(&call.name) {
                            self.validate_direct_zi_site(
                                call.name.as_str(),
                                call.args.get(4),
                                span,
                            )?;
                        }
                        pending.extend(call.args.iter().rev().map(Pending::Expression));
                    }
                    Expression::AnalogOperator(AnalogOperator::Limit {
                        proposed,
                        candidate,
                        type_metadata,
                        ..
                    }) => {
                        if let Some(value) = type_metadata {
                            pending.push(Pending::Expression(value));
                        }
                        pending.push(Pending::Expression(candidate));
                        pending.push(Pending::Expression(proposed));
                    }
                    Expression::Binary(binary) => {
                        pending.push(Pending::Expression(&binary.right));
                        pending.push(Pending::Expression(&binary.left));
                    }
                    Expression::Unary(unary) => {
                        pending.push(Pending::Expression(&unary.operand));
                    }
                    Expression::Conditional(conditional) => {
                        pending.push(Pending::Expression(&conditional.else_expr));
                        pending.push(Pending::Expression(&conditional.then_expr));
                        pending.push(Pending::Expression(&conditional.condition));
                    }
                    Expression::SystemFunction(function) => {
                        pending.extend(function.args.iter().rev().map(Pending::Expression));
                    }
                    Expression::ArrayAccess(access) => {
                        pending.extend(access.children().map(Pending::Expression));
                    }
                    Expression::ArrayLiteral(array) => {
                        pending.extend(array.elements.iter().rev().map(Pending::Element));
                    }
                    Expression::Number(_)
                    | Expression::StringLit(_)
                    | Expression::NullArgument(_)
                    | Expression::Identifier(_)
                    | Expression::BranchAccess(_)
                    | Expression::AnalogOperator(AnalogOperator::LimiterArgument { .. }) => {}
                    Expression::NoiseSource(noise) => match noise {
                        NoiseSource::White { power, .. } => {
                            pending.push(Pending::Expression(power));
                        }
                        NoiseSource::Flicker {
                            power, exponent, ..
                        } => {
                            pending.push(Pending::Expression(exponent));
                            pending.push(Pending::Expression(power));
                        }
                        NoiseSource::Table { data, .. } => {
                            pending.extend(data.iter().rev().map(Pending::Expression));
                        }
                    },
                },
                Pending::Element(ArrayLiteralElement::Value(expression)) => {
                    pending.push(Pending::Expression(expression));
                }
                Pending::Element(ArrayLiteralElement::Replication(replication)) => {
                    pending.extend(replication.elements.iter().rev().map(Pending::Element));
                    pending.push(Pending::Expression(&replication.count));
                }
            }
            next = pending.pop();
        }
        Ok(())
    }

    fn validate_direct_zi_site(
        &self,
        name: &str,
        transition: Option<&Expression>,
        contribution_span: Span,
    ) -> CompileResult<()> {
        let statically_invalid = match transition {
            None => (self.current_default_transition == 0.0)
                .then_some("the effective `default_transition` is zero".to_string()),
            Some(Expression::NullArgument(_)) => {
                Some("the transition argument is null".to_string())
            }
            Some(value) => self.eval_const_invariant(value).and_then(|value| {
                (!value.is_finite() || value <= 0.0)
                    .then_some(format!("the transition expression evaluates to {value}"))
            }),
        };
        if let Some(reason) = statically_invalid {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "{name} cannot be contributed directly to an analog branch because {reason}; its transition time must evaluate strictly positive, or the Zi result must first be assigned to an intermediate variable (VAMS-2023 section 4.5.12)"
                )),
                contribution_span,
            )));
        }
        Ok(())
    }

    /// Analyze an indirect contribution `V(x): lhs == rhs`: the target
    /// branch carries an unknown source whose value the solver picks so
    /// the constraint holds. The recorded expression is the residual
    /// `lhs - rhs`; an inactive guard opens the branch by letting structural
    /// stamping pin its unused current unknown to zero.
    fn analyze_indirect_contribution(
        &mut self,
        stmt: &IndirectContributionStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        if self.dynamic_analog_operator_guard_depth != 0 {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidContribution(
                    "indirect contribution controls must remain constant during an analysis".into(),
                ),
                stmt.span,
            )));
        }
        let (branch_name, is_current, declared_branch) =
            self.resolve_contribution_target(&stmt.branch, module, stmt.span)?;

        let mut lhs_source = stmt.lhs.clone();
        if let Expression::Call(call) = &mut lhs_source
            && call.name == "ddt"
            && let Some(Expression::Identifier(identifier)) = call.args.get_mut(1)
            && self.symbols.lookup(&identifier.name).is_none()
            && let Some(nature) = self.disciplines.get_nature(&identifier.name)
        {
            call.args[1] = Self::number_expr(nature.abstol, identifier.span);
        }
        // The optional derivative tolerance belongs to the equation, while
        // ordinary numerical ddt lowering accepts its signal operand only.
        let explicit_ddt_abstol = if let Expression::Call(call) = &mut lhs_source
            && call.name == "ddt"
            && call.args.len() == 2
        {
            call.args.pop()
        } else {
            None
        };
        // Resolve the physical access before implicit integrators introduce
        // electrical state nodes, which no longer describe the authored units.
        let lhs = if let Expression::Call(call) = &lhs_source
            && matches!(call.name.as_str(), "ddt" | "idt" | "idtmod")
        {
            self.validate_builtin_call_arity(call)?;
            if call.name == "idt"
                && let Some(assert) = call.args.get(2)
            {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidContribution(
                        "an idt with an assert operand cannot be the left side of an indirect equation"
                            .into(),
                    ),
                    assert.span(),
                )));
            }
            Expression::Call(CallExpr {
                resolved_builtin: call.resolved_builtin,
                name: call.name.clone(),
                args: vec![self.lower_expression(&call.args[0])?],
                span: call.span,
            })
        } else {
            self.lower_expression(&lhs_source)?
        };
        let valid_lhs = matches!(&lhs, Expression::BranchAccess(_))
            || matches!(&lhs, Expression::Call(call)
                if matches!(call.name.as_str(), "ddt" | "idt" | "idtmod")
                    && matches!(call.args.first(), Some(Expression::BranchAccess(_))));
        if !valid_lhs {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidContribution(
                    "cannot contribute to an indirect equation whose left side is not an access function, or ddt, idt or idtmod applied to one".into(),
                ),
                stmt.lhs.span(),
            )));
        }
        let equation_abstol = match explicit_ddt_abstol {
            Some(tolerance) => self.lower_expression(&tolerance)?,
            None => self.indirect_equation_abstol(&lhs, module)?,
        };
        if let Some(span) = Self::invalid_setup_dependency(&equation_abstol, false) {
            return Err(SemanticError::new(
                SemanticErrorKind::InvalidContribution(
                    "An equation tolerance may read only parameters and pure arithmetic. Capture instance inputs in a parameter first.".into(),
                ),
                span,
            ).into());
        }
        let lhs = self.lower_expression_with_side_effects(&lhs_source, module, sink)?;
        let rhs = self.lower_expression_with_side_effects(&stmt.rhs, module, sink)?;
        for (side, expr) in [("left", &lhs), ("right", &rhs)] {
            let ty = self.infer_type(expr)?;
            if !ty.is_numeric() && ty != ValueType::Unknown && ty != ValueType::NatureAccess {
                self.record_error_at(
                    SemanticErrorKind::TypeMismatch {
                        expected: "numeric".to_string(),
                        found: ty.to_string(),
                        context: format!("{side} side of indirect contribution"),
                    },
                    stmt.span,
                );
            }
        }

        let residual = Self::binary_expr(BinaryOp::Sub, lhs, rhs);

        let site = self.next_analog_site();
        let expression_guard = self.active_site_guard();
        self.record_region(AnalyzedRegion::Contribution(AnalyzedContribution {
            branch: branch_name.clone(),
            declared_branch: declared_branch.clone(),
            is_current,
            indirect: true,
            equation_abstol: Some(equation_abstol.clone()),
            expression: residual.clone(),
            site,
            expression_guard,
            expr_type: ValueType::Real,
            span: stmt.span,
            members: Vec::new(),
        }));
        // The ordinary static-guard pass must see a zero fallback so it can
        // deactivate this source. Structural stamping then pins the unused
        // current with one identity row; a synthetic I(branch) fallback would
        // hide the activation guard and disagree with the structured CFG.
        let expression = self.apply_guard(residual, Self::number_expr(0.0, stmt.span));

        module.contributions.push(AnalyzedContribution {
            branch: branch_name,
            declared_branch,
            is_current,
            indirect: true,
            equation_abstol: Some(equation_abstol),
            expression,
            site,
            expression_guard,
            expr_type: ValueType::Real,
            span: stmt.span,
            members: Vec::new(),
        });

        Ok(())
    }

    fn indirect_equation_abstol(
        &self,
        lhs: &Expression,
        module: &AnalyzedModule,
    ) -> CompileResult<Expression> {
        let (access, operator) = match lhs {
            Expression::BranchAccess(access) => (access, None),
            Expression::Call(call) => {
                let Some(Expression::BranchAccess(access)) = call.args.first() else {
                    unreachable!("indirect LHS was validated before tolerance resolution");
                };
                (access, Some(call.name.as_str()))
            }
            _ => unreachable!("indirect LHS was validated before tolerance resolution"),
        };
        let kind = self.resolve_branch_access_kind(access, lhs.span())?;
        let names = match access {
            BranchAccess::Nodes { pos, neg, .. } => [Some(pos.as_str()), neg.as_deref()],
            BranchAccess::Branch { name, .. } => [Some(name.as_str()), None],
        };
        let names = if let [Some(name), None] = names
            && let Some(branch) = module.branches.iter().find(|branch| branch.name == name)
        {
            [
                Some(branch.pos_node.as_str()),
                Some(branch.neg_node.as_str()),
            ]
        } else {
            names
        };
        let mut tolerance: Option<f64> = None;
        for name in names.into_iter().flatten() {
            let Some(symbol) = self.symbols.lookup(name) else {
                continue;
            };
            if symbol.attrs.is_ground {
                continue;
            }
            let discipline = symbol.attrs.discipline.as_deref().unwrap_or("electrical");
            if let Some(value) = self.indirect_discipline_abstol(discipline, kind, operator) {
                tolerance = Some(tolerance.map_or(value, |current| current.min(value)));
            }
        }
        let tolerance = tolerance
            .or_else(|| {
                names
                    .into_iter()
                    .flatten()
                    .filter_map(|name| {
                        self.symbols
                            .lookup(name)
                            .and_then(|symbol| symbol.attrs.discipline.as_deref())
                            .and_then(|discipline| {
                                self.indirect_discipline_abstol(discipline, kind, operator)
                            })
                    })
                    .reduce(f64::min)
            })
            .or_else(|| self.indirect_discipline_abstol("electrical", kind, operator))
            .ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidContribution(
                        "indirect equation has no resolved nature tolerance".into(),
                    ),
                    lhs.span(),
                ))
            })?;
        Ok(Self::number_expr(tolerance, lhs.span()))
    }

    fn indirect_discipline_abstol(
        &self,
        discipline: &str,
        kind: AccessKind,
        operator: Option<&str>,
    ) -> Option<f64> {
        let discipline = self.disciplines.get_discipline(discipline)?;
        let name = match kind {
            AccessKind::Potential => &discipline.potential,
            AccessKind::Flow => &discipline.flow,
        }
        .as_deref()?;
        let nature = self.disciplines.get_nature(name)?;
        let transformed = match operator {
            Some("ddt") => nature.ddt_nature.as_deref(),
            Some("idt" | "idtmod") => nature.idt_nature.as_deref(),
            _ => None,
        };
        Some(match transformed {
            Some(name) => self.disciplines.get_nature(name)?.abstol,
            None => nature.abstol,
        })
    }

    /// `$bound_step(max_dt)`: cap the next transient step while the call
    /// is active. Only the reset may supply +inf. Validate each request
    /// before reducing it, since ordinary `min` discards a single NaN.
    fn analyze_bound_step(
        &mut self,
        call: &CallStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let Some(arg) = call.args.first() else {
            self.record_error_at(
                SemanticErrorKind::MissingAttribute(
                    "$bound_step requires a maximum-step argument".into(),
                ),
                call.span,
            );
            return Ok(());
        };
        let var_index =
            self.ensure_task_variable(BOUND_STEP_SLOT, f64::INFINITY, module, call.span);
        // A negative value survives every subsequent min and is rejected by
        // try_transient_bound_step. Evaluate the argument once, under its
        // original guard, even when it draws a random sample or calls a task.
        let bound = if let Some(value) = self.eval_const_invariant(arg) {
            Self::number_expr(if value.is_finite() { value } else { -1.0 }, call.span)
        } else {
            let name = self.evaluate_once(arg.clone(), VarType::Real, call.span, module, sink)?;
            let request = Expression::Identifier(Identifier {
                name,
                span: call.span,
            });
            Expression::Conditional(ConditionalExpr {
                condition: Box::new(Expression::Binary(BinaryExpr {
                    op: BinaryOp::Lt,
                    left: Box::new(request.clone()),
                    right: Box::new(Self::number_expr(f64::INFINITY, call.span)),
                    span: call.span,
                })),
                then_expr: Box::new(request),
                else_expr: Box::new(Self::number_expr(-1.0, call.span)),
                span: call.span,
            })
        };
        let current = Expression::Identifier(Identifier {
            name: BOUND_STEP_SLOT.into(),
            span: call.span,
        });
        let min = Expression::Call(CallExpr {
            resolved_builtin: false,
            name: "min".into(),
            args: vec![current.clone(), bound],
            span: call.span,
        });
        let expression_guard = self.active_site_guard();
        let mut assignment = AnalyzedAssignment {
            occurrence_source: None,
            target: BOUND_STEP_SLOT.into(),
            var_index,
            index: None,
            expression: min,
            site: self.next_analog_site(),
            expression_guard,
            expr_type: ValueType::Real,
            span: call.span,
            unfiltered_initial_step_guard: None,
        };
        self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
        assignment.expression = self.apply_guard(assignment.expression, current);
        sink.push(AnalyzedStatement::Assignment(assignment));
        Ok(())
    }

    /// A discontinuity publishes independent transient and Newton hints.
    /// Bit 2 is reserved for invalid instance-dependent degree values.
    fn analyze_discontinuity(
        &mut self,
        call: &CallStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let degree = self.discontinuity_degree(call)?;
        let binary = |op, left, right| {
            Expression::Binary(BinaryExpr {
                op,
                left: Box::new(left),
                right: Box::new(right),
                span: call.span,
            })
        };
        let number = |value| Self::number_expr(value, call.span);
        let mask = if let Some(value) = self.eval_const_invariant(&degree) {
            number(if value == -1.0 { 2.0 } else { 1.0 })
        } else {
            let integral = binary(
                BinaryOp::Eq,
                degree.clone(),
                Expression::Call(CallExpr {
                    resolved_builtin: false,
                    name: "floor".into(),
                    args: vec![degree.clone()],
                    span: call.span,
                }),
            );
            let finite = binary(BinaryOp::Lt, degree.clone(), number(f64::INFINITY));
            let valid = binary(
                BinaryOp::And,
                binary(BinaryOp::Ge, degree.clone(), number(-1.0)),
                binary(BinaryOp::And, finite, integral),
            );
            Expression::Conditional(ConditionalExpr {
                condition: Box::new(valid),
                then_expr: Box::new(Expression::Conditional(ConditionalExpr {
                    condition: Box::new(binary(BinaryOp::Eq, degree, number(-1.0))),
                    then_expr: Box::new(number(2.0)),
                    else_expr: Box::new(number(1.0)),
                    span: call.span,
                })),
                else_expr: Box::new(number(4.0)),
                span: call.span,
            })
        };
        let var_index = self.ensure_task_variable(DISCONTINUITY_SLOT, 0.0, module, call.span);
        let current = Expression::Identifier(Identifier {
            name: DISCONTINUITY_SLOT.into(),
            span: call.span,
        });
        let expression_guard = self.active_site_guard();
        let mut assignment = AnalyzedAssignment {
            occurrence_source: None,
            target: DISCONTINUITY_SLOT.into(),
            var_index,
            index: None,
            expression: binary(BinaryOp::BitOr, current.clone(), mask),
            site: self.next_analog_site(),
            expression_guard,
            expr_type: ValueType::Real,
            span: call.span,
            unfiltered_initial_step_guard: None,
        };
        self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
        assignment.expression = self.apply_guard(assignment.expression, current);
        sink.push(AnalyzedStatement::Assignment(assignment));
        Ok(())
    }

    fn discontinuity_degree(&mut self, call: &CallStmt) -> CompileResult<Expression> {
        let degree = match call.args.first() {
            Some(value) => {
                self.lower_expression_without_side_effects(value, "$discontinuity degree")?
            }
            None => Self::number_expr(0.0, call.span),
        };
        let invalid = || {
            CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::InvalidAnalogOperator(
                "$discontinuity degree must be a numeric constant expression with a finite integer value >= -1".into(),
            ), call.span,
        ))
        };
        let mut pending = vec![&degree];
        while let Some(value) = pending.pop() {
            match value {
                Expression::Number(_) => {}
                Expression::Identifier(id)
                    if id.name == "inf"
                        || self.invariant_consts.contains_key(&id.name)
                        || self
                            .symbols
                            .lookup(&id.name)
                            .is_some_and(|symbol| symbol.kind == SymbolKind::Parameter) => {}
                Expression::Unary(value) => pending.push(&value.operand),
                Expression::Binary(value) => {
                    pending.push(&value.left);
                    pending.push(&value.right);
                }
                Expression::Conditional(value) => {
                    pending.extend([&*value.condition, &*value.then_expr, &*value.else_expr]);
                }
                Expression::Call(value)
                    if self
                        .functions
                        .get(&value.name)
                        .is_some_and(|function| !function.is_analog_operator) =>
                {
                    pending.extend(&value.args)
                }
                _ => return Err(invalid()),
            }
        }
        if !self.infer_type(&degree)?.is_numeric()
            || self
                .eval_const_invariant(&degree)
                .is_some_and(|value| !value.is_finite() || value.fract() != 0.0 || value < -1.0)
        {
            return Err(invalid());
        }
        Ok(degree)
    }

    /// Register a hidden system-task variable on first use and emit its
    /// unguarded per-evaluation reset (the `$`-prefixed name cannot
    /// collide with user identifiers)
    fn ensure_task_variable(
        &mut self,
        name: &str,
        reset: f64,
        module: &mut AnalyzedModule,
        span: Span,
    ) -> usize {
        if let Some(&idx) = self.task_vars.get(name) {
            return idx;
        }
        let var_index = module.variables.len();
        module.variables.push(AnalyzedVariable {
            name: name.into(),
            var_type: VarType::Real,
            value_type: ValueType::Real,
            is_state: false,
            retains_input: false,
            is_event_controlled: false,
            output: None,
        });
        self.task_vars.insert(name.into(), var_index);
        // The reset runs unconditionally: every evaluation starts neutral
        // and only active calls move the value
        let site = self.next_analog_site();
        self.task_resets.push(AnalyzedAssignment {
            occurrence_source: None,
            target: name.into(),
            var_index,
            index: None,
            expression: Self::number_expr(reset, span),
            site,
            expression_guard: AnalogSiteGuard::None,
            expr_type: ValueType::Real,
            span,
            unfiltered_initial_step_guard: None,
        });
        var_index
    }

    /// Resolve a contribution target (node pair or named branch) to the
    /// IR branch string and its flow/potential kind
    fn resolve_contribution_target(
        &mut self,
        target: &BranchAccess,
        module: &AnalyzedModule,
        span: Span,
    ) -> CompileResult<(SmolStr, bool, Option<SmolStr>)> {
        let resolved = self.resolve_vector_access(target)?;
        let target = &resolved;
        let is_current = self.resolve_branch_access_kind(target, span)? == AccessKind::Flow;
        if matches!(target, BranchAccess::Branch { name, .. }
            if self.symbols.lookup(name).is_some_and(|symbol| symbol.kind == SymbolKind::Port)
                || self.physical_nodes.external_ports.contains(name))
        {
            return Err(node_vectors::error(
                "A port flow probe I(<p>) can be read but not contributed to; contribute to a \
                 branch instead",
                span,
            ));
        }
        match target {
            BranchAccess::Nodes { pos, neg, .. } => {
                // V(name)/I(name) where `name` is a declared branch resolves
                // through the branch table
                if neg.is_none()
                    && let Some(branch) = module.branches.iter().find(|b| b.name == *pos)
                {
                    let branch_str = if branch.neg_node.is_empty() {
                        branch.pos_node.to_string()
                    } else {
                        format!("{},{}", branch.pos_node, branch.neg_node)
                    };
                    Ok((
                        SmolStr::from(branch_str),
                        is_current,
                        Some(branch.name.clone()),
                    ))
                } else {
                    self.validate_node(pos, span)?;
                    if let Some(n) = neg {
                        self.validate_node(n, span)?;
                    }
                    self.validate_distinct_branch_nodes(pos, neg.as_deref().unwrap_or("0"), span)?;
                    // Format as "pos,neg" for IR parser compatibility
                    let branch = if neg.is_some() {
                        format!("{},{}", pos, neg.as_deref().unwrap())
                    } else {
                        pos.to_string()
                    };
                    Ok((branch.into(), is_current, None))
                }
            }
            BranchAccess::Branch { name, .. } => {
                match module.branches.iter().find(|b| b.name == *name) {
                    Some(branch) => {
                        let branch_str = if branch.neg_node.is_empty() {
                            branch.pos_node.to_string()
                        } else {
                            format!("{},{}", branch.pos_node, branch.neg_node)
                        };
                        Ok((
                            SmolStr::from(branch_str),
                            is_current,
                            Some(branch.name.clone()),
                        ))
                    }
                    None => {
                        self.validate_node(name, span)?;
                        Ok((name.to_string().into(), is_current, None))
                    }
                }
            }
        }
    }

    fn validate_distinct_branch_nodes(
        &self,
        pos: &str,
        neg: &str,
        span: Span,
    ) -> CompileResult<()> {
        let ground = |name: &str| {
            name.is_empty()
                || is_global_ground_name(name)
                || self
                    .symbols
                    .lookup(name)
                    .is_some_and(|symbol| symbol.attrs.is_ground)
        };
        if pos == neg || (ground(pos) && ground(neg)) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidBranch("branch endpoints must name distinct nets".into()),
                span,
            )));
        }
        Ok(())
    }

    fn resolve_branch_access_kind(
        &self,
        access_expr: &BranchAccess,
        span: Span,
    ) -> CompileResult<AccessKind> {
        let (access, pos, neg) = match access_expr {
            BranchAccess::Nodes {
                access, pos, neg, ..
            } => (access.as_str(), pos.as_str(), neg.as_deref()),
            BranchAccess::Branch { access, name, .. } => (access.as_str(), name.as_str(), None),
        };
        let pos_kind = self.resolve_access_with_symbol(access, pos, span)?;
        let neg_kind = neg
            .map(|neg| self.resolve_access_with_symbol(access, neg, span))
            .transpose()?
            .flatten();
        if let (Some(pos), Some(neg)) = (pos_kind, neg_kind)
            && pos != neg
        {
            // Probes and contributions share this resolution, so these are
            // branch errors rather than contribution errors.
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidBranch(format!(
                    "access function '{access}' has different physical roles at the branch endpoints"
                )),
                span,
            )));
        }
        let kind = pos_kind
            .or(neg_kind)
            .or_else(|| {
                // Ground-only potential reads still retain the declared
                // physical role (for example, Temp(thermal_ground)).
                [Some(pos), neg].into_iter().flatten().find_map(|name| {
                    self.symbols
                        .lookup(name)
                        .and_then(|symbol| symbol.attrs.discipline.as_deref())
                        .and_then(|discipline| self.disciplines.access_kind(discipline, access))
                })
            })
            .or_else(|| self.disciplines.access_kind("electrical", access))
            .ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidBranch(format!(
                        "access function '{access}' has no resolved branch discipline"
                    )),
                    span,
                ))
            })?;
        if matches!(access_expr, BranchAccess::Branch { .. })
            && !self
                .symbols
                .lookup(pos)
                .is_some_and(|symbol| symbol.kind == SymbolKind::Branch)
            && (kind != AccessKind::Flow
                || !self
                    .symbols
                    .lookup(pos)
                    .is_some_and(|symbol| symbol.kind == SymbolKind::Port)
                    && !self.physical_nodes.external_ports.contains(pos))
        {
            return Err(node_vectors::error(
                format!("'{access}(<{pos}>)' must name a declared branch or a flow-probed port"),
                span,
            ));
        }
        // Existing compact models use V(n,n) as a zero-valued read. Retain
        // that compatibility without accepting undefined self-flow probes.
        if kind == AccessKind::Flow
            && matches!(access_expr, BranchAccess::Nodes { .. })
            && (neg.is_some()
                || !self
                    .symbols
                    .lookup(pos)
                    .is_some_and(|symbol| symbol.kind == SymbolKind::Branch))
        {
            self.validate_distinct_branch_nodes(pos, neg.unwrap_or("0"), span)?;
        }
        Ok(kind)
    }

    fn resolve_access_with_symbol(
        &self,
        access: &str,
        name: &str,
        span: Span,
    ) -> CompileResult<Option<AccessKind>> {
        if self.disciplines.resolve_access(access).is_none() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidBranch(format!("unknown access function '{access}'")),
                span,
            )));
        }
        let Some(symbol) = self.symbols.lookup(name) else {
            if is_global_ground_name(name) {
                return Ok(None);
            }
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UndeclaredSymbol { name: name.into() },
                span,
            )));
        };
        if !matches!(
            symbol.kind,
            SymbolKind::Port | SymbolKind::Node | SymbolKind::Branch
        ) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidNodeReference {
                    name: name.into(),
                    kind: format!("{:?}", symbol.kind),
                },
                span,
            )));
        }
        // A reference net is compatible with every continuous discipline;
        // resolve the physical role using the other branch endpoint.
        if symbol.attrs.is_ground {
            return Ok(None);
        }
        let discipline = symbol.attrs.discipline.as_deref().unwrap_or("electrical");
        if self.disciplines.get_discipline(discipline).is_none() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UndefinedDiscipline(discipline.to_string()),
                span,
            )));
        }
        if let Some(kind) = self.disciplines.access_kind(discipline, access) {
            return Ok(Some(kind));
        }

        // Reached by probes as well as contributions: `Temp(p, n)` on an
        // electrical net reads nothing it could name.
        Err(CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::InvalidBranch(format!(
                "'{name}' has discipline '{discipline}', which has no access function '{access}'"
            )),
            span,
        )))
    }

    /// Put implicit real-to-integer conversion into the shared expression
    /// before guards, correspondence and AD are built. The explicit internal
    /// operator remains distinguishable from user-authored bitwise syntax.
    fn coerce_assignment_expression(
        &self,
        expression: Expression,
        target_type: ValueType,
    ) -> CompileResult<(Expression, ValueType)> {
        let expression = self.normalize_integer_expression(&expression)?;
        let source_type = self.infer_type(&expression)?;
        if target_type == ValueType::Integer
            && matches!(source_type, ValueType::Real | ValueType::NatureAccess)
        {
            let span = expression.span();
            Ok((
                Expression::Unary(UnaryExpr {
                    op: UnaryOp::ToInteger,
                    operand: Box::new(expression),
                    span,
                }),
                ValueType::Integer,
            ))
        } else {
            Ok((expression, source_type))
        }
    }

    /// Procedural integer storage keeps the low 32 bits of an integral RHS.
    /// Arithmetic already runs in that lane, but a literal (including a
    /// folded wide constant or a selected arm) can still carry a wider value.
    /// Keep the separate checked conversion for real RHSs and leave constant
    /// declaration validation to the parameter routines.
    fn coerce_storage_assignment(
        &self,
        expression: Expression,
        target_type: ValueType,
    ) -> CompileResult<(Expression, ValueType)> {
        let (mut value, source_type) =
            self.coerce_assignment_expression(expression, target_type)?;
        if target_type == ValueType::Integer
            && source_type == ValueType::Integer
            && matches!(value, Expression::Number(_) | Expression::Conditional(_))
            && wide_integer_value(&value)
        {
            let mut pending = vec![&mut value];
            while let Some(node) = pending.pop() {
                match node {
                    Expression::Number(number) => {
                        if let Some(integer) = Self::integer_literal_value(number)
                            && i32::try_from(integer).is_err()
                        {
                            *node =
                                exact_integer_expression(i64::from(integer as i32), number.span);
                        }
                    }
                    Expression::Conditional(choice) => {
                        pending.push(&mut choice.then_expr);
                        pending.push(&mut choice.else_expr);
                    }
                    _ => {}
                }
            }
        }
        Ok((value, source_type))
    }

    /// A substituted expression has no storage slot to retain its declared
    /// type. Preserve real promotion after resolving arithmetic in the RHS,
    /// so `real x = 3/2` stores 1, but a subsequent `x/2` yields 0.5.
    fn coerce_substitution(
        &self,
        expression: Expression,
        target_type: ValueType,
    ) -> CompileResult<Expression> {
        let (value, source_type) = self.coerce_storage_assignment(expression, target_type)?;
        if target_type == ValueType::Real
            && !matches!(source_type, ValueType::Real | ValueType::NatureAccess)
        {
            Ok(Expression::Unary(UnaryExpr {
                op: UnaryOp::ToReal,
                span: value.span(),
                operand: Box::new(value),
            }))
        } else {
            Ok(value)
        }
    }

    fn analyze_assignment(
        &mut self,
        assign: &AssignmentStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        self.check_function_scope(assign.target_name(), assign.span)?;
        self.check_function_parameter_write(assign.target_name(), assign.span)?;
        if self.analyze_whole_array_assignment(assign, module, sink)? {
            return Ok(());
        }
        // `symbol_name` is the declared symbol checked for kind/type;
        // `target_name` is the storage slot (for const-index array elements
        // they differ: symbol `arr`, storage `arr[k]`)
        let (symbol_name, target_name, span, dyn_index) = match &assign.target {
            LValue::Variable { name, span } => {
                let resolved = self.resolve_substituted_name(name);
                if self.symbols.lookup(&resolved).is_none() {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UndeclaredSymbol { name: name.clone() },
                        *span,
                    )));
                }
                self.symbols.mark_used(&resolved);
                (resolved.clone(), resolved, *span, None)
            }
            LValue::ArrayAccess {
                normalized,
                name,
                index,
                additional_indices,
                span,
            } => {
                let array_name = self.resolve_substituted_name(name);
                let Some(layout) = self.arrays.get(&array_name).cloned() else {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "'{}' is indexed, but it is not an array; declare it as an array or \
                             drop the index.",
                            name
                        )),
                        *span,
                    );
                    return Ok(());
                };
                self.symbols.mark_used(&array_name);
                let index = if *normalized {
                    self.lower_expression_with_side_effects(index, module, sink)?
                } else if !layout.dimensions.is_empty() {
                    let indices = std::iter::once(index.as_ref())
                        .chain(additional_indices.iter())
                        .map(|index| self.materialize_output_function_calls(index, module, sink))
                        .collect::<CompileResult<Vec<_>>>()?;
                    self.lower_array_coordinates(
                        &array_name,
                        &layout.dimensions,
                        &indices.iter().collect::<Vec<_>>(),
                        *span,
                    )?
                } else {
                    if !additional_indices.is_empty() {
                        return Err(self.array_coordinate_error(
                            &array_name,
                            "requires one unpacked index",
                            *span,
                        ));
                    }
                    self.lower_expression_with_side_effects(index, module, sink)?
                };
                if let Some(k) = self.constant_array_index(&index, &array_name)? {
                    // Compile-time index: target the element slot directly
                    self.check_array_bounds(name, &layout, k, *span)?;
                    let elem =
                        Self::array_element_name(&self.array_storage_name(&array_name), &layout, k);
                    (array_name, elem, *span, None)
                } else {
                    (array_name.clone(), array_name, *span, Some(index))
                }
            }
        };

        // Assignments may only target variables
        if let Some(sym) = self.symbols.lookup(&symbol_name)
            && sym.kind != SymbolKind::Variable
        {
            let (what, remedy) = match sym.kind {
                SymbolKind::Parameter | SymbolKind::ParamAlias => (
                    "parameter",
                    "its value is fixed for the analysis; assign a variable instead",
                ),
                SymbolKind::Port | SymbolKind::Node => {
                    ("net", "contribute to its potential or flow with `<+`")
                }
                SymbolKind::Branch => (
                    "branch",
                    "contribute to it with an access function and `<+`",
                ),
                SymbolKind::LoopVar => ("genvar", "only its generate loop sets it"),
                SymbolKind::Variable => unreachable!("variables are assignable"),
            };
            self.record_error_at(
                SemanticErrorKind::InvalidAssignment(format!(
                    "cannot assign to {what} '{target_name}': {remedy}"
                )),
                span,
            );
            return Ok(());
        }

        let target_type = self
            .symbols
            .lookup(&symbol_name)
            .map_or(ValueType::Unknown, |symbol| symbol.value_type);
        let held_string = if target_type == ValueType::String {
            let value = self.settle_run_time_string(&assign.value, module, sink)?;
            Some(self.string_variable_value(&value)?)
        } else {
            None
        };
        let assigned = held_string.as_ref().unwrap_or(&assign.value);
        let expression = self.lower_typed_expression(assigned, target_type, module, sink)?;
        let (expression, value_type) = self.coerce_storage_assignment(expression, target_type)?;

        if let Some(sym) = self.symbols.lookup(&symbol_name)
            && held_string.is_none()
            && !value_type.can_coerce_to(&sym.value_type)
        {
            self.record_error_at(
                SemanticErrorKind::TypeMismatch {
                    expected: sym.value_type.to_string(),
                    found: value_type.to_string(),
                    context: format!("assignment to '{}'", target_name),
                },
                span,
            );
        }

        if let Some(mut index) = dyn_index {
            // The write and its occurrence must use the same address, even
            // when the write changes an array value used by that address.
            if self.assignment_events.has_counter(&target_name) {
                let name = self.temporary_name("$rspice$array_write_index$");
                self.register_function_temp(module, name.clone(), VarType::Real, span)?;
                self.analyze_assignment(
                    &AssignmentStmt {
                        target: LValue::Variable {
                            name: name.clone(),
                            span,
                        },
                        value: index,
                        span,
                    },
                    module,
                    sink,
                )?;
                index = Expression::Identifier(Identifier { name, span });
            }
            self.push_indexed_assignment(
                target_name.clone(),
                index.clone(),
                expression,
                value_type,
                span,
                sink,
            )?;
            self.record_inout_write(&symbol_name, module, span, sink);
            if let Some(increment) = self.assignment_events.record_indexed(
                &target_name,
                index,
                self.in_analog_initial,
                span,
            ) {
                self.analyze_statement(&increment, module, sink)?;
            }
            return Ok(());
        }

        // Find variable index; assignments to unknown storage are an error
        let Some(var_index) = module.variables.iter().position(|v| v.name == target_name) else {
            self.record_error_at(
                SemanticErrorKind::UndeclaredSymbol {
                    name: target_name.clone(),
                },
                span,
            );
            return Ok(());
        };

        self.note_parameter_only_assignment(
            &target_name,
            target_type,
            assigned,
            symbol_name == target_name,
        );
        self.push_scalar_assignment(&target_name, var_index, expression, value_type, span, sink);
        self.record_inout_write(&symbol_name, module, span, sink);

        if let Some(increment) =
            self.assignment_events
                .record(&target_name, self.in_analog_initial, span)
        {
            self.analyze_statement(&increment, module, sink)?;
        }
        Ok(())
    }

    /// Note that the running call has assigned the inout argument `name`.
    fn record_inout_write(
        &mut self,
        name: &SmolStr,
        module: &AnalyzedModule,
        span: Span,
        sink: &mut Vec<AnalyzedStatement>,
    ) {
        if let Some(&(_, flag)) = self
            .inout_writes
            .iter()
            .rev()
            .find(|(formal, _)| formal == name)
        {
            self.push_scalar_assignment(
                &module.variables[flag].name,
                flag,
                exact_integer_expression(1, span),
                ValueType::Integer,
                span,
                sink,
            );
        }
    }

    fn push_scalar_assignment(
        &mut self,
        target_name: &SmolStr,
        var_index: usize,
        expression: Expression,
        value_type: ValueType,
        span: Span,
        sink: &mut Vec<AnalyzedStatement>,
    ) {
        // Under a guard, the variable keeps its previous value when the
        // guard is inactive
        let fallback = Expression::Identifier(Identifier {
            name: target_name.clone(),
            span,
        });
        // Structured form first: it needs the expression as written, and the
        // next line is where that stops being available.
        let site = self.next_analog_site();
        let expression_guard = self.active_site_guard();
        self.record_region(AnalyzedRegion::Assignment(AnalyzedAssignment {
            occurrence_source: self.occurrence_source,
            target: target_name.clone(),
            var_index,
            index: None,
            expression: expression.clone(),
            site,
            expression_guard,
            expr_type: value_type,
            span,
            unfiltered_initial_step_guard: self.unfiltered_initial_step_guards.last().cloned(),
        }));
        let expression = self.apply_guard(expression, fallback);

        // Record the assignment for code generation
        sink.push(AnalyzedStatement::Assignment(AnalyzedAssignment {
            occurrence_source: self.occurrence_source,
            target: target_name.clone(),
            var_index,
            index: None,
            expression,
            site,
            expression_guard,
            expr_type: value_type,
            span,
            unfiltered_initial_step_guard: self.unfiltered_initial_step_guards.last().cloned(),
        }));
    }

    /// Record an array element assignment whose index is only known at
    /// runtime. Guards fall back to re-reading the same element, so an
    /// inactive guard leaves the array untouched.
    fn push_indexed_assignment(
        &mut self,
        array_name: SmolStr,
        index: Expression,
        expression: Expression,
        value_type: ValueType,
        span: Span,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let layout = self.arrays.get(&array_name).cloned().expect("checked");
        let array_name = self.array_storage_name(&array_name);
        let fallback = Expression::ArrayAccess(ArrayAccessExpr {
            normalized: true,
            packed: None,
            discrete_validity: None,
            array: array_name.clone(),
            index: Box::new(index.clone()),
            span,
        });
        let site = self.next_analog_site();
        let expression_guard = self.active_site_guard();
        self.record_region(AnalyzedRegion::Assignment(AnalyzedAssignment {
            occurrence_source: self.occurrence_source,
            target: array_name.clone(),
            var_index: layout.base,
            index: Some(index.clone()),
            expression: expression.clone(),
            site,
            expression_guard,
            expr_type: value_type,
            span,
            unfiltered_initial_step_guard: None,
        }));
        let expression = self.apply_guard(expression, fallback);
        sink.push(AnalyzedStatement::Assignment(AnalyzedAssignment {
            occurrence_source: self.occurrence_source,
            target: array_name,
            var_index: layout.base,
            index: Some(index),
            expression,
            site,
            expression_guard,
            expr_type: value_type,
            span,
            unfiltered_initial_step_guard: None,
        }));
        Ok(())
    }

    /// Preserve integral constants exactly and give real constants the same
    /// checked rounding as runtime array indices. Saturating casts would turn
    /// NaN or an unrepresentable index into an unrelated valid element.
    fn constant_array_index(
        &self,
        expression: &Expression,
        name: &str,
    ) -> CompileResult<Option<i64>> {
        let Some(value) = self.eval_const_invariant_value(expression) else {
            return Ok(None);
        };
        match value {
            ConstantValue::Integer(value) => Ok(Some(value)),
            ConstantValue::Real(value) => crate::array_index::checked_rounded_i64(value)
                .map(Some)
                .map_err(|_| {
                    CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::IndexOutOfBounds(format!(
                            "Index {value} of '{name}' must be a finite whole number that fits a \
                             signed 64-bit integer."
                        )),
                        expression.span(),
                    ))
                }),
        }
    }

    /// Validate a compile-time array index against the declared bounds
    fn check_array_bounds(
        &self,
        name: &SmolStr,
        layout: &AnalyzedArray,
        k: i64,
        span: Span,
    ) -> CompileResult<()> {
        let offset = i128::from(k) - i128::from(layout.lower);
        if offset < 0 || offset >= layout.len as i128 {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::IndexOutOfBounds(format!(
                    "Index {k} is outside the bounds of '{name}[{}:{}]'.",
                    layout.lower,
                    i128::from(layout.lower) + layout.len as i128 - 1
                )),
                span,
            )));
        }
        Ok(())
    }

    /// A caller's block local can own an unrenamed storage slot. That slot
    /// stays live while lowering the call, but the name is out of scope.
    fn check_function_scope(&self, name: &SmolStr, span: Span) -> CompileResult<()> {
        if !self.inline_stack.is_empty()
            && self
                .array_bound_shadows
                .iter()
                .any(|scope| scope.contains(name))
            && self.substitution(name).is_none()
            && !self.symbols.declared_in_module(name)
        {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UndeclaredSymbol { name: name.clone() },
                span,
            )));
        }
        Ok(())
    }

    /// Actuals and output targets are resolved before entering the function.
    /// Its body sees its own locals and nested blocks, then module symbols.
    fn substitution(&self, name: &SmolStr) -> Option<&Expression> {
        let start = self.inline_stack.last().map_or(0, |&(_, start)| start);
        self.subst_stack[start..]
            .iter()
            .rev()
            .find_map(|frame| frame.get(name))
    }

    /// Resolve a name through the substitution stack (innermost first).
    /// Only identity renames (identifier-to-identifier) are returned; other
    /// substitutions keep the original name.
    fn resolve_substituted_name(&self, name: &SmolStr) -> SmolStr {
        match self.substitution(name) {
            Some(Expression::Identifier(id)) => id.name.clone(),
            _ => name.clone(),
        }
    }

    /// Look up a substitution for an identifier
    fn lookup_substitution(&self, name: &SmolStr) -> Option<Expression> {
        self.substitution(name).cloned()
    }

    fn user_function_for_call(&self, call: &CallExpr) -> Option<&FunctionDef> {
        if call.resolved_builtin {
            None
        } else {
            self.user_functions.get(&call.name)
        }
    }

    fn materialize_output_function_call(
        &mut self,
        mut func: FunctionDef,
        call: &CallExpr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        self.check_inline_call(&call.name, call.span)?;
        if call.args.len() != func.params.len() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::ArgumentCountMismatch {
                    name: call.name.to_string(),
                    expected: func.params.len().to_string(),
                    got: call.args.len(),
                },
                call.span,
            )));
        }

        let arrays = self.function_arrays(&func)?;
        let mut output_bindings = Vec::new();
        let mut array_outputs = Vec::new();
        for (param, arg) in func.params.iter().zip(call.args.iter()) {
            if arrays.get(&param.name).is_some() {
                if param.direction != ParamDirection::Input {
                    let target = self.array_argument_target(&func, &arrays, param, arg, module)?;
                    array_outputs.push((param.name.clone(), target, param.span));
                }
                continue;
            }
            self.check_scalar_argument(&func.name, param, arg)?;
            if param.direction != ParamDirection::Input {
                let target = self.function_output_lvalue(&func.name, param, arg)?;
                output_bindings.push((param.name.clone(), target, param.span));
            }
        }

        self.local_counter += 1;
        let call_id = self.local_counter;
        let prefix = format!("__fn{call_id}_{}", func.name);
        // Function call storage belongs to the compiler's private namespace.
        // Unlike a textual prefix, '@' cannot collide with an authored variable
        // and does not make a task-only argument into a public readback root.
        let make_name =
            |name: &SmolStr| -> SmolStr { SmolStr::from(format!("{prefix} @local_{name}")) };

        let return_name: SmolStr = format!("{prefix} @result").into();
        self.register_function_temp(module, return_name.clone(), func.return_type, func.span)?;

        let mut frame = HashMap::new();
        frame.insert(
            func.name.clone(),
            Expression::Identifier(Identifier {
                name: return_name.clone(),
                span: func.span,
            }),
        );

        let mut formal_temps = HashMap::new();
        for param in &func.params {
            if arrays.get(&param.name).is_some() {
                continue;
            }
            let temp_name = make_name(&param.name);
            self.register_function_temp(module, temp_name.clone(), param.param_type, param.span)?;
            formal_temps.insert(param.name.clone(), temp_name.clone());
            frame.insert(
                param.name.clone(),
                Expression::Identifier(Identifier {
                    name: temp_name,
                    span: param.span,
                }),
            );
        }

        let zero_return = AssignmentStmt {
            target: LValue::Variable {
                name: return_name.clone(),
                span: func.span,
            },
            value: Self::number_expr(0.0, func.span),
            span: func.span,
        };
        self.analyze_assignment(&zero_return, module, sink)?;

        for (param, arg) in func.params.iter().zip(call.args.iter()) {
            if arrays.get(&param.name).is_some() {
                let storage = self.bind_array_argument(
                    &func,
                    &arrays,
                    param,
                    arg,
                    make_name(&param.name),
                    module,
                    sink,
                )?;
                frame.insert(
                    param.name.clone(),
                    Expression::Identifier(Identifier {
                        name: storage.clone(),
                        span: param.span,
                    }),
                );
                formal_temps.insert(param.name.clone(), storage);
                continue;
            }
            let formal_temp = formal_temps
                .get(&param.name)
                .expect("formal temp registered")
                .clone();
            let value = match param.direction {
                ParamDirection::Input | ParamDirection::Inout => arg.clone(),
                ParamDirection::Output => Self::number_expr(0.0, param.span),
            };
            let assignment = AssignmentStmt {
                target: LValue::Variable {
                    name: formal_temp,
                    span: param.span,
                },
                value,
                span: param.span,
            };
            self.analyze_assignment(&assignment, module, sink)?;
        }

        // Preserve declaration order across scalars and arrays. Lower the
        // whole group through the block path so a call gets private checked
        // storage, ordinary element writes and the same shadow Jacobians.
        let local_block = func
            .locals
            .iter()
            .flat_map(|decl| &decl.items)
            .any(|item| !item.dimensions.is_empty())
            .then(|| {
                for decl in &mut func.locals {
                    for item in &mut decl.items {
                        if item.dimensions.is_empty() && item.init.is_none() {
                            item.init = Some(Self::function_zero(decl.var_type, item.span));
                        }
                    }
                }
                AnalogStatement::Block(BlockStmt {
                    name: None,
                    span: func.span,
                    parameters: Vec::new(),
                    variables: std::mem::take(&mut func.locals),
                    statements: std::mem::take(&mut func.body.statements),
                })
            });
        for var_decl in &func.locals {
            for item in &var_decl.items {
                if func.params.iter().any(|param| param.name == item.name) {
                    continue;
                }
                let temp_name = make_name(&item.name);
                self.register_function_temp(
                    module,
                    temp_name.clone(),
                    var_decl.var_type,
                    item.span,
                )?;
                frame.insert(
                    item.name.clone(),
                    Expression::Identifier(Identifier {
                        name: temp_name.clone(),
                        span: item.span,
                    }),
                );
            }
        }

        self.inline_stack
            .push((call.name.clone(), self.subst_stack.len()));
        self.subst_stack.push(frame);
        let outer_locals = self.unrolled_locals.take();
        let declarations = self.block_initializers.len();
        let first_site = self.next_analog_site;
        let first_reset = self.task_resets.len();
        let body_start = sink.len();
        let region_start = self.region_stack.last().map_or(0, Vec::len);
        let first_inout = self.inout_writes.len();
        let body_result = (|| -> CompileResult<()> {
            // Verilog-AMS 2.4 §4.7.2.3 leaves an unwritten inout actual
            // untouched. Assignment, even of the same value, is observable
            // through @(actual). Start tracking only after copy-in.
            for param in &func.params {
                if param.direction != ParamDirection::Inout {
                    continue;
                }
                let flag = module.variables.len();
                let name = SmolStr::from(format!("{prefix} @written_{}", param.name));
                self.register_function_temp(module, name.clone(), VarType::Integer, param.span)?;
                self.push_scalar_assignment(
                    &name,
                    flag,
                    exact_integer_expression(0, param.span),
                    ValueType::Integer,
                    param.span,
                    sink,
                );
                self.inout_writes
                    .push((formal_temps[&param.name].clone(), flag));
            }
            self.bind_function_parameters(&func)?;
            if let Some(block) = &local_block {
                return self.analyze_statement(block, module, sink);
            }
            for var_decl in &func.locals {
                for item in &var_decl.items {
                    if func.params.iter().any(|param| param.name == item.name) {
                        continue;
                    }
                    let target_name = self.resolve_substituted_name(&item.name);
                    let value = item
                        .init
                        .clone()
                        .unwrap_or_else(|| Self::number_expr(0.0, item.span));
                    let assignment = AssignmentStmt {
                        target: LValue::Variable {
                            name: target_name,
                            span: item.span,
                        },
                        value,
                        span: item.span,
                    };
                    self.analyze_assignment(&assignment, module, sink)?;
                }
            }
            for statement in &func.body.statements {
                self.analyze_statement(statement, module, sink)?;
            }
            Ok(())
        })();
        self.unrolled_locals = outer_locals;
        self.inline_stack.pop();
        self.subst_stack.pop().expect("function frame");
        let inouts = self.inout_writes.split_off(first_inout);
        body_result?;

        // Initialize an inlined function's named storage once per call,
        // before any runtime loop or nested conditional can enter its block.
        // Both recordings must use the caller's guard and the same sites.
        if self.block_initializers.len() > declarations {
            let initializers = self.block_initializers.split_off(declarations);
            let sites: Vec<_> = initializers
                .iter()
                .map(|assignment| assignment.site)
                .collect();
            let remap = Self::prepend_sites(&sites, first_site);
            for assignment in initializers {
                self.emit_block_initializer(assignment, sink)?;
            }
            let flat = &mut sink[body_start..];
            let tree = &mut self.region_stack.last_mut().expect("function region")[region_start..];
            flat.rotate_right(sites.len());
            tree.rotate_right(sites.len());
            Self::remap_sites(flat, tree, &remap);
            for reset in &mut self.task_resets[first_reset..] {
                reset.site = remap(reset.site);
            }
        }

        let mut results = Vec::with_capacity(output_bindings.len() + array_outputs.len());
        for (formal, target, span) in output_bindings {
            let formal_temp = &formal_temps[&formal];
            results.push((
                formal_temp,
                AnalogStatement::Assignment(AssignmentStmt {
                    target,
                    value: Expression::Identifier(Identifier {
                        name: formal_temp.clone(),
                        span,
                    }),
                    span,
                }),
                span,
            ));
        }
        for (formal, target, span) in array_outputs {
            let storage = &formal_temps[&formal];
            results.push((
                storage,
                self.array_argument_result(&arrays, &formal, storage, target, span),
                span,
            ));
        }
        for (storage, result, span) in results {
            if let Some(&(_, flag)) = inouts.iter().find(|(name, _)| name == storage) {
                self.analyze_statement(
                    &AnalogStatement::Conditional(ConditionalStmt {
                        condition: Expression::Identifier(Identifier {
                            name: module.variables[flag].name.clone(),
                            span,
                        }),
                        then_branch: Box::new(result),
                        else_branch: None,
                        span,
                    }),
                    module,
                    sink,
                )?;
            } else if let AnalogStatement::Assignment(assignment) = &result {
                self.analyze_assignment(assignment, module, sink)?;
            } else {
                self.analyze_statement(&result, module, sink)?;
            }
        }

        Ok(Expression::Identifier(Identifier {
            name: return_name,
            span: call.span,
        }))
    }

    fn lower_expression_with_side_effects(
        &mut self,
        expr: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        self.lower_typed_expression(expr, ValueType::Unknown, module, sink)
    }

    fn lower_typed_expression(
        &mut self,
        expr: &Expression,
        target: ValueType,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        let sized = self.size_analog_operands(expr, target);
        let expr = sized.as_ref().unwrap_or(expr);
        // Borrow trees that need neither function materialization nor a solver
        // equation for an integrator without an explicit initial condition.
        let materialized = if self.user_functions.is_empty()
            && !self.expression_contains_output_function_call(expr)
        {
            None
        } else {
            Some(self.materialize_output_function_calls(expr, module, sink)?)
        };
        let expr = materialized.as_ref().unwrap_or(expr);
        let side_effect_start = self.function_side_effects.len();
        let lowered = self.lower_expression(expr)?;
        let side_effects = self.function_side_effects.split_off(side_effect_start);
        for assignment in side_effects {
            self.analyze_assignment(&assignment, module, sink)?;
        }
        Ok(lowered)
    }

    fn materialize_output_function_calls(
        &mut self,
        expr: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        if matches!(expr, Expression::Binary(_) | Expression::Unary(_)) {
            rewrite_operator_tree(
                expr,
                self,
                |analyzer| analyzer.logical_pass(expr, LogicalPass::Materialize),
                |analyzer, node| match node {
                    OperatorRewrite::Leaf(expression) => {
                        analyzer.materialize_non_operator_function_calls(expression, module, sink)
                    }
                    OperatorRewrite::Binary(binary) => Ok(Expression::Binary(binary)),
                    OperatorRewrite::Unary(unary) => Ok(Expression::Unary(unary)),
                },
            )
        } else {
            self.materialize_non_operator_function_calls(expr, module, sink)
        }
    }

    /// A right-nested chain of `arms` ending in `tail` that calls a function
    /// with output arguments, materialized into `target` without nesting a
    /// statement per arm. Each arm's `if`/`else` would nest one statement in
    /// the last, so a chain of more than [`FLAT_CHAIN_ARMS`] arms would nest
    /// statements far deeper than its source does.
    ///
    /// A selector records whether an arm has been taken; every arm after the
    /// first runs its condition only while none has, and a taken arm assigns
    /// its value and sets the selector. The conditions and branches, with the
    /// output arguments they write, run exactly where the nested statements
    /// would run them.
    fn materialize_conditional_chain(
        &mut self,
        arms: &[&ConditionalExpr],
        tail: &Expression,
        target: &SmolStr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let span = arms[0].span;
        let taken = self.temporary_name("__conditional");
        self.register_function_temp(module, taken.clone(), VarType::Integer, span)?;
        let assign = |name: &SmolStr, value: Expression| {
            AnalogStatement::Assignment(AssignmentStmt {
                target: LValue::Variable {
                    name: name.clone(),
                    span,
                },
                value,
                span,
            })
        };
        let flag = |value: u8| {
            Expression::Number(NumberLit {
                value: f64::from(value),
                raw: value.to_string().into(),
                span,
            })
        };
        let when = |condition: Expression, then_branch: AnalogStatement| {
            AnalogStatement::Conditional(ConditionalStmt {
                condition,
                then_branch: Box::new(then_branch),
                else_branch: None,
                span,
            })
        };
        let untaken = Expression::Binary(BinaryExpr {
            op: BinaryOp::Eq,
            left: Box::new(Expression::Identifier(Identifier {
                name: taken.clone(),
                span,
            })),
            right: Box::new(flag(0)),
            span,
        });
        self.analyze_statement(&assign(&taken, flag(0)), module, sink)?;
        for (index, arm) in arms.iter().enumerate() {
            let body = AnalogStatement::Block(BlockStmt {
                name: None,
                statements: vec![
                    assign(target, (*arm.then_expr).clone()),
                    assign(&taken, flag(1)),
                ],
                variables: Vec::new(),
                parameters: Vec::new(),
                span: arm.span,
            });
            let mut statement = when((*arm.condition).clone(), body);
            if index > 0 {
                statement = when(untaken.clone(), statement);
            }
            self.analyze_statement(&statement, module, sink)?;
        }
        self.analyze_statement(&when(untaken, assign(target, tail.clone())), module, sink)
    }

    /// Both truncation and the integer search read their input more than
    /// once. Evaluate a nontrivial operand once under the current guard.
    fn conversion_temp(&self, function: &SystemFunction) -> Option<VarType> {
        let [arg] = function.args.as_slice() else {
            return None;
        };
        if matches!(
            arg,
            Expression::Number(_) | Expression::Identifier(_) | Expression::BranchAccess(_)
        ) {
            return None;
        }
        match function.name.as_str() {
            "$rtoi" => Some(VarType::Real),
            "$clog2"
                if !self.parameter_operand_is_closed(arg)
                    && self
                        .infer_type(arg)
                        .is_ok_and(|ty| ty == ValueType::Integer) =>
            {
                Some(VarType::Integer)
            }
            _ => None,
        }
    }

    /// Assign `value` to a variable of its own under the current guard, for
    /// a use that reads it more than once.
    fn evaluate_once(
        &mut self,
        value: Expression,
        var_type: VarType,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<SmolStr> {
        let name = self.temporary_name("$rspice$conversion_");
        self.register_function_temp(module, name.clone(), var_type, span)?;
        self.analyze_assignment(
            &AssignmentStmt {
                target: LValue::Variable {
                    name: name.clone(),
                    span,
                },
                value,
                span,
            },
            module,
            sink,
        )?;
        Ok(name)
    }

    fn materialize_non_operator_function_calls(
        &mut self,
        expr: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        if self.is_run_time_string_operation(expr) {
            return self.run_time_string(expr, module, sink);
        }
        Ok(match expr {
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::NullArgument(_)
            | Expression::Identifier(_)
            | Expression::BranchAccess(_) => expr.clone(),
            Expression::Digital(digital) => {
                // Source bracket expressions are shared by both domains. Their
                // coordinates can call analog functions with output arguments.
                let mut expression = Expression::Digital(digital.clone());
                let mut children = Vec::new();
                flow_probes::for_child_mut(&mut expression, &mut |child| children.push(child));
                for child in children {
                    *child = self.materialize_output_function_calls(child, module, sink)?;
                }
                if analog_bitwise::copies_operands(digital) {
                    self.bind_copied_operands(&mut expression, module, sink)?;
                }
                expression
            }
            Expression::SystemFunction(function) => {
                if let Some(resolved) = self.lower_module_query_function(function)? {
                    return Ok(resolved);
                }
                if let Some(var_type) = self.conversion_temp(function) {
                    let span = function.span;
                    let name =
                        self.evaluate_once(function.args[0].clone(), var_type, span, module, sink)?;
                    return Ok(Expression::SystemFunction(SystemFunction {
                        name: function.name.clone(),
                        args: vec![Expression::Identifier(Identifier { name, span })],
                        span,
                    }));
                }
                if self.is_system_value_call(function)
                    && let Some(value) =
                        self.ordinary_effect(function.span, module, sink, |this, module, sink| {
                            this.materialize_system_value_call(function, module, sink)
                        })?
                {
                    return Ok(value);
                }
                if function.name == "$table_model" {
                    let mut function = function.clone();
                    for arg in &mut function.args {
                        if let Some(data) = self.initial_table_array(arg, sink)? {
                            *arg = data;
                        } else {
                            *arg = self.materialize_output_function_calls(arg, module, sink)?;
                        }
                    }
                    return Ok(Expression::SystemFunction(function));
                }
                let function = SystemFunction {
                    name: function.name.clone(),
                    args: function
                        .args
                        .iter()
                        .map(|arg| self.materialize_output_function_calls(arg, module, sink))
                        .collect::<CompileResult<Vec<_>>>()?,
                    span: function.span,
                };
                Expression::SystemFunction(function)
            }
            Expression::Binary(_) | Expression::Unary(_) => {
                unreachable!("operator expressions use the iterative materialization path")
            }
            Expression::Conditional(conditional) => {
                if self.expression_contains_output_function_call(expr) {
                    let value_type = self.infer_type(expr)?;
                    let name = self.temporary_name("__conditional");
                    let var_type = if value_type == ValueType::Integer {
                        VarType::Integer
                    } else {
                        VarType::Real
                    };
                    self.register_function_temp(module, name.clone(), var_type, conditional.span)?;
                    let (arms, tail) = conditional.chain();
                    if arms.len() > FLAT_CHAIN_ARMS {
                        self.materialize_conditional_chain(&arms, tail, &name, module, sink)?;
                        return Ok(Expression::Identifier(Identifier {
                            name,
                            span: conditional.span,
                        }));
                    }
                    let assignment = |value: &Expression| {
                        Box::new(AnalogStatement::Assignment(AssignmentStmt {
                            target: LValue::Variable {
                                name: name.clone(),
                                span: conditional.span,
                            },
                            value: value.clone(),
                            span: conditional.span,
                        }))
                    };
                    self.analyze_statement(
                        &AnalogStatement::Conditional(ConditionalStmt {
                            condition: (*conditional.condition).clone(),
                            then_branch: assignment(&conditional.then_expr),
                            else_branch: Some(assignment(&conditional.else_expr)),
                            span: conditional.span,
                        }),
                        module,
                        sink,
                    )?;
                    return Ok(Expression::Identifier(Identifier {
                        name,
                        span: conditional.span,
                    }));
                }
                conditional.try_map(|operand| {
                    self.materialize_output_function_calls(operand, module, sink)
                })?
            }
            Expression::Call(call) => {
                // A system function such as $random can become an ordinary
                // temporary below. Inspect the authored definition before
                // that replacement hides a nondeterministic coefficient.
                if is_zi_operator_name(&call.name) && self.user_function_for_call(call).is_none() {
                    self.validate_zi_definition_purity(call)?;
                }
                if self.materializes_ac_stimulus(call) {
                    return self.materialize_ac_stimulus(call, module, sink);
                }
                if self.is_noise_with_history(call) {
                    return self.materialize_noise_with_history(call, module, sink);
                }
                if self.may_have_origin_pole(call)
                    && let Some(output) = self.materialize_implicit_laplace(call, module, sink)?
                {
                    return Ok(output);
                }
                if call.name == "idt"
                    && call.args.len() == 1
                    && !matches!(call.args[0], Expression::NullArgument(_))
                {
                    return self.materialize_implicit_integrator(call, module, sink);
                }
                if self.is_resettable_integral(call) {
                    return self.materialize_resettable_integral(call, module, sink);
                }
                if let Some(func) = self.user_function_for_call(call).cloned()
                    && self.function_should_materialize(&func, call)
                {
                    let args = if call.args.len() == func.params.len() {
                        call.args
                            .iter()
                            .zip(func.params.iter())
                            .map(|(arg, param)| match param.direction {
                                ParamDirection::Input => {
                                    self.materialize_output_function_calls(arg, module, sink)
                                }
                                ParamDirection::Output | ParamDirection::Inout => Ok(arg.clone()),
                            })
                            .collect::<CompileResult<Vec<_>>>()?
                    } else {
                        call.args.clone()
                    };
                    let call = CallExpr {
                        resolved_builtin: call.resolved_builtin,
                        name: call.name.clone(),
                        args,
                        span: call.span,
                    };
                    return self.materialize_output_function_call(func, &call, module, sink);
                }
                let args = call
                    .args
                    .iter()
                    .enumerate()
                    .map(|(index, arg)| {
                        let value = self.materialize_output_function_calls(arg, module, sink)?;
                        if !self.bind_transition_time(call, index, &value) {
                            return Ok(value);
                        }
                        let span = value.span();
                        let name = self.evaluate_once(value, VarType::Real, span, module, sink)?;
                        Ok(Expression::Identifier(Identifier { name, span }))
                    })
                    .collect::<CompileResult<Vec<_>>>()?;
                Expression::Call(CallExpr {
                    resolved_builtin: call.resolved_builtin,
                    name: call.name.clone(),
                    args,
                    span: call.span,
                })
            }
            Expression::ArrayAccess(access) => {
                let index = Box::new(self.materialize_output_function_calls(
                    &access.index,
                    module,
                    sink,
                )?);
                let packed = access
                    .packed
                    .as_ref()
                    .map(|packed| {
                        Ok::<_, CompileError>(PackedArrayIndex {
                            bit: Box::new(self.materialize_output_function_calls(
                                &packed.bit,
                                module,
                                sink,
                            )?),
                            layout: packed.layout,
                        })
                    })
                    .transpose()?;
                Expression::ArrayAccess(ArrayAccessExpr {
                    normalized: access.normalized,
                    packed,
                    discrete_validity: access.discrete_validity.clone(),
                    array: access.array.clone(),
                    index,
                    span: access.span,
                })
            }
            Expression::ArrayLiteral(array) => Expression::ArrayLiteral(ArrayLiteralExpr {
                elements: array
                    .elements
                    .iter()
                    .map(|element| {
                        self.materialize_output_function_calls_in_array_element(
                            element, module, sink,
                        )
                    })
                    .collect::<CompileResult<Vec<_>>>()?,
                keys: array.keys.clone(),
                assignment_pattern: array.assignment_pattern,
                span: array.span,
            }),
            Expression::AnalogOperator(op) => Expression::AnalogOperator(
                self.materialize_output_function_calls_in_analog_operator(op, module, sink)?,
            ),
            Expression::NoiseSource(noise) => Expression::NoiseSource(
                self.materialize_output_function_calls_in_noise_source(noise, module, sink)?,
            ),
        })
    }

    fn materialize_output_function_calls_in_array_element(
        &mut self,
        element: &ArrayLiteralElement,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<ArrayLiteralElement> {
        Ok(match element {
            ArrayLiteralElement::Value(expression) => ArrayLiteralElement::Value(
                self.materialize_output_function_calls(expression, module, sink)?,
            ),
            ArrayLiteralElement::Replication(replication) => {
                ArrayLiteralElement::Replication(ReplicationExpr {
                    count: Box::new(self.materialize_output_function_calls(
                        &replication.count,
                        module,
                        sink,
                    )?),
                    elements: replication
                        .elements
                        .iter()
                        .map(|element| {
                            self.materialize_output_function_calls_in_array_element(
                                element, module, sink,
                            )
                        })
                        .collect::<CompileResult<Vec<_>>>()?,
                    span: replication.span,
                })
            }
        })
    }

    fn materialize_output_function_calls_in_analog_operator(
        &mut self,
        op: &AnalogOperator,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<AnalogOperator> {
        Ok(match op {
            AnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                selector,
                span,
            } => AnalogOperator::Limit {
                proposed: self.materialize_output_function_calls_box(proposed, module, sink)?,
                candidate: self.materialize_output_function_calls_box(candidate, module, sink)?,
                type_metadata: self.materialize_output_function_calls_opt_box(
                    type_metadata,
                    module,
                    sink,
                )?,
                selector: selector.clone(),
                span: *span,
            },
            AnalogOperator::LimiterArgument { argument, span } => AnalogOperator::LimiterArgument {
                argument: *argument,
                span: *span,
            },
        })
    }

    fn materialize_output_function_calls_box(
        &mut self,
        expr: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Box<Expression>> {
        Ok(Box::new(
            self.materialize_output_function_calls(expr, module, sink)?,
        ))
    }

    fn materialize_output_function_calls_opt_box(
        &mut self,
        expr: &Option<Box<Expression>>,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Option<Box<Expression>>> {
        expr.as_deref()
            .map(|expr| self.materialize_output_function_calls_box(expr, module, sink))
            .transpose()
    }

    fn materialize_output_function_calls_in_noise_source(
        &mut self,
        noise: &NoiseSource,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<NoiseSource> {
        Ok(match noise {
            NoiseSource::White {
                process_id,
                power,
                name,
                span,
            } => NoiseSource::White {
                process_id: *process_id,
                power: Box::new(self.materialize_output_function_calls(power, module, sink)?),
                name: name.clone(),
                span: *span,
            },
            NoiseSource::Flicker {
                process_id,
                power,
                exponent,
                name,
                span,
            } => NoiseSource::Flicker {
                process_id: *process_id,
                power: Box::new(self.materialize_output_function_calls(power, module, sink)?),
                exponent: Box::new(self.materialize_output_function_calls(exponent, module, sink)?),
                name: name.clone(),
                span: *span,
            },
            NoiseSource::Table {
                process_id,
                data,
                log_interp,
                name,
                span,
            } => NoiseSource::Table {
                process_id: *process_id,
                data: self.materialize_output_function_calls_in_expr_list(data, module, sink)?,
                log_interp: *log_interp,
                name: name.clone(),
                span: *span,
            },
        })
    }

    fn materialize_output_function_calls_in_expr_list(
        &mut self,
        exprs: &[Expression],
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Vec<Expression>> {
        exprs
            .iter()
            .map(|expr| self.materialize_output_function_calls(expr, module, sink))
            .collect()
    }

    fn expression_contains_output_function_call(&self, expr: &Expression) -> bool {
        if !matches!(expr, Expression::Binary(_) | Expression::Unary(_)) {
            return self.non_operator_contains_output_function_call(expr);
        }
        // Operator chains can be much deeper than the host call stack.
        let mut pending = vec![expr];
        while let Some(expression) = pending.pop() {
            match expression {
                Expression::Binary(binary) => {
                    pending.push(&binary.right);
                    pending.push(&binary.left);
                }
                Expression::Unary(unary) => pending.push(&unary.operand),
                _ if self.non_operator_contains_output_function_call(expression) => return true,
                _ => {}
            }
        }
        false
    }

    fn non_operator_contains_output_function_call(&self, expr: &Expression) -> bool {
        if self.is_run_time_string_operation(expr) {
            return true;
        }
        match expr {
            Expression::Digital(digital) => {
                analog_bitwise::binds_operands(digital)
                    || digital
                        .children()
                        .into_iter()
                        .any(|child| self.expression_contains_output_function_call(child))
            }
            Expression::Call(call) => {
                (call.name == "idt" && call.args.len() == 1)
                    || self.is_resettable_integral(call)
                    || self.materializes_ac_stimulus(call)
                    || self.is_noise_with_history(call)
                    || self.may_have_origin_pole(call)
                    || self
                        .user_function_for_call(call)
                        .is_some_and(|func| self.function_should_materialize(func, call))
                    || call.args.iter().enumerate().any(|(index, arg)| {
                        self.bind_transition_time(call, index, arg)
                            || self.expression_contains_output_function_call(arg)
                    })
            }
            Expression::SystemFunction(function) => {
                self.is_system_value_call(function)
                    || self.conversion_temp(function).is_some()
                    || (function.name=="$table_model" && function.args.iter().any(|arg|
                        matches!(arg,Expression::Identifier(id) if self.arrays.contains_key(&id.name) && !self.parameter_arrays.contains(&id.name))))
                    || function
                        .args
                        .iter()
                        .any(|arg| self.expression_contains_output_function_call(arg))
            }
            Expression::Binary(binary) => {
                self.expression_contains_output_function_call(&binary.left)
                    || self.expression_contains_output_function_call(&binary.right)
            }
            Expression::Unary(unary) => {
                self.expression_contains_output_function_call(&unary.operand)
            }
            Expression::Conditional(conditional) => conditional
                .operands()
                .any(|operand| self.expression_contains_output_function_call(operand)),
            Expression::ArrayAccess(access) => access
                .children()
                .any(|child| self.expression_contains_output_function_call(child)),
            Expression::ArrayLiteral(array) => array
                .elements
                .iter()
                .any(|element| self.array_element_contains_output_function_call(element)),
            Expression::AnalogOperator(op) => {
                self.analog_operator_contains_output_function_call(op)
            }
            Expression::NoiseSource(noise) => {
                self.noise_source_contains_output_function_call(noise)
            }
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::NullArgument(_)
            | Expression::Identifier(_)
            | Expression::BranchAccess(_) => false,
        }
    }

    fn array_element_contains_output_function_call(&self, element: &ArrayLiteralElement) -> bool {
        match element {
            ArrayLiteralElement::Value(expression) => {
                self.expression_contains_output_function_call(expression)
            }
            ArrayLiteralElement::Replication(replication) => {
                self.expression_contains_output_function_call(&replication.count)
                    || replication
                        .elements
                        .iter()
                        .any(|element| self.array_element_contains_output_function_call(element))
            }
        }
    }

    fn analog_operator_contains_output_function_call(&self, op: &AnalogOperator) -> bool {
        let contains_opt = |expr: &Option<Box<Expression>>| {
            expr.as_ref()
                .is_some_and(|expr| self.expression_contains_output_function_call(expr))
        };
        match op {
            AnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                ..
            } => {
                self.expression_contains_output_function_call(proposed)
                    || self.expression_contains_output_function_call(candidate)
                    || contains_opt(type_metadata)
            }
            AnalogOperator::LimiterArgument { .. } => false,
        }
    }

    fn noise_source_contains_output_function_call(&self, noise: &NoiseSource) -> bool {
        match noise {
            NoiseSource::White { power, .. } => {
                self.expression_contains_output_function_call(power)
            }
            NoiseSource::Flicker {
                power, exponent, ..
            } => {
                self.expression_contains_output_function_call(power)
                    || self.expression_contains_output_function_call(exponent)
            }
            NoiseSource::Table { data, .. } => data
                .iter()
                .any(|expr| self.expression_contains_output_function_call(expr)),
        }
    }

    fn lower_expression_without_side_effects(
        &mut self,
        expr: &Expression,
        context: &str,
    ) -> CompileResult<Expression> {
        let side_effect_start = self.function_side_effects.len();
        let lowered = self.lower_expression(expr)?;
        if self.function_side_effects.len() != side_effect_start {
            self.function_side_effects.truncate(side_effect_start);
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "analog function output/inout arguments are not supported in {context}"
                )),
                expr.span(),
            )));
        }
        Ok(lowered)
    }

    /// The default-time test reads a width twice and an omitted fall reuses
    /// the rise. Bind any analog operator first so these reads share its
    /// single history and the default test never guards the operator.
    fn bind_transition_time(&self, call: &CallExpr, index: usize, arg: &Expression) -> bool {
        matches!(index, 2 | 3)
            && call.name.eq_ignore_ascii_case("transition")
            && self.user_function_for_call(call).is_none()
            && self.contains_analog_operator(arg)
    }

    /// Materialize transition timing defaults before IR construction so the
    /// runtime receives the module-scoped `default_transition` value without
    /// extending the compact four-operand VM instruction. Explicit zero rise
    /// or fall values select the same default; an omitted fall reuses the
    /// effective rise time as required by VAMS-2023 4.5.8.
    fn materialize_transition_defaults(
        &self,
        name: &str,
        args: &mut Vec<Expression>,
        span: Span,
    ) -> CompileResult<()> {
        if !(1..=5).contains(&args.len()) {
            return Err(Self::argument_count_error(name, 1, 5, args.len(), span));
        }
        if args.len() == 1 {
            args.push(Self::number_expr(0.0, span));
        }
        let raw_rise = args
            .get(2)
            .cloned()
            .unwrap_or_else(|| Self::number_expr(self.current_default_transition, span));
        let effective_rise = self.materialize_transition_time_default(raw_rise, span);
        let effective_fall = match args.get(3) {
            Some(value) => self.materialize_transition_time_default(value.clone(), span),
            None => effective_rise.clone(),
        };
        if args.len() == 2 {
            args.push(effective_rise);
        } else {
            args[2] = effective_rise;
        }
        if args.len() == 3 {
            args.push(effective_fall);
        } else {
            args[3] = effective_fall;
        }
        Ok(())
    }

    /// The error for a call of `name` whose `got` arguments are not between
    /// `min` and `max`.
    fn argument_count_error(
        name: &str,
        min: usize,
        max: usize,
        got: usize,
        span: Span,
    ) -> CompileError {
        let expected = if min == max {
            min.to_string()
        } else {
            format!("{min}..{max}")
        };
        CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::ArgumentCountMismatch {
                name: name.to_string(),
                expected,
                got,
            },
            span,
        ))
    }

    fn materialize_transition_time_default(&self, value: Expression, span: Span) -> Expression {
        let condition = Expression::Binary(BinaryExpr {
            op: BinaryOp::Eq,
            left: Box::new(value.clone()),
            right: Box::new(Self::number_expr(0.0, span)),
            span,
        });
        Expression::Conditional(ConditionalExpr {
            condition: Box::new(condition),
            then_expr: Box::new(Self::number_expr(self.current_default_transition, span)),
            else_expr: Box::new(value),
            span,
        })
    }

    /// Rewrite an expression: apply substitutions (block locals, loop
    /// variables) and inline calls to user-defined analog functions.
    fn lower_expression(&mut self, expr: &Expression) -> CompileResult<Expression> {
        if matches!(expr, Expression::Binary(_) | Expression::Unary(_)) {
            self.lower_operator_expression(expr)
        } else {
            self.lower_non_operator_expression(expr)
        }
    }

    /// Operator chains retain their authored association and left-to-right
    /// lowering order without reserving a semantic-analysis frame per operand.
    fn lower_operator_expression(&mut self, expr: &Expression) -> CompileResult<Expression> {
        resolve_integer_operator_tree(
            expr,
            true,
            self,
            |analyzer| analyzer.logical_pass(expr, LogicalPass::Lower),
            |analyzer, expression| {
                if analyzer.is_string_operand(expression) {
                    let index = analyzer.string_comparison_operand(expression)?;
                    return Ok((index, ValueType::String));
                }
                let expression = analyzer.lower_non_operator_expression(expression)?;
                let value_type = analyzer.infer_type(&expression)?;
                Ok((expression, value_type))
            },
        )
    }

    fn scalar_parameter_expression(
        &mut self,
        expression: Expression,
        value_type: ValueType,
    ) -> CompileResult<Expression> {
        if matches!(expression, Expression::Digital(DigitalExpr::FourState(_))) {
            Ok(expression)
        } else {
            // The analog default is computed from the
            // parameters it depends on; the constant
            // system functions it may call are legal in
            // a declaration (IEEE 1364-2005 17.11).
            let expression = self
                .default_with_function_calls(&expression)?
                .unwrap_or(expression);
            let expression = self.normalize_integer_expression_in(&expression, true)?;
            self.coerce_assignment_expression(expression, value_type)
                .map(|(expression, _)| expression)
        }
    }

    /// Preserve the packed spelling when a scalar slot can carry this
    /// value exactly. Wider or X/Z values may require digital elaboration.
    fn numeric_parameter_literal(literal: Expression, span: Span) -> Expression {
        if let Expression::Digital(DigitalExpr::FourState(bits)) = &literal
            && let Ok(value) = crate::numeric_literal::parse_numeric_literal(&bits.value.raw)
                .and_then(|number| number.as_exact_f64(&bits.value.raw))
        {
            return Expression::Number(NumberLit {
                value,
                raw: bits.value.raw.clone(),
                span,
            });
        }
        literal
    }

    /// Fold a closed numeric scalar default in its declared assignment context,
    /// using exactly the evaluator used for digital constants and child overrides.
    /// Numeric parameter identifiers stay symbolic so defaults respond to
    /// runtime updates. Exact parameters without numeric slots are immutable
    /// until source specialization and may close a dependent expression.
    fn normalize_scalar_parameter_default(
        &self,
        parameter: &ParameterDecl,
        expression: &Expression,
        module: &Module,
    ) -> CompileResult<Expression> {
        // IEEE 1364-2005 section 5.1.5 gives an integer divided by zero the
        // value x, which a module with no analog behaviour keeps; an analog
        // model has no value to give it.
        let analog = module.analog_block.is_some()
            || module.analog_initial.is_some()
            || module.analog_final.is_some();
        if analog
            && parameter.param_type != ParamType::String
            && let Some((span, detail)) = self.integer_default_error(expression)
        {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!(
                    "The default of parameter '{}' {detail}",
                    parameter.name
                )),
                span,
            )));
        }
        let closed = parameter.param_type != ParamType::String
            && self.parameter_operand_is_closed(expression);
        // Operators, concatenations, replications and selectors share an
        // explicit lowering stack, including nested constant selector bounds.
        if closed
            && let Ok(value) = crate::canonical_ir::digital_lower::parameter_override_literal(
                parameter,
                self.exact_parameter_constants.source(),
                self.current_time_scale,
            )
        {
            return Ok(Self::numeric_parameter_literal(value, expression.span()));
        }
        // Runtime queries, unsupported constant functions and parameter
        // dependencies keep their existing executable expression. They must
        // never be replaced by a declaration-time approximation.
        if matches!(expression, Expression::Digital(DigitalExpr::FourState(_))) {
            Ok(expression.clone())
        } else {
            let folded = self.fold_real_parameter_operands(parameter, expression);
            self.normalize_integer_expression(folded.as_ref().unwrap_or(expression))
        }
    }

    /// Catch invalid analog integer operations before the digital constant
    /// evaluator assigns their result into a wrapping 32-bit slot.
    fn integer_default_error(&self, expression: &Expression) -> Option<(Span, String)> {
        // Most defaults contain no faults. Avoid evaluating their conditions
        // (including every prefix of a logical chain) in that common case.
        let mut has_fault = false;
        crate::ast::visit_expression_while(expression, &mut |expr| {
            has_fault = has_fault || self.integer_default_fault(expr).is_some();
            !has_fault
        });
        if !has_fault {
            return None;
        }

        // Only a guaranteed execution is a declaration error. Parameter
        // overrides can change a guard, so leave those paths to the checked
        // setup program. This traversal does not alter either arm for typing.
        let mut pending = vec![expression];
        while let Some(root) = pending.pop() {
            let mut found = None;
            crate::ast::visit_expression_while(root, &mut |expr| {
                if found.is_some() {
                    return false;
                }
                match expr {
                    Expression::Conditional(c) => {
                        if let Some(value) = self.eval_const_invariant_value(&c.condition) {
                            pending.push(if value.is_truthy() {
                                &c.then_expr
                            } else {
                                &c.else_expr
                            });
                        }
                        pending.push(&c.condition);
                        false
                    }
                    Expression::Binary(b)
                        if matches!(b.op, BinaryOp::And | BinaryOp::Or)
                            && self.logical_pass(expr, LogicalPass::Lower)
                                != LogicalPass::Preserve =>
                    {
                        if self
                            .eval_const_invariant_value(&b.left)
                            .is_some_and(|v| v.is_truthy() == (b.op == BinaryOp::And))
                        {
                            pending.push(&b.right);
                        }
                        pending.push(&b.left);
                        false
                    }
                    _ => {
                        found = self.integer_default_fault(expr);
                        found.is_none()
                    }
                }
            });
            if found.is_some() {
                return found;
            }
        }
        None
    }

    fn integer_default_fault(&self, expression: &Expression) -> Option<(Span, String)> {
        if let Expression::Binary(binary) = expression
            && matches!(binary.op, BinaryOp::Div | BinaryOp::Mod)
            && matches!(
                self.eval_const_invariant_value(&binary.right),
                Some(ConstantValue::Integer(0))
            )
            && matches!(self.infer_type(&binary.left), Ok(ValueType::Integer))
        {
            return Some((
                binary.span,
                "divides an integer by zero, which has no value".into(),
            ));
        } else if let Expression::SystemFunction(function) = expression
            && matches!(function.name.as_str(), "$rtoi" | "$itor")
            && let [operand] = function.args.as_slice()
            && let Some(value) = self.eval_const_invariant_value(operand)
            && (function.name == "$rtoi" || matches!(value, ConstantValue::Real(_)))
        {
            let numeric = value.as_f64();
            let converted = if function.name == "$rtoi" {
                numeric.trunc()
            } else {
                numeric
            };
            if let Err(error) = real_to_integer(converted) {
                return Some((
                    function.span,
                    format!("calls {} outside its integer range: {error}", function.name),
                ));
            }
        }
        None
    }

    /// The real value an explicitly `integer` parameter's closed default
    /// converts from, when that default is real-typed.
    ///
    /// The typed constant evaluator returns the default already assigned at
    /// 32 bits. That is the value an integral default (`8'd255+8'd1`) has, but
    /// a real default converts by rounding, and one that rounds outside the
    /// signed 32-bit range is refused like the runtime `real_to_integer`
    /// conversion refuses it, never wrapped into a different integer.
    fn real_operand_of_integer_default(
        &self,
        parameter: &ParameterDecl,
        expression: &Expression,
    ) -> Option<f64> {
        if parameter.param_type != ParamType::Integer
            || !matches!(self.infer_type(expression), Ok(ValueType::Real))
        {
            return None;
        }
        let folded = self.fold_real_parameter_operands(parameter, expression);
        let normalized = self
            .normalize_integer_expression(folded.as_ref().unwrap_or(expression))
            .ok()?;
        self.eval_const_value(&normalized)
            .map(ConstantValue::as_f64)
    }

    /// Parameter/default coercion does not perform executable lowering, but
    /// still must retain arithmetic types in every nested scalar expression.
    fn normalize_integer_expression(&self, expr: &Expression) -> CompileResult<Expression> {
        self.normalize_integer_expression_in(expr, false)
    }

    /// [`Self::normalize_integer_expression`], where `constant` says `expr`
    /// is a declaration's constant expression that analog code computes: its
    /// constant system functions become what [`Self::analog_conversion`] and
    /// [`Self::analog_math_call`] make of them.
    fn normalize_integer_expression_in(
        &self,
        expr: &Expression,
        constant: bool,
    ) -> CompileResult<Expression> {
        if let Expression::ArrayLiteral(array) = expr {
            let mut array = array.clone();
            for element in &mut array.elements {
                if let ArrayLiteralElement::Value(value) = element {
                    *value = self.normalize_integer_expression_in(value, constant)?;
                }
            }
            return Ok(Expression::ArrayLiteral(array));
        }
        // A standalone select only needs its operands normalized. The
        // enclosing operator, if any, infers their common type and width.
        // Repeating both walks for every nested arm is quadratic.
        if let Expression::Conditional(c) = expr {
            return c.try_map(|operand| self.normalize_integer_expression_in(operand, constant));
        }
        let normalize = |_: &mut (), expression: &Expression| {
            if let Expression::SystemFunction(function) = expression
                && let Some(resolved) = self.lower_module_query_function(function)?
            {
                return Ok((resolved, ValueType::Real));
            }
            if matches!(expression, Expression::Conditional(_)) {
                let expression = self.normalize_integer_expression_in(expression, constant)?;
                let value_type = self.infer_type(&expression)?;
                return Ok((expression, value_type));
            }
            let mut expression = expression.clone();
            let mut replacement = None;
            match &mut expression {
                Expression::Call(c) => {
                    self.validate_round_call(c)?;
                    self.validate_null_arguments(c)?;
                    for arg in &mut c.args {
                        // A permitted omission carries no scalar value to
                        // coerce. Preserve it for the owning operator.
                        if !matches!(arg, Expression::NullArgument(_)) {
                            *arg = self.normalize_integer_expression_in(arg, constant)?;
                        }
                    }
                }
                Expression::SystemFunction(c) => {
                    for arg in &mut c.args {
                        *arg = self.normalize_integer_expression_in(arg, constant)?;
                    }
                    replacement = self.analog_conversion(&c.name, &c.args, c.span)?;
                    if replacement.is_none() && constant {
                        replacement = Self::analog_math_call(c);
                    }
                }
                Expression::ArrayAccess(a) => {
                    for child in a.children_mut() {
                        *child = self.normalize_integer_expression_in(child, constant)?;
                    }
                }
                Expression::Digital(digital) => {
                    if let Some(equivalent) = self.analog_integer_operator(digital)? {
                        replacement =
                            Some(self.normalize_integer_expression_in(&equivalent, constant)?);
                    }
                }
                _ => {}
            }
            let expression = replacement.unwrap_or(expression);
            let value_type = self.infer_type(&expression)?;
            Ok((expression, value_type))
        };
        if !matches!(expr, Expression::Unary(_) | Expression::Binary(_)) {
            return normalize(&mut (), expr).map(|(value, _)| value);
        }
        // Parameter programs use the same conditional control flow as live
        // expressions. Keep both arms for type checking and dependency
        // analysis, including an operand skipped by a literal condition.
        resolve_integer_operator_tree(
            expr,
            false,
            (),
            |_| self.logical_pass(expr, LogicalPass::Materialize),
            normalize,
        )
    }

    /// Resolve declaration-owned queries before flattening and before any
    /// function call in an unused fallback can acquire executable side effects.
    fn lower_module_query_function(
        &self,
        function: &SystemFunction,
    ) -> CompileResult<Option<Expression>> {
        let invalid = |detail: String| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(detail),
                function.span,
            ))
        };
        let real = |value| {
            Expression::Number(NumberLit {
                value,
                raw: format!("{value:e}").into(),
                span: function.span,
            })
        };
        if function.name.eq_ignore_ascii_case("$param_given")
            || function.name.eq_ignore_ascii_case("param_given")
        {
            let [Expression::Identifier(identifier)] = function.args.as_slice() else {
                return Err(invalid(
                    "$param_given takes one argument, the name of a parameter of \
                                    this module"
                        .into(),
                ));
            };
            let Some(canonical) = self
                .external_parameter_names
                .get(&identifier.name.to_ascii_lowercase())
            else {
                return Err(invalid(format!(
                    "$param_given names '{}', which is not a parameter of this module",
                    identifier.name
                )));
            };
            if let Some(given) = self.exact_parameter_constants.is_given(canonical) {
                return Ok(Some(real(if given { 1.0 } else { 0.0 })));
            }
            // Keep this as a name query. A same-spelled local variable is not
            // an operand, and both executable backends receive the same key.
            return Ok(Some(Expression::SystemFunction(SystemFunction {
                name: "$param_given".into(),
                args: vec![Expression::Identifier(Identifier {
                    name: canonical.clone(),
                    span: identifier.span,
                })],
                span: function.span,
            })));
        }
        if function.name.eq_ignore_ascii_case("$realtime") {
            if !function.args.is_empty() {
                return Err(invalid("$realtime takes no arguments".into()));
            }
            let unit = self
                .current_time_scale
                .unit_seconds()
                .map_err(|detail| invalid(detail.into()))?;
            return Ok(Some(Expression::Binary(BinaryExpr {
                op: BinaryOp::Div,
                left: Box::new(Expression::SystemFunction(SystemFunction {
                    name: "$abstime".into(),
                    args: Vec::new(),
                    span: function.span,
                })),
                right: Box::new(real(unit)),
                span: function.span,
            })));
        }
        // The hierarchical system parameters of an instance's placement (LRM
        // 2.4 section 6.3.6). A deck places no instance, so each reads the
        // default the standard gives it.
        let placement = match function.name.to_ascii_lowercase().as_str() {
            "$xposition" | "$yposition" | "$angle" => Some(0.0),
            "$hflip" | "$vflip" => Some(1.0),
            _ => None,
        };
        if let Some(value) = placement {
            if !function.args.is_empty() {
                return Err(invalid(format!("{} takes no arguments.", function.name)));
            }
            return Ok(Some(real(value)));
        }
        if function.name.eq_ignore_ascii_case("$simparam$str") {
            // Module names closed before analysis. The instance query is
            // handled where a string operand is expected.
            let [Expression::StringLit(query)] = function.args.as_slice() else {
                return Err(invalid(
                    "$simparam$str takes one argument, the name to look up as a string literal, \
                     such as $simparam$str(\"module\")"
                        .into(),
                ));
            };
            let reason = match query.value.as_str() {
                "module" => "its value is the module's name, which only a string comparison \
                             or a string parameter can read"
                    .to_string(),
                "instance" => "the instance name requires a string operand".to_string(),
                "path" => "the call-site path includes lexical scopes beyond the instance name"
                    .to_string(),
                "cwd" => "a compiled model is shared across runs and working directories, so \
                          it cannot hold one"
                    .to_string(),
                "analysis_name" | "analysis_type" => "the model reads the analysis through the \
                                                      analysis() queries, such as \
                                                      analysis(\"tran\")"
                    .to_string(),
                _ => "supported names are \"module\" and \"instance\"".to_string(),
            };
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "$simparam$str(\"{}\") cannot be answered: {reason}",
                    query.value
                )),
                function.span,
            )));
        }
        if !function.name.eq_ignore_ascii_case("$simparam") {
            return Ok(None);
        }
        let Some(Expression::StringLit(name)) = function.args.first() else {
            return Ok(None);
        };
        let Some(value) = self
            .current_time_scale
            .parameter_value(&name.value)
            .map_err(|detail| invalid(detail.into()))?
        else {
            return Ok(None);
        };
        if !(1..=2).contains(&function.args.len()) {
            return Err(invalid(
                "$simparam takes the name to look up, as a string, and at most one number to use \
                 when the name has no value"
                    .into(),
            ));
        }
        if let Some(fallback) = function.args.get(1) {
            // Retain static name/type checks, but do not execute a fallback for
            // a module declaration that is always available.
            self.validate_discarded_query_names(fallback)?;
            let fallback = self.normalize_integer_expression(fallback)?;
            if self.infer_type(&fallback)? == ValueType::String {
                return Err(invalid(
                    "The second argument of $simparam, the value used when the \
                                    name has no value, must be a number"
                        .into(),
                ));
            }
        }
        Ok(Some(real(value)))
    }

    fn validate_discarded_query_names(&self, expression: &Expression) -> CompileResult<()> {
        let mut result = Ok(());
        flow_probes::visit_expression(expression, &mut |expression| {
            if result.is_err() {
                return;
            }
            let name = match expression {
                Expression::Identifier(identifier) => Some(&identifier.name),
                Expression::ArrayAccess(access) => Some(&access.array),
                _ => None,
            };
            if let Some(name) = name
                && name != "inf"
                && self.symbols.lookup(name).is_none()
                && self.lookup_substitution(name).is_none()
                && self.array_element_owner(name).is_none()
            {
                result = Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UndeclaredSymbol { name: name.clone() },
                    expression.span(),
                )));
            }
            if let Expression::Call(call) = expression {
                result = self.validate_builtin_call_arity(call);
                if let Some(function) = self.user_function_for_call(call)
                    && call.args.len() != function.params.len()
                {
                    result = Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::ArgumentCountMismatch {
                            name: call.name.to_string(),
                            expected: function.params.len().to_string(),
                            got: call.args.len(),
                        },
                        call.span,
                    )));
                }
            }
        });
        result
    }

    /// Lower a right-nested `?:` chain arm by arm, in a loop.
    ///
    /// Each branch below a condition that varies during simulation lowers
    /// inside one more dynamic guard, as a nested conditional would: arm `k`'s
    /// condition inside the guards of arms `0..k`, its then-branch and every
    /// arm after it inside its own as well. A failed condition stops the
    /// chain; the error reported is the first in source order among the
    /// then-branches before it and that condition.
    fn lower_conditional_chain(&mut self, c: &ConditionalExpr) -> CompileResult<Expression> {
        let (arms, tail) = c.chain();
        let mut lowered = Vec::with_capacity(arms.len());
        let mut guards = 0;
        let mut stopped = None;
        for arm in &arms {
            let condition = match self.lower_expression(&arm.condition) {
                Ok(condition) => condition,
                Err(error) => {
                    stopped = Some(error);
                    break;
                }
            };
            if !self.expression_is_simulation_invariant(&condition) {
                self.dynamic_analog_operator_guard_depth += 1;
                guards += 1;
            }
            let then_result = self.lower_expression(&arm.then_expr);
            lowered.push((condition, then_result, arm.span));
        }
        let tail = match stopped {
            Some(error) => Err(error),
            None => self.lower_expression(tail),
        };
        self.dynamic_analog_operator_guard_depth -= guards;
        let mut arms = Vec::with_capacity(lowered.len());
        for (condition, then_result, span) in lowered {
            arms.push((condition, then_result?, span));
        }
        Ok(ConditionalExpr::from_arms(arms.into_iter(), tail?))
    }

    fn validate_round_call(&self, call: &CallExpr) -> CompileResult<()> {
        if call.name == "round"
            && self.user_function_for_call(call).is_none()
            && !self.digital_function_names.contains(&call.name)
        {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature("round() is not an analog built-in. Assign to an integer for nearest rounding (half away from zero), or use $rtoi() for truncation toward zero".into()),
                call.span,
            )));
        }
        Ok(())
    }

    /// Exact unsigned integer comparisons. A balanced search takes at most
    /// five comparisons for a nonnegative signed-32 value and avoids a log
    /// rounding onto an adjacent power of two.
    fn clog2_search(operand: &Expression, low: u32, high: u32, span: Span) -> Expression {
        if low == high {
            return exact_integer_expression(i64::from(low), span);
        }
        let bit = low + (high - low) / 2;
        let condition = Self::binary_expr(
            BinaryOp::Gt,
            operand.clone(),
            exact_integer_expression(1_i64 << bit, span),
        );
        ConditionalExpr::from_arms(
            std::iter::once((
                condition,
                Self::clog2_search(operand, bit + 1, high, span),
                span,
            )),
            Self::clog2_search(operand, low, bit, span),
        )
    }

    /// Constant and executable calls share the analog scalar operators. The
    /// integer lane checks range and finiteness and has zero tangent. Only
    /// $rtoi truncates before the ordinary integer conversion.
    fn analog_conversion(
        &self,
        name: &str,
        args: &[Expression],
        span: Span,
    ) -> CompileResult<Option<Expression>> {
        if !matches!(name, "$rtoi" | "$itor" | "$clog2") {
            return Ok(None);
        }
        let invalid = |detail: &str| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!("{name} {detail}")),
                span,
            ))
        };
        let [operand] = args else {
            return Err(invalid("takes exactly one argument"));
        };
        let unary = |op, value| {
            Expression::Unary(UnaryExpr {
                op,
                operand: Box::new(value),
                span,
            })
        };
        let integer = |n| exact_integer_expression(n, span);
        if name == "$clog2" {
            if let Expression::Digital(DigitalExpr::FourState(literal)) = operand {
                use crate::canonical_ir::digital_value::{FourStateValue, clog2};
                return clog2(&FourStateValue::from_literal(&literal.value))
                    .to_u64()
                    .map(|n| Some(integer(n as i64)))
                    .ok_or_else(|| invalid("of a value with unknown bits has no analog value"));
            }
            if !matches!(
                self.infer_type(operand)?,
                ValueType::Integer | ValueType::Boolean
            ) {
                return Err(invalid("takes one integral argument"));
            }
            if let Expression::Number(number) = operand
                && let Some(value) = Self::integer_literal_value(number)
            {
                let width = explicit_integer_shape(operand).map_or(32, |(width, _)| width);
                if !(1..=64).contains(&width) {
                    return Err(invalid(
                        "requires an exactly representable integral literal or a packed digital signal",
                    ));
                }
                let unsigned = value as u64 & (u64::MAX >> (64 - width));
                return Ok(Some(integer(i64::from(
                    64 - unsigned.saturating_sub(1).leading_zeros(),
                ))));
            }
            let negative = Self::binary_expr(BinaryOp::Lt, operand.clone(), integer(0));
            let minimum =
                Self::binary_expr(BinaryOp::Lt, operand.clone(), integer(-i64::from(i32::MAX)));
            // Read negative integers as unsigned. Only -2**31 is a power of two.
            return Ok(Some(ConditionalExpr::from_arms(
                [(minimum, integer(31), span), (negative, integer(32), span)].into_iter(),
                Self::clog2_search(operand, 0, 31, span),
            )));
        }
        let kind = self.infer_type(operand)?;
        if !matches!(
            kind,
            ValueType::Integer | ValueType::Real | ValueType::NatureAccess | ValueType::Boolean
        ) {
            return Err(invalid("takes one numeric argument"));
        }
        if name == "$itor" {
            let value = if matches!(kind, ValueType::Real | ValueType::NatureAccess) {
                unary(UnaryOp::ToInteger, operand.clone())
            } else {
                operand.clone()
            };
            return Ok(Some(unary(UnaryOp::ToReal, value)));
        }
        let truncate = |function: &str| {
            Expression::Call(CallExpr {
                resolved_builtin: true,
                name: function.into(),
                args: vec![operand.clone()],
                span,
            })
        };
        let condition = Self::binary_expr(BinaryOp::Lt, operand.clone(), integer(0));
        let value = ConditionalExpr::from_arms(
            std::iter::once((condition, truncate("ceil"), span)),
            truncate("floor"),
        );
        Ok(Some(unary(UnaryOp::ToInteger, value)))
    }

    /// Fold a closed call before analog literal conversion. This keeps every
    /// input bit even for sized values that cannot be represented by f64.
    fn constant_clog2(&self, expression: &Expression) -> Option<Expression> {
        if !self.parameter_operand_is_closed(expression) {
            return None;
        }
        let crate::numeric_literal::NumericLiteralValue::Integer(value) =
            crate::canonical_ir::digital_lower::elaboration_constant(
                expression,
                self.exact_parameter_constants.source(),
                self.current_time_scale,
            )?
        else {
            return None;
        };
        Some(exact_integer_expression(value, expression.span()))
    }

    /// A math function of IEEE 1364-2005 section 17.11.2 (LRM 2.4 table 9-11
    /// admits each in analog code), as the analog math function of the same
    /// meaning.
    fn analog_math_name(function: &SystemFunction) -> Option<&str> {
        Some(match function.name.as_str() {
            "$log10" => "log10",
            name @ ("$ln" | "$exp" | "$sqrt" | "$pow" | "$floor" | "$ceil" | "$sin" | "$cos"
            | "$tan" | "$asin" | "$acos" | "$atan" | "$atan2" | "$hypot" | "$sinh"
            | "$cosh" | "$tanh" | "$asinh" | "$acosh" | "$atanh" | "$expm1" | "$ln1p") => {
                &name[1..]
            }
            _ => return None,
        })
    }

    fn analog_math_call(function: &SystemFunction) -> Option<Expression> {
        let name = Self::analog_math_name(function)?;
        Some(Expression::Call(CallExpr {
            resolved_builtin: true,
            name: name.into(),
            args: function.args.clone(),
            span: function.span,
        }))
    }

    fn lower_non_operator_expression(&mut self, expr: &Expression) -> CompileResult<Expression> {
        let mut lowered = self.lower_non_operator_node(expr)?;
        self.read_settled_discrete_values(&mut lowered)?;
        Ok(lowered)
    }

    fn lower_non_operator_node(&mut self, expr: &Expression) -> CompileResult<Expression> {
        if let Expression::ArrayAccess(access) = expr {
            self.check_function_scope(&access.array, access.span)?;
            if !access.normalized
                && self
                    .arrays
                    .get(&self.resolve_substituted_name(&access.array))
                    .is_some_and(|array| !array.dimensions.is_empty())
            {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "Array '{}' must be indexed in every unpacked dimension here.",
                        access.array
                    )),
                    access.span,
                )));
            }
        }
        Ok(match expr {
            Expression::Digital(DigitalExpr::PartSelect(select)) => self.lower_packed_analog_read(
                &select.name,
                None,
                &PackedSelect::Part {
                    msb: select.msb.clone(),
                    lsb: select.lsb.clone(),
                },
                select.span,
            )?,
            Expression::Digital(DigitalExpr::ArraySelect(select)) => {
                self.check_function_scope(&select.name, select.span)?;
                if let Some(value) = self.lower_shaped_array_read(select)? {
                    value
                } else {
                    self.lower_packed_analog_read(
                        &select.name,
                        Some(&select.index),
                        &select.select,
                        select.span,
                    )?
                }
            }
            // Section 7.3.2's comparison of four-state bits.
            Expression::Digital(DigitalExpr::CaseEquality(equality)) => {
                self.lower_analog_case_equality(equality)?
            }
            Expression::Digital(digital) => {
                if let Some(equivalent) = self.analog_integer_operator(digital)? {
                    return self.lower_expression(&equivalent);
                }
                // Other discrete syntax still requires its own
                // continuous-domain contract.
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "{} has no value in the continuous (analog) domain on this backend; \
                         it is supported in discrete expressions, including variable initializers",
                        digital.described()
                    )),
                    digital.span(),
                )));
            }
            Expression::Identifier(id) => {
                self.check_function_scope(&id.name, id.span)?;
                if self
                    .symbols
                    .lookup(&id.name)
                    .is_some_and(|symbol| symbol.kind == SymbolKind::LoopVar)
                    && self.lookup_substitution(&id.name).is_none()
                {
                    return Err(node_vectors::error(
                        format!(
                            "Genvar '{}' is used outside the analog for loop that sets it; \
                                 use it only inside that loop",
                            id.name
                        ),
                        id.span,
                    ));
                }
                if self.parameter_arrays.contains(&id.name) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Parameter array '{}' cannot be used as a single value; index one \
                             element.",
                            id.name
                        )),
                        id.span,
                    )));
                }
                if !self.name_argument
                    && let Some(read) = self.signal_read_as_value(&id.name)
                {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidExpression(read),
                        id.span,
                    )));
                }
                if self.is_function_array(&id.name) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Array '{}' cannot be used as a single value; index one element.",
                            id.name
                        )),
                        id.span,
                    )));
                }
                if !self.identifier_resolves(&id.name) {
                    // Recorded rather than returned: analysis continues, so
                    // every undeclared name in the module is reported at once.
                    self.record_unresolved_name(
                        SemanticErrorKind::UndeclaredSymbol {
                            name: id.name.clone(),
                        },
                        id.span,
                    );
                }
                let resolved = match self.lookup_substitution(&id.name) {
                    Some(subst) => subst,
                    None => expr.clone(),
                };
                self.checked_discrete_read(resolved)
            }
            Expression::Number(_) | Expression::StringLit(_) | Expression::NullArgument(_) => {
                expr.clone()
            }
            Expression::BranchAccess(access) => {
                let access = self.resolve_vector_access(access)?;
                let kind = self.resolve_branch_access_kind(&access, access.span())?;
                Expression::BranchAccess(access.with_kind(kind))
            }
            Expression::Binary(_) | Expression::Unary(_) => {
                unreachable!("operator expressions use the iterative lowering path")
            }
            Expression::Conditional(c) => self.lower_conditional_chain(c)?,
            Expression::SystemFunction(f) => {
                if node_aliases::is_alias_call(&f.name) {
                    return self.lower_node_alias_call(f);
                }
                if let Some(resolved) = self.lower_module_query_function(f)? {
                    return Ok(resolved);
                }
                if f.name == "$clog2" && f.args.len() == 1 {
                    if let Some(value) = self.constant_clog2(expr) {
                        return Ok(value);
                    }
                    if let Expression::Identifier(id) = &f.args[0]
                        && self.substitution(&id.name).is_none()
                        && let Some(value) = self.packed_clog2(&id.name, f.span)?
                    {
                        return Ok(value);
                    }
                }
                if f.name == NATURE_ATTRIBUTE_REFERENCE {
                    return self.nature_attribute_value(f);
                }
                if f.name == STRING_METHOD {
                    return match f.args.get(1) {
                        Some(Expression::StringLit(method)) if method.value == "len" => {
                            self.string_length(f)
                        }
                        _ => Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidExpression(
                                "`substr` gives a string, which can be compared with `==` or \
                                 `!=`, assigned to a string variable, or printed with %s, but \
                                 not used as a number."
                                    .into(),
                            ),
                            f.span,
                        ))),
                    };
                }
                self.validate_limit_call(f)?;
                if let Some(limit) = self.lower_custom_limit_call(f)? {
                    return Ok(limit);
                }
                if let Some(call) = Self::analog_math_call(f) {
                    return self.lower_expression(&call);
                }
                let args = f
                    .args
                    .iter()
                    .enumerate()
                    .map(|(index, a)| {
                        if index == 0
                            && matches!(f.name.as_str(), "$noise_table" | "$noise_table_log")
                        {
                            return self.lower_noise_vector(a, f.span, f.name.ends_with("_log"));
                        }
                        if index > 0 && f.name == "$table_model" {
                            if let Expression::Identifier(id) = a
                                && self.lookup_substitution(&id.name).is_none()
                                && let Some(value) = self.string_parameter_values.get(&id.name) {
                                return Ok(Expression::StringLit(StringLit { value:value.clone(),span:a.span() }));
                            }
                            if matches!(a, Expression::ArrayLiteral(_))
                                || matches!(a, Expression::Identifier(id) if self.parameter_arrays.contains(&id.name)) {
                                let mut data=a.clone();
                                self.freeze_parameter_vector(&mut data, "$table_model", max_array_elements())?;
                                return self.lower_expression(&data);
                            }
                        }
                        let named = matches!(a, Expression::Identifier(_));
                        let outer = std::mem::replace(&mut self.name_argument, named);
                        let lowered = self.lower_expression(a);
                        self.name_argument = outer;
                        lowered
                    })
                    .collect::<CompileResult<Vec<_>>>()?;
                if f.name == "$itor"
                    && let [Expression::Identifier(id)] = f.args.as_slice()
                    && self.substitution(&id.name).is_none()
                    && let Some(value) = self.packed_itor(&id.name, &args[0], f.span)
                {
                    return Ok(value);
                }
                if let Some(value) = self.analog_conversion(&f.name, &args, f.span)? {
                    return Ok(value);
                }
                if let Some(noise) = self.lower_noise_process_call(&f.name, &args, f.span)? {
                    Expression::NoiseSource(noise)
                } else {
                    if f.name.starts_with('$')
                        && !crate::expr_converter::LOWERED_SYSTEM_FUNCTION_NAMES
                            .contains(&f.name.as_str())
                        && !system_calls::is_internal_system_name(&f.name)
                    {
                        self.record_unresolved_name(
                            Self::system_name_error_kind(&f.name, "function"),
                            f.span,
                        );
                    }
                    Expression::SystemFunction(SystemFunction {
                        name: f.name.clone(),
                        args,
                        span: f.span,
                    })
                }
            }
            Expression::Call(call) => {
                if self.module_language == SourceLanguage::SystemVerilog
                    && !self.digital_function_names.contains(&call.name)
                    && crate::canonical_ir::digital_value::DigitalMathFunction::from_ams_name(
                        &call.name,
                    )
                    .is_some()
                {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnknownFunction(call.name.to_string()),
                        call.span,
                    )));
                }
                self.validate_round_call(call)?;
                // An event control reaches here only through its arguments:
                // its own call is built from the event expression after them.
                if matches!(call.name.as_str(), "cross" | "above" | "timer")
                    && self.user_function_for_call(call).is_none()
                    && !self.digital_function_names.contains(&call.name)
                {
                    return Err(analog_event_function_as_value(call));
                }
                self.validate_builtin_call_arity(call)?;
                self.validate_null_arguments(call)?;
                if let Some(stripped) = self.strip_integral_operator_options(call)? {
                    return self.lower_expression(&stripped);
                }
                self.validate_filter_vector_operands(call)?;
                if call.name.eq_ignore_ascii_case("absdelay")
                    && let Some(max_delay) = call.args.get(2)
                    && !self.expression_is_simulation_invariant(max_delay)
                {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidAnalogOperator(
                            "absdelay maxdelay must be constant for the duration of an analysis"
                                .into(),
                        ),
                        max_delay.span(),
                    )));
                }
                let mut call = self.materialize_filter_call_replication(call)?;
                if call.name.eq_ignore_ascii_case("transition")
                    && let Some(argument) = call.args.get_mut(4)
                {
                    let Some(value) = self
                        .freeze_parameter_only_value(argument, ValueType::Real)
                        .filter(|value| *value >= 0.0)
                    else {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidAnalogOperator(
                                "transition time_tol must be a finite nonnegative constant in seconds".into(),
                            ),
                            argument.span(),
                        )));
                    };
                    *argument = Self::number_expr(value, argument.span());
                }
                let call = self.freeze_laplace_coefficients(call)?;
                if is_zi_operator_name(&call.name) {
                    self.validate_zi_operand_budget(&call)?;
                    self.validate_zi_definition_purity(&call)?;
                }

                if let Some(operator) = stateful_analog_operator_call_name(&call.name) {
                    self.validate_stateful_analog_operator_placement(operator, call.span)?;
                }

                // All nature access functions share physical lane resolution.
                if let Some(access) = self.physical_access_call(&call) {
                    let access = self.resolve_vector_access(&access)?;
                    let kind = self.resolve_branch_access_kind(&access, call.span)?;
                    return Ok(Expression::BranchAccess(access.with_kind(kind)));
                }

                if let Some(func) = self.user_function_for_call(&call) {
                    if self.function_needs_materialization(func) {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidAnalogOperator(format!(
                                "analog function '{}': output/inout calls must be lowered at a statement boundary",
                                call.name
                            )),
                            call.span,
                        )));
                    }
                    self.inline_function(&call.name, &call.args, call.span)?
                } else {
                    if call.name == "absdelta" && !self.digital_function_names.contains(&call.name)
                    {
                        return Err(absdelta_outside_digital_event(call.span, false));
                    }
                    if call.name == "ac_stim" && !self.digital_function_names.contains(&call.name) {
                        return self.lower_ac_stimulus(&call);
                    }
                    if !crate::expr_converter::LOWERED_CALL_NAMES.contains(&call.name.as_str())
                        && !self.digital_function_names.contains(&call.name)
                    {
                        self.record_unresolved_name(
                            SemanticErrorKind::UnknownFunction(call.name.to_string()),
                            call.span,
                        );
                    }
                    // A digital constant function folds here when its
                    // arguments are fixed; otherwise the digital elaboration
                    // says why it cannot.
                    if self.lowering_declaration_constant
                        && self.digital_function_names.contains(&call.name)
                        && let Some(folded) = self.digital_constant_call(&call)
                    {
                        return Ok(folded);
                    }
                    let mut args = call
                        .args
                        .iter()
                        .enumerate()
                        .map(|(index, a)| {
                            if index == 0
                                && matches!(call.name.as_str(), "noise_table" | "noise_table_log")
                            {
                                self.lower_noise_vector(a, call.span, call.name.ends_with("_log"))
                            } else {
                                self.lower_expression(a)
                            }
                        })
                        .collect::<CompileResult<Vec<_>>>()?;
                    // ddx needs an independent direction. Match named branch
                    // validation after resolving vector lanes, but do not
                    // reject a plain V(p,p) read or externally shorted ports.
                    if call.name == "ddx"
                        && let Some(Expression::BranchAccess(BranchAccess::Nodes {
                            pos,
                            neg,
                            span,
                            ..
                        })) = args.get(1)
                    {
                        self.validate_distinct_branch_nodes(
                            pos,
                            neg.as_deref().unwrap_or(""),
                            *span,
                        )?;
                    }
                    if call.name.eq_ignore_ascii_case("transition") {
                        self.materialize_transition_defaults(&call.name, &mut args, call.span)?;
                    }
                    if self.limexp == crate::LimexpMode::Strict && call.name == "limexp" {
                        self.validate_stateful_analog_operator_placement("limexp", call.span)?;
                        let input = args.pop().expect("validated unary limexp");
                        return Ok(builtin_limiters::Body { span: call.span }.limexp(input));
                    }
                    // Materialize the declaration-order-scoped default now.
                    // Hierarchy flattening may later combine modules authored
                    // under different directives into one analyzed module.
                    if is_zi_operator_name(&call.name) && args.len() == 4 {
                        args.push(Self::number_expr(
                            self.current_default_transition,
                            call.span,
                        ));
                    }
                    if let Some(noise) =
                        self.lower_noise_process_call(&call.name, &args, call.span)?
                    {
                        Expression::NoiseSource(noise)
                    } else {
                        Expression::Call(CallExpr {
                            resolved_builtin: call.resolved_builtin,
                            name: call.name.clone(),
                            args,
                            span: call.span,
                        })
                    }
                }
            }
            Expression::ArrayAccess(a) => {
                if let Some(packed) = &a.packed {
                    return Ok(Expression::ArrayAccess(ArrayAccessExpr {
                        normalized: a.normalized,
                        packed: Some(PackedArrayIndex {
                            bit: Box::new(self.lower_expression(&packed.bit)?),
                            layout: packed.layout,
                        }),
                        array: a.array.clone(),
                        discrete_validity: a.discrete_validity.clone(),
                        index: Box::new(self.lower_expression(&a.index)?),
                        span: a.span,
                    }));
                }
                if self.is_symbolic_array(&a.array) {
                    return self.lower_symbolic_array_read(&a.array, &[&a.index], a.span);
                }
                if self
                    .discrete_projection
                    .is_scalar(&self.resolve_substituted_name(&a.array))
                {
                    return self.lower_packed_analog_read(
                        &a.array,
                        None,
                        &PackedSelect::Bit(a.index.clone()),
                        a.span,
                    );
                }
                let index = self.lower_expression(&a.index)?;
                let array_name = self.resolve_substituted_name(&a.array);
                let Some(layout) = self.arrays.get(&array_name).cloned() else {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "'{}' is indexed, but it is not an array; declare it as an array or \
                             drop the index.",
                            a.array
                        )),
                        a.span,
                    )));
                };
                // Indexes that fold to instance-invariant constants (literals,
                // unrolled loop variables) resolve straight to the element
                // variable; everything else stays a runtime indexed access
                if let Some(k) = self.constant_array_index(&index, &array_name)? {
                    self.check_array_bounds(&a.array, &layout, k, a.span)?;
                    self.checked_discrete_read(Expression::Identifier(Identifier {
                        name: Self::array_element_name(
                            &self.array_storage_name(&array_name),
                            &layout,
                            k,
                        ),
                        span: a.span,
                    }))
                } else {
                    self.checked_discrete_read(Expression::ArrayAccess(ArrayAccessExpr {
                        normalized: a.normalized,
                        packed: None,
                        discrete_validity: None,
                        array: self.array_storage_name(&array_name),
                        index: Box::new(index),
                        span: a.span,
                    }))
                }
            }
            Expression::ArrayLiteral(a) => {
                if let Some(replication) = a.first_replication() {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(
                            "A replication cannot stand in an analog expression; write the \
                             elements out."
                                .into(),
                        ),
                        replication.span,
                    )));
                }
                let elements = a
                    .elements
                    .iter()
                    .map(|element| {
                        let ArrayLiteralElement::Value(expression) = element else {
                            unreachable!("replication was rejected before expression lowering");
                        };
                        self.lower_expression(expression)
                            .map(ArrayLiteralElement::Value)
                    })
                    .collect::<CompileResult<Vec<_>>>()?;
                Expression::ArrayLiteral(ArrayLiteralExpr {
                    elements,
                    keys: a.keys.clone(),
                    assignment_pattern: a.assignment_pattern,
                    span: a.span,
                })
            }
            Expression::AnalogOperator(_) => expr.clone(),
            Expression::NoiseSource(noise) => {
                Expression::NoiseSource(self.lower_typed_noise_source(noise)?)
            }
        })
    }

    fn allocate_noise_process_id(&mut self, span: Span) -> CompileResult<u32> {
        if self.runtime_loop_depth != 0 {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(
                    "A noise source inside a loop whose count is known only during the run is not \
                     allowed; use a loop with a count fixed when the module compiles."
                        .into(),
                ),
                span,
            )));
        }
        let process_id = self.next_noise_process;
        self.next_noise_process = self.next_noise_process.checked_add(1).ok_or_else(|| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(
                    "The module has more than 4294967295 noise sources, which is more than RSpice \
                     can number."
                        .into(),
                ),
                span,
            ))
        })?;
        Ok(process_id)
    }

    fn lower_noise_vector(
        &mut self,
        operand: &Expression,
        span: Span,
        log: bool,
    ) -> CompileResult<Expression> {
        let filename = match operand {
            Expression::StringLit(literal) => Some(&literal.value),
            Expression::Identifier(id) if self.lookup_substitution(&id.name).is_none() => {
                self.string_parameter_values.get(&id.name)
            }
            _ => None,
        };
        if let Some(name) = filename {
            let points = self
                .noise_resources
                .as_ref()
                .and_then(|snapshot| snapshot.get(&span.start))
                .and_then(|files| files.get(name))
                .ok_or_else(|| {
                    format!("noise_table file '{name}' was not supplied by the source provider")
                })
                .and_then(|text| crate::noise_spectrum::read(name, text, log));
            let points = match points {
                Ok(points) => points,
                Err(message) => {
                    self.noise_file_error
                        .get_or_insert_with(|| Box::new((message, operand.span())));
                    return Ok(Expression::StringLit(StringLit {
                        value: name.clone(),
                        span: operand.span(),
                    }));
                }
            };
            let elements = points
                .into_iter()
                .flat_map(|(f, p)| [f, p])
                .map(|value| ArrayLiteralElement::Value(Self::number_expr(value, operand.span())))
                .collect();
            return Ok(Expression::ArrayLiteral(ArrayLiteralExpr {
                elements,
                keys: None,
                assignment_pattern: true,
                span: operand.span(),
            }));
        }
        let mut vector = operand.clone();
        self.freeze_parameter_vector(&mut vector, "noise_table", max_array_elements())?;
        self.lower_expression(&vector)
    }

    fn lower_noise_process_call(
        &mut self,
        name: &str,
        args: &[Expression],
        span: Span,
    ) -> CompileResult<Option<NoiseSource>> {
        let normalized = name.trim_start_matches('$').to_ascii_lowercase();
        let allowed = match normalized.as_str() {
            "white_noise" | "noise_table" | "noise_table_log" => 1..=2,
            "flicker_noise" => 2..=3,
            _ => return Ok(None),
        };
        if !allowed.contains(&args.len()) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "'{name}' requires {} to {} arguments, found {}",
                    allowed.start(),
                    allowed.end(),
                    args.len()
                )),
                span,
            )));
        }
        let process_id = match normalized.as_str() {
            "white_noise" | "flicker_noise" | "noise_table" | "noise_table_log" => {
                self.allocate_noise_process_id(span)?
            }
            _ => unreachable!("recognized above"),
        };
        let label_at = |index: usize| match args.get(index) {
            Some(Expression::StringLit(label)) => Some(label.value.clone()),
            _ => None,
        };
        let source = match normalized.as_str() {
            "white_noise" => NoiseSource::White {
                process_id: Some(process_id),
                power: Box::new(args[0].clone()),
                name: label_at(1),
                span,
            },
            "flicker_noise" => NoiseSource::Flicker {
                process_id: Some(process_id),
                power: Box::new(args[0].clone()),
                exponent: Box::new(args[1].clone()),
                name: label_at(2),
                span,
            },
            "noise_table" | "noise_table_log" => {
                let data = match &args[0] {
                    Expression::ArrayLiteral(array) => array
                        .elements
                        .iter()
                        .map(|element| match element {
                            ArrayLiteralElement::Value(value) => Ok(value.clone()),
                            ArrayLiteralElement::Replication(replication) => {
                                Err(CompileError::Semantic(SemanticError::new(
                                    SemanticErrorKind::UnsupportedFeature(
                                        "A replication cannot stand in a noise table; write each \
                                         frequency and power pair out."
                                            .into(),
                                    ),
                                    replication.span,
                                )))
                            }
                        })
                        .collect::<CompileResult<Vec<_>>>()?,
                    value => vec![value.clone()],
                };
                NoiseSource::Table {
                    process_id: Some(process_id),
                    data,
                    log_interp: normalized == "noise_table_log",
                    name: label_at(1),
                    span,
                }
            }
            _ => unreachable!("recognized above"),
        };
        Ok(Some(source))
    }

    fn lower_typed_noise_source(&mut self, source: &NoiseSource) -> CompileResult<NoiseSource> {
        let process_id = match source {
            NoiseSource::White { process_id, .. }
            | NoiseSource::Flicker { process_id, .. }
            | NoiseSource::Table { process_id, .. } => match process_id {
                Some(process_id) => *process_id,
                None => self.allocate_noise_process_id(source.span())?,
            },
        };
        Ok(match source {
            NoiseSource::White {
                power, name, span, ..
            } => NoiseSource::White {
                process_id: Some(process_id),
                power: Box::new(self.lower_expression(power)?),
                name: name.clone(),
                span: *span,
            },
            NoiseSource::Flicker {
                power,
                exponent,
                name,
                span,
                ..
            } => NoiseSource::Flicker {
                process_id: Some(process_id),
                power: Box::new(self.lower_expression(power)?),
                exponent: Box::new(self.lower_expression(exponent)?),
                name: name.clone(),
                span: *span,
            },
            NoiseSource::Table {
                data,
                log_interp,
                name,
                span,
                ..
            } => NoiseSource::Table {
                process_id: Some(process_id),
                data: data
                    .iter()
                    .map(|value| self.lower_expression(value))
                    .collect::<CompileResult<Vec<_>>>()?,
                log_interp: *log_interp,
                name: name.clone(),
                span: *span,
            },
        })
    }

    fn validate_stateful_analog_operator_placement(
        &self,
        operator: &str,
        span: Span,
    ) -> CompileResult<()> {
        let context = match (
            !self.inline_stack.is_empty(),
            self.dynamic_analog_operator_guard_depth != 0,
        ) {
            (false, false) => return Ok(()),
            (true, true) => "inside a user-defined analog function under runtime control flow",
            (true, false) => "inside a user-defined analog function",
            (false, true) => "under runtime control flow",
        };
        Err(CompileError::Semantic(stateful_placement_error(
            operator,
            context,
            self.varying_guard.unwrap_or(span),
        )))
    }

    fn validate_zi_definition_purity(&self, call: &CallExpr) -> CompileResult<()> {
        for (index, argument) in call.args.iter().enumerate() {
            if matches!(index, 1 | 2 | 3 | 5) {
                self.validate_zi_freeze_expression(argument, &call.name, index)?;
            }
        }
        Ok(())
    }

    fn validate_zi_operand_budget(&self, call: &CallExpr) -> CompileResult<()> {
        if !(4..=6).contains(&call.args.len()) {
            return Err(Self::argument_count_error(
                &call.name,
                4,
                6,
                call.args.len(),
                call.span,
            ));
        }
        let scalar_count = |expression: &Expression| match expression {
            Expression::NullArgument(_) => 0,
            Expression::ArrayLiteral(array) => array.elements.len(),
            Expression::Identifier(id) => self.arrays.get(&id.name).map_or(1, |array| array.len),
            _ => 1,
        };
        self.validate_zi_scalar_budget(
            &call.name,
            scalar_count(&call.args[1]),
            scalar_count(&call.args[2]),
            call.span,
        )
    }

    fn validate_zi_scalar_budget(
        &self,
        operator: &str,
        numerator: usize,
        denominator: usize,
        span: Span,
    ) -> CompileResult<()> {
        crate::zfilter::validate_zi_runtime_operand_budget(operator, numerator, denominator)
            .map(|_| ())
            .map_err(|error| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(error.to_string()),
                    span,
                ))
            })
    }

    fn validate_zi_freeze_expression(
        &self,
        expression: &Expression,
        operator: &str,
        argument_index: usize,
    ) -> CompileResult<()> {
        let reject = |detail: String, span: Span| {
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "{operator} constant argument {} must be side-effect-free and deterministic for analysis-start freezing: {detail}",
                    argument_index + 1
                )),
                span,
            )))
        };
        match expression {
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::NullArgument(_)
            | Expression::Identifier(_)
            | Expression::BranchAccess(_) => Ok(()),
            // The parser keeps a second subscript as a possible packed
            // selection until the array's unpacked rank is known.
            Expression::Digital(DigitalExpr::ArraySelect(read))
                if self.parameter_arrays.contains(&read.name)
                    && self.arrays.get(&read.name).is_some_and(|array| {
                        matches!(read.split(array.declared_dimensions.len()), Some((_, None)))
                    }) =>
            {
                read.children().into_iter().try_for_each(|index| {
                    self.validate_zi_freeze_expression(index, operator, argument_index)
                })
            }
            Expression::Digital(digital) => reject(
                format!("{} is not a continuous-domain value", digital.described()),
                digital.span(),
            ),
            Expression::Binary(binary) => {
                self.validate_zi_freeze_expression(&binary.left, operator, argument_index)?;
                self.validate_zi_freeze_expression(&binary.right, operator, argument_index)
            }
            Expression::Unary(unary) => {
                self.validate_zi_freeze_expression(&unary.operand, operator, argument_index)
            }
            Expression::Conditional(conditional) => {
                conditional.operands().try_for_each(|operand| {
                    self.validate_zi_freeze_expression(operand, operator, argument_index)
                })
            }
            Expression::ArrayAccess(access) => access.children().try_for_each(|child| {
                self.validate_zi_freeze_expression(child, operator, argument_index)
            }),
            Expression::ArrayLiteral(array) => {
                for element in &array.elements {
                    self.validate_zi_freeze_array_element(element, operator, argument_index)?;
                }
                Ok(())
            }
            Expression::SystemFunction(function) => {
                let normalized = function.name.to_ascii_lowercase();
                if normalized.contains("random")
                    || normalized.starts_with("$dist_")
                    || normalized.starts_with("$rdist_")
                    || normalized == "$limit"
                {
                    return reject(
                        format!(
                            "system function '{}' is stateful or nondeterministic",
                            function.name
                        ),
                        function.span,
                    );
                }
                for argument in &function.args {
                    self.validate_zi_freeze_expression(argument, operator, argument_index)?;
                }
                Ok(())
            }
            Expression::Call(nested) => {
                let normalized = nested.name.to_ascii_lowercase();
                if matches!(
                    normalized.as_str(),
                    "ddt"
                        | "idt"
                        | "idtmod"
                        | "transition"
                        | "slew"
                        | "absdelay"
                        | "cross"
                        | "last_crossing"
                        | "above"
                        | "timer"
                        | "laplace_zp"
                        | "laplace_zd"
                        | "laplace_np"
                        | "laplace_nd"
                        | "zi_zp"
                        | "zi_zd"
                        | "zi_np"
                        | "zi_nd"
                        | "white_noise"
                        | "flicker_noise"
                        | "noise_table"
                ) {
                    return reject(
                        format!(
                            "nested operator '{}' is stateful or nondeterministic",
                            nested.name
                        ),
                        nested.span,
                    );
                }
                for argument in &nested.args {
                    self.validate_zi_freeze_expression(argument, operator, argument_index)?;
                }
                Ok(())
            }
            Expression::AnalogOperator(analog) => reject(
                format!("nested analog operator at {:?} is stateful", analog.span()),
                analog.span(),
            ),
            Expression::NoiseSource(noise) => reject(
                "a noise source is nondeterministic in this context".into(),
                noise.span(),
            ),
        }
    }

    fn validate_zi_freeze_array_element(
        &self,
        element: &ArrayLiteralElement,
        operator: &str,
        argument_index: usize,
    ) -> CompileResult<()> {
        match element {
            ArrayLiteralElement::Value(expression) => {
                self.validate_zi_freeze_expression(expression, operator, argument_index)
            }
            ArrayLiteralElement::Replication(replication) => {
                self.validate_zi_freeze_expression(&replication.count, operator, argument_index)?;
                for element in &replication.elements {
                    self.validate_zi_freeze_array_element(element, operator, argument_index)?;
                }
                Ok(())
            }
        }
    }

    /// Validate the selector and callable contract of named `$limit` forms.
    ///
    /// Numeric `$limit(value)` and `$limit(value, step)` calls intentionally
    /// remain outside this check. A named limiter receives the proposed and
    /// previous values implicitly, followed by every argument after its
    /// selector in the `$limit` call.
    fn validate_limit_call(&self, function: &SystemFunction) -> CompileResult<()> {
        if function.name != "$limit" {
            return Ok(());
        }

        let named_function = matches!(function.args.get(1), Some(Expression::Identifier(id)) if self.user_functions.contains_key(&id.name));
        let selector = match function.args.get(1) {
            Some(Expression::StringLit(selector)) => selector.value.as_str(),
            Some(Expression::Identifier(selector)) if named_function => selector.name.as_str(),
            _ if function.args.len() <= 2 => return Ok(()),
            _ => {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(
                        "named $limit requires a function identifier or literal string selector as its second argument"
                            .into(),
                    ),
                    function.span,
                )));
            }
        };

        // Xyce's named limiter ABI has untyped and typed selector families.
        // Typed built-ins carry one additional type/polarity argument; dummy
        // selectors retain the same shape for initialization bookkeeping even
        // though they intentionally leave the proposed value unchanged.
        if let Some(expected) = BuiltinLimiter::named(selector)
            .filter(|_| !named_function)
            .map(BuiltinLimiter::arity)
        {
            if function.args.len() != expected {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::ArgumentCountMismatch {
                        name: format!("$limit(\"{selector}\")"),
                        expected: expected.to_string(),
                        got: function.args.len(),
                    },
                    function.span,
                )));
            }
            return Ok(());
        }

        let Some(limiter) = self.user_functions.get(selector) else {
            // A string names a built-in limiter or an analog function; one
            // naming neither is a mistake, not a request for some default.
            if matches!(function.args.get(1), Some(Expression::StringLit(_))) {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(format!(
                        "$limit selector \"{selector}\" names no built-in limiter \
                         ({BUILTIN_LIMITER_NAMES}) and no analog function"
                    )),
                    function.span,
                )));
            }
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnknownFunction(selector.to_string()),
                function.span,
            )));
        };

        if !matches!(limiter.return_type, VarType::Real | VarType::Integer) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "named $limit function '{selector}' must return a numeric value"
                )),
                function.span,
            )));
        }

        // The source function's first two inputs receive the proposed and
        // previous values. In Xyce's typed custom-limiter convention, the
        // literal `"typed"` and the following type/polarity expression are
        // metadata and are not forwarded to the analog function.
        let typed_custom = !named_function
            && function.args.get(2).is_some_and(|argument| {
                matches!(
                    argument,
                    Expression::StringLit(marker) if marker.value == "typed"
                )
            });
        if typed_custom && function.args.len() < 4 {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "typed named $limit function '{selector}' requires a type/polarity metadata argument after \"typed\""
                )),
                function.span,
            )));
        }
        let expected_formals = if typed_custom {
            function.args.len() - 2
        } else {
            function.args.len()
        };
        if limiter.params.len() != expected_formals {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::ArgumentCountMismatch {
                    name: selector.to_string(),
                    expected: expected_formals.to_string(),
                    got: limiter.params.len(),
                },
                function.span,
            )));
        }
        if let Some(param) = limiter
            .params
            .iter()
            .find(|param| param.direction != ParamDirection::Input)
        {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "named $limit function '{selector}' requires input formal '{}', found {}",
                    param.name,
                    match param.direction {
                        ParamDirection::Input => unreachable!(),
                        ParamDirection::Output => "output",
                        ParamDirection::Inout => "inout",
                    }
                )),
                function.span,
            )));
        }
        if let Some(param) = limiter
            .params
            .iter()
            .find(|param| !matches!(param.param_type, VarType::Real | VarType::Integer))
        {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "Named $limit function '{selector}' takes numbers, but its argument '{}' is \
                     a string; declare it real or integer",
                    param.name
                )),
                function.span,
            )));
        }

        Ok(())
    }

    /// Lower a callback into a stateful operator with implicit proposed and
    /// previous values. Quoted custom selectors additionally accept Xyce's
    /// `"typed"` marker and polarity expression as metadata, not formals. A
    /// quoted built-in selector lowers to the same operator with the
    /// built-in algorithm as its body.
    fn lower_custom_limit_call(
        &mut self,
        function: &SystemFunction,
    ) -> CompileResult<Option<Expression>> {
        if function.name != "$limit" {
            return Ok(None);
        }
        let (selector, named_function) = match function.args.get(1) {
            Some(Expression::StringLit(literal)) => (literal.value.clone(), false),
            Some(Expression::Identifier(id)) if self.user_functions.contains_key(&id.name) => {
                (id.name.clone(), true)
            }
            _ => return Ok(None),
        };
        if !named_function && let Some(limiter) = BuiltinLimiter::named(&selector) {
            return self
                .lower_builtin_limit_call(function, &selector, limiter)
                .map(Some);
        }
        if !self.user_functions.contains_key(&selector) {
            // `validate_limit_call` has refused an unknown selector.
            return Ok(None);
        }

        let typed = !named_function && function.args.get(2).is_some_and(
            |argument| matches!(argument, Expression::StringLit(marker) if marker.value == "typed"),
        );
        let proposed = self.lower_expression(
            function
                .args
                .first()
                .expect("validated custom $limit has a proposed value"),
        )?;
        let type_metadata = typed
            .then(|| self.lower_expression(&function.args[3]))
            .transpose()?
            .map(Box::new);
        let implicit_proposed = Expression::AnalogOperator(AnalogOperator::LimiterArgument {
            argument: LimiterArgument::Proposed,
            span: function.span,
        });
        let previous = Expression::AnalogOperator(AnalogOperator::LimiterArgument {
            argument: LimiterArgument::Previous,
            span: function.span,
        });
        // The initial-junction load's unknown history reaches the function as
        // the proposal, as a limiter's first iterate always has.
        let start = builtin_limiters::Body {
            span: function.span,
        };
        let implicit_previous = start.cond(
            start.unknown(previous.clone()),
            implicit_proposed.clone(),
            previous,
        );
        let forwarded_start = if typed { 4 } else { 2 };
        let mut limiter_args = Vec::with_capacity(2 + function.args.len() - forwarded_start);
        limiter_args.extend([implicit_proposed, implicit_previous]);
        limiter_args.extend(function.args[forwarded_start..].iter().cloned());
        let candidate = self.inline_function(&selector, &limiter_args, function.span)?;

        Ok(Some(Expression::AnalogOperator(AnalogOperator::Limit {
            proposed: Box::new(proposed),
            candidate: Box::new(candidate),
            type_metadata,
            selector,
            span: function.span,
        })))
    }

    /// `ddt`, `idt` or `idtmod` without the optional operands this simulator
    /// accepts but does not use (LRM 2.4 sections 4.5.2, 4.5.4 and 4.5.5), or
    /// `None` when the call has none.
    ///
    /// The trailing absolute tolerance, or the nature whose `abstol` it
    /// names, is advisory: these operators are companion evaluations with no
    /// state unknown of their own for a tolerance to converge, so it is
    /// checked (a positive constant, or a nature or its access function) and
    /// dropped. An `idt` assert that is a constant zero never resets, so the
    /// call is the two-argument form; a constant nonzero assert holds the
    /// output at its initial condition for the whole simulation, so the call
    /// is that initial condition; one that parameters fix for the instance
    /// chooses between the two. An assert that can change during the
    /// simulation resets the integral
    /// ([`Self::materialize_resettable_integral`]) wherever a statement can
    /// hold the reset; anywhere else it is refused by name.
    fn strip_integral_operator_options(
        &self,
        call: &CallExpr,
    ) -> CompileResult<Option<Expression>> {
        let name = call.name.to_ascii_lowercase();
        let tolerance = match name.as_str() {
            "ddt" => 1,
            "idt" => 3,
            "idtmod" => 4,
            _ => return Ok(None),
        };
        let invalid = |message: String, span: Span| {
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(message),
                span,
            )))
        };
        let mut args = call.args.clone();
        let mut changed = false;
        if let Some(operand) = args.get(tolerance) {
            let nature = matches!(operand, Expression::Identifier(identifier)
                if self.symbols.lookup(&identifier.name).is_none()
                    && (self.disciplines.get_nature(&identifier.name).is_some()
                        || self.disciplines.resolve_access(&identifier.name).is_some()));
            if !nature {
                if !self.expression_is_simulation_invariant(operand) {
                    return invalid(
                        format!(
                            "{name} tolerance must be a constant expression or a nature, not a value that changes during the simulation"
                        ),
                        operand.span(),
                    );
                }
                if let Some(value) = self.eval_const_invariant(operand)
                    && !(value.is_finite() && value > 0.0)
                {
                    return invalid(
                        format!("{name} tolerance must be positive, not {value}"),
                        operand.span(),
                    );
                }
            }
            args.truncate(tolerance);
            changed = true;
        }
        if name == "idt" && args.len() == 3 {
            let assert = args.pop().expect("three operands");
            let held = args[1].clone();
            let integral = Expression::Call(CallExpr {
                resolved_builtin: call.resolved_builtin,
                name: call.name.clone(),
                args,
                span: call.span,
            });
            return match self.eval_const_invariant(&assert) {
                Some(value) if value != 0.0 => Ok(Some(held)),
                Some(_) => Ok(Some(integral)),
                // Fixed for the instance: one of the two forms for its whole
                // life, chosen by a condition that cannot change while it runs.
                None if self.expression_is_simulation_invariant(&assert) => {
                    Ok(Some(Expression::Conditional(ConditionalExpr {
                        condition: Box::new(assert),
                        then_expr: Box::new(held),
                        else_expr: Box::new(integral),
                        span: call.span,
                    })))
                }
                None => invalid(
                    "an idt whose assert can change during the simulation cannot be used here; assign it to a variable first and use the variable".into(),
                    assert.span(),
                ),
            };
        }
        Ok(changed.then(|| {
            Expression::Call(CallExpr {
                resolved_builtin: call.resolved_builtin,
                name: call.name.clone(),
                args,
                span: call.span,
            })
        }))
    }

    fn validate_builtin_call_arity(&self, call: &CallExpr) -> CompileResult<()> {
        if call.name == "analysis" {
            for argument in &call.args {
                if let Expression::StringLit(name) = argument {
                    Self::check_analysis_name(&name.value, "analysis()", name.span)?;
                }
            }
        }
        let Some(signature) = self.functions.get(&call.name) else {
            return Ok(());
        };

        let min_args = signature.min_args();
        let max_args = signature.max_args();
        let got = call.args.len();
        if got < min_args || got > max_args {
            let expected = if min_args == max_args {
                min_args.to_string()
            } else {
                format!("{min_args}..{max_args}")
            };
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::ArgumentCountMismatch {
                    name: call.name.to_string(),
                    expected,
                    got,
                },
                call.span,
            )));
        }

        Ok(())
    }

    fn validate_null_arguments(&self, call: &CallExpr) -> CompileResult<()> {
        let normalized = call.name.to_ascii_lowercase();
        for (index, argument) in call.args.iter().enumerate() {
            if !matches!(argument, Expression::NullArgument(_)) {
                continue;
            }
            let authorized = match normalized.as_str() {
                "cross" => (1..=3).contains(&index),
                "above" | "timer" => (1..=2).contains(&index),
                "zi_zp" | "zi_zd" | "laplace_zp" | "laplace_zd" => index == 1,
                _ => false,
            };
            if !authorized {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(format!(
                        "{} argument {} may not be null at this position",
                        call.name,
                        index + 1
                    )),
                    argument.span(),
                )));
            }
        }
        let defined = |index: usize| {
            call.args
                .get(index)
                .is_some_and(|argument| !matches!(argument, Expression::NullArgument(_)))
        };
        let dependency_error = |message: &str| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(message.to_string()),
                call.span,
            ))
        };
        match normalized.as_str() {
            "cross" => {
                if (defined(2) || defined(3)) && !defined(1) {
                    return Err(dependency_error(
                        "cross tolerances require a defined direction",
                    ));
                }
                if defined(3) && !defined(2) {
                    return Err(dependency_error("cross expr_tol requires time_tol"));
                }
            }
            "above" if defined(2) && !defined(1) => {
                return Err(dependency_error("above expr_tol requires time_tol"));
            }
            _ => {}
        }
        Ok(())
    }

    /// Enforce the array-value grammar used by the Laplace and Zi operators.
    /// A brace list, `'{...}` or the older `{...}` that Spectre and pre-2.3
    /// libraries write, is the vector's value; a bare scalar cannot be
    /// silently promoted to a one-element vector.
    fn validate_filter_vector_operands(&self, call: &CallExpr) -> CompileResult<()> {
        let normalized = call.name.to_ascii_lowercase();
        let Some(roles) = filter_vector_roles(&normalized) else {
            return Ok(());
        };

        for (index, role, allow_null) in [(1, roles.0, roles.2), (2, roles.1, false)] {
            let Some(argument) = call.args.get(index) else {
                // The arity validator owns the missing-argument diagnostic.
                continue;
            };
            match argument {
                Expression::NullArgument(_) if allow_null => {}
                Expression::ArrayLiteral(_) => {}
                // A Laplace vector folds to constants. A sampled filter
                // reads its parameter vector when the analysis starts.
                Expression::Identifier(identifier)
                    if self.parameter_arrays.contains(&identifier.name)
                        && (normalized.starts_with("laplace_")
                            || (is_zi_operator_name(&normalized)
                                && self.arrays.get(&identifier.name).is_some_and(|array| {
                                    array.declared_dimensions.len() == 1
                                }))) => {}
                Expression::Identifier(identifier)
                    if self.parameter_arrays.contains(&identifier.name)
                        || self.arrays.contains_key(&identifier.name) =>
                {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "The {role} of {} names array '{}', which is valid Verilog-AMS, but \
                             RSpice cannot yet run a filter whose coefficients come from an array \
                             variable; write the coefficients as `'{{...}}`.",
                            call.name, identifier.name
                        )),
                        identifier.span,
                    )));
                }
                other => {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidAnalogOperator(format!(
                            "{} {role} operand must be an assignment pattern opened with `'{{` or an array identifier; a scalar expression is not a filter vector",
                            call.name
                        )),
                        other.span(),
                    )));
                }
            }
        }
        Ok(())
    }

    fn materialize_filter_call_replication(&self, call: &CallExpr) -> CompileResult<CallExpr> {
        let Some(roles) = filter_vector_roles(&call.name.to_ascii_lowercase()) else {
            return Ok(call.clone());
        };

        let mut materialized = call.clone();
        for (index, role) in [(1, roles.0), (2, roles.1)] {
            let Some(argument) = materialized.args.get_mut(index) else {
                continue;
            };
            if let Expression::Identifier(id) = &*argument
                && is_zi_operator_name(&call.name)
                && let Some(array) = self.arrays.get(&id.name)
            {
                // Check the combined bound before allocating any element
                // reads. Replications are checked again after expansion.
                self.validate_zi_operand_budget(call)?;
                let shape = crate::array_index::UnpackedArrayLayout::new(
                    &array.declared_dimensions,
                    max_array_elements(),
                )
                .map_err(|_| {
                    self.array_coordinate_error(&id.name, "has an invalid shape", id.span)
                })?;
                *argument = Expression::ArrayLiteral(ArrayLiteralExpr {
                    keys: None,
                    assignment_pattern: true,
                    elements: (0..shape.len())
                        .map(|ordinal| {
                            ArrayLiteralElement::Value(crate::array_values::element_read(
                                &id.name, &shape, ordinal, id.span,
                            ))
                        })
                        .collect(),
                    span: id.span,
                });
                continue;
            }
            let Expression::ArrayLiteral(vector) = argument else {
                continue;
            };
            vector.read_as_unpacked_array(1);
            *argument = self.materialize_replication_expression(
                argument,
                MAX_ANALOG_FILTER_VECTOR_ELEMENTS,
                MAX_ANALOG_FILTER_VECTOR_ELEMENTS.saturating_mul(4),
                &format!("{} {role} vector", call.name),
                true,
            )?;
        }
        Ok(materialized)
    }

    /// Fold the coefficient and root vectors of a `laplace_*` call that depend
    /// on parameters, localparams, a parameter array or a variable that holds
    /// an expression of them to the numbers they have for this elaboration.
    ///
    /// A Laplace filter's realization is built once, from numbers, on every
    /// route. A coefficient that reads a parameter is still fixed for the
    /// life of an instance, so each parameter it reads becomes an elaboration
    /// dependency: an instance that gives it a different value compiles its
    /// own specialization, the way a parameter-dependent array bound does,
    /// and every instance gets the filter its own parameters describe. An
    /// element that reads anything else (any other variable, a probe) is left
    /// for the converter, which refuses it by name.
    fn freeze_laplace_coefficients(&self, mut call: CallExpr) -> CompileResult<CallExpr> {
        if !call.name.to_ascii_lowercase().starts_with("laplace_") {
            return Ok(call);
        }
        for index in [1, 2] {
            let Some(argument) = call.args.get_mut(index) else {
                continue;
            };
            self.freeze_parameter_vector(argument, &call.name, MAX_ANALOG_FILTER_VECTOR_ELEMENTS)?;
        }
        self.freeze_laplace_tolerance(&mut call)?;
        Ok(call)
    }

    /// Resolve the optional fourth operand before ordinary identifier lookup.
    /// A local binding takes precedence over a nature or its access function.
    fn freeze_laplace_tolerance(&self, call: &mut CallExpr) -> CompileResult<()> {
        let Some(argument) = call.args.get_mut(3) else {
            return Ok(());
        };
        let span = argument.span();
        let value = if let Expression::Identifier(id) = &*argument
            && self.symbols.lookup(&id.name).is_none()
            && let Some(nature) = self.disciplines.get_nature(&id.name).or_else(|| {
                // A derived nature can override abstol while inheriting
                // its access name. An unqualified access denotes its
                // unique root, independent of hash table iteration order.
                let mut roots =
                    self.disciplines.natures.values().filter(|nature| {
                        nature.base.is_none() && nature.access == id.name.as_str()
                    });
                let root = roots.next()?;
                roots.next().is_none().then_some(root)
            }) {
            Some(nature.abstol)
        } else if matches!(argument, Expression::ArrayLiteral(_))
            || matches!(self.infer_type(argument), Ok(ValueType::String))
        {
            // Integral constant folding can otherwise pack strings as bits.
            None
        } else {
            self.freeze_parameter_only_value(argument, ValueType::Real)
        };
        let Some(value) = value.filter(|v| v.is_finite() && *v > 0.0) else {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "{} tolerance must be a finite positive constant or a nature with positive abstol",
                    call.name
                )),
                span,
            )));
        };
        *argument = Self::number_expr(value, span);
        Ok(())
    }

    /// Laplace coefficients and noise spectra both close over parameter values.
    /// Preserve declaration order, including a descending array's initializer.
    fn freeze_parameter_vector(
        &self,
        argument: &mut Expression,
        operator: &str,
        limit: usize,
    ) -> CompileResult<()> {
        use parameter_only_values::Binding;
        let mut binding = Binding::Current;
        let mut element_type = ValueType::Real;
        if let Expression::Identifier(identifier) = &*argument
            && self.parameter_arrays.contains(&identifier.name)
        {
            let declared = self
                .digital_selector_constants
                .definitions
                .iter()
                .find(|declaration| declaration.name == identifier.name);
            let Some(declared) = declared else {
                return Ok(());
            };
            if declared.param_type == ParamType::Integer {
                element_type = ValueType::Integer;
            }
            let Some(initializer) = declared.default.as_ref() else {
                return Ok(());
            };
            binding = Binding::Declaration;
            *argument = self.materialize_replication_expression(
                initializer,
                limit,
                limit.saturating_mul(4),
                &format!("{operator} array '{}'", identifier.name),
                true,
            )?;
        }
        let Expression::ArrayLiteral(array) = argument else {
            return Ok(());
        };
        for element in &mut array.elements {
            let ArrayLiteralElement::Value(value) = element else {
                continue;
            };
            if matches!(value, Expression::ArrayLiteral(_))
                || (element_type == ValueType::Real && matches!(value, Expression::Number(_)))
            {
                continue;
            }
            let Some(folded) = self.freeze_bound_value(value, element_type, binding) else {
                continue;
            };
            let span = value.span();
            *value = Expression::Number(NumberLit {
                value: folded,
                raw: SmolStr::new(format!("{folded:e}")),
                span,
            });
        }
        Ok(())
    }

    /// How deep analog function calls may nest. Each level inlines one body
    /// into its caller; a chain costs what its bodies cost, so the bound only
    /// keeps the analyzer's recursion within its stack.
    const MAX_INLINE_DEPTH: usize = 64;

    /// Refuse to inline `name` when it is already being inlined (a recursive
    /// call, named with its cycle) or when calls already nest
    /// [`Self::MAX_INLINE_DEPTH`] deep.
    fn check_inline_call(&self, name: &SmolStr, span: Span) -> CompileResult<()> {
        if let Some(first) = self.inline_stack.iter().position(|(open, _)| open == name) {
            let cycle: Vec<&str> = self.inline_stack[first..]
                .iter()
                .map(|(name, _)| name.as_str())
                .chain([name.as_str()])
                .collect();
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::CircularDependency(format!(
                    "analog function '{name}' ({}): an analog function cannot call itself, \
                     directly or through another function",
                    cycle.join(" -> ")
                )),
                span,
            )));
        }
        if self.inline_stack.len() >= Self::MAX_INLINE_DEPTH {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "analog function '{name}' is called {} functions deep; this compiler \
                     inlines analog function calls at most {} deep",
                    self.inline_stack.len() + 1,
                    Self::MAX_INLINE_DEPTH
                )),
                span,
            )));
        }
        Ok(())
    }

    /// Inline a call to a user-defined analog function by symbolically
    /// executing its body. The return value is the final expression bound
    /// to the function-name variable.
    ///
    /// # This is guard flattening, and it is the backend rebuild's last one
    ///
    /// A function body's control flow is dissolved here exactly as the analog
    /// block's used to be: each assignment under a guard becomes
    /// `guard ? value : previous`, where `previous` is the *entire* expression
    /// tree built so far. A chain of `n` assignments under nested conditions
    /// therefore duplicates its predecessor at every step, and the tree grows
    /// multiplicatively rather than additively.
    ///
    /// Measured on `EPFL_HEMT_10a`: its analog block holds **6 conditionals and
    /// 191 assignments**, and the front end turns them into **186,444 HIR
    /// expressions** — roughly a thousand nodes per assignment — because its
    /// `core` function nests three arms over five chained locals and is called
    /// from several places. Lowering those `?:` trees produces 8,248 CFG blocks
    /// and 6.3 MB of Rust against 78 KB from the tier being replaced. It is the
    /// single largest obstacle to the plan's size gate.
    ///
    /// The fix is the one Phase 1 applied a level up: materialise a call whose
    /// body has control flow at a statement boundary and inline the body as
    /// statements, so one `if` in a function becomes one
    /// [`AnalyzedRegion::Conditional`] rather than a duplicated expression. The
    /// machinery for statement-boundary materialisation already exists here for
    /// output/inout arguments. See `design/VERILOGA_BACKEND_PLAN.md`.
    fn inline_function(
        &mut self,
        name: &SmolStr,
        args: &[Expression],
        span: Span,
    ) -> CompileResult<Expression> {
        self.check_inline_call(name, span)?;

        let func = self
            .user_functions
            .get(name)
            .cloned()
            .expect("checked by caller");

        if args.len() != func.params.len() {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::ArgumentCountMismatch {
                    name: name.to_string(),
                    expected: func.params.len().to_string(),
                    got: args.len(),
                },
                span,
            )));
        }

        // Bind parameters and locals in a fresh substitution frame
        let arrays = self.function_arrays(&func)?;
        let mut frame = HashMap::new();
        let mut variable_types = HashMap::new();
        let mut output_bindings = Vec::new();
        for (param, arg) in func.params.iter().zip(args.iter()) {
            let target_type = Self::value_type_for_var_type(param.param_type);
            variable_types.insert(param.name.clone(), target_type);
            if arrays.get(&param.name).is_some() {
                let value = self.symbolic_array_argument(&func, &arrays, param, arg)?;
                frame.insert(param.name.clone(), value);
                continue;
            }
            self.check_scalar_argument(&func.name, param, arg)?;
            if param.direction != ParamDirection::Input {
                let target = self.function_output_lvalue(name, param, arg)?;
                output_bindings.push((param.name.clone(), target, param.span));
            }
            let value = if param.direction == ParamDirection::Output {
                Self::function_zero(param.param_type, param.span)
            } else {
                let sized = self.size_analog_operands(arg, target_type);
                let value = self.lower_expression(sized.as_ref().unwrap_or(arg))?;
                self.coerce_substitution(value, target_type)?
            };
            frame.insert(param.name.clone(), value);
        }
        for var_decl in &func.locals {
            for item in &var_decl.items {
                if func.params.iter().any(|p| p.name == item.name) {
                    continue;
                }
                variable_types.insert(
                    item.name.clone(),
                    Self::value_type_for_var_type(var_decl.var_type),
                );
                frame.insert(
                    item.name.clone(),
                    Self::function_zero(var_decl.var_type, item.span),
                );
            }
        }
        // The return value accumulates in a variable named after the function
        frame.insert(
            func.name.clone(),
            Self::function_zero(func.return_type, span),
        );
        variable_types.insert(
            func.name.clone(),
            Self::value_type_for_var_type(func.return_type),
        );

        self.inline_stack
            .push((name.clone(), self.subst_stack.len()));
        self.subst_stack.push(frame);
        let result = (|| {
            self.bind_function_parameters(&func)?;
            // Bind initializers once, in declaration order, after the formal
            // arguments are visible. Keeping raw initializer syntax in the
            // frame would make it read later writes when a local is used.
            for declaration in &func.locals {
                for item in &declaration.items {
                    if func.params.iter().any(|param| param.name == item.name) {
                        continue;
                    }
                    if arrays.get(&item.name).is_some() {
                        let value =
                            self.symbolic_array_initializer(item, declaration.var_type, &arrays)?;
                        self.subst_stack
                            .last_mut()
                            .expect("function frame")
                            .insert(item.name.clone(), value);
                    } else if let Some(initializer) = &item.init {
                        let sized =
                            self.size_analog_operands(initializer, variable_types[&item.name]);
                        let value = self.lower_expression_without_side_effects(
                            sized.as_ref().unwrap_or(initializer),
                            "analog function initializer",
                        )?;
                        let value = self.coerce_substitution(value, variable_types[&item.name])?;
                        self.subst_stack
                            .last_mut()
                            .expect("function frame")
                            .insert(item.name.clone(), value);
                    }
                }
            }
            self.exec_function_body(&func.body.statements, None, &variable_types)
        })();
        self.inline_stack.pop();
        let frame = self.subst_stack.pop().expect("pushed above");
        result?;

        for (formal, target, span) in output_bindings {
            let value = frame
                .get(&formal)
                .cloned()
                .unwrap_or_else(|| Self::number_expr(0.0, span));
            self.function_side_effects.push(AssignmentStmt {
                target,
                value,
                span,
            });
        }

        Ok(frame
            .get(&func.name)
            .cloned()
            .unwrap_or_else(|| Self::number_expr(0.0, span)))
    }

    fn function_output_lvalue(
        &mut self,
        function_name: &SmolStr,
        param: &FunctionParam,
        arg: &Expression,
    ) -> CompileResult<LValue> {
        match arg {
            Expression::Identifier(id) => {
                self.check_function_parameter_write(&id.name, id.span)?;
                let resolved = self.resolve_substituted_name(&id.name);
                Ok(LValue::Variable {
                    name: resolved,
                    span: id.span,
                })
            }
            Expression::ArrayAccess(access) => {
                let array = self.resolve_substituted_name(&access.array);
                let index = self.lower_expression_without_side_effects(
                    &access.index,
                    "analog function output argument index",
                )?;
                Ok(LValue::ArrayAccess {
                    normalized: access.normalized,
                    additional_indices: Vec::new(),
                    name: array,
                    index: Box::new(index),
                    span: access.span,
                })
            }
            _ => Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "analog function '{}': {} argument '{}' must be an assignable variable",
                    function_name,
                    match param.direction {
                        ParamDirection::Output => "output",
                        ParamDirection::Inout => "inout",
                        ParamDirection::Input => "input",
                    },
                    param.name
                )),
                arg.span(),
            ))),
        }
    }

    /// Symbolically execute function-body statements, updating the topmost
    /// substitution frame.
    fn exec_function_body(
        &mut self,
        statements: &[AnalogStatement],
        guard: Option<&Expression>,
        variable_types: &HashMap<SmolStr, ValueType>,
    ) -> CompileResult<()> {
        for stmt in statements {
            self.exec_function_statement(stmt, guard, variable_types)?;
        }
        Ok(())
    }

    fn exec_function_statement(
        &mut self,
        stmt: &AnalogStatement,
        guard: Option<&Expression>,
        variable_types: &HashMap<SmolStr, ValueType>,
    ) -> CompileResult<()> {
        match stmt {
            AnalogStatement::Assignment(assign) => {
                self.check_function_scope(assign.target_name(), assign.span)?;
                if !variable_types.contains_key(assign.target_name()) {
                    self.check_function_parameter_write(assign.target_name(), assign.span)?;
                }
                if self.assign_symbolic_array(assign, guard)? {
                    return Ok(());
                }
                let LValue::Variable { name, span } = &assign.target else {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "'{}' is indexed, but it is not an array; declare it as an array or \
                             drop the index.",
                            assign.target_name()
                        )),
                        assign.span,
                    )));
                };
                let target = variable_types
                    .get(name)
                    .copied()
                    .unwrap_or(ValueType::Unknown);
                let sized = self.size_analog_operands(&assign.value, target);
                let value = self.lower_expression_without_side_effects(
                    sized.as_ref().unwrap_or(&assign.value),
                    "analog function body",
                )?;
                let value = self.coerce_substitution(value, target)?;
                let prev = self
                    .lookup_substitution(name)
                    .unwrap_or_else(|| Self::number_expr(0.0, *span));
                let new_value = match guard {
                    Some(g) => Expression::Conditional(ConditionalExpr {
                        condition: Box::new(g.clone()),
                        then_expr: Box::new(value),
                        else_expr: Box::new(prev),
                        span: *span,
                    }),
                    None => value,
                };
                self.subst_stack
                    .last_mut()
                    .expect("function frame")
                    .insert(name.clone(), new_value);
            }
            AnalogStatement::Conditional(cond) => {
                let condition = self.lower_expression_without_side_effects(
                    &cond.condition,
                    "analog function body",
                )?;
                let dynamic_condition = !self.expression_is_simulation_invariant(&condition);
                let then_guard = match guard {
                    Some(g) => Self::binary_expr(BinaryOp::And, g.clone(), condition.clone()),
                    None => condition.clone(),
                };
                if dynamic_condition {
                    self.dynamic_analog_operator_guard_depth += 1;
                }
                let then_result = self.exec_function_statement(
                    &cond.then_branch,
                    Some(&then_guard),
                    variable_types,
                );
                if dynamic_condition {
                    self.dynamic_analog_operator_guard_depth -= 1;
                }
                then_result?;
                if let Some(else_branch) = &cond.else_branch {
                    let not_cond = Self::not_expr(condition);
                    let else_guard = match guard {
                        Some(g) => Self::binary_expr(BinaryOp::And, g.clone(), not_cond),
                        None => not_cond,
                    };
                    if dynamic_condition {
                        self.dynamic_analog_operator_guard_depth += 1;
                    }
                    let else_result = self.exec_function_statement(
                        else_branch,
                        Some(&else_guard),
                        variable_types,
                    );
                    if dynamic_condition {
                        self.dynamic_analog_operator_guard_depth -= 1;
                    }
                    else_result?;
                }
            }
            AnalogStatement::Case(case_stmt) => {
                let selector = self.lower_expression_without_side_effects(
                    &case_stmt.expr,
                    "analog function body",
                )?;
                let mut prior_match: Option<Expression> = None;
                for item in &case_stmt.items {
                    let mut item_match: Option<Expression> = None;
                    for m in &item.matches {
                        let m_lowered =
                            self.lower_expression_without_side_effects(m, "analog function body")?;
                        let eq = Self::binary_expr(BinaryOp::Eq, selector.clone(), m_lowered);
                        item_match = Some(match item_match {
                            Some(acc) => Self::binary_expr(BinaryOp::Or, acc, eq),
                            None => eq,
                        });
                    }
                    let Some(item_match) = item_match else {
                        continue;
                    };
                    let mut item_guard = match &prior_match {
                        Some(prior) => Self::binary_expr(
                            BinaryOp::And,
                            item_match.clone(),
                            Self::not_expr(prior.clone()),
                        ),
                        None => item_match.clone(),
                    };
                    if let Some(g) = guard {
                        item_guard = Self::binary_expr(BinaryOp::And, g.clone(), item_guard);
                    }
                    self.exec_function_statement(
                        &item.statement,
                        Some(&item_guard),
                        variable_types,
                    )?;
                    prior_match = Some(match prior_match {
                        Some(prior) => Self::binary_expr(BinaryOp::Or, prior, item_match),
                        None => item_match,
                    });
                }
                if let Some(default) = &case_stmt.default {
                    let default_guard = match (guard, prior_match) {
                        (Some(g), Some(prior)) => Some(Self::binary_expr(
                            BinaryOp::And,
                            g.clone(),
                            Self::not_expr(prior),
                        )),
                        (None, Some(prior)) => Some(Self::not_expr(prior)),
                        (Some(g), None) => Some(g.clone()),
                        (None, None) => None,
                    };
                    self.exec_function_statement(default, default_guard.as_ref(), variable_types)?;
                }
            }
            AnalogStatement::Block(block) => {
                let mut scope_types = variable_types.clone();
                let mut shadowed = Vec::new();
                let result = (|| {
                    for var_decl in &block.variables {
                        for item in &var_decl.items {
                            if !item.dimensions.is_empty() {
                                return Err(CompileError::Semantic(SemanticError::new(
                                    SemanticErrorKind::UnsupportedFeature(format!(
                                        "Array '{}' is declared in a block of a function that \
                                         `$limit` or a parameter's value calls; declare it at \
                                         the start of the function instead.",
                                        item.name
                                    )),
                                    item.span,
                                )));
                            }
                            let target_type = Self::value_type_for_var_type(var_decl.var_type);
                            scope_types.insert(item.name.clone(), target_type);
                            let previous =
                                self.subst_stack.last_mut().expect("function frame").insert(
                                    item.name.clone(),
                                    Self::function_zero(var_decl.var_type, item.span),
                                );
                            shadowed.push((item.name.clone(), previous));
                            let init = match &item.init {
                                Some(init) => {
                                    let sized = self.size_analog_operands(init, target_type);
                                    self.lower_expression_without_side_effects(
                                        sized.as_ref().unwrap_or(init),
                                        "analog function body",
                                    )?
                                }
                                None => Self::number_expr(0.0, item.span),
                            };
                            let init = self.coerce_substitution(init, target_type)?;
                            self.subst_stack
                                .last_mut()
                                .expect("function frame")
                                .insert(item.name.clone(), init);
                        }
                    }
                    self.exec_function_body(&block.statements, guard, &scope_types)
                })();
                let frame = self.subst_stack.last_mut().expect("function frame");
                for (name, previous) in shadowed.into_iter().rev() {
                    match previous {
                        Some(value) => {
                            frame.insert(name, value);
                        }
                        None => {
                            frame.remove(&name);
                        }
                    }
                }
                result?;
            }
            AnalogStatement::Null(_) => {}
            AnalogStatement::Call(call) => self.validate_no_effect_system_task(call)?,
            AnalogStatement::For(loop_) => {
                self.exec_function_for(loop_, guard, variable_types)?;
            }
            AnalogStatement::Repeat(loop_) => {
                self.exec_function_repeat(loop_, guard, variable_types)?;
            }
            AnalogStatement::While(loop_) => {
                return Err(function_arrays::symbolic_loop_error(loop_.span));
            }
            AnalogStatement::Contribution(_)
            | AnalogStatement::IndirectContribution(_)
            | AnalogStatement::EventControl(_)
            | AnalogStatement::Disable(_) => {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(
                        "an analog function cannot contribute to a branch, wait on an event or \
                         disable a block"
                            .into(),
                    ),
                    stmt.span(),
                )));
            }
        }
        Ok(())
    }

    fn is_no_effect_system_task(name: &str) -> bool {
        matches!(
            name,
            "$display" | "$error" | "$info" | "$monitor" | "$strobe" | "$warning" | "$write"
        )
    }

    /// Report one no-effect system task the analyzer is about to drop.
    ///
    /// The task is legal Verilog-A and parses, but this compiler emits device
    /// equations rather than a simulation program, so the call contributes
    /// nothing. Silence would leave the author believing the model prints.
    fn warn_no_effect_system_task(&mut self, call: &CallStmt) {
        self.warn(
            NO_EFFECT_SYSTEM_TASK_CODE,
            format!(
                "System task '{}' is parsed and discarded: it has no effect on the device equations and writes nothing at run time.",
                call.name
            ),
            call.span,
        );
    }

    fn validate_no_effect_system_task(&mut self, call: &CallStmt) -> CompileResult<()> {
        if Self::is_no_effect_system_task(call.name.as_str()) {
            self.warn_no_effect_system_task(call);
            return Ok(());
        }

        if matches!(call.name.as_str(), "$bound_step" | "$discontinuity") {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "system task '{}' is not supported inside analog functions",
                    call.name
                )),
                call.span,
            )));
        }

        Err(Self::unknown_system_task_error(call))
    }

    fn validate_system_task_arity(
        &self,
        call: &CallStmt,
        min_args: usize,
        max_args: Option<usize>,
    ) -> CompileResult<()> {
        let got = call.args.len();
        let too_many = max_args.is_some_and(|max| got > max);
        if got >= min_args && !too_many {
            return Ok(());
        }

        let expected = match max_args {
            Some(max) if min_args == max => min_args.to_string(),
            Some(max) => format!("{min_args}..{max}"),
            None => format!("{min_args}+"),
        };
        Err(CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::ArgumentCountMismatch {
                name: call.name.to_string(),
                expected,
                got,
            },
            call.span,
        )))
    }

    fn unknown_system_task_error(call: &CallStmt) -> CompileError {
        CompileError::Semantic(SemanticError::new(
            Self::system_name_error_kind(&call.name, "task"),
            call.span,
        ))
    }

    /// A standard system task or function this position does not accept is
    /// unsupported; any other `$name` is unknown.
    fn system_name_error_kind(name: &str, role: &'static str) -> SemanticErrorKind {
        if crate::analog_tasks::is_standard_system_name(name)
            || name == crate::analog_tasks::CDS_GET_ANALOG_VALUE
        {
            SemanticErrorKind::UnsupportedFeature(crate::analog_tasks::system_name_refusal(
                name, role,
            ))
        } else {
            SemanticErrorKind::UnknownSystemName {
                role,
                name: name.to_string(),
            }
        }
    }

    /// Record an unresolved name once per site; lowering may visit a site
    /// more than once.
    fn record_unresolved_name(&mut self, kind: SemanticErrorKind, span: Span) {
        let code = kind.code();
        if !self
            .errors
            .iter()
            .any(|error| error.span == span && error.kind.code() == code)
        {
            self.record_error_at(kind, span);
        }
    }

    /// Whether a bare identifier in an analog expression names something:
    /// a declaration in scope, a substitution, an array, a built-in
    /// constant, or a hierarchical reference (resolved during elaboration).
    fn identifier_resolves(&self, name: &SmolStr) -> bool {
        self.symbols.lookup(name).is_some()
            || self.substitution(name).is_some()
            || crate::expr_converter::BUILTIN_CONSTANT_NAMES.contains(&name.as_str())
            || self.arrays.contains_key(name)
            || self.parameter_arrays.contains(name)
            || name.contains('.')
            || self.array_element_owner(name).is_some()
    }

    fn validate_node(&self, name: &str, span: Span) -> CompileResult<()> {
        if is_global_ground_name(name) {
            return Ok(());
        }
        if let Some(sym) = self.symbols.lookup(name) {
            match sym.kind {
                SymbolKind::Port | SymbolKind::Node | SymbolKind::Branch => Ok(()),
                _ => Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidNodeReference {
                        name: name.into(),
                        kind: format!("{:?}", sym.kind),
                    },
                    span,
                ))),
            }
        } else {
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UndeclaredSymbol { name: name.into() },
                span,
            )))
        }
    }

    fn infer_type(&self, expr: &Expression) -> CompileResult<ValueType> {
        Self::infer_type_with(expr, Some(self), |leaf| self.infer_non_operator_type(leaf))
    }

    fn infer_type_with(
        expr: &Expression,
        analyzer: Option<&Self>,
        leaf_type: impl Fn(&Expression) -> CompileResult<ValueType>,
    ) -> CompileResult<ValueType> {
        // VAMS 2.4 §4.3.1. These three functions keep integral arguments
        // integral. Handle them on the same stack as arithmetic so a chain
        // of nested extrema also works in a conditional's unselected arm.
        let overloaded = |expr: &Expression| {
            matches!(expr, Expression::Call(call) if matches!(
                (call.name.as_str(), call.args.len()), ("abs", 1) | ("min" | "max", 2)
            ) && analyzer.is_none_or(|a| a.user_function_for_call(call).is_none()))
        };
        if !matches!(
            expr,
            Expression::Binary(_) | Expression::Unary(_) | Expression::Conditional(_)
        ) && !overloaded(expr)
        {
            return leaf_type(expr);
        }
        let mut pending = vec![(expr, false)];
        let mut types = Vec::new();
        while let Some((expression, children_typed)) = pending.pop() {
            let value_type = match expression {
                Expression::Binary(binary) if !children_typed => {
                    pending.push((expression, true));
                    pending.push((&binary.right, false));
                    pending.push((&binary.left, false));
                    continue;
                }
                Expression::Unary(unary) if !children_typed => {
                    pending.push((expression, true));
                    pending.push((&unary.operand, false));
                    continue;
                }
                Expression::Conditional(conditional) if !children_typed => {
                    pending.push((expression, true));
                    pending.push((&conditional.else_expr, false));
                    pending.push((&conditional.then_expr, false));
                    continue;
                }
                Expression::Call(call) if overloaded(expression) => {
                    if !children_typed {
                        pending.push((expression, true));
                        pending.extend(call.args.iter().rev().map(|arg| (arg, false)));
                        continue;
                    }
                    let start = types.len() - call.args.len();
                    let integral = types[start..]
                        .iter()
                        .all(|ty| matches!(ty, ValueType::Integer | ValueType::Boolean));
                    types.truncate(start);
                    if integral {
                        ValueType::Integer
                    } else {
                        ValueType::Real
                    }
                }
                Expression::Binary(binary) => {
                    let right = types.pop().expect("right operand type was inferred");
                    let left: ValueType = types.pop().expect("left operand type was inferred");
                    match binary.op {
                        BinaryOp::CheckedValue => ValueType::Real,
                        BinaryOp::DiscreteValue => right,
                        BinaryOp::IntAdd
                        | BinaryOp::IntSub
                        | BinaryOp::IntMul
                        | BinaryOp::IntDiv
                        | BinaryOp::IntMod
                        | BinaryOp::IntPow => ValueType::Integer,
                        BinaryOp::Eq
                        | BinaryOp::Ne
                        | BinaryOp::Lt
                        | BinaryOp::Le
                        | BinaryOp::Gt
                        | BinaryOp::Ge
                        | BinaryOp::And
                        | BinaryOp::Or => ValueType::Boolean,
                        BinaryOp::Add
                        | BinaryOp::Sub
                        | BinaryOp::Mul
                        | BinaryOp::Div
                        | BinaryOp::Pow
                        | BinaryOp::Mod => left.common_type(right),
                        BinaryOp::BitAnd
                        | BinaryOp::BitOr
                        | BinaryOp::BitXor
                        | BinaryOp::Shl
                        | BinaryOp::Shr => {
                            Self::validate_integer_operator_operand(
                                left,
                                "left operand of bitwise or shift operator",
                                binary.left.span(),
                            )?;
                            Self::validate_integer_operator_operand(
                                right,
                                "right operand of bitwise or shift operator",
                                binary.right.span(),
                            )?;
                            ValueType::Integer
                        }
                    }
                }
                Expression::Unary(unary) => {
                    let operand_type = types.pop().expect("unary operand type was inferred");
                    match unary.op {
                        UnaryOp::ToInteger => ValueType::Integer,
                        UnaryOp::ToReal | UnaryOp::ArrayIndex { .. } => ValueType::Real,
                        UnaryOp::Pos | UnaryOp::Neg => operand_type,
                        UnaryOp::Not => ValueType::Boolean,
                        UnaryOp::BitNot => {
                            Self::validate_integer_operator_operand(
                                operand_type,
                                "operand of bitwise complement",
                                unary.operand.span(),
                            )?;
                            ValueType::Integer
                        }
                    }
                }
                Expression::Conditional(_) => {
                    let else_type = types.pop().expect("else branch type was inferred");
                    let then_type: ValueType = types.pop().expect("then branch type was inferred");
                    then_type.common_type(else_type)
                }
                expression => leaf_type(expression)?,
            };
            types.push(value_type);
        }
        debug_assert_eq!(types.len(), 1);
        Ok(types.pop().expect("root expression type was inferred"))
    }

    fn infer_non_operator_type(&self, expr: &Expression) -> CompileResult<ValueType> {
        match expr {
            Expression::Digital(DigitalExpr::CaseEquality(equality)) => {
                Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "{} has no continuous-domain type. Use == or != to compare real operands",
                        if equality.negate { "!==" } else { "===" }
                    )),
                    equality.span,
                )))
            }
            Expression::Digital(
                DigitalExpr::Xnor(_)
                | DigitalExpr::ArithmeticShiftRight(_)
                | DigitalExpr::Reduction(_),
            ) => Ok(ValueType::Integer),
            Expression::Digital(digital) => Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "{} has no value in analog code; read it in a digital or event context \
                     instead.",
                    digital.described()
                )),
                digital.span(),
            ))),
            Expression::Number(number) => Ok(if Self::integer_literal_value(number).is_some() {
                ValueType::Integer
            } else {
                ValueType::Real
            }),
            Expression::StringLit(_) => Ok(ValueType::String),
            Expression::NullArgument(span) => Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(
                    "An empty argument is allowed only as the zero list of zi_zp, zi_zd, \
                     laplace_zp or laplace_zd."
                        .into(),
                ),
                *span,
            ))),
            Expression::Identifier(ident) => {
                if self.parameter_arrays.contains(&ident.name) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Parameter array '{}' cannot be used as a single value; index one \
                             element.",
                            ident.name
                        )),
                        ident.span,
                    )));
                }
                if let Some(sym) = self.symbols.lookup(&ident.name) {
                    Ok(sym.value_type)
                } else if ident.name == "inf" {
                    // Keep arithmetic on an infinite range endpoint real.
                    // Unknown would adopt the integer type of `2` in `2*inf`.
                    Ok(ValueType::Real)
                } else if let Some(base) = self.array_element_owner(&ident.name)
                    && let Some(sym) = self.symbols.lookup(base)
                {
                    // Array element slot (`arr[k]`): typed like the array
                    Ok(sym.value_type)
                } else {
                    Ok(ValueType::Unknown)
                }
            }
            Expression::BranchAccess(_) => Ok(ValueType::NatureAccess),
            Expression::SystemFunction(f) if matches!(f.name.as_str(), "$rtoi" | "$clog2") => {
                Ok(ValueType::Integer)
            }
            Expression::SystemFunction(_) => Ok(ValueType::Real),
            Expression::Call(call) => {
                // A conditional containing an output argument chooses its
                // temporary's type before the function body is expanded.
                if let Some(function) = self.user_function_for_call(call) {
                    Ok(Self::value_type_for_var_type(function.return_type))
                } else if call.name == "analysis" {
                    // This variadic intrinsic has no fixed-arity registration.
                    Ok(ValueType::Integer)
                } else if let Some(sig) = self.functions.get(&call.name) {
                    Ok(sig.return_type)
                } else if crate::expr_converter::LOWERED_CALL_NAMES.contains(&call.name.as_str()) {
                    // Every built-in the converter lowers is real-valued
                    // (`analysis` is typed above). Unknown would take the
                    // integer type of `3` in `3*transition(...)` and make the
                    // product an integer multiply.
                    Ok(ValueType::Real)
                } else {
                    Ok(ValueType::Unknown)
                }
            }
            Expression::Unary(_) | Expression::Binary(_) | Expression::Conditional(_) => {
                unreachable!("operator types use the iterative inference path")
            }
            Expression::ArrayAccess(a) => {
                if let Some(sym) = self.symbols.lookup(a.array.trim_end()) {
                    Ok(sym.value_type)
                } else {
                    Ok(ValueType::Unknown)
                }
            }
            Expression::ArrayLiteral(_) => Ok(ValueType::Unknown),
            Expression::AnalogOperator(_) => Ok(ValueType::Real),
            Expression::NoiseSource(_) => Ok(ValueType::Real),
        }
    }

    fn validate_integer_operator_operand(
        operand_type: ValueType,
        context: &str,
        span: Span,
    ) -> CompileResult<()> {
        if matches!(
            operand_type,
            ValueType::Integer | ValueType::Boolean | ValueType::Unknown | ValueType::Error
        ) {
            return Ok(());
        }
        Err(CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::TypeMismatch {
                expected: "integer".into(),
                found: operand_type.to_string(),
                context: context.into(),
            },
            span,
        )))
    }

    fn validate_integer_operator_expression(
        &mut self,
        expression: &Expression,
        context: &str,
    ) -> bool {
        match self.infer_type(expression) {
            Ok(operand_type) => {
                match Self::validate_integer_operator_operand(
                    operand_type,
                    context,
                    expression.span(),
                ) {
                    Ok(()) => true,
                    Err(CompileError::Semantic(error)) => {
                        self.errors.push(error);
                        false
                    }
                    Err(error) => {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(error.to_string()),
                            expression.span(),
                        );
                        false
                    }
                }
            }
            Err(CompileError::Semantic(error)) => {
                self.errors.push(error);
                false
            }
            Err(error) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(error.to_string()),
                    expression.span(),
                );
                false
            }
        }
    }

    /// Constant evaluation against parameter defaults. Suitable only for
    /// compile-time diagnostics (range checks on declared defaults):
    /// instances may override parameters.
    fn eval_const(&self, expr: &Expression) -> Option<f64> {
        self.eval_const_value(expr).map(ConstantValue::as_f64)
    }

    fn eval_const_value(&self, expr: &Expression) -> Option<ConstantValue> {
        Self::eval_const_typed(expr, &self.param_consts, Some(self))
    }

    /// Whether an expression is fixed for the duration of an analysis.
    /// Model parameters may differ between instances, but each resolved
    /// parameter value is constant while that instance is evaluated, so it is
    /// legal as an analog-operator control expression even though it is not
    /// safe for compile-time code-shape folding.
    fn expression_is_simulation_invariant(&self, expr: &Expression) -> bool {
        self.varying_operand(expr).is_none()
    }

    /// Defaults are examples, not proofs. Only an instance-independent
    /// condition can make an arm unreachable in every legal configuration.
    fn varying_operand(&self, expr: &Expression) -> Option<Span> {
        let fixed = match expr {
            Expression::Number(_) => true,
            Expression::Identifier(id) => {
                id.name == "inf"
                    || self.invariant_consts.contains_key(&id.name)
                    || self
                        .symbols
                        .lookup(&id.name)
                        .is_some_and(|s| s.kind == SymbolKind::Parameter)
            }
            Expression::Unary(unary) => return self.varying_operand(&unary.operand),
            Expression::Binary(binary) => {
                return self
                    .varying_operand(&binary.left)
                    .or_else(|| self.varying_operand(&binary.right));
            }
            Expression::Conditional(c) => {
                let mut arm = c;
                loop {
                    if let Some(condition) = self.eval_const_invariant_value(&arm.condition) {
                        if condition.is_truthy() {
                            return self.varying_operand(&arm.then_expr);
                        }
                    } else if let Some(span) = self
                        .varying_operand(&arm.condition)
                        .or_else(|| self.varying_operand(&arm.then_expr))
                    {
                        return Some(span);
                    }
                    match &*arm.else_expr {
                        Expression::Conditional(next) => arm = next,
                        tail => return self.varying_operand(tail),
                    }
                }
            }
            Expression::Call(call)
                if DigitalMathFunction::from_ams_name(&call.name)
                    .is_some_and(|function| function.arity() == call.args.len()) =>
            {
                return call
                    .args
                    .iter()
                    .find_map(|argument| self.varying_operand(argument));
            }
            // Physical analysis selection is fixed across its solver phases.
            // IC, static, nodeset, and step-event queries may change within it.
            // Unknown literal queries are consistently false.
            Expression::Call(call) if call.name == "analysis" && !call.args.is_empty() => {
                call.args.iter().all(|argument| {
                    matches!(argument, Expression::StringLit(value)
                    if !matches!(
                        rspice_veriloga_runtime::analysis_query_id(&value.value),
                        Some(4 | 5 | 7..=9)
                    ))
                })
            }
            // Connectivity is fixed when an instance is elaborated. Compact
            // models use it together with model selectors to choose which
            // terminal owns a thermal `ddt`; that choice cannot change during
            // Newton or between accepted transient steps.
            Expression::SystemFunction(function)
                if function.name.eq_ignore_ascii_case("$port_connected")
                    && function.args.len() == 1 =>
            {
                matches!(
                    &function.args[0],
                    Expression::Identifier(identifier)
                        if self.symbols.lookup(&identifier.name).is_some_and(|symbol| {
                            matches!(symbol.kind, SymbolKind::Port | SymbolKind::Node)
                        })
                )
            }
            _ => false,
        };
        (!fixed).then(|| expr.span())
    }

    /// Constant evaluation that only resolves instance-invariant values.
    /// Anything that shapes generated code (loop unrolling, repeat counts)
    /// must use this: folding a parameter's *default* would bake it in and
    /// break per-instance overrides.
    fn eval_const_invariant(&self, expr: &Expression) -> Option<f64> {
        self.eval_const_invariant_value(expr)
            .map(ConstantValue::as_f64)
    }

    fn eval_const_invariant_value(&self, expr: &Expression) -> Option<ConstantValue> {
        Self::eval_const_typed(expr, &self.invariant_consts, Some(self))
    }

    pub(crate) fn exact_const_i64(value: f64) -> Option<i64> {
        (value.is_finite()
            && value.fract() == 0.0
            && value >= i64::MIN as f64
            && value < 9_223_372_036_854_775_808.0)
            .then_some(value as i64)
    }

    fn integer_literal_value(number: &NumberLit) -> Option<i64> {
        parse_integer_literal(number.raw.as_str()).ok().flatten()
    }

    fn constant_for_declared_type(
        value: ConstantValue,
        declared_type: ParamType,
    ) -> Option<ConstantValue> {
        match declared_type {
            ParamType::Real => Some(ConstantValue::Real(value.as_f64())),
            ParamType::Integer => real_to_integer(value.as_f64())
                .ok()
                .map(|value| ConstantValue::Integer(i64::from(value))),
            ParamType::String => None,
        }
    }

    fn constant_integer(value: ConstantValue) -> Option<i64> {
        match value {
            ConstantValue::Integer(value) => Some(value),
            ConstantValue::Real(_) => None,
        }
    }

    fn constant_add(left: ConstantValue, right: ConstantValue) -> Option<ConstantValue> {
        match (left, right) {
            (ConstantValue::Integer(left), ConstantValue::Integer(right)) => {
                left.checked_add(right).map(ConstantValue::Integer)
            }
            _ => Some(ConstantValue::Real(left.as_f64() + right.as_f64())),
        }
    }

    fn constant_sub(left: ConstantValue, right: ConstantValue) -> Option<ConstantValue> {
        match (left, right) {
            (ConstantValue::Integer(left), ConstantValue::Integer(right)) => {
                left.checked_sub(right).map(ConstantValue::Integer)
            }
            _ => Some(ConstantValue::Real(left.as_f64() - right.as_f64())),
        }
    }

    fn constant_mul(left: ConstantValue, right: ConstantValue) -> Option<ConstantValue> {
        match (left, right) {
            (ConstantValue::Integer(left), ConstantValue::Integer(right)) => {
                left.checked_mul(right).map(ConstantValue::Integer)
            }
            _ => Some(ConstantValue::Real(left.as_f64() * right.as_f64())),
        }
    }

    fn constant_div(left: ConstantValue, right: ConstantValue) -> Option<ConstantValue> {
        match (left, right) {
            (ConstantValue::Integer(left), ConstantValue::Integer(right)) => {
                left.checked_div(right).map(ConstantValue::Integer)
            }
            _ => Some(ConstantValue::Real(left.as_f64() / right.as_f64())),
        }
    }

    fn constant_mod(left: ConstantValue, right: ConstantValue) -> Option<ConstantValue> {
        match (left, right) {
            (ConstantValue::Integer(left), ConstantValue::Integer(right)) => {
                left.checked_rem(right).map(ConstantValue::Integer)
            }
            _ => Some(ConstantValue::Real(left.as_f64() % right.as_f64())),
        }
    }

    fn constant_pow(left: ConstantValue, right: ConstantValue) -> Option<ConstantValue> {
        match (left, right) {
            (ConstantValue::Integer(left), ConstantValue::Integer(right)) => {
                let exponent = u32::try_from(right).ok()?;
                left.checked_pow(exponent).map(ConstantValue::Integer)
            }
            _ => Some(ConstantValue::Real(left.as_f64().va_powf(right.as_f64()))),
        }
    }

    fn constant_min(left: ConstantValue, right: ConstantValue) -> ConstantValue {
        if left.is_real() || right.is_real() {
            ConstantValue::Real(left.as_f64().min(right.as_f64()))
        } else {
            ConstantValue::Integer(
                Self::constant_integer(left)
                    .expect("integer checked")
                    .min(Self::constant_integer(right).expect("integer checked")),
            )
        }
    }

    fn constant_max(left: ConstantValue, right: ConstantValue) -> ConstantValue {
        if left.is_real() || right.is_real() {
            ConstantValue::Real(left.as_f64().max(right.as_f64()))
        } else {
            ConstantValue::Integer(
                Self::constant_integer(left)
                    .expect("integer checked")
                    .max(Self::constant_integer(right).expect("integer checked")),
            )
        }
    }

    fn eval_const_value_with(
        expr: &Expression,
        env: &HashMap<SmolStr, ConstantValue>,
    ) -> Option<ConstantValue> {
        Self::eval_const_typed(expr, env, None)
    }

    fn eval_const_typed(
        expr: &Expression,
        env: &HashMap<SmolStr, ConstantValue>,
        analyzer: Option<&Self>,
    ) -> Option<ConstantValue> {
        let eval = |e: &Expression| Self::eval_const_typed(e, env, analyzer);
        match expr {
            Expression::Number(number) => Some(
                Self::integer_literal_value(number)
                    .map(ConstantValue::Integer)
                    .unwrap_or(ConstantValue::Real(number.value)),
            ),
            Expression::Unary(u) => {
                let v = eval(&u.operand)?;
                Some(match u.op {
                    UnaryOp::ArrayIndex { lower, len } => {
                        let offset = match v {
                            ConstantValue::Integer(value) => {
                                crate::array_index::checked_integer_array_slot(
                                    value,
                                    0,
                                    len as usize,
                                    lower,
                                )
                            }
                            ConstantValue::Real(value) => crate::array_index::checked_array_slot(
                                value,
                                0,
                                len as usize,
                                lower,
                            ),
                        }
                        .ok()?;
                        ConstantValue::Integer(offset as i64)
                    }
                    UnaryOp::ToReal => ConstantValue::Real(v.as_f64()),
                    UnaryOp::ToInteger => {
                        ConstantValue::Integer(i64::from(real_to_integer(v.as_f64()).ok()?))
                    }
                    UnaryOp::Neg => match v {
                        ConstantValue::Integer(value) => {
                            ConstantValue::Integer(value.checked_neg()?)
                        }
                        ConstantValue::Real(value) => ConstantValue::Real(-value),
                    },
                    UnaryOp::Pos => v,
                    UnaryOp::Not => ConstantValue::Integer(i64::from(!v.is_truthy())),
                    UnaryOp::BitNot => ConstantValue::Integer(i64::from(
                        !i32::try_from(Self::constant_integer(v)?).ok()?,
                    )),
                })
            }
            Expression::Binary(b) => {
                let l = eval(&b.left)?;
                if ((b.op == BinaryOp::And && !l.is_truthy())
                    || (b.op == BinaryOp::Or && l.is_truthy()))
                    && analyzer.is_none_or(|a| {
                        a.logical_pass(expr, LogicalPass::Lower) != LogicalPass::Preserve
                    })
                {
                    return Some(ConstantValue::Integer(i64::from(l.is_truthy())));
                }
                let r = eval(&b.right)?;
                Some(match b.op {
                    BinaryOp::CheckedValue | BinaryOp::DiscreteValue => return None,
                    BinaryOp::IntAdd
                    | BinaryOp::IntSub
                    | BinaryOp::IntMul
                    | BinaryOp::IntDiv
                    | BinaryOp::IntMod
                    | BinaryOp::IntPow => ConstantValue::Integer(
                        crate::integer_runtime::integer_arithmetic(
                            b.op.integer_arithmetic()?,
                            l.as_f64(),
                            r.as_f64(),
                        )
                        .ok()? as i64,
                    ),
                    BinaryOp::Add => Self::constant_add(l, r)?,
                    BinaryOp::Sub => Self::constant_sub(l, r)?,
                    BinaryOp::Mul => Self::constant_mul(l, r)?,
                    BinaryOp::Div => Self::constant_div(l, r)?,
                    BinaryOp::Mod => Self::constant_mod(l, r)?,
                    BinaryOp::Pow => Self::constant_pow(l, r)?,
                    BinaryOp::Eq => ConstantValue::Integer(i64::from(
                        l.numeric_order(r) == Some(Ordering::Equal),
                    )),
                    BinaryOp::Ne => ConstantValue::Integer(i64::from(
                        l.numeric_order(r) != Some(Ordering::Equal),
                    )),
                    BinaryOp::Lt => ConstantValue::Integer(i64::from(
                        l.numeric_order(r) == Some(Ordering::Less),
                    )),
                    BinaryOp::Le => ConstantValue::Integer(i64::from(matches!(
                        l.numeric_order(r),
                        Some(Ordering::Less | Ordering::Equal)
                    ))),
                    BinaryOp::Gt => ConstantValue::Integer(i64::from(
                        l.numeric_order(r) == Some(Ordering::Greater),
                    )),
                    BinaryOp::Ge => ConstantValue::Integer(i64::from(matches!(
                        l.numeric_order(r),
                        Some(Ordering::Greater | Ordering::Equal)
                    ))),
                    BinaryOp::And => {
                        ConstantValue::Integer(i64::from(l.is_truthy() && r.is_truthy()))
                    }
                    BinaryOp::Or => {
                        ConstantValue::Integer(i64::from(l.is_truthy() || r.is_truthy()))
                    }
                    BinaryOp::Shl => {
                        let value = integer_binary(
                            IntegerBinaryOperation::Shl,
                            Self::constant_integer(l)? as f64,
                            Self::constant_integer(r)? as f64,
                        )
                        .ok()?;
                        ConstantValue::Integer(i64::from(real_to_integer(value).ok()?))
                    }
                    BinaryOp::Shr => {
                        let value = integer_binary(
                            IntegerBinaryOperation::Shr,
                            Self::constant_integer(l)? as f64,
                            Self::constant_integer(r)? as f64,
                        )
                        .ok()?;
                        ConstantValue::Integer(i64::from(real_to_integer(value).ok()?))
                    }
                    BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                        let operation = match b.op {
                            BinaryOp::BitAnd => IntegerBinaryOperation::BitAnd,
                            BinaryOp::BitOr => IntegerBinaryOperation::BitOr,
                            BinaryOp::BitXor => IntegerBinaryOperation::BitXor,
                            _ => unreachable!("bitwise branch only receives bitwise operators"),
                        };
                        let value = integer_binary(
                            operation,
                            Self::constant_integer(l)? as f64,
                            Self::constant_integer(r)? as f64,
                        )
                        .ok()?;
                        ConstantValue::Integer(i64::from(real_to_integer(value).ok()?))
                    }
                })
            }
            Expression::Conditional(c) => {
                // Only execute the chosen value, but both arms determine its
                // type. In particular a following division must see a real
                // numerator even when the chosen literal was integral.
                let mut conditional = c;
                let value = loop {
                    if eval(&conditional.condition)?.is_truthy() {
                        break eval(&conditional.then_expr)?;
                    }
                    match &*conditional.else_expr {
                        Expression::Conditional(next) => conditional = next,
                        tail => break eval(tail)?,
                    }
                };
                if matches!(value, ConstantValue::Real(_)) {
                    return Some(value);
                }
                let ty = Self::infer_type_with(expr, analyzer, |leaf| {
                    // An override can change a parameter's value but never
                    // its declared type, even in a skipped arm.
                    if let Some(analyzer) = analyzer {
                        return analyzer.infer_non_operator_type(leaf);
                    }
                    Ok(match leaf {
                        Expression::Number(n) if Self::integer_literal_value(n).is_some() => {
                            ValueType::Integer
                        }
                        Expression::Identifier(id) if id.name != "inf" => match env.get(&id.name) {
                            Some(ConstantValue::Integer(_)) => ValueType::Integer,
                            Some(ConstantValue::Real(_)) => ValueType::Real,
                            None => ValueType::Unknown,
                        },
                        Expression::SystemFunction(f)
                            if matches!(f.name.as_str(), "$rtoi" | "$clog2") =>
                        {
                            ValueType::Integer
                        }
                        Expression::Call(call) if call.name == "analysis" => ValueType::Integer,
                        _ => ValueType::Real,
                    })
                })
                .ok()?;
                Some(if ty == ValueType::Real {
                    ConstantValue::Real(value.as_f64())
                } else {
                    value
                })
            }
            Expression::Call(call) => {
                // Use the same arities and portable scalar math as constant
                // calls in digital expressions. Preserve integral overloads.
                let function = DigitalMathFunction::from_ams_name(&call.name)?;
                if call.args.len() != function.arity() {
                    return None;
                }
                let x = eval(&call.args[0])?;
                if let Some(second) = call.args.get(1) {
                    let y = eval(second)?;
                    return Some(match function {
                        DigitalMathFunction::Min => Self::constant_min(x, y),
                        DigitalMathFunction::Max => Self::constant_max(x, y),
                        _ => ConstantValue::Real(function.apply(&[x.as_f64(), y.as_f64()])),
                    });
                }
                if let (DigitalMathFunction::Abs, ConstantValue::Integer(value)) = (function, x) {
                    return Some(ConstantValue::Integer(value.checked_abs()?));
                }
                Some(ConstantValue::Real(function.apply(&[x.as_f64()])))
            }
            Expression::Identifier(ident) => match ident.name.as_str() {
                "inf" => Some(ConstantValue::Real(f64::INFINITY)),
                name => env.get(name).copied(),
            },
            _ => None,
        }
    }

    /// Compatibility entry point for hierarchy elaboration, whose resolved
    /// scalar vector is still represented as `f64`. Literal arithmetic keeps
    /// its source type; resolved identifiers are real until the hierarchy
    /// parameter vector gains explicit type metadata.
    fn eval_const_with(expr: &Expression, env: &HashMap<SmolStr, f64>) -> Option<f64> {
        let typed_env = env
            .iter()
            .map(|(name, value)| (name.clone(), ConstantValue::Real(*value)))
            .collect();
        Self::eval_const_value_with(expr, &typed_env).map(ConstantValue::as_f64)
    }

    /// Instance inputs are available to defaults. Bounds and tolerances read
    /// the finalized parameter vector. None of these phases has a solution.
    fn invalid_setup_dependency(expression: &Expression, allow_instance: bool) -> Option<Span> {
        let mut invalid = None;
        visit_expression(expression, &mut |expr| {
            if invalid.is_some() {
                return;
            }
            let rejected = match expr {
                Expression::BranchAccess(_) | Expression::NoiseSource(_) => true,
                Expression::Call(call) => matches!(call.name.as_str(), "analysis" | "$analysis"),
                Expression::SystemFunction(function) => {
                    !allow_instance
                        || matches!(
                            function.name.as_str(),
                            "$analysis" | "$abstime" | "$realtime"
                        )
                }
                _ => false,
            };
            if rejected {
                invalid = Some(expr.span());
            }
        });
        invalid
    }

    /// Reject invalid arithmetic before a NaN can enter two copies of a
    /// range and fail IR equality. Explicit infinity remains a legal endpoint.
    fn check_range_arithmetic(
        &self,
        parameter: &ParameterDecl,
        range: &ParameterRange,
        names: &HashSet<SmolStr>,
    ) -> CompileResult<()> {
        for (label, expression) in range
            .bounds
            .iter()
            .flat_map(|bound| {
                [
                    ("lower range bound", bound.lower.as_ref()),
                    ("upper range bound", bound.upper.as_ref()),
                ]
            })
            .chain(range.exclude.iter().map(|e| ("excluded value", Some(e))))
        {
            let Some(expr) = expression else { continue };
            if Self::references_identifiers(expr, names) {
                if let Some(span) = Self::invalid_setup_dependency(expr, false) {
                    return Err(SemanticError::new(
                        SemanticErrorKind::InvalidExpression(format!(
                            "The {label} of parameter '{}' may read only parameters and pure arithmetic. Capture instance inputs in a parameter first.",
                            parameter.name
                        )),
                        span,
                    ).into());
                }
                // Instance setup checks computed bounds after applying overrides.
                continue;
            }
            let Some(value) = self.eval_const(expr) else {
                continue;
            };
            if value.is_finite() {
                continue;
            }
            let mut endpoint = expr;
            while let Expression::Unary(unary) = endpoint
                && matches!(unary.op, UnaryOp::Pos | UnaryOp::Neg)
            {
                endpoint = &unary.operand;
            }
            if matches!(endpoint, Expression::Identifier(id) if id.name == "inf") {
                continue;
            }
            let operation = match endpoint {
                Expression::Call(call) => call.name.as_str(),
                Expression::Binary(b) if matches!(b.op, BinaryOp::Div | BinaryOp::IntDiv) => {
                    "division"
                }
                _ => "arithmetic",
            };
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!(
                    "parameter '{}' range {operation} produced a non-finite value ({value})",
                    parameter.name
                )),
                expr.span(),
            )));
        }
        Ok(())
    }

    /// A range endpoint or exclusion is a numeric expression, independent
    /// of the storage width of the parameter under test.
    fn normalize_range_operands(&self, range: &mut ParameterRange) -> CompileResult<()> {
        let operands = range
            .bounds
            .iter_mut()
            .flat_map(|bound| [bound.lower.as_mut(), bound.upper.as_mut()])
            .flatten()
            .chain(&mut range.exclude);
        for value in operands {
            let sized = self.size_analog_operands(value, ValueType::Real);
            *value = self.normalize_integer_expression(sized.as_ref().unwrap_or(value))?;
        }
        Ok(())
    }

    fn parse_range(
        &self,
        range: &ParameterRange,
        param_names: &std::collections::HashSet<SmolStr>,
    ) -> TypedParameterRange {
        // Bounds that directly reference another parameter remain dynamic;
        // they must be checked against the final instance parameter vector.
        let fold = |e: &Expression| -> Option<f64> {
            if Self::references_identifiers(e, param_names) {
                None
            } else {
                self.eval_const(e)
            }
        };
        let computed = |expression: &Expression| {
            (Self::references_identifiers(expression, param_names)
                && Self::direct_parameter_reference(expression, param_names).is_none())
            .then(|| expression.clone())
        };

        // Keep the compact single-range path for ordinary declarations.
        // With interval exclusions or a union, retain the entire set. Even a
        // direct parameter reference is an expression in that representation.
        use crate::types::{NumericInterval, RangeEndpoint};
        let bound = range
            .bounds
            .first()
            .filter(|b| range.bounds.len() == 1 && !b.excluded);
        let endpoint = |expr: &Option<Expression>| match expr {
            None => RangeEndpoint::Unbounded,
            Some(e) => fold(e).map_or_else(
                || RangeEndpoint::Expression(e.clone()),
                RangeEndpoint::Constant,
            ),
        };
        let intervals = if bound.is_some() {
            Vec::new()
        } else {
            range
                .bounds
                .iter()
                .map(|b| NumericInterval {
                    lower: endpoint(&b.lower),
                    upper: endpoint(&b.upper),
                    lower_exclusive: !b.lower_inclusive,
                    upper_exclusive: !b.upper_inclusive,
                    excluded: b.excluded,
                })
                .collect()
        };
        let lower = bound.and_then(|bound| bound.lower.as_ref());
        let upper = bound.and_then(|bound| bound.upper.as_ref());
        TypedParameterRange {
            intervals,
            min: lower.and_then(fold),
            max: upper.and_then(fold),
            min_parameter: lower
                .and_then(|expression| Self::direct_parameter_reference(expression, param_names)),
            max_parameter: upper
                .and_then(|expression| Self::direct_parameter_reference(expression, param_names)),
            min_expression: lower.and_then(computed),
            max_expression: upper.and_then(computed),
            min_exclusive: bound.is_some_and(|bound| !bound.lower_inclusive),
            max_exclusive: bound.is_some_and(|bound| !bound.upper_inclusive),
            exclude: range.exclude.iter().filter_map(fold).collect(),
            exclude_parameters: range
                .exclude
                .iter()
                .filter_map(|expression| Self::direct_parameter_reference(expression, param_names))
                .collect(),
            exclude_expressions: range.exclude.iter().filter_map(computed).collect(),
        }
    }

    /// How deeply the analysis is nested as a statement starts.
    fn statement_state(&self) -> StatementState {
        StatementState {
            guards: self.guard_stack.len(),
            regions: self.region_stack.len(),
            substitutions: self.subst_stack.len(),
            shadows: self.array_bound_shadows.len(),
            scopes: self.symbols.depth(),
            initial_step_guards: self.unfiltered_initial_step_guards.len(),
            operator_guard_depth: self.dynamic_analog_operator_guard_depth,
            runtime_loop_depth: self.runtime_loop_depth,
            event_depth: self.assignment_events.event_depth,
            operand_depth: self.assignment_events.operand_depth,
        }
    }

    /// Return the analysis to the depth `state` saved, after a statement
    /// that stopped part way.
    fn restore_statement_state(&mut self, state: StatementState) {
        self.guard_stack.truncate(state.guards);
        self.region_stack.truncate(state.regions);
        self.subst_stack.truncate(state.substitutions);
        self.array_bound_shadows.truncate(state.shadows);
        while self.symbols.depth() > state.scopes {
            self.symbols.exit_scope();
        }
        self.unfiltered_initial_step_guards
            .truncate(state.initial_step_guards);
        self.dynamic_analog_operator_guard_depth = state.operator_guard_depth;
        self.runtime_loop_depth = state.runtime_loop_depth;
        if state.runtime_loop_depth == 0 {
            self.loop_contributions = None;
        }
        self.assignment_events.event_depth = state.event_depth;
        self.assignment_events.operand_depth = state.operand_depth;
    }

    /// Keep a statement's mistakes with the module's others, once each; a
    /// failure that is not a mistake in the source ends the analysis.
    fn note_statement_error(&mut self, error: CompileError) -> CompileResult<()> {
        match error {
            CompileError::Semantic(error) => {
                if !self
                    .errors
                    .iter()
                    .any(|seen| seen.span == error.span && seen.kind.code() == error.kind.code())
                {
                    self.errors.push(error);
                }
                Ok(())
            }
            CompileError::Multiple(errors) => errors
                .into_iter()
                .try_for_each(|error| self.note_statement_error(error)),
            other => Err(other),
        }
    }

    fn record_error_at(&mut self, kind: SemanticErrorKind, span: Span) {
        self.errors.push(SemanticError::new(kind, span));
    }

    /// Validate the declaration-only portion of a public parameter array.
    /// Bounds remain symbolic in analyzed output: instance overrides of an
    /// earlier scalar parameter may change the eventual shape. This pass only
    /// proves that resolving those bounds later is deterministic and numeric.
    /// Expand retained replication only for language constructs whose result
    /// is an unpacked assignment-pattern value. The source AST is never
    /// mutated; analyzed/canonical metadata receives a bounded materialized
    /// clone. A complete sizing pass runs before any expanded vector is
    /// allocated, including checked multiplication for nested replication.
    fn materialize_replication_expression(
        &self,
        expression: &Expression,
        max_elements_per_pattern: usize,
        max_work: usize,
        owner: &str,
        require_instance_invariant_count: bool,
    ) -> CompileResult<Expression> {
        let Expression::ArrayLiteral(array) = expression else {
            return Ok(expression.clone());
        };
        self.measure_replication_array(
            array,
            max_elements_per_pattern,
            max_work,
            owner,
            require_instance_invariant_count,
            0,
        )?;
        Ok(Expression::ArrayLiteral(self.build_materialized_array(
            array,
            owner,
            require_instance_invariant_count,
        )?))
    }

    fn replication_count(
        &self,
        replication: &ReplicationExpr,
        owner: &str,
        require_instance_invariant_count: bool,
    ) -> CompileResult<u64> {
        let value = if require_instance_invariant_count {
            self.eval_const_invariant_value(&replication.count)
        } else {
            self.eval_const_value(&replication.count)
        };
        let count = match value {
            Some(ConstantValue::Integer(value)) => value,
            Some(ConstantValue::Real(value)) => {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The replication count of {owner} must be an integer constant, but it is \
                         the real value {value}."
                    )),
                    replication.count.span(),
                )));
            }
            None => {
                let requirement = if require_instance_invariant_count {
                    "an instance-invariant integer constant expression (overridable parameters cannot determine executable operand shape)"
                } else {
                    "an integer constant expression"
                };
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The replication count of {owner} must be {requirement}."
                    )),
                    replication.count.span(),
                )));
            }
        };
        if count < 0 {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!(
                    "The replication count of {owner} cannot be negative, but it is {count}."
                )),
                replication.count.span(),
            )));
        }
        u64::try_from(count).map_err(|_| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!(
                    "The replication count {count} of {owner} is too large for this computer."
                )),
                replication.count.span(),
            ))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_replication_array(
        &self,
        array: &ArrayLiteralExpr,
        max_elements_per_pattern: usize,
        max_work: usize,
        owner: &str,
        require_instance_invariant_count: bool,
        depth: usize,
    ) -> CompileResult<(usize, usize)> {
        if depth >= MAX_REPLICATION_NESTING {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "{owner} replication nesting exceeds the safety limit of {MAX_REPLICATION_NESTING}"
                )),
                array.span,
            )));
        }
        let (elements, work) = self.measure_replication_elements(
            &array.elements,
            max_elements_per_pattern,
            max_work,
            owner,
            require_instance_invariant_count,
            depth,
        )?;
        if elements > max_elements_per_pattern {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "{owner} writes out {elements} elements in one dimension of an assignment pattern, but holds at most {max_elements_per_pattern}"
                )),
                array.span,
            )));
        }
        if work > max_work {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "{owner} has replications that write out {work} items, more than the {max_work} it can hold; write the value with fewer repeats"
                )),
                array.span,
            )));
        }
        Ok((elements, work))
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_replication_elements(
        &self,
        elements: &[ArrayLiteralElement],
        max_elements_per_pattern: usize,
        max_work: usize,
        owner: &str,
        require_instance_invariant_count: bool,
        depth: usize,
    ) -> CompileResult<(usize, usize)> {
        if depth >= MAX_REPLICATION_NESTING {
            let span = elements
                .first()
                .map(ArrayLiteralElement::span)
                .unwrap_or_else(|| Span::new(crate::source::SourceId::new(0), 0, 0));
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "{owner} replication nesting exceeds the safety limit of {MAX_REPLICATION_NESTING}"
                )),
                span,
            )));
        }
        let mut output_len = 0_usize;
        let mut work = 0_usize;
        for element in elements {
            let (element_len, element_work, span) = match element {
                ArrayLiteralElement::Value(Expression::ArrayLiteral(nested)) => {
                    let (_, nested_work) = self.measure_replication_array(
                        nested,
                        max_elements_per_pattern,
                        max_work,
                        owner,
                        require_instance_invariant_count,
                        depth + 1,
                    )?;
                    (1, nested_work.checked_add(1), nested.span)
                }
                ArrayLiteralElement::Value(expression) => (1, Some(1), expression.span()),
                ArrayLiteralElement::Replication(replication) => {
                    if replication.elements.is_empty() {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidExpression(format!(
                                "A replication in {owner} must hold at least one element."
                            )),
                            replication.span,
                        )));
                    }
                    let count = self.replication_count(
                        replication,
                        owner,
                        require_instance_invariant_count,
                    )?;
                    let (body_len, body_work) = self.measure_replication_elements(
                        &replication.elements,
                        max_elements_per_pattern,
                        max_work,
                        owner,
                        require_instance_invariant_count,
                        depth + 1,
                    )?;
                    let expanded_len = count
                        .checked_mul(u64::try_from(body_len).map_err(|_| {
                            CompileError::Semantic(SemanticError::new(
                                SemanticErrorKind::InvalidExpression(format!(
                                    "The replication in {owner} is too long for this computer to \
                                     count."
                                )),
                                replication.span,
                            ))
                        })?)
                        .ok_or_else(|| {
                            CompileError::Semantic(SemanticError::new(
                                SemanticErrorKind::InvalidExpression(format!(
                                    "The replication in {owner} gives more elements than this \
                                     computer can count."
                                )),
                                replication.span,
                            ))
                        })?;
                    let expanded_work = count
                        .checked_mul(u64::try_from(body_work).map_err(|_| {
                            CompileError::Semantic(SemanticError::new(
                                SemanticErrorKind::InvalidExpression(format!(
                                    "The replication in {owner} is too large for this computer to \
                                     expand."
                                )),
                                replication.span,
                            ))
                        })?)
                        .ok_or_else(|| {
                            CompileError::Semantic(SemanticError::new(
                                SemanticErrorKind::InvalidExpression(format!(
                                    "The replication in {owner} is too large for this computer to \
                                     expand."
                                )),
                                replication.span,
                            ))
                        })?;
                    if expanded_len > max_elements_per_pattern as u64 {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::UnsupportedFeature(format!(
                                "{owner} writes out {expanded_len} elements in one dimension of an assignment pattern, but holds at most {max_elements_per_pattern}"
                            )),
                            replication.span,
                        )));
                    }
                    if expanded_work > max_work as u64 {
                        return Err(CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::UnsupportedFeature(format!(
                                "{owner} has replications that write out {expanded_work} items, more than the {max_work} it can hold; write the value with fewer repeats"
                            )),
                            replication.span,
                        )));
                    }
                    (
                        usize::try_from(expanded_len).map_err(|_| {
                            CompileError::Semantic(SemanticError::new(
                                SemanticErrorKind::InvalidExpression(format!(
                                    "The replication in {owner} gives {expanded_len} elements, \
                                     more than this computer can hold."
                                )),
                                replication.span,
                            ))
                        })?,
                        usize::try_from(expanded_work).ok(),
                        replication.span,
                    )
                }
            };
            let element_work = element_work.ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The replication in {owner} is too large for this computer to expand."
                    )),
                    span,
                ))
            })?;
            output_len = output_len.checked_add(element_len).ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The replication in {owner} gives more elements than this computer can \
                         count."
                    )),
                    span,
                ))
            })?;
            work = work.checked_add(element_work).ok_or_else(|| {
                CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The replication in {owner} is too large for this computer to expand."
                    )),
                    span,
                ))
            })?;
            if output_len > max_elements_per_pattern {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "{owner} writes out {output_len} elements in one dimension of an assignment pattern, but holds at most {max_elements_per_pattern}"
                    )),
                    span,
                )));
            }
            if work > max_work {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "{owner} has replications that write out more than the {max_work} items it can hold; write the value with fewer repeats"
                    )),
                    span,
                )));
            }
        }
        Ok((output_len, work))
    }

    fn build_materialized_array(
        &self,
        array: &ArrayLiteralExpr,
        owner: &str,
        require_instance_invariant_count: bool,
    ) -> CompileResult<ArrayLiteralExpr> {
        let elements = self.build_materialized_elements(
            &array.elements,
            owner,
            require_instance_invariant_count,
        )?;
        Ok(ArrayLiteralExpr {
            elements,
            keys: array.keys.clone(),
            assignment_pattern: array.assignment_pattern,
            span: array.span,
        })
    }

    fn build_materialized_elements(
        &self,
        elements: &[ArrayLiteralElement],
        owner: &str,
        require_instance_invariant_count: bool,
    ) -> CompileResult<Vec<ArrayLiteralElement>> {
        let mut materialized = Vec::new();
        for element in elements {
            match element {
                ArrayLiteralElement::Value(Expression::ArrayLiteral(nested)) => {
                    materialized.push(ArrayLiteralElement::Value(Expression::ArrayLiteral(
                        self.build_materialized_array(
                            nested,
                            owner,
                            require_instance_invariant_count,
                        )?,
                    )));
                }
                ArrayLiteralElement::Value(expression) => {
                    materialized.push(ArrayLiteralElement::Value(expression.clone()));
                }
                ArrayLiteralElement::Replication(replication) => {
                    let count = self.replication_count(
                        replication,
                        owner,
                        require_instance_invariant_count,
                    )?;
                    // A parameter array keeps its materialized elements, so even
                    // counts that leave its total extent unchanged can move a
                    // different initializer into a selected slot. Keep these
                    // inputs alongside other selectors fixed by elaboration.
                    if !require_instance_invariant_count
                        && !matches!(*replication.count, Expression::Number(_))
                    {
                        self.physical_selectors
                            .borrow_mut()
                            .push((*replication.count).clone());
                    }
                    let count = usize::try_from(count).map_err(|_| {
                        CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidExpression(format!(
                                "The replication count of {owner} is too large for this computer."
                            )),
                            replication.span,
                        ))
                    })?;
                    let body = self.build_materialized_elements(
                        &replication.elements,
                        owner,
                        require_instance_invariant_count,
                    )?;
                    let additional = count.checked_mul(body.len()).ok_or_else(|| {
                        CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::InvalidExpression(format!(
                                "The replication in {owner} gives more elements than this computer \
                                 can count."
                            )),
                            replication.span,
                        ))
                    })?;
                    materialized.try_reserve(additional).map_err(|_| {
                        CompileError::Semantic(SemanticError::new(
                            SemanticErrorKind::UnsupportedFeature(format!(
                                "The replication in {owner} needs storage for {additional} \
                                 elements, which could not be found; use a smaller count."
                            )),
                            replication.span,
                        ))
                    })?;
                    for _ in 0..count {
                        materialized.extend(body.iter().cloned());
                    }
                }
            }
        }
        Ok(materialized)
    }

    /// Only an earlier, validated numeric parameter can defer the value
    /// of an array element. A default reading e.g. `$temperature` has no
    /// declaration-time number. Array dimensions still require constants.
    fn array_needs_instance_value(&self, expression: &Expression) -> bool {
        let mut deferred = false;
        crate::ast::visit_expression_while(expression, &mut |value| {
            if let Expression::Identifier(id) = value {
                deferred = !self.param_consts.contains_key(&id.name)
                    && self.exact_parameter_constants.is_given(&id.name).is_none()
                    && self.symbols.lookup(&id.name).is_some_and(|symbol| {
                        symbol.kind == SymbolKind::Parameter
                            && matches!(symbol.value_type, ValueType::Real | ValueType::Integer)
                    });
            }
            !deferred
        });
        deferred
    }

    /// Check every element of a parameter array against the array's range
    /// (LRM 2.4 section 3.4.2 lets an array declaration carry one, and each
    /// element must satisfy it). `value` is the value this elaboration gives
    /// the array, so an instance's override is checked as well. An element
    /// that reads another parameter has its value only once an instance sets
    /// that one, so it becomes a hidden scalar parameter in `computed`,
    /// checked with the instance's own. Without an explicit range an override
    /// can still make arithmetic nonfinite or an integer conversion overflow.
    fn check_parameter_array_values(
        &mut self,
        parameter: &ParameterDecl,
        value: Option<&Expression>,
        names: &HashSet<SmolStr>,
        computed: &mut Vec<AnalyzedParameter>,
    ) -> CompileResult<()> {
        let typed = if let Some(range) = &parameter.range {
            let ends_are_constant = range
                .bounds
                .iter()
                .flat_map(|bound| [bound.lower.as_ref(), bound.upper.as_ref()])
                .flatten()
                .chain(&range.exclude)
                .all(|end| {
                    !Self::references_identifiers(end, names) && self.eval_const(end).is_some()
                });
            if !ends_are_constant {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The range of parameter array '{}' must have constant ends; a range that \
                         reads other parameters is allowed only on a scalar parameter.",
                        parameter.name
                    )),
                    range.span,
                );
                return Ok(());
            }
            self.check_range_arithmetic(parameter, range, names)?;
            Some(self.parse_range(range, names))
        } else if value.is_some_and(|expr| Self::references_identifiers(expr, names)) {
            None
        } else {
            return Ok(());
        };
        let Some(Expression::ArrayLiteral(value)) = value else {
            return Ok(());
        };
        let bounds: Vec<Option<(f64, f64)>> = parameter
            .dimensions
            .iter()
            .map(|dimension| {
                self.eval_const(&dimension.start)
                    .zip(self.eval_const(&dimension.end))
            })
            .collect();
        // Private checks use the same cell spelling as the runtime array.
        // An escaped scalar parameter can legally be named \a[0] .
        let storage = self.array_storage_name(&parameter.name);
        let mut pending = vec![(storage.to_string(), 0, value)];
        while let Some((path, depth, literal)) = pending.pop() {
            for (position, element) in literal.elements.iter().enumerate() {
                let ArrayLiteralElement::Value(element) = element else {
                    continue;
                };
                let offset = position as f64;
                let index = match bounds.get(depth).copied().flatten() {
                    Some((start, end)) if end < start => start - offset,
                    Some((start, _)) => start + offset,
                    None => offset,
                };
                let name = format!("{path}[{index}]");
                // A bare scalar without bounds or a conversion has already
                // been checked. Replicating one needs no extra storage.
                if let Expression::ArrayLiteral(nested) = element {
                    pending.push((name, depth + 1, nested));
                } else if (typed.is_some() || !matches!(element, Expression::Identifier(_)))
                    && Self::references_identifiers(element, names)
                {
                    let value_type = match parameter.param_type {
                        ParamType::Integer => ValueType::Integer,
                        _ => ValueType::Real,
                    };
                    let (element, _) =
                        self.coerce_assignment_expression(element.clone(), value_type)?;
                    computed.push(AnalyzedParameter {
                        instance_string: None,
                        is_given: false,
                        name: name.into(),
                        is_public: false,
                        scope: ParameterScope::Instance,
                        also_model: false,
                        param_type: parameter.param_type,
                        value_type,
                        elaboration_value: None,
                        elaboration_given: None,
                        packed_bounds: None,
                        dimensions: Vec::new(),
                        default: None,
                        default_expr: Some(element),
                        range: typed.clone(),
                        units: None,
                        description: None,
                    });
                } else if let Some(typed) = &typed
                    && let Some(number) = self.eval_const(element)
                    && !typed.contains(number)
                {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "Element '{name}' is {number}, which is outside the array's range \
                             {typed}."
                        )),
                        element.span(),
                    );
                }
            }
        }
        Ok(())
    }

    fn validate_parameter_array_declaration(
        &mut self,
        parameter: &ParameterDecl,
        materialized_default: Option<&Expression>,
        parameter_index: usize,
        parameters: &[ParameterDecl],
        parameter_indices: &HashMap<SmolStr, usize>,
    ) {
        if !parameter.type_is_explicit {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Parameter array '{}' needs an explicit element type; declare it `integer` or \
                     `real`.",
                    parameter.name
                )),
                parameter.span,
            );
        }
        if parameter.default.is_none() {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "Parameter array '{}' needs a default value.",
                    parameter.name
                )),
                parameter.span,
            );
        }
        if parameter.param_type == ParamType::String {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Parameter array '{}' holds strings, which is not supported; a parameter array \
                     holds integers or reals.",
                    parameter.name
                )),
                parameter.span,
            );
        }
        if parameter.dimensions.len() > MAX_PARAMETER_ARRAY_RANK {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Parameter array '{}' has {} dimensions; RSpice reads parameter arrays of at \
                     most {} dimensions.",
                    parameter.name,
                    parameter.dimensions.len(),
                    MAX_PARAMETER_ARRAY_RANK
                )),
                parameter.span,
            );
        }

        let initializer = match materialized_default.or(parameter.default.as_ref()) {
            Some(Expression::ArrayLiteral(initializer)) if initializer.assignment_pattern => {
                Some(initializer)
            }
            Some(Expression::ArrayLiteral(initializer)) => {
                self.record_error_at(
                    SemanticErrorKind::TypeMismatch {
                        expected: "constant assignment pattern opened with `'{'".into(),
                        found: "concatenation opened with '{'".into(),
                        context: format!("default of parameter array '{}'", parameter.name),
                    },
                    initializer.span,
                );
                None
            }
            Some(other) => {
                self.record_error_at(
                    SemanticErrorKind::TypeMismatch {
                        expected: "constant assignment pattern".into(),
                        found: "scalar expression".into(),
                        context: format!("default of parameter array '{}'", parameter.name),
                    },
                    other.span(),
                );
                None
            }
            None => None,
        };

        for (dimension_index, dimension) in parameter.dimensions.iter().enumerate() {
            for (side, bound) in [("left", &dimension.start), ("right", &dimension.end)] {
                let owner = format!(
                    "{side} bound of dimension {} of parameter array '{}'",
                    dimension_index + 1,
                    parameter.name
                );
                if !self.validate_parameter_array_bound_expression(
                    bound,
                    &owner,
                    parameter_index,
                    parameters,
                    parameter_indices,
                ) {
                    continue;
                }

                match self.eval_const(bound) {
                    Some(value) if !value.is_finite() => {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "{owner} has the value {value}, which is not a finite number."
                            )),
                            bound.span(),
                        );
                    }
                    Some(value) if value.fract() != 0.0 => {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "{owner} has the value {value}, which is not a whole number."
                            )),
                            bound.span(),
                        );
                    }
                    Some(value)
                        if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0)
                            .contains(&value) =>
                    {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "{owner} has the value {value}, which does not fit a signed 64-bit \
                                 integer."
                            )),
                            bound.span(),
                        );
                    }
                    Some(_) => {}
                    None => self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "{owner} cannot be computed from the parameter defaults as a whole \
                             number."
                        )),
                        bound.span(),
                    ),
                }
            }
        }

        let constant_shape = self.resolve_parameter_array_default_shape(parameter);
        if let Some(initializer) = initializer {
            if parameter.param_type != ParamType::String {
                let owner = format!("default of parameter array '{}'", parameter.name);
                for element in &initializer.elements {
                    match element {
                        ArrayLiteralElement::Value(expression) => {
                            self.validate_parameter_array_initializer_elements(
                                expression,
                                parameter,
                                &owner,
                                parameter_index,
                                parameters,
                                parameter_indices,
                            );
                        }
                        ArrayLiteralElement::Replication(replication) => {
                            self.record_error_at(
                                SemanticErrorKind::InvalidExpression(format!(
                                    "{owner} holds a replication that did not expand; this is a \
                                     fault in RSpice, please report it with this file."
                                )),
                                replication.span,
                            );
                        }
                    }
                }
            }

            if let Some(shape) = constant_shape
                && let Err(detail) =
                    Self::validate_parameter_array_initializer_shape(initializer, &shape, 0)
            {
                self.record_error_at(
                    SemanticErrorKind::TypeMismatch {
                        expected: format!("rectangular assignment pattern with shape {shape:?}"),
                        found: detail,
                        context: format!("default of parameter array '{}'", parameter.name),
                    },
                    initializer.span,
                );
            }
        }
    }

    fn resolve_parameter_array_default_shape(
        &mut self,
        parameter: &ParameterDecl,
    ) -> Option<Vec<u64>> {
        if parameter.dimensions.len() > MAX_PARAMETER_ARRAY_RANK {
            return None;
        }

        let mut shape = Vec::with_capacity(parameter.dimensions.len());
        let mut total_elements = 1_u64;
        for (dimension_index, dimension) in parameter.dimensions.iter().enumerate() {
            let left = Self::exact_const_i64(self.eval_const(&dimension.start)?)?;
            let right = Self::exact_const_i64(self.eval_const(&dimension.end)?)?;
            let Some(extent) = left.abs_diff(right).checked_add(1) else {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "Dimension {} of parameter array '{}' is too large for this computer.",
                        dimension_index + 1,
                        parameter.name
                    )),
                    dimension.span,
                );
                return None;
            };
            let Some(next_total) = total_elements.checked_mul(extent) else {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "Parameter array '{}' has more elements than this computer can count.",
                        parameter.name
                    )),
                    parameter.span,
                );
                return None;
            };
            if next_total > max_array_elements() as u64 {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "Parameter array '{}' declares {next_total} elements, more than this computer's memory holds",
                        parameter.name
                    )),
                    parameter.span,
                );
                return None;
            }
            total_elements = next_total;
            shape.push(extent);
        }
        Some(shape)
    }

    fn validate_parameter_array_initializer_elements(
        &mut self,
        expression: &Expression,
        parameter: &ParameterDecl,
        owner: &str,
        parameter_index: usize,
        parameters: &[ParameterDecl],
        parameter_indices: &HashMap<SmolStr, usize>,
    ) -> bool {
        if let Expression::ArrayLiteral(array) = expression {
            return array.elements.iter().fold(true, |valid, element| {
                let element_valid = match element {
                    ArrayLiteralElement::Value(expression) => self
                        .validate_parameter_array_initializer_elements(
                            expression,
                            parameter,
                            owner,
                            parameter_index,
                            parameters,
                            parameter_indices,
                        ),
                    ArrayLiteralElement::Replication(replication) => {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "{owner} holds a replication that did not expand; this is a fault \
                                 in RSpice, please report it with this file."
                            )),
                            replication.span,
                        );
                        false
                    }
                };
                element_valid && valid
            });
        }

        let valid = self.validate_parameter_array_bound_expression(
            expression,
            owner,
            parameter_index,
            parameters,
            parameter_indices,
        );
        if !valid {
            return false;
        }

        let Some(value) = self.eval_const(expression) else {
            if self.array_needs_instance_value(expression) {
                return true;
            }
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "An element of {owner} cannot be computed from the parameter defaults."
                )),
                expression.span(),
            );
            return false;
        };
        if !value.is_finite() {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "An element of {owner} has the value {value}, which is not a finite number."
                )),
                expression.span(),
            );
            return false;
        }
        if parameter.param_type == ParamType::Integer && real_to_integer(value).is_err() {
            self.record_error_at(
                SemanticErrorKind::TypeMismatch {
                    expected: "32-bit integer array element".into(),
                    found: value.to_string(),
                    context: owner.into(),
                },
                expression.span(),
            );
            return false;
        }
        true
    }

    fn coerce_integer_parameter_array_default(
        &self,
        expression: Expression,
    ) -> CompileResult<Expression> {
        match expression {
            Expression::ArrayLiteral(mut array) => {
                for element in &mut array.elements {
                    if let ArrayLiteralElement::Value(value) = element {
                        *value = self.coerce_integer_parameter_array_default(value.clone())?;
                    }
                }
                Ok(Expression::ArrayLiteral(array))
            }
            value => self
                .coerce_assignment_expression(value, ValueType::Integer)
                .map(|(value, _)| value),
        }
    }

    fn validate_parameter_array_initializer_shape(
        initializer: &crate::ast::ArrayLiteralExpr,
        shape: &[u64],
        dimension: usize,
    ) -> Result<(), String> {
        let Some(&expected_len) = shape.get(dimension) else {
            return Err(format!(
                "nested assignment pattern extends beyond declared rank {}",
                shape.len()
            ));
        };
        if u64::try_from(initializer.elements.len()).ok() != Some(expected_len) {
            return Err(format!(
                "dimension {} has {} elements",
                dimension + 1,
                initializer.elements.len()
            ));
        }

        let is_leaf = dimension + 1 == shape.len();
        for element in &initializer.elements {
            match (is_leaf, element) {
                (_, ArrayLiteralElement::Replication(_)) => {
                    return Err(format!(
                        "dimension {} contains retained replication after the materialization boundary",
                        dimension + 1
                    ));
                }
                (true, ArrayLiteralElement::Value(Expression::ArrayLiteral(_))) => {
                    return Err(format!(
                        "dimension {} contains an unexpected nested pattern",
                        dimension + 1
                    ));
                }
                (false, ArrayLiteralElement::Value(Expression::ArrayLiteral(nested))) => {
                    if !nested.assignment_pattern {
                        return Err(format!(
                            "dimension {} contains a concatenation instead of an assignment pattern",
                            dimension + 1
                        ));
                    }
                    Self::validate_parameter_array_initializer_shape(nested, shape, dimension + 1)?;
                }
                (false, ArrayLiteralElement::Value(_)) => {
                    return Err(format!(
                        "dimension {} contains a scalar before the final dimension",
                        dimension + 1
                    ));
                }
                (true, ArrayLiteralElement::Value(_)) => {}
            }
        }
        Ok(())
    }

    /// Return true when `expression` belongs to the numeric constant-expression
    /// subset used by parameter-array bounds. Diagnostics identify the first
    /// invalid leaf so malformed shapes cannot degrade into an unresolved
    /// runtime expression.
    fn validate_parameter_array_bound_expression(
        &mut self,
        expression: &Expression,
        owner: &str,
        parameter_index: usize,
        parameters: &[ParameterDecl],
        parameter_indices: &HashMap<SmolStr, usize>,
    ) -> bool {
        let validate_child = |this: &mut Self, child: &Expression| {
            this.validate_parameter_array_bound_expression(
                child,
                owner,
                parameter_index,
                parameters,
                parameter_indices,
            )
        };

        match expression {
            Expression::Number(_) => true,
            Expression::Digital(digital) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "{owner} reads {}, which has no value in analog code.",
                        digital.described()
                    )),
                    digital.span(),
                );
                false
            }
            Expression::Identifier(identifier) if identifier.name == "inf" => true,
            Expression::Identifier(identifier) => {
                let Some(&referenced_index) = parameter_indices.get(&identifier.name) else {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "{owner} reads '{}', which is not declared.",
                            identifier.name
                        )),
                        identifier.span,
                    );
                    return false;
                };
                let referenced = &parameters[referenced_index];
                if referenced_index == parameter_index {
                    self.record_error_at(
                        SemanticErrorKind::CircularDependency(format!(
                            "{owner} references parameter '{}' itself",
                            parameters[parameter_index].name
                        )),
                        identifier.span,
                    );
                    false
                } else if referenced_index > parameter_index {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "{owner} reads parameter '{}', which is declared later; the bounds of \
                             a parameter array may read only scalar parameters declared before it.",
                            referenced.name
                        )),
                        identifier.span,
                    );
                    false
                } else if !referenced.dimensions.is_empty() {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "{owner} reads parameter array '{}'; the bounds of a parameter array \
                             may read only scalar parameters declared before it.",
                            referenced.name
                        )),
                        identifier.span,
                    );
                    false
                } else if referenced.param_type == ParamType::String {
                    self.record_error_at(
                        SemanticErrorKind::TypeMismatch {
                            expected: "previously declared numeric scalar parameter".into(),
                            found: format!("string parameter '{}'", referenced.name),
                            context: owner.into(),
                        },
                        identifier.span,
                    );
                    false
                } else {
                    true
                }
            }
            Expression::Unary(unary) => {
                let child = validate_child(self, &unary.operand);
                let operand = unary.op != UnaryOp::BitNot
                    || self.validate_integer_operator_expression(
                        &unary.operand,
                        "operand of bitwise complement",
                    );
                child && operand
            }
            Expression::Binary(binary) => {
                let left = validate_child(self, &binary.left);
                let right = validate_child(self, &binary.right);
                let operands = if matches!(
                    binary.op,
                    BinaryOp::BitAnd
                        | BinaryOp::BitOr
                        | BinaryOp::BitXor
                        | BinaryOp::Shl
                        | BinaryOp::Shr
                ) {
                    let left_type = self.validate_integer_operator_expression(
                        &binary.left,
                        "left operand of bitwise or shift operator",
                    );
                    let right_type = self.validate_integer_operator_expression(
                        &binary.right,
                        "right operand of bitwise or shift operator",
                    );
                    left_type && right_type
                } else {
                    true
                };
                left && right && operands
            }
            Expression::Conditional(conditional) => {
                // Visit every child so a failure does not hide later diagnostics.
                let mut valid = true;
                for operand in conditional.operands() {
                    valid &= validate_child(self, operand);
                }
                valid
            }
            Expression::Call(call) => {
                let expected_arity =
                    DigitalMathFunction::from_ams_name(&call.name).map(DigitalMathFunction::arity);
                let Some(expected_arity) = expected_arity else {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "{owner} calls function '{}', which is not a constant function.",
                            call.name
                        )),
                        call.span,
                    );
                    return false;
                };
                if call.args.len() != expected_arity {
                    self.record_error_at(
                        SemanticErrorKind::ArgumentCountMismatch {
                            name: call.name.to_string(),
                            expected: expected_arity.to_string(),
                            got: call.args.len(),
                        },
                        call.span,
                    );
                    return false;
                }
                let mut valid = true;
                for argument in &call.args {
                    valid &= validate_child(self, argument);
                }
                valid
            }
            Expression::StringLit(string) => {
                self.record_error_at(
                    SemanticErrorKind::TypeMismatch {
                        expected: "numeric constant expression".into(),
                        found: "string literal".into(),
                        context: owner.into(),
                    },
                    string.span,
                );
                false
            }
            Expression::ArrayAccess(access) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "{owner} indexes array '{}'; the bounds of a parameter array may read only \
                         scalar parameters declared before it.",
                        access.array
                    )),
                    access.span,
                );
                false
            }
            Expression::ArrayLiteral(array) => {
                self.record_error_at(
                    SemanticErrorKind::TypeMismatch {
                        expected: "numeric constant expression".into(),
                        found: "array literal".into(),
                        context: owner.into(),
                    },
                    array.span,
                );
                false
            }
            Expression::SystemFunction(function) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "{owner} calls system function '{}', which does not give a constant.",
                        function.name
                    )),
                    function.span,
                );
                false
            }
            Expression::NullArgument(span) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!("{owner} has an empty argument.")),
                    *span,
                );
                false
            }
            Expression::BranchAccess(access) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "{owner} reads a branch, which has no constant value."
                    )),
                    access.span(),
                );
                false
            }
            Expression::AnalogOperator(operator) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "{owner} holds an analog operator, which has no constant value."
                    )),
                    operator.span(),
                );
                false
            }
            Expression::NoiseSource(noise) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "{owner} holds a noise source, which has no constant value."
                    )),
                    noise.span(),
                );
                false
            }
        }
    }

    // Strict limexp is an analog operator. Setup expressions run outside
    // Newton iteration, and constant folding them would select the legacy
    // linear tail before the analog-operator placement checks can run.
    fn check_setup_limexp(&self, expression: &Expression) -> CompileResult<()> {
        let mut invalid = None;
        visit_expression(expression, &mut |expr| {
            if let Expression::Call(call) = expr
                && call.name == "limexp"
                && self.user_function_for_call(call).is_none()
            {
                invalid.get_or_insert(call.span);
            }
        });
        if let Some(span) = invalid {
            return Err(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(
                    "limexp requires analog iteration in strict mode. Use exp in a parameter \
                     value or range, or move limexp to the analog process."
                        .into(),
                ),
                span,
            )
            .into());
        }
        Ok(())
    }

    fn check_parameter_limexp(&self, parameter: &ParameterDecl) -> CompileResult<()> {
        if let Some(value) = &parameter.default {
            self.check_setup_limexp(value)?;
        }
        if let Some(range) = &parameter.packed_range {
            self.check_setup_limexp(&range.msb)?;
            self.check_setup_limexp(&range.lsb)?;
        }
        for dimension in &parameter.dimensions {
            self.check_setup_limexp(&dimension.start)?;
            self.check_setup_limexp(&dimension.end)?;
        }
        if let Some(range) = &parameter.range {
            for bound in &range.bounds {
                for value in bound.lower.iter().chain(&bound.upper) {
                    self.check_setup_limexp(value)?;
                }
            }
            for value in &range.exclude {
                self.check_setup_limexp(value)?;
            }
        }
        Ok(())
    }

    /// Verilog-AMS 2023 section 3.4 permits a parameter initializer to read
    /// only parameters declared before it. Enforce that language rule here,
    /// before symbolic defaults reach any backend, so composite forward and
    /// cyclic references cannot acquire order-dependent values.
    fn validate_parameter_default_dependencies(
        &mut self,
        parameters: &[&ParameterDecl],
        aliases: &[AliasParamDecl],
        indices: &HashMap<SmolStr, usize>,
        public_names: &HashSet<SmolStr>,
    ) {
        // External SPICE parameter names and the generated `$param_given`
        // resolver are intentionally case-insensitive. Reject collisions up
        // front: otherwise the backend's sorted lookup table would pick one
        // declaration nondeterministically. Aliases resolve to their exact,
        // case-sensitive Verilog-A target.
        //
        // A name spelled identically twice is a duplicate declaration, not a
        // case collision. The symbol table reports that by name, so leave it
        // to that diagnostic rather than end analysis here with a message
        // claiming `res` conflicts "case-insensitively" with `res`.
        let mut param_given_indices: std::collections::HashMap<String, (usize, SmolStr)> =
            std::collections::HashMap::new();
        let mut spellings = HashSet::new();
        for (index, parameter) in parameters.iter().enumerate() {
            if !public_names.contains(&parameter.name) || !spellings.insert(parameter.name.as_str())
            {
                continue;
            }
            Self::insert_external_parameter_name(
                &mut param_given_indices,
                parameter.name.as_str(),
                parameter.name.as_str(),
                index,
                parameter.span,
                &mut self.errors,
            );
        }
        for alias in aliases {
            let Some(&target) = indices.get(&alias.target) else {
                continue;
            };
            if !spellings.insert(alias.alias.as_str()) {
                continue;
            }
            Self::insert_external_parameter_name(
                &mut param_given_indices,
                alias.alias.as_str(),
                parameters[target].name.as_str(),
                target,
                alias.span,
                &mut self.errors,
            );
        }

        for (index, parameter) in parameters.iter().enumerate() {
            let Some(default) = &parameter.default else {
                continue;
            };
            // A name that is no parameter, net or other declaration used to
            // reach code generation ("Unknown identifier: zz").
            // A system function's name arguments (`$param_given(ALIAS)`,
            // `$port_connected(p)`) are resolved by that function.
            let mut named_arguments = HashSet::new();
            visit_expression(default, &mut |expression| {
                if let Expression::SystemFunction(function) = expression {
                    named_arguments.extend(function.args.iter().filter_map(|argument| {
                        matches!(argument, Expression::Identifier(_)).then(|| argument.span())
                    }));
                } else if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = expression
                    && let Some(name) = cast.type_name(self.sv_types.as_deref())
                {
                    named_arguments.insert(name.span);
                }
            });
            let mut undeclared = Vec::new();
            crate::ast::visit_expression_while(default, &mut |expression| {
                // The digital type environment checks object names in a
                // `$bits` operand, including nested arithmetic and casts.
                if matches!(expression, Expression::SystemFunction(f) if f.is_object_query()) {
                    return false;
                }
                if let Expression::Identifier(identifier) = expression
                    && !named_arguments.contains(&identifier.span)
                    && !indices.contains_key(&identifier.name)
                    && !self.identifier_resolves(&identifier.name)
                {
                    undeclared.push((identifier.name.clone(), identifier.span));
                }
                true
            });
            for (name, span) in undeclared {
                self.record_unresolved_name(SemanticErrorKind::UndeclaredSymbol { name }, span);
            }
            let mut references = Vec::new();
            Self::collect_parameter_identifier_references(
                default,
                indices,
                &param_given_indices,
                &mut references,
            );
            let mut reported = std::collections::HashSet::new();
            for (referenced_index, referenced, span) in references {
                if !reported.insert(referenced_index) {
                    continue;
                }
                if referenced_index == index {
                    self.record_error_at(
                        SemanticErrorKind::CircularDependency(format!(
                            "default of parameter '{}' references itself",
                            parameter.name
                        )),
                        span,
                    );
                } else if referenced_index > index {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "The default of parameter '{}' reads parameter '{}', which is declared \
                             later; a default may read only parameters declared before it, so move \
                             the declaration.",
                            parameter.name, referenced
                        )),
                        span,
                    );
                }
            }
        }
    }

    fn insert_external_parameter_name(
        names: &mut std::collections::HashMap<String, (usize, SmolStr)>,
        name: &str,
        canonical_name: &str,
        index: usize,
        span: Span,
        errors: &mut Vec<SemanticError>,
    ) {
        let folded = name.to_ascii_lowercase();
        if let Some((_, first_name)) = names.get(&folded) {
            errors.push(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "parameter name '{name}' differs from '{first_name}' only in letter case, \
                     which a netlist does not tell apart; rename one of them"
                )),
                span,
            ));
            return;
        }
        names.insert(folded, (index, canonical_name.into()));
    }

    fn collect_parameter_identifier_references<'a>(
        expression: &'a Expression,
        parameter_indices: &std::collections::HashMap<SmolStr, usize>,
        param_given_indices: &std::collections::HashMap<String, (usize, SmolStr)>,
        references: &mut Vec<(usize, SmolStr, Span)>,
    ) {
        match expression {
            Expression::Identifier(identifier) => {
                if let Some(&index) = parameter_indices.get(&identifier.name) {
                    references.push((index, identifier.name.clone(), identifier.span));
                }
            }
            Expression::Digital(digital) => {
                if let Some(name) = digital.base_name()
                    && let Some(&index) = parameter_indices.get(name)
                {
                    references.push((index, name.clone(), digital.span()));
                }
                for child in digital.children() {
                    Self::collect_parameter_identifier_references(
                        child,
                        parameter_indices,
                        param_given_indices,
                        references,
                    );
                }
            }
            Expression::Binary(binary) => {
                Self::collect_parameter_identifier_references(
                    &binary.left,
                    parameter_indices,
                    param_given_indices,
                    references,
                );
                Self::collect_parameter_identifier_references(
                    &binary.right,
                    parameter_indices,
                    param_given_indices,
                    references,
                );
            }
            Expression::Unary(unary) => Self::collect_parameter_identifier_references(
                &unary.operand,
                parameter_indices,
                param_given_indices,
                references,
            ),
            Expression::Conditional(conditional) => {
                for operand in conditional.operands() {
                    Self::collect_parameter_identifier_references(
                        operand,
                        parameter_indices,
                        param_given_indices,
                        references,
                    );
                }
            }
            Expression::Call(call) => {
                for argument in &call.args {
                    Self::collect_parameter_identifier_references(
                        argument,
                        parameter_indices,
                        param_given_indices,
                        references,
                    );
                }
            }
            Expression::SystemFunction(function) => {
                if function.name.eq_ignore_ascii_case("$param_given")
                    || function.name.eq_ignore_ascii_case("param_given")
                {
                    if let [Expression::Identifier(identifier)] = function.args.as_slice()
                        && let Some((index, canonical)) =
                            param_given_indices.get(&identifier.name.to_ascii_lowercase())
                    {
                        references.push((*index, canonical.clone(), identifier.span));
                    }
                    return;
                }
                for argument in &function.args {
                    Self::collect_parameter_identifier_references(
                        argument,
                        parameter_indices,
                        param_given_indices,
                        references,
                    );
                }
            }
            Expression::ArrayAccess(access) => {
                if let Some(&index) = parameter_indices.get(&access.array) {
                    references.push((index, access.array.clone(), access.span));
                }
                for child in access.children() {
                    Self::collect_parameter_identifier_references(
                        child,
                        parameter_indices,
                        param_given_indices,
                        references,
                    );
                }
            }
            Expression::ArrayLiteral(array) => {
                for element in &array.elements {
                    Self::collect_array_element_parameter_identifier_references(
                        element,
                        parameter_indices,
                        param_given_indices,
                        references,
                    );
                }
            }
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::NullArgument(_)
            | Expression::BranchAccess(_)
            | Expression::AnalogOperator(_)
            | Expression::NoiseSource(_) => {}
        }
    }

    fn collect_array_element_parameter_identifier_references<'a>(
        element: &'a ArrayLiteralElement,
        parameter_indices: &HashMap<SmolStr, usize>,
        param_given_indices: &HashMap<String, (usize, SmolStr)>,
        references: &mut Vec<(usize, SmolStr, Span)>,
    ) {
        match element {
            ArrayLiteralElement::Value(expression) => {
                Self::collect_parameter_identifier_references(
                    expression,
                    parameter_indices,
                    param_given_indices,
                    references,
                );
            }
            ArrayLiteralElement::Replication(replication) => {
                Self::collect_parameter_identifier_references(
                    &replication.count,
                    parameter_indices,
                    param_given_indices,
                    references,
                );
                for element in &replication.elements {
                    Self::collect_array_element_parameter_identifier_references(
                        element,
                        parameter_indices,
                        param_given_indices,
                        references,
                    );
                }
            }
        }
    }

    /// Whether an expression references any identifier from the given set
    fn references_identifiers(
        expr: &Expression,
        names: &std::collections::HashSet<SmolStr>,
    ) -> bool {
        match expr {
            Expression::Identifier(id) => names.contains(&id.name),
            Expression::Digital(digital) => {
                digital.base_name().is_some_and(|name| names.contains(name))
                    || digital
                        .children()
                        .into_iter()
                        .any(|child| Self::references_identifiers(child, names))
            }
            Expression::Number(_) | Expression::StringLit(_) | Expression::NullArgument(_) => false,
            Expression::Binary(b) => {
                Self::references_identifiers(&b.left, names)
                    || Self::references_identifiers(&b.right, names)
            }
            Expression::Unary(u) => Self::references_identifiers(&u.operand, names),
            Expression::Conditional(c) => c
                .operands()
                .any(|operand| Self::references_identifiers(operand, names)),
            Expression::Call(call) => call
                .args
                .iter()
                .any(|a| Self::references_identifiers(a, names)),
            Expression::SystemFunction(f) => f
                .args
                .iter()
                .any(|a| Self::references_identifiers(a, names)),
            Expression::ArrayAccess(a) => {
                names.contains(&a.array)
                    || a.children()
                        .any(|child| Self::references_identifiers(child, names))
            }
            Expression::ArrayLiteral(a) => a
                .elements
                .iter()
                .any(|element| Self::array_element_references_identifiers(element, names)),
            Expression::BranchAccess(_)
            | Expression::AnalogOperator(_)
            | Expression::NoiseSource(_) => false,
        }
    }

    fn array_element_references_identifiers(
        element: &ArrayLiteralElement,
        names: &std::collections::HashSet<SmolStr>,
    ) -> bool {
        match element {
            ArrayLiteralElement::Value(expression) => {
                Self::references_identifiers(expression, names)
            }
            ArrayLiteralElement::Replication(replication) => {
                Self::references_identifiers(&replication.count, names)
                    || replication
                        .elements
                        .iter()
                        .any(|element| Self::array_element_references_identifiers(element, names))
            }
        }
    }

    /// Whether a model-parameter default reads a parameter that has no
    /// model-card storage. Ordinary Verilog-A identifiers resolve with exact
    /// case; `$param_given` follows the generated external lookup and accepts
    /// canonical names and aliases case-insensitively.
    fn references_parameter_without_model_storage(
        expr: &Expression,
        canonical_storage: &std::collections::HashMap<SmolStr, bool>,
        external_storage: &std::collections::HashMap<String, bool>,
    ) -> bool {
        match expr {
            Expression::Identifier(identifier) => canonical_storage
                .get(&identifier.name)
                .is_some_and(|has_model_storage| !has_model_storage),
            Expression::Digital(digital) => digital.children().into_iter().any(|child| {
                Self::references_parameter_without_model_storage(
                    child,
                    canonical_storage,
                    external_storage,
                )
            }),
            Expression::SystemFunction(function)
                if function.name.eq_ignore_ascii_case("$param_given")
                    || function.name.eq_ignore_ascii_case("param_given") =>
            {
                let [Expression::Identifier(identifier)] = function.args.as_slice() else {
                    return false;
                };
                external_storage
                    .get(&identifier.name.to_ascii_lowercase())
                    .is_some_and(|has_model_storage| !has_model_storage)
            }
            Expression::Binary(binary) => {
                Self::references_parameter_without_model_storage(
                    &binary.left,
                    canonical_storage,
                    external_storage,
                ) || Self::references_parameter_without_model_storage(
                    &binary.right,
                    canonical_storage,
                    external_storage,
                )
            }
            Expression::Unary(unary) => Self::references_parameter_without_model_storage(
                &unary.operand,
                canonical_storage,
                external_storage,
            ),
            Expression::Conditional(conditional) => conditional.operands().any(|operand| {
                Self::references_parameter_without_model_storage(
                    operand,
                    canonical_storage,
                    external_storage,
                )
            }),
            Expression::Call(call) => call.args.iter().any(|argument| {
                Self::references_parameter_without_model_storage(
                    argument,
                    canonical_storage,
                    external_storage,
                )
            }),
            Expression::SystemFunction(function) => function.args.iter().any(|argument| {
                Self::references_parameter_without_model_storage(
                    argument,
                    canonical_storage,
                    external_storage,
                )
            }),
            Expression::ArrayAccess(access) => {
                canonical_storage
                    .get(&access.array)
                    .is_some_and(|has_model_storage| !has_model_storage)
                    || access.children().any(|child| {
                        Self::references_parameter_without_model_storage(
                            child,
                            canonical_storage,
                            external_storage,
                        )
                    })
            }
            Expression::ArrayLiteral(array) => array.elements.iter().any(|element| {
                Self::array_element_references_parameter_without_model_storage(
                    element,
                    canonical_storage,
                    external_storage,
                )
            }),
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::NullArgument(_)
            | Expression::BranchAccess(_)
            | Expression::AnalogOperator(_)
            | Expression::NoiseSource(_) => false,
        }
    }

    fn array_element_references_parameter_without_model_storage(
        element: &ArrayLiteralElement,
        canonical_storage: &std::collections::HashMap<SmolStr, bool>,
        external_storage: &std::collections::HashMap<String, bool>,
    ) -> bool {
        match element {
            ArrayLiteralElement::Value(expression) => {
                Self::references_parameter_without_model_storage(
                    expression,
                    canonical_storage,
                    external_storage,
                )
            }
            ArrayLiteralElement::Replication(replication) => {
                Self::references_parameter_without_model_storage(
                    &replication.count,
                    canonical_storage,
                    external_storage,
                ) || replication.elements.iter().any(|element| {
                    Self::array_element_references_parameter_without_model_storage(
                        element,
                        canonical_storage,
                        external_storage,
                    )
                })
            }
        }
    }

    fn direct_parameter_reference(
        expression: &Expression,
        names: &std::collections::HashSet<SmolStr>,
    ) -> Option<SmolStr> {
        let Expression::Identifier(identifier) = expression else {
            return None;
        };
        names
            .contains(&identifier.name)
            .then(|| identifier.name.clone())
    }
}

/// Where to point a connect specification refusal that blames no one construct.
///
/// [`crate::connect::ConnectError::span`] is used on the variants that have
/// one construct to blame, but several — an ambiguous rule, an excluded pair —
/// are about a *relation* between two. The first connect construct in the file
/// is the honest fallback: it is the block the reader has to look at either
/// way, and it beats pointing at offset zero.
fn connect_rules_span(source: &SourceFile) -> Span {
    source
        .items
        .iter()
        .find_map(|item| match item {
            Item::ConnectRules(block) => Some(block.span),
            Item::ConnectModule(module) => Some(module.span),
            _ => None,
        })
        .unwrap_or(source.span)
}

fn is_global_ground_name(name: &str) -> bool {
    name == "0"
}

/// `absdelta` outside the event control of a digital process.
///
/// VAMS-2023 5.10.3.4 allows the function only in an `initial` or `always`
/// block: it observes its expression without forcing analog timesteps and
/// dates an event by interpolating between two solutions, where an analog
/// block, which runs only at solutions, has no statement to execute. The
/// grammar of A.6.5 lists it among the analog event functions, so the parse
/// succeeds and the rule is enforced here, by name, rather than reported as an
/// unknown function.
fn absdelta_outside_digital_event(span: Span, event: bool) -> CompileError {
    let site = if event {
        "an analog block's event control"
    } else {
        "an analog expression"
    };
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::InvalidAnalogOperator(format!(
            "absdelta in {site}: VAMS-2023 5.10.3.4 allows absdelta only as the event of an \
             initial or always block, because it dates events between analog solutions \
             without forcing a timestep; move the event into an always block, or use cross, \
             above or timer in the analog block"
        )),
        span,
    ))
}

/// `cross`, `above` and `timer` are analog event functions (Verilog-AMS LRM
/// 2.4 section 5.10.3): the grammar admits them only in an event expression,
/// not among the primaries (A.8.4), so they have no value to read.
fn analog_event_function_as_value(call: &CallExpr) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::InvalidAnalogOperator(analog_event_function_value_message(&call.name)),
        call.span,
    ))
}

/// The refusal of an analog event function read as a value, in an analog
/// or a discrete-domain expression alike.
fn analog_event_function_value_message(name: &str) -> String {
    format!(
        "{name}() used as a value: Verilog-AMS LRM 2.4 section 5.10.3 makes {name} an analog \
         event function, allowed only in an event expression @(...), and it has no value; \
         write @({name}(...)) before the statement the event runs"
    )
}

/// Coefficient argument roles and whether a null first vector denotes no zeros.
/// The caller supplies the normalized built-in name.
pub(crate) fn filter_vector_roles(normalized: &str) -> Option<(&'static str, &'static str, bool)> {
    Some(match normalized {
        "laplace_zp" | "zi_zp" => ("zeros", "poles", true),
        "laplace_zd" | "zi_zd" => ("zeros", "denominator", true),
        "laplace_np" | "zi_np" => ("numerator", "poles", false),
        "laplace_nd" | "zi_nd" => ("numerator", "denominator", false),
        _ => return None,
    })
}

fn is_zi_operator_name(name: &str) -> bool {
    ["zi_zp", "zi_zd", "zi_np", "zi_nd"]
        .iter()
        .any(|operator| name.eq_ignore_ascii_case(operator))
}

fn stateful_placement_error(operator: &str, context: &str, span: Span) -> SemanticError {
    SemanticError::new(
        SemanticErrorKind::InvalidAnalogOperator(format!(
            "'{operator}' analog operator must be evaluated on every Newton iteration and cannot appear {context} (VAMS 2.4 and 2023 section 4.5.15)"
        )),
        span,
    )
}

/// Canonical name of a source-level analog operator whose state must be
/// visited on every Newton iteration. Keep this list deliberately narrower
/// than the built-in-function registry: `ddx`, math, access, nature, and noise
/// calls are not stateful evaluation sites.
fn stateful_analog_operator_call_name(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "ddt" => "ddt",
        "idt" => "idt",
        "idtmod" => "idtmod",
        "absdelay" => "absdelay",
        "transition" => "transition",
        "slew" => "slew",
        "last_crossing" => "last_crossing",
        "laplace_zp" => "laplace_zp",
        "laplace_zd" => "laplace_zd",
        "laplace_np" => "laplace_np",
        "laplace_nd" => "laplace_nd",
        "zi_zp" => "zi_zp",
        "zi_zd" => "zi_zd",
        "zi_np" => "zi_np",
        "zi_nd" => "zi_nd",
        _ => return None,
    })
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests;
