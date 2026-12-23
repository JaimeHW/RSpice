//! Errors raised while parsing or evaluating an expression.
//!
//! [`ExprError`] covers both phases, since callers using the combined
//! `eval_expression` entry points cannot tell them apart anyway.

//=============================================================================
// Errors
//=============================================================================

/// What the text of an [`ExprError::InstanceFunction`] is told by.
const PER_INSTANCE: &str = "depends on the subcircuit instance";

/// Errors that can occur during expression parsing/evaluation
#[derive(Debug, Clone, PartialEq)]
pub enum ExprError {
    InvalidNumber(String),
    UnexpectedChar(char),
    MissingCloseParen,
    MissingCloseQuote,
    TrailingInput(String),
    UndefinedParam(String),
    UnknownFunction(String),
    /// A function that `.if` branches of the subcircuit being read define, so
    /// that each instance calls its own.
    InstanceFunction(String),
    WrongArgCount(String),
    InvalidArgument(String),
    DivisionByZero,
}

impl std::fmt::Display for ExprError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExprError::InvalidNumber(s) => write!(f, "Invalid number: {}", s),
            // The parser reports running out of input as a NUL character;
            // printing it put a raw control byte in the diagnostic (`{}`).
            ExprError::UnexpectedChar('\0') => write!(f, "Unexpected end of expression"),
            ExprError::UnexpectedChar(c) => write!(
                f,
                "Unexpected character: {}",
                crate::netlist::lexer::describe_character(*c)
            ),
            ExprError::MissingCloseParen => write!(f, "Missing closing parenthesis"),
            ExprError::MissingCloseQuote => write!(f, "Missing closing single quote"),
            ExprError::TrailingInput(s) => write!(f, "Trailing input: {}", s),
            ExprError::UndefinedParam(s) => write!(f, "Undefined parameter: {}", s),
            ExprError::UnknownFunction(s) => write!(f, "Unknown function: {}", s),
            ExprError::InstanceFunction(s) => write!(
                f,
                "The function {s} {PER_INSTANCE}, because an .if branch defines it"
            ),
            ExprError::WrongArgCount(s) => write!(f, "Wrong argument count for function: {}", s),
            ExprError::InvalidArgument(s) => write!(f, "Invalid argument: {}", s),
            ExprError::DivisionByZero => write!(f, "Division by zero"),
        }
    }
}

impl std::error::Error for ExprError {}

impl ExprError {
    /// Whether the expression reads something that can be known later, in the
    /// deck or in an instance, so that it is kept rather than refused.
    pub(crate) fn can_be_known_later(&self) -> bool {
        matches!(self, Self::UndefinedParam(_) | Self::InstanceFunction(_))
    }

    /// [`Self::can_be_known_later`] of the error that `text` tells of.
    pub(crate) fn text_can_be_known_later(text: &str) -> bool {
        text.contains("Undefined parameter") || text.contains(PER_INSTANCE)
    }
}
