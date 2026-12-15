//! Type System for Verilog-A/AMS
//!
//! Provides type representation, inference, and compatibility checking
//! following the Verilog-A LRM 2.4 type rules.

use smol_str::SmolStr;
use std::fmt;

/// Value types in Verilog-A
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueType {
    /// IEEE 754 double precision floating point
    Real,
    /// Signed 32-bit integer
    Integer,
    /// String literal
    String,
    /// Boolean (result of comparisons)
    Boolean,
    /// Nature access (V, I, etc.)
    NatureAccess,
    /// Void (for statements without value)
    Void,
    /// Type could not be determined
    Unknown,
    /// Type error occurred
    Error,
}

impl ValueType {
    /// Check if this type can be coerced to another
    pub fn can_coerce_to(&self, target: &ValueType) -> bool {
        if self == target {
            return true;
        }
        match (self, target) {
            // Integer can coerce to Real
            (ValueType::Integer, ValueType::Real) => true,
            // Reals round to nearest (exact halves away from zero) when
            // assigned to integer per LRM 4.2.1.1.
            (ValueType::Real, ValueType::Integer) => true,
            // Boolean can coerce to Integer (0/1) then to Real
            (ValueType::Boolean, ValueType::Integer) => true,
            (ValueType::Boolean, ValueType::Real) => true,
            // Branch quantities (V, I, ...) are real-valued
            (ValueType::NatureAccess, ValueType::Real) => true,
            (ValueType::NatureAccess, ValueType::Integer) => true,
            // Error and Unknown are compatible with anything
            (ValueType::Error, _) | (_, ValueType::Error) => true,
            (ValueType::Unknown, _) | (_, ValueType::Unknown) => true,
            _ => false,
        }
    }

    /// Get the common type for binary operations
    pub fn common_type(self, other: ValueType) -> ValueType {
        if self == other {
            return self;
        }
        match (self, other) {
            // Errors propagate
            (ValueType::Error, _) | (_, ValueType::Error) => ValueType::Error,
            // Unknown defers to the known type
            (ValueType::Unknown, t) | (t, ValueType::Unknown) => t,
            // Integer + Real = Real
            (ValueType::Integer, ValueType::Real) | (ValueType::Real, ValueType::Integer) => {
                ValueType::Real
            }
            // Boolean promotes to Integer
            (ValueType::Boolean, ValueType::Integer) | (ValueType::Integer, ValueType::Boolean) => {
                ValueType::Integer
            }
            // Boolean promotes to Real through Integer
            (ValueType::Boolean, ValueType::Real) | (ValueType::Real, ValueType::Boolean) => {
                ValueType::Real
            }
            // Branch quantities (V, I, ...) behave as reals in arithmetic
            (ValueType::NatureAccess, other) | (other, ValueType::NatureAccess)
                if other.is_numeric() =>
            {
                ValueType::Real
            }
            // Incompatible types
            _ => ValueType::Error,
        }
    }

    /// Check if this type is numeric (can participate in arithmetic)
    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            ValueType::Real | ValueType::Integer | ValueType::Boolean | ValueType::NatureAccess
        )
    }

    /// Check if this type is a valid condition
    pub fn is_condition(&self) -> bool {
        matches!(
            self,
            ValueType::Boolean
                | ValueType::Real
                | ValueType::Integer
                | ValueType::NatureAccess
                | ValueType::Unknown
                | ValueType::Error
        )
    }
}

impl fmt::Display for ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValueType::Real => write!(f, "real"),
            ValueType::Integer => write!(f, "integer"),
            ValueType::String => write!(f, "string"),
            ValueType::Boolean => write!(f, "boolean"),
            ValueType::NatureAccess => write!(f, "nature_access"),
            ValueType::Void => write!(f, "void"),
            ValueType::Unknown => write!(f, "unknown"),
            ValueType::Error => write!(f, "<error>"),
        }
    }
}

/// Array type information
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayType {
    pub element_type: ValueType,
    pub dimensions: Vec<ArrayDimension>,
}

/// Array dimension
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayDimension {
    pub lower: i32,
    pub upper: i32,
}

impl ArrayDimension {
    pub fn size(&self) -> usize {
        (self.upper - self.lower + 1).max(0) as usize
    }
}

/// One module occurrence's private string-table input. The compiled model
/// contains only its relative suffix and the strings it can compare against.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstanceString {
    pub suffix: SmolStr,
    pub values: Box<[SmolStr]>,
}

