//! Shared protocol between the control-session machine and its command host.
//!
//! The execution layer produces commands through this protocol and the engine
//! consumes them. Keeping the vocabulary below both sides prevents either one
//! from owning an interface the other must reach upward to use.

use crate::ComplexValue;
use crate::abort_signal::AbortSignal;
use crate::netlist::expr::ParamContext;

pub use crate::netlist::control_command::{ControlError, ControlErrorKind};

/// One command for the analysis/output host, after variable substitution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlCommand {
    pub line: usize,
    pub name: String,
    pub arguments: String,
}

/// Hosts may extend scalar evaluation with values from completed datasets.
/// Values must retain both components; real-only consumers validate them at
/// their command boundary rather than projecting an expression's real part.
/// Hosts must poll the abort signal during expression evaluation, including
/// user function calls, and return `ControlErrorKind::Aborted` on cancellation.
pub trait ControlScalarEvaluator {
    fn evaluate_scalar(
        &mut self,
        expression: &str,
        variables: &ParamContext,
        line: usize,
        abort: &dyn AbortSignal,
    ) -> Result<ComplexValue, ControlError>;

    /// `let name = expression`. Returns the scalar the session binds as a
    /// parameter, or `None` once a host that keeps vectors has bound `name`
    /// as one of its own. Hosts without vectors evaluate a scalar.
    fn evaluate_let(
        &mut self,
        _name: &str,
        expression: &str,
        variables: &ParamContext,
        line: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<ComplexValue>, ControlError> {
        self.evaluate_scalar(expression, variables, line, abort)
            .map(Some)
    }

    /// `let name[index] = expression` (ngspice frontend/com_let.c:115): the
    /// elements `index` selects of the existing vector `name` take the
    /// expression's values. Returns the scalar the session rebinds when
    /// `name` is a scalar `let`, else `None`. Hosts without vectors have no
    /// vector to index.
    fn evaluate_indexed_let(
        &mut self,
        _name: &str,
        _index: &str,
        _expression: &str,
        _variables: &ParamContext,
        line: usize,
        _abort: &dyn AbortSignal,
    ) -> Result<Option<ComplexValue>, ControlError> {
        Err(ControlError::new(
            line,
            ControlErrorKind::Host,
            "when creating a new vector, it cannot be indexed",
        ))
    }

    /// `$&name`: the words ngspice makes of the vector `name` (a `let`
    /// vector, a dataset's vector or an expression naming one), one per
    /// element, or `None` when the host keeps no such vector. Hosts without
    /// vectors keep none.
    fn vector_words(
        &mut self,
        _name: &str,
        _variables: &ParamContext,
        _line: usize,
        _abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<String>>, ControlError> {
        Ok(None)
    }

    /// `$name` of a variable the host defines rather than the script, such
    /// as ngspice's `curplot` (frontend/options.c:51 `cp_enqvar`): its words,
    /// none for a Boolean that is set, or `None` when the host defines no
    /// such variable.
    fn host_variable(&mut self, _name: &str) -> Option<Vec<String>> {
        None
    }
}
