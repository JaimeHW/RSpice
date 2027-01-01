//! Calculator Abstract Syntax Tree (AST)
//!
//! Defines the structure of expressions for the waveform calculator.
//! Supports scalars, waveform references, and algebraic operations.

use serde::{Deserialize, Serialize};

/// Expression node in the AST
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CalculatorExpr {
    /// Numeric literal (scalar)
    Number(f64),
    /// Waveform reference (signal name, optional file/run ID)
    /// Format: V("node"), I("dev"), v("/sub/node"), etc.
    WaveformRef {
        signal: String,
        /// Optional dataset/run identifier (e.g., "tran-001")
        dataset: Option<String>,
    },
    /// Binary operation
    BinaryOp {
        op: BinaryOp,
        left: Box<CalculatorExpr>,
        right: Box<CalculatorExpr>,
    },
    /// Unary operation
    UnaryOp {
        op: UnaryOp,
        operand: Box<CalculatorExpr>,
    },
    /// Function call
    FunctionCall {
        name: String,
        args: Vec<CalculatorExpr>,
    },
    /// Constant (TIME, FREQ)
    Constant(CalculatorConstant),
    /// A quoted option word a measurement function reads, in lower case:
    /// an edge type (`"rising"`, `"falling"`, `"either"`), a pulse level
    /// (`"high"`, `"low"`) or a bandwidth shape (`"low"`, `"high"`,
    /// `"band"`). Only those words are options; any other quoted text still
    /// names a signal.
    Keyword(String),
}

/// Binary operators
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Add, // +
    Sub, // -
    Mul, // *
    Div, // /
    Pow, // ^ or **
    /// The comparisons, which read 1 where they hold and 0 where they do not.
    Lt, // <
    Gt,  // >
    Le,  // <=
    Ge,  // >=
    Eq,  // ==
    Ne,  // !=
}

impl BinaryOp {
    /// Whether the operator compares its operands rather than combining them.
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Lt | Self::Gt | Self::Le | Self::Ge | Self::Eq | Self::Ne
        )
    }
}

/// Unary operators
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg, // -
}

/// Simulation constants
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalculatorConstant {
    Time,
    Frequency,
    /// Where a cursor of the A/B pair stands on the x-axis: `xA` or `xB`.
    Cursor(Cursor),
    /// A placed marker's X or Y, by the name the cursor table gives it:
    /// `m1.x`, `M1.y`.
    Marker(MarkerReading),
}

/// One coordinate of a placed marker, as an expression names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerReading {
    /// The number the marker is shown by: 1 for M1.
    pub number: u64,
    pub axis: MarkerAxis,
}

/// Which coordinate of a marker an expression reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkerAxis {
    X,
    Y,
}

impl MarkerReading {
    /// The reading `name` spells: `m` or `M`, the marker's number, a point,
    /// then `x` or `y`. `None` for any other name.
    pub fn parse(name: &str) -> Option<Self> {
        let rest = name.strip_prefix(['m', 'M'])?;
        let (number, axis) = rest.split_once('.')?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let axis = match axis {
            "x" => MarkerAxis::X,
            "y" => MarkerAxis::Y,
            _ => return None,
        };
        Some(Self {
            number: number.parse().ok()?,
            axis,
        })
    }

    /// The name an expression reads it by.
    pub fn name(self) -> String {
        let axis = match self.axis {
            MarkerAxis::X => "x",
            MarkerAxis::Y => "y",
        };
        format!("M{}.{axis}", self.number)
    }
}

/// One cursor of the A/B pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cursor {
    A,
    B,
}

impl Cursor {
    /// The name an expression reads its position by.
    pub fn name(self) -> &'static str {
        match self {
            Self::A => "xA",
            Self::B => "xB",
        }
    }

    /// The letter the cursor is known by.
    pub fn letter(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}

impl CalculatorExpr {
    /// Every signal the expression reads, in the order it names them, each
    /// with the other run it reads it from, where it names one.
    #[must_use]
    pub fn signals(&self) -> Vec<(&str, Option<&str>)> {
        let mut signals = Vec::new();
        let mut pending = vec![self];
        while let Some(expr) = pending.pop() {
            match expr {
                Self::WaveformRef { signal, dataset } => {
                    signals.push((signal.as_str(), dataset.as_deref()));
                }
                Self::BinaryOp { left, right, .. } => {
                    pending.extend([right.as_ref(), left.as_ref()]);
                }
                Self::UnaryOp { operand, .. } => pending.push(operand),
                Self::FunctionCall { args, .. } => pending.extend(args.iter().rev()),
                Self::Number(_) | Self::Constant(_) | Self::Keyword(_) => {}
            }
        }
        signals
    }

    /// Helper to create a binary operation
    pub fn binary(op: BinaryOp, left: Self, right: Self) -> Self {
        Self::BinaryOp {
            op,
            left: Box::new(left),
            right: Box::new(right),
        }
    }

    /// Helper to create a unary operation
    pub fn unary(op: UnaryOp, operand: Self) -> Self {
        Self::UnaryOp {
            op,
            operand: Box::new(operand),
        }
    }

    /// Helper to create a function call
    pub fn func(name: &str, args: Vec<Self>) -> Self {
        Self::FunctionCall {
            name: name.to_string(),
            args,
        }
    }

    /// Helper to create a waveform reference
    pub fn wave(signal: &str) -> Self {
        Self::WaveformRef {
            signal: signal.to_string(),
            dataset: None,
        }
    }
}