impl InstanceString {
    /// No source literal equals the instance name when the index is -1.
    /// Output tasks then print the actual name supplied by the host.
    pub(crate) fn index(&self, name: &str) -> f64 {
        self.values
            .iter()
            .position(|s| s.strip_prefix(name) == Some(self.suffix.as_str()))
            .map_or(-1., |i| i as f64)
    }
}

/// One endpoint of a numeric interval. An absent limit is distinct from an
/// expression that evaluates to a non-finite number.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum RangeEndpoint<T> {
    Unbounded,
    Constant(#[serde(with = "crate::json_float")] f64),
    Expression(T),
}

/// Additional storage is needed only for unions and interval exclusions.
/// The same shape follows expressions from analysis through code generation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NumericInterval<T> {
    pub lower: RangeEndpoint<T>,
    pub upper: RangeEndpoint<T>,
    pub lower_exclusive: bool,
    pub upper_exclusive: bool,
    pub excluded: bool,
}

impl<T> NumericInterval<T> {
    pub(crate) fn try_map<U, E>(
        &self,
        mut convert: impl FnMut(&T) -> Result<U, E>,
    ) -> Result<NumericInterval<U>, E> {
        let mut bound = |b: &RangeEndpoint<T>| {
            Ok::<_, E>(match b {
                RangeEndpoint::Unbounded => RangeEndpoint::Unbounded,
                RangeEndpoint::Constant(n) => RangeEndpoint::Constant(*n),
                RangeEndpoint::Expression(e) => RangeEndpoint::Expression(convert(e)?),
            })
        };
        Ok(NumericInterval {
            lower: bound(&self.lower)?,
            upper: bound(&self.upper)?,
            lower_exclusive: self.lower_exclusive,
            upper_exclusive: self.upper_exclusive,
            excluded: self.excluded,
        })
    }

    pub(crate) fn map<U>(&self, mut convert: impl FnMut(&T) -> U) -> NumericInterval<U> {
        self.try_map(|expression| Ok::<_, std::convert::Infallible>(convert(expression)))
            .unwrap()
    }

    pub(crate) fn expressions(&self) -> impl Iterator<Item = &T> {
        [&self.lower, &self.upper]
            .into_iter()
            .filter_map(|b| match b {
                RangeEndpoint::Expression(e) => Some(e),
                _ => None,
            })
    }

    pub(crate) fn expressions_mut(&mut self) -> impl Iterator<Item = &mut T> {
        [&mut self.lower, &mut self.upper]
            .into_iter()
            .filter_map(|b| match b {
                RangeEndpoint::Expression(e) => Some(e),
                _ => None,
            })
    }

    pub(crate) fn invalid_constants(&self) -> Option<(f64, f64)> {
        match (&self.lower, &self.upper) {
            (RangeEndpoint::Constant(lo), RangeEndpoint::Constant(hi)) if lo >= hi => {
                Some((*lo, *hi))
            }
            _ => None,
        }
    }

    /// A partial check can reject known violations, but a dependent endpoint
    /// may change when later overrides are installed.
    pub fn permits_static(intervals: &[Self], value: f64) -> bool {
        matches!(
            Self::check(intervals, value, |_| Ok::<_, std::convert::Infallible>(
                None
            )),
            Ok(IntervalMatch::Allowed)
        )
    }

    pub(crate) fn check<E>(
        intervals: &[Self],
        value: f64,
        mut evaluate: impl FnMut(&T) -> Result<Option<f64>, E>,
    ) -> Result<IntervalMatch, E> {
        let mut resolve = |endpoint: &RangeEndpoint<T>, infinity| {
            Ok::<_, E>(match endpoint {
                RangeEndpoint::Unbounded => Some(infinity),
                RangeEndpoint::Constant(n) => Some(*n),
                RangeEndpoint::Expression(e) => evaluate(e)?,
            })
        };
        let mut membership = rspice_veriloga_runtime::ParameterIntervals::default();
        for interval in intervals {
            let lower = resolve(&interval.lower, f64::NEG_INFINITY)?;
            let upper = resolve(&interval.upper, f64::INFINITY)?;
            membership.add(
                value,
                lower,
                upper,
                interval.lower_exclusive,
                interval.upper_exclusive,
                interval.excluded,
            );
        }
        Ok(membership.outcome())
    }
}

pub(crate) use rspice_veriloga_runtime::IntervalMatch;

