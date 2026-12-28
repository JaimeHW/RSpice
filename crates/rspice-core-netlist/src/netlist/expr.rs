//! Expression evaluator for `.PARAM` statements and behavioral sources.
//!
//! Evaluation is complex-valued throughout so the same expressions serve AC
//! analysis; real-only callers use `eval_expression`.
//!
//! Supports arithmetic (`+ - * / **`), comparison and boolean operators,
//! parenthesized grouping, parameter substitution from a [`ParamContext`],
//! and roughly fifty built-in functions: transcendental and hyperbolic
//! functions and their inverses, rounding (`FLOOR`, `CEIL`, `ROUND`, `INT`,
//! `NINT`), complex accessors (`R`/`RE`, `IMG`, `PH`, `M`/`MAG`, `DB`),
//! conditionals (`IF`, `LIMIT`, `TABLE`), sign and step helpers (`SGN`,
//! `URAMP`, `U`, `U2`, `EQ0`, `GT0`, and the rest of the comparison family),
//! and the statistical generators `GAUSS`, `UNIF`, and `RAND`. Most accept
//! several spellings, so `ABS`, `M`, and `MAG` are one function.
//!
//! Two dialect-sensitive cases are worth knowing, since they change results
//! rather than raise errors:
//!
//! - `LOG` is the natural logarithm, except under
//!   [`crate::config::ExpressionDialect::Xyce`] where it is base 10. `LN` and
//!   `LOG10` are unambiguous and always mean what they say.
//! - `PH`/`PHASE` returns degrees, not radians.
//!
//! Submodules: `parser` and `types` build the AST, `eval` walks it, `context`
//! holds parameter scopes and the statistical generators' state, `behavioral`
//! adds the circuit probes and runtime quantities that behavioral sources
//! reference, and `api` is the public entry surface.

use crate::Value;
use std::collections::HashMap;

mod api;
mod behavioral;
mod context;
mod error;
mod eval;
mod model;
mod output_expression;
mod parameter_direction;
mod parser;
mod resolution;
mod scalar_direction;
mod types;

#[cfg(test)]
mod tests;

use parser::ExprParser;

#[doc(hidden)]
pub use api::{
    ParseExpressionWithAbortError, eval_expression_complex_with_abort,
    parse_control_expression_prefix_with_abort, parse_control_expression_with_abort,
    parse_expression_with_abort, parse_xyce_expression_with_abort,
};
pub(crate) use api::{
    ParseMemo, eval_expression_complex_with_probe_and_abort, needs_forward_reference_probe,
};
pub use api::{eval_expression, eval_expression_complex, parse_expression};
#[cfg(any(test, feature = "test-support"))]
pub use behavioral::finalize_parameter_expressions;
#[doc(hidden)]
pub use behavioral::{
    BehavioralPreparationError, draw_random_calls, expand_output_user_functions_with_abort,
    materialize_available_parameter_expressions_with_abort,
    prepare_behavioral_expression_with_abort,
};
pub(crate) use behavioral::{
    FunctionProbeOperands, draw_waiting_model_expression,
    finalize_parameter_expressions_with_abort,
    prepare_behavioral_expression_preserving_parameters_with_abort,
    prepare_behavioral_expression_preserving_spelling_with_abort, prepare_output_tree_with_abort,
    validate_prepared_behavioral_runtime_expression,
};
pub use behavioral::{
    ParameterCircuitProbe, ParameterCircuitProbeKind, RuntimeSpecialQuantity,
    behavioral_expression_references_runtime_quantity,
    behavioral_expression_references_unbound_frequency, expand_output_user_functions,
    materialize_available_parameter_expressions, parameter_expression_circuit_probe,
    prepare_behavioral_expression, runtime_special_quantity, validate_global_parameter_expressions,
    validate_parameter_expressions,
};
pub(crate) use context::{CapturedStatisticalParameter, MODEL_TEMPERATURE_PARAMETERS, splitmix64};
pub use context::{
    DEFAULT_RANDOM_SEED, FunctionDef, ParamContext, ParameterRedefinitionDiagnosticPolicy,
    ParameterRedefinitionPolicy, RandomState, StatisticalParamMode,
};
#[doc(hidden)]
pub use context::{ParameterReach, ParameterReachSite, ReachedSourceSpec};
pub use error::ExprError;
#[doc(hidden)]
pub use eval::{
    ExpressionEvaluationError, PreparedExpression, evaluate_complex_raw,
    evaluate_complex_with_functions_and_abort, normalize_xyce_expression_component,
    normalize_xyce_expression_result, observe_xyce_substitutions,
};
pub(crate) use eval::{PreparedProgress, draws_random_sample, fixed_stream_steps};
pub use eval::{evaluate, evaluate_complex};
pub(crate) use model::evaluate_instance_expression;
#[doc(hidden)]
pub use model::{
    ModelEvaluationContext, ModelNominalTemperature, resolve_real_instance_expressions,
    set_model_temperature_scalars,
};
pub use num_complex::Complex64 as ComplexValue;
#[doc(hidden)]
pub use output_expression::{FunctionInstance, OutputExpression, OutputExpressionError};
#[doc(hidden)]
pub use parameter_direction::ComplexDirection;
#[doc(hidden)]
pub use resolution::ParameterResolutionError;
pub(crate) use resolution::{ParameterEnvironment, ParameterResolver};
pub use types::{BinOpKind, Expr, UnaryOpKind, is_real};
pub(crate) use types::{ensure_stack_safe_level, require_real};
