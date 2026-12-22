//! The words of a `.control` script: how a command line is read, and the
//! `pre_` commands that run before the circuit is loaded.

use super::expr::ExpressionEvaluationError;

pub mod preload;
pub mod shell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlErrorKind {
    Syntax,
    Expression,
    ResourceLimit,
    Aborted,
    Host,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlError {
    pub line: usize,
    pub kind: ControlErrorKind,
    pub message: String,
}

impl ControlError {
    #[doc(hidden)]
    pub fn evaluation(line: usize, error: ExpressionEvaluationError) -> Self {
        match error {
            ExpressionEvaluationError::Aborted => {
                Self::new(line, ControlErrorKind::Aborted, "control execution aborted")
            }
            ExpressionEvaluationError::Expression(error) => {
                Self::new(line, ControlErrorKind::Expression, error.to_string())
            }
        }
    }

    #[doc(hidden)]
    pub fn new(line: usize, kind: ControlErrorKind, message: impl Into<String>) -> Self {
        Self {
            line,
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "control line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ControlError {}