impl<T: fmt::Display> fmt::Display for NumericInterval<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let endpoint = |f: &mut fmt::Formatter<'_>, bound: &RangeEndpoint<T>, infinity| match bound
        {
            RangeEndpoint::Unbounded => f.write_str(infinity),
            RangeEndpoint::Constant(n) => write!(f, "{n}"),
            RangeEndpoint::Expression(e) => write!(f, "{e}"),
        };
        f.write_str(if self.excluded { "exclude " } else { "from " })?;
        f.write_str(if self.lower_exclusive { "(" } else { "[" })?;
        endpoint(f, &self.lower, "-inf")?;
        f.write_str(":")?;
        endpoint(f, &self.upper, "inf")?;
        f.write_str(if self.upper_exclusive { ")" } else { "]" })
    }
}

/// Parameter range constraint
#[derive(Debug, Clone)]
pub struct ParameterRange {
    /// Complete interval set when there are multiple or excluded intervals.
    pub intervals: Vec<NumericInterval<crate::ast::Expression>>,
    /// Minimum value (exclusive if `min_exclusive`)
    pub min: Option<f64>,
    /// Maximum value (exclusive if `max_exclusive`)
    pub max: Option<f64>,
    /// Parameter supplying the lower bound at instance setup time.
    pub min_parameter: Option<smol_str::SmolStr>,
    /// Parameter supplying the upper bound at instance setup time.
    pub max_parameter: Option<smol_str::SmolStr>,
    /// Parameter-only expression supplying the lower bound at instance setup.
    pub min_expression: Option<crate::ast::Expression>,
    /// Parameter-only expression supplying the upper bound at instance setup.
    pub max_expression: Option<crate::ast::Expression>,
    /// Whether minimum is exclusive (uses `from (min:max)` vs `from [min:max]`)
    pub min_exclusive: bool,
    /// Whether maximum is exclusive
    pub max_exclusive: bool,
    /// Excluded values
    pub exclude: Vec<f64>,
    /// Parameters whose current values are explicitly excluded.
    pub exclude_parameters: Vec<smol_str::SmolStr>,
    /// Parameter-only expressions whose final values are explicitly excluded.
    pub exclude_expressions: Vec<crate::ast::Expression>,
}

impl ParameterRange {
    /// Create an unrestricted range
    pub fn unrestricted() -> Self {
        Self {
            intervals: Vec::new(),
            min: None,
            max: None,
            min_parameter: None,
            max_parameter: None,
            min_expression: None,
            max_expression: None,
            min_exclusive: false,
            max_exclusive: false,
            exclude: Vec::new(),
            exclude_parameters: Vec::new(),
            exclude_expressions: Vec::new(),
        }
    }

    /// Create a range (min, max) exclusive
    pub fn open(min: f64, max: f64) -> Self {
        Self {
            intervals: Vec::new(),
            min: Some(min),
            max: Some(max),
            min_parameter: None,
            max_parameter: None,
            min_expression: None,
            max_expression: None,
            min_exclusive: true,
            max_exclusive: true,
            exclude: Vec::new(),
            exclude_parameters: Vec::new(),
            exclude_expressions: Vec::new(),
        }
    }

    /// Create a range [min, max] inclusive
    pub fn closed(min: f64, max: f64) -> Self {
        Self {
            intervals: Vec::new(),
            min: Some(min),
            max: Some(max),
            min_parameter: None,
            max_parameter: None,
            min_expression: None,
            max_expression: None,
            min_exclusive: false,
            max_exclusive: false,
            exclude: Vec::new(),
            exclude_parameters: Vec::new(),
            exclude_expressions: Vec::new(),
        }
    }

    /// Check if a value is within this range
    pub fn contains(&self, value: f64) -> bool {
        // NaN is never a valid parameter value (commercial simulator behavior)
        if value.is_nan() {
            return false;
        }

        // Check minimum
        if let Some(min) = self.min {
            if self.min_exclusive {
                if value <= min {
                    return false;
                }
            } else if value < min {
                return false;
            }
        }

        // Check maximum
        if let Some(max) = self.max {
            if self.max_exclusive {
                if value >= max {
                    return false;
                }
            } else if value > max {
                return false;
            }
        }

        // Check exclusions
        if self.exclude.contains(&value) || !NumericInterval::permits_static(&self.intervals, value)
        {
            return false;
        }

        true
    }
}

impl fmt::Display for ParameterRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.intervals.is_empty() {
            write!(f, "from ")?;

            let open = if self.min_exclusive { "(" } else { "[" };
            let close = if self.max_exclusive { ")" } else { "]" };

            let min = self
                .min_parameter
                .as_ref()
                .map(ToString::to_string)
                .or_else(|| {
                    self.min_expression
                        .as_ref()
                        .map(|_| "<expression>".to_string())
                })
                .or_else(|| self.min.map(|value| value.to_string()))
                .unwrap_or_else(|| "-inf".to_string());
            let max = self
                .max_parameter
                .as_ref()
                .map(ToString::to_string)
                .or_else(|| {
                    self.max_expression
                        .as_ref()
                        .map(|_| "<expression>".to_string())
                })
                .or_else(|| self.max.map(|value| value.to_string()))
                .unwrap_or_else(|| "inf".to_string());
            write!(f, "{open}{min}:{max}{close}")?;
        } else {
            for (i, interval) in self.intervals.iter().enumerate() {
                if i > 0 {
                    f.write_str(" ")?;
                }
                write!(f, "{}", interval.map(|_| "<expression>"))?;
            }
        }

        if !self.exclude.is_empty()
            || !self.exclude_parameters.is_empty()
            || !self.exclude_expressions.is_empty()
        {
            write!(f, " exclude ")?;
            for (i, value) in self
                .exclude
                .iter()
                .map(ToString::to_string)
                .chain(self.exclude_parameters.iter().map(ToString::to_string))
                .chain(
                    self.exclude_expressions
                        .iter()
                        .map(|_| "<expression>".to_string()),
                )
                .enumerate()
            {
                if i > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{value}")?;
            }
        }

        Ok(())
    }
}

/// Function signature for built-in and user-defined functions
#[derive(Debug, Clone)]
pub struct FunctionSignature {
    pub name: SmolStr,
    pub params: Vec<FunctionParam>,
    pub return_type: ValueType,
    pub is_analog_operator: bool,
}

/// Function parameter specification
#[derive(Debug, Clone)]
pub struct FunctionParam {
    pub name: SmolStr,
    pub param_type: ValueType,
    pub is_optional: bool,
    pub default: Option<f64>,
}

impl FunctionSignature {
    /// Create a simple math function signature (one real arg, returns real)
    pub fn math_unary(name: &str) -> Self {
        Self {
            name: name.into(),
            params: vec![FunctionParam {
                name: "x".into(),
                param_type: ValueType::Real,
                is_optional: false,
                default: None,
            }],
            return_type: ValueType::Real,
            is_analog_operator: false,
        }
    }

    /// Create a binary math function signature
    pub fn math_binary(name: &str) -> Self {
        Self {
            name: name.into(),
            params: vec![
                FunctionParam {
                    name: "x".into(),
                    param_type: ValueType::Real,
                    is_optional: false,
                    default: None,
                },
                FunctionParam {
                    name: "y".into(),
                    param_type: ValueType::Real,
                    is_optional: false,
                    default: None,
                },
            ],
            return_type: ValueType::Real,
            is_analog_operator: false,
        }
    }

    /// Create an analog operator signature (e.g., ddt, idt)
    pub fn analog_operator(name: &str, num_args: usize) -> Self {
        let params: Vec<_> = (0..num_args)
            .map(|i| FunctionParam {
                name: format!("arg{}", i).into(),
                param_type: ValueType::Real,
                is_optional: i > 0,
                default: None,
            })
            .collect();

        Self {
            name: name.into(),
            params,
            return_type: ValueType::Real,
            is_analog_operator: true,
        }
    }

    /// Get the minimum required argument count
    pub fn min_args(&self) -> usize {
        self.params.iter().filter(|p| !p.is_optional).count()
    }

    /// Get the maximum allowed argument count
    pub fn max_args(&self) -> usize {
        self.params.len()
    }
}

/// Registry of built-in function signatures
#[derive(Debug, Clone)]
pub struct FunctionRegistry {
    functions: std::collections::HashMap<SmolStr, FunctionSignature>,
}

impl FunctionRegistry {
    /// Create a new registry with all standard Verilog-A functions
    pub fn new() -> Self {
        let mut functions = std::collections::HashMap::new();

        // Math functions
        for name in &[
            "abs",
            "sqrt",
            "exp",
            "ln",
            "log",
            "log10",
            "sin",
            "cos",
            "tan",
            "asin",
            "acos",
            "atan",
            "sinh",
            "cosh",
            "tanh",
            "asinh",
            "acosh",
            "atanh",
            "floor",
            "ceil",
            "limexp",
            "__rspice_limited_exp",
        ] {
            functions.insert((*name).into(), FunctionSignature::math_unary(name));
        }

        // Binary math functions
        for name in &["pow", "hypot", "atan2", "min", "max"] {
            functions.insert((*name).into(), FunctionSignature::math_binary(name));
        }

        // Analog operators
        // LRM 2.4 sections 4.5.2, 4.5.4 and 4.5.5: each takes a trailing
        // absolute tolerance or nature, and `idt` an assert before it.
        functions.insert("ddt".into(), FunctionSignature::analog_operator("ddt", 2));
        functions.insert("idt".into(), FunctionSignature::analog_operator("idt", 4));
        functions.insert(
            "idtmod".into(),
            FunctionSignature::analog_operator("idtmod", 5),
        );
        functions.insert("ddx".into(), FunctionSignature::analog_operator("ddx", 2));
        functions.insert(
            "absdelay".into(),
            FunctionSignature {
                name: "absdelay".into(),
                params: vec![
                    FunctionParam {
                        name: "expr".into(),
                        param_type: ValueType::Real,
                        is_optional: false,
                        default: None,
                    },
                    FunctionParam {
                        name: "td".into(),
                        param_type: ValueType::Real,
                        is_optional: false,
                        default: None,
                    },
                    FunctionParam {
                        name: "maxdelay".into(),
                        param_type: ValueType::Real,
                        is_optional: true,
                        default: None,
                    },
                ],
                return_type: ValueType::Real,
                is_analog_operator: true,
            },
        );
        functions.insert("slew".into(), FunctionSignature::analog_operator("slew", 3));
        functions.insert(
            "last_crossing".into(),
            FunctionSignature::analog_operator("last_crossing", 2),
        );
        functions.insert(
            "laplace_zp".into(),
            FunctionSignature::analog_operator("laplace_zp", 3),
        );
        functions.insert(
            "laplace_zd".into(),
            FunctionSignature::analog_operator("laplace_zd", 3),
        );
        functions.insert(
            "laplace_np".into(),
            FunctionSignature::analog_operator("laplace_np", 3),
        );
        functions.insert(
            "laplace_nd".into(),
            FunctionSignature::analog_operator("laplace_nd", 3),
        );

        // Noise functions
        functions.insert(
            "white_noise".into(),
            FunctionSignature {
                name: "white_noise".into(),
                params: vec![
                    FunctionParam {
                        name: "pwr".into(),
                        param_type: ValueType::Real,
                        is_optional: false,
                        default: None,
                    },
                    FunctionParam {
                        name: "name".into(),
                        param_type: ValueType::String,
                        is_optional: true,
                        default: None,
                    },
                ],
                return_type: ValueType::Real,
                is_analog_operator: true,
            },
        );

        functions.insert(
            "flicker_noise".into(),
            FunctionSignature {
                name: "flicker_noise".into(),
                params: vec![
                    FunctionParam {
                        name: "pwr".into(),
                        param_type: ValueType::Real,
                        is_optional: false,
                        default: None,
                    },
                    FunctionParam {
                        name: "exp".into(),
                        param_type: ValueType::Real,
                        is_optional: false,
                        default: None,
                    },
                    FunctionParam {
                        name: "name".into(),
                        param_type: ValueType::String,
                        is_optional: true,
                        default: None,
                    },
                ],
                return_type: ValueType::Real,
                is_analog_operator: true,
            },
        );

        Self { functions }
    }

    /// Look up a function signature
    pub fn get(&self, name: &str) -> Option<&FunctionSignature> {
        self.functions.get(name)
    }

    /// Check if a function exists
    pub fn contains(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }
}

impl Default for FunctionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::FunctionRegistry;

    #[test]
    fn slew_signature_accepts_exactly_one_to_three_arguments() {
        let registry = FunctionRegistry::new();
        let signature = registry.get("slew").expect("slew is registered");

        assert!(signature.is_analog_operator);
        assert_eq!(signature.min_args(), 1);
        assert_eq!(signature.max_args(), 3);
        for arity in 1..=3 {
            assert!(
                (signature.min_args()..=signature.max_args()).contains(&arity),
                "slew arity {arity} must be accepted"
            );
        }
        for arity in [0, 4] {
            assert!(
                !(signature.min_args()..=signature.max_args()).contains(&arity),
                "slew arity {arity} must be rejected"
            );
        }
    }

    #[test]
    fn absdelay_signature_accepts_exactly_two_or_three_arguments() {
        let registry = FunctionRegistry::new();
        let signature = registry.get("absdelay").expect("absdelay is registered");

        assert!(signature.is_analog_operator);
        assert_eq!(signature.min_args(), 2);
        assert_eq!(signature.max_args(), 3);
        for arity in 2..=3 {
            assert!((signature.min_args()..=signature.max_args()).contains(&arity));
        }
        for arity in [0, 1, 4] {
            assert!(!(signature.min_args()..=signature.max_args()).contains(&arity));
        }
    }
}
