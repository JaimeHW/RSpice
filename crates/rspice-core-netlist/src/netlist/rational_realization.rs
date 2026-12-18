//! The one realization of a real rational transfer function as circuit
//! elements.
//!
//! The LAPLACE, CHEBYSHEV and FREQ controlled sources and the translated
//! XSPICE `s_xfer` code model all stand for a transfer
//!
//! ```text
//! H(s) = gain · N(s/ω) / D(s/ω)
//! ```
//!
//! acting on an input plus a constant offset, and all of them are realized
//! here: one grounded capacitor per state, in controller-canonical form. Each
//! state's derivative is a current into its capacitor, and the output is a
//! weighted sum of the states and the input. Every analysis then handles the
//! transfer with no device code of its own: the capacitors open at DC, AC
//! linearizes the realization to `H(jω)`, and the transient integrates the
//! states under its own truncation-error control.
//!
//! The scaling rounds nothing. Every state runs at a frequency scale Ω, the
//! power of two nearest the geometric mean of the nonzero poles' magnitudes,
//! so each capacitor is 1/Ω; and the states are scaled by a second power of
//! two, λ, that balances the gain into the top state against the weights the
//! output reads the states with. Coefficients are formed as a mantissa and an
//! exponent, so no intermediate overflows or underflows before a value the
//! circuit stamps does, and only a value still outside the double range after
//! balancing is refused, by name.
//!
//! A factor s^m common to the numerator and the denominator is cancelled: its
//! m lowest states feed nothing and nothing reads them, so they cannot change
//! any answer, and a held initial value on one of them changes nothing either.
//! A transfer that is identically zero has no states. Any other common factor
//! keeps its states, so a pole the numerator hides is still there to report.

use std::fmt;

use super::{ElementKind, SourceMultiplicity, SourceSpec};

/// What a realization's input is.
#[derive(Debug, Clone, PartialEq)]
pub enum TransferInput {
    /// The voltage of the first node against the second.
    Voltage(String, String),
    /// The current through the named branch.
    Current(String),
    /// A behavioral expression.
    Expression(String),
}

/// A transfer to realize: `gain · N(s/frequency) / D(s/frequency)`, acting on
/// the input plus `input_offset`.
#[derive(Debug, Clone, Copy)]
pub struct RationalTransfer<'a> {
    /// The numerator's coefficients, constant term first.
    pub numerator: &'a [f64],
    /// The denominator's coefficients, constant term first.
    pub denominator: &'a [f64],
    /// The gain the transfer is multiplied by.
    pub gain: f64,
    /// The angular frequency `s` is normalized to.
    pub frequency: f64,
    /// A constant added to the input.
    pub input_offset: f64,
    /// An initial value for each state's capacitor, or `None` for none.
    /// Entry k is x_k, the k-th time derivative of the innermost state of the
    /// unscaled controller-canonical form x_{n-1}' = g'·(u + input_offset) −
    /// Σ a_k·x_k, with a_k = d_k·ω^{n-k}/d_n and g' = gain·ω^n/d_n: the
    /// states XSPICE's `s_xfer` takes its `int_ic` for. A missing entry is
    /// zero.
    pub initial_states: Option<&'a [f64]>,
}

/// What part of a realization an element is, so its caller can name it and
/// record where it came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RealizationPart<'a> {
    /// The capacitor of the `index`-th state, the innermost being 0, on
    /// `node`.
    State { index: usize, node: &'a str },
    /// A current into the `index`-th state's capacitor: its derivative, or one
    /// term of it. Each state takes exactly one when the input is an
    /// expression. `dc_determined` says whether the state equations alone fix
    /// every state at DC, as they do when the denominator, once a common power
    /// of s is cancelled, has a nonzero constant term.
    Derivative { index: usize, dc_determined: bool },
}

/// Where a realization's elements go.
pub trait RealizationSink {
    /// The name of the private node that carries the `index`-th state.
    fn state_node(&mut self, index: usize) -> String;

    /// Takes one element of the realization.
    fn add(&mut self, part: RealizationPart<'_>, nodes: Vec<String>, kind: ElementKind);
}

/// A realized transfer's output equation, and its poles.
///
/// The output is `Σ weight·V(node) + direct·input + constant`; the caller
/// drives it onto its own terminals.
#[derive(Debug, Clone, PartialEq)]
pub struct Realization {
    /// Each state node the output reads, with its weight. A state with no
    /// weight is left out.
    pub taps: Vec<(String, f64)>,
    /// The weight the output reads the input with.
    pub direct: f64,
    /// A constant the output adds.
    pub constant: f64,
    /// The realized poles, when the transfer has any.
    pub poles: Option<RealizedPoles>,
}

impl Realization {
    /// The output as one behavioral expression of `input`.
    pub fn output_expression(&self, input: &str) -> String {
        let mut terms: Vec<String> = self
            .taps
            .iter()
            .map(|(node, weight)| format!("{}*V({node})", expression_number(*weight)))
            .collect();
        if self.direct != 0.0 {
            terms.push(format!("{}*({input})", expression_number(self.direct)));
        }
        if self.constant != 0.0 {
            terms.push(expression_number(self.constant));
        }
        if terms.is_empty() {
            "0".to_string()
        } else {
            terms.join(" + ")
        }
    }
}

/// A realization's poles, as its state equations carry them.
#[derive(Debug, Clone, PartialEq)]
pub struct RealizedPoles {
    /// The denominator over the realized states in σ = s/Ω, constant term
    /// first and monic, its integrators' constant terms included.
    pub denominator: Vec<f64>,
    /// Ω, in rad/s: the frequency the realization is balanced at.
    pub frequency_scale: f64,
    /// The gain that feeds the top state.
    pub input_gain: f64,
}

/// A value of a transfer that the realization could not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferQuantity {
    /// The frequency `s` is normalized to.
    Frequency,
    /// The gain into the top state.
    InputGain,
    /// The constant added to the input.
    InputOffset,
    /// The value of a transfer that does not depend on `s`.
    Quotient,
    /// The gain at infinite frequency: the gain times the ratio of the
    /// leading coefficients.
    Feedthrough,
    /// The numerator, times the gain, as a whole.
    Numerator,
    /// The numerator's coefficient of this power of s.
    NumeratorCoefficient(usize),
    /// The denominator's coefficient of this power of s.
    DenominatorCoefficient(usize),
    /// The initial value of the state that carries this power of s.
    InitialState(usize),
}

impl fmt::Display for TransferQuantity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let power = |power: usize| match power {
            0 => "constant term".to_string(),
            1 => "coefficient of s".to_string(),
            power => format!("coefficient of s^{power}"),
        };
        match self {
            Self::Frequency => f.write_str("the frequency scale"),
            Self::InputGain => f.write_str("the input gain"),
            Self::InputOffset => f.write_str("the input offset"),
            Self::Quotient => f.write_str("the transfer's constant value"),
            Self::Feedthrough => f.write_str("the transfer's gain at infinite frequency"),
            Self::Numerator => f.write_str("the numerator"),
            Self::NumeratorCoefficient(p) => write!(f, "the numerator's {}", power(*p)),
            Self::DenominatorCoefficient(p) => write!(f, "the denominator's {}", power(*p)),
            Self::InitialState(p) => write!(f, "the initial value of the s^{p} state"),
        }
    }
}

/// Why a transfer has no realization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealizationError {
    /// The numerator or the denominator has no coefficients.
    Empty,
    /// A coefficient is not finite.
    NonFinite,
    /// The denominator's leading coefficient is zero.
    ZeroLeading,
    /// The numerator's degree exceeds the denominator's.
    Improper {
        numerator: usize,
        denominator: usize,
    },
    /// A value is outside the double range even after balancing.
    OutOfRange(TransferQuantity),
}

impl fmt::Display for RealizationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str(
                "transfer function requires non-empty numerator and denominator polynomials",
            ),
            Self::NonFinite => f.write_str("transfer-function coefficients must all be finite"),
            Self::ZeroLeading => f.write_str(
                "transfer function denominator must have a non-zero leading coefficient",
            ),
            Self::Improper {
                numerator,
                denominator,
            } => write!(
                f,
                "improper transfer function (numerator degree {numerator} exceeds denominator \
                 degree {denominator})"
            ),
            Self::OutOfRange(quantity) => write!(
                f,
                "{quantity} is outside the double-precision range even after the transfer is \
                 balanced"
            ),
        }
    }
}

impl std::error::Error for RealizationError {}

/// `value` as a behavioral-expression literal: shortest round trip, so the
/// expression reads back exactly the double it was given, and a negative one
/// parenthesized so no `--` or `+-` sequence forms.
pub fn expression_number(value: f64) -> String {
    if value < 0.0 {
        format!("({value})")
    } else {
        format!("{value}")
    }
}

/// Realizes `transfer` on `input`, sending its states and their derivatives
/// to `sink` and returning the output equation for the caller to drive.
///
/// With an expression input the top state's derivative is one behavioral
/// current that also carries the feedback; with a voltage or current input
/// every element is linear.
pub fn realize_rational_transfer(
    transfer: &RationalTransfer<'_>,
    input: &TransferInput,
    sink: &mut dyn RealizationSink,
) -> Result<Realization, RealizationError> {
    use RealizationError::OutOfRange;
    use TransferQuantity as Q;

    let RationalTransfer {
        numerator,
        denominator: den,
        gain,
        frequency,
        input_offset,
        initial_states,
    } = *transfer;
    if numerator.is_empty() || den.is_empty() {
        return Err(RealizationError::Empty);
    }
    if numerator.iter().chain(den).any(|value| !value.is_finite()) {
        return Err(RealizationError::NonFinite);
    }
    let order = den.len() - 1;
    if den[order] == 0.0 {
        return Err(RealizationError::ZeroLeading);
    }
    if numerator.len() - 1 > order {
        return Err(RealizationError::Improper {
            numerator: numerator.len() - 1,
            denominator: order,
        });
    }
    let num = |power: usize| numerator.get(power).copied().unwrap_or(0.0);
    let normal =
        |value: Scaled, quantity: TransferQuantity| value.normal().ok_or(OutOfRange(quantity));
    if gain == 0.0 || numerator.iter().all(|&value| value == 0.0) {
        return Ok(Realization {
            taps: Vec::new(),
            direct: 0.0,
            constant: 0.0,
            poles: None,
        });
    }
    let lowest = |coefficients: &[f64]| coefficients.iter().position(|&value| value != 0.0);
    let common = lowest(numerator)
        .unwrap_or(order)
        .min(lowest(den).unwrap_or(order));
    let leading = Scaled::new(den[order]);
    let feedthrough = Scaled::new(gain).mul(Scaled::new(num(order))).div(leading);
    if common == order {
        // A constant quotient, after any common power of s.
        return Ok(Realization {
            taps: Vec::new(),
            direct: normal(feedthrough, Q::Quotient)?,
            constant: normal(feedthrough.mul(Scaled::new(input_offset)), Q::InputOffset)?,
            poles: None,
        });
    }
    if !(frequency.is_finite() && frequency != 0.0) {
        return Err(OutOfRange(Q::Frequency));
    }
    let frequency = Scaled::new(frequency);
    // Ω: the geometric mean of the nonzero poles' magnitudes, |a_j|^(1/(n−j))
    // for the lowest nonzero a_j; with every pole at the origin, |ω|.
    let scale_log2 = match (common..order).find(|&power| den[power] != 0.0) {
        Some(power) => {
            frequency.log2_abs()
                + (Scaled::new(den[power]).log2_abs() - leading.log2_abs()) / (order - power) as f64
        }
        None => frequency.log2_abs(),
    };
    // Held where both Ω and the 1/Ω capacitance are normal doubles; past
    // that the poles' own values carry the rest of the scale.
    let scale_exponent = (scale_log2.round() as i64).clamp(-1022, 1022);
    let frequency_scale = normal(Scaled::power_of_two(scale_exponent), Q::Frequency)?;
    let capacitance = normal(Scaled::power_of_two(-scale_exponent), Q::Frequency)?;
    let rho = frequency.mul(Scaled::power_of_two(-scale_exponent));
    let power_of = |base: Scaled, exponent: usize| {
        (0..exponent).fold(Scaled::new(1.0), |product, _| product.mul(base))
    };
    // ã_k = (d_k/d_n)·ρ^{n−k}, monic.
    let feedback: Vec<Scaled> = (common..=order)
        .map(|power| {
            Scaled::new(den[power])
                .div(leading)
                .mul(power_of(rho, order - power))
        })
        .collect();
    // c_k·Ω^k = ρ^{-k}·(n_k − n_n·d_k/d_n): the output weights before λ.
    let weights: Vec<Scaled> = (common..order)
        .map(|power| {
            let correction = Scaled::new(num(order))
                .mul(Scaled::new(den[power]))
                .div(leading);
            Scaled::new(num(power))
                .add(correction.neg())
                .div(power_of(rho, power))
        })
        .collect();
    let input_weight = Scaled::new(gain).div(leading).mul(power_of(rho, order));
    let direct = normal(feedthrough, Q::Feedthrough)?;
    // Every product γ·ĉ_k is a coefficient of the balanced transfer itself.
    for weight in &weights {
        normal(weight.mul(input_weight), Q::Numerator)?;
    }
    let tap_log2 = weights
        .iter()
        .filter(|weight| !weight.is_zero())
        .map(|weight| weight.log2_abs())
        .fold(f64::NEG_INFINITY, f64::max);
    // A numerator that is the feedthrough times the denominator reads no
    // state; its states still run.
    let lambda_exponent = if tap_log2.is_finite() {
        (0.5 * (tap_log2 - input_weight.log2_abs())).round() as i64
    } else {
        (-input_weight.log2_abs()).round() as i64
    };
    let lambda = Scaled::power_of_two(lambda_exponent);
    let input_gain = normal(input_weight.mul(lambda), Q::InputGain)?;
    let initial_voltages = (common..order)
        .map(|power| {
            initial_states
                .map(|values| {
                    let value = values.get(power).copied().unwrap_or(0.0);
                    normal(
                        lambda
                            .mul(Scaled::power_of_two(-scale_exponent * power as i64))
                            .mul(Scaled::new(value)),
                        Q::InitialState(power),
                    )
                })
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()?;
    let input_offset_current = normal(
        input_weight.mul(lambda).mul(Scaled::new(input_offset)),
        Q::InputOffset,
    )?;
    let monic = feedback
        .iter()
        .zip(common..=order)
        .map(|(coefficient, power)| normal(*coefficient, Q::DenominatorCoefficient(power)))
        .collect::<Result<Vec<_>, _>>()?;
    let taps = weights
        .iter()
        .zip(common..order)
        .map(|(weight, power)| normal(weight.div(lambda), Q::NumeratorCoefficient(power)))
        .collect::<Result<Vec<_>, _>>()?;
    let constant = normal(feedthrough.mul(Scaled::new(input_offset)), Q::InputOffset)?;

    let count = order - common;
    let states: Vec<String> = (0..count).map(|index| sink.state_node(index)).collect();
    let dc_determined = monic[0] != 0.0;
    for (index, (state, initial_voltage)) in states.iter().zip(initial_voltages).enumerate() {
        sink.add(
            RealizationPart::State { index, node: state },
            vec![state.clone(), "0".to_string()],
            ElementKind::Capacitor {
                value: capacitance,
                value_expr: None,
                initial_voltage,
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
        );
    }
    let vccs = |control: &str, transconductance: f64| ElementKind::Vccs {
        transconductance,
        transconductance_expr: None,
        multiplicity: SourceMultiplicity::default(),
        control_nodes: (control.to_string(), "0".to_string()),
    };
    let derivative = |index: usize| RealizationPart::Derivative {
        index,
        dc_determined,
    };
    // Each state but the top integrates the one above it.
    for index in 0..count - 1 {
        sink.add(
            derivative(index),
            vec!["0".to_string(), states[index].clone()],
            vccs(&states[index + 1], 1.0),
        );
    }
    // The top state integrates the input less the feedback of every state.
    let top = count - 1;
    let top_nodes = || vec!["0".to_string(), states[top].clone()];
    let fed_back = || {
        states
            .iter()
            .zip(&monic)
            .filter(|(_, coefficient)| **coefficient != 0.0)
    };
    match input {
        TransferInput::Expression(expression) => {
            let mut terms: Vec<String> = fed_back()
                .map(|(state, coefficient)| {
                    format!("-{}*V({state})", expression_number(*coefficient))
                })
                .collect();
            terms.push(if input_gain == 1.0 {
                format!("({expression})")
            } else {
                format!("{}*({expression})", expression_number(input_gain))
            });
            if input_offset_current != 0.0 {
                terms.push(expression_number(input_offset_current));
            }
            sink.add(
                derivative(top),
                top_nodes(),
                ElementKind::BehavioralCurrent {
                    expression: terms.join(" + "),
                    tc1: 0.0,
                    tc2: 0.0,
                    multiplicity: SourceMultiplicity::default(),
                    jacobian: true,
                },
            );
        }
        TransferInput::Voltage(pos, neg) => {
            let kind = ElementKind::Vccs {
                transconductance: input_gain,
                transconductance_expr: None,
                multiplicity: SourceMultiplicity::default(),
                control_nodes: (pos.clone(), neg.clone()),
            };
            sink.add(derivative(top), top_nodes(), kind);
        }
        TransferInput::Current(branch) => {
            let kind = ElementKind::Cccs {
                gain: input_gain,
                gain_expr: None,
                control_element: branch.clone(),
            };
            sink.add(derivative(top), top_nodes(), kind);
        }
    }
    if !matches!(input, TransferInput::Expression(_)) {
        if input_offset_current != 0.0 {
            sink.add(
                derivative(top),
                top_nodes(),
                ElementKind::CurrentSource(SourceSpec::Dc(input_offset_current)),
            );
        }
        for (state, coefficient) in fed_back() {
            sink.add(derivative(top), top_nodes(), vccs(state, -coefficient));
        }
    }
    Ok(Realization {
        taps: states
            .into_iter()
            .zip(taps)
            .filter(|(_, weight)| *weight != 0.0)
            .collect(),
        direct,
        constant,
        poles: Some(RealizedPoles {
            denominator: monic,
            frequency_scale,
            input_gain,
        }),
    })
}

/// A value as m·2^e, m in [0.5, 1), so the products a balanced transfer
/// stamps are formed exactly as their factors allow, without an
/// intermediate overflowing or underflowing before the product does.
#[derive(Clone, Copy, Debug)]
struct Scaled {
    mantissa: f64,
    exponent: i64,
}

impl Scaled {
    /// `value`; a non-finite one is beyond every range.
    fn new(value: f64) -> Self {
        if !value.is_finite() {
            return Self {
                mantissa: 0.5,
                exponent: 1 << 20,
            };
        }
        if value == 0.0 {
            return Self {
                mantissa: 0.0,
                exponent: 0,
            };
        }
        // A subnormal is scaled into the normal range first, exactly.
        let (value, shift) = if value.abs() < f64::MIN_POSITIVE {
            (value * 2f64.powi(64), -64)
        } else {
            (value, 0)
        };
        let bits = value.to_bits();
        let biased = ((bits >> 52) & 0x7ff) as i64;
        let mantissa = f64::from_bits((bits & !(0x7ff << 52)) | (1022 << 52));
        Self {
            mantissa,
            exponent: biased - 1022 + shift,
        }
    }

    fn power_of_two(exponent: i64) -> Self {
        Self {
            mantissa: 0.5,
            exponent: exponent + 1,
        }
    }

    fn renormalized(mantissa: f64, exponent: i64) -> Self {
        let scaled = Self::new(mantissa);
        Self {
            mantissa: scaled.mantissa,
            exponent: if mantissa == 0.0 {
                0
            } else {
                scaled.exponent + exponent
            },
        }
    }

    fn mul(self, other: Self) -> Self {
        Self::renormalized(
            self.mantissa * other.mantissa,
            self.exponent + other.exponent,
        )
    }

    /// `self / other`, `other` nonzero.
    fn div(self, other: Self) -> Self {
        Self::renormalized(
            self.mantissa / other.mantissa,
            self.exponent - other.exponent,
        )
    }

    /// `self + other`, rounded once.
    fn add(self, other: Self) -> Self {
        if self.is_zero() {
            return other;
        }
        if other.is_zero() {
            return self;
        }
        let top = self.exponent.max(other.exponent);
        // A term more than 2^1000 below the other is below its rounding.
        let aligned = |value: Self| match value.exponent - top {
            shift if shift < -1000 => 0.0,
            shift => value.mantissa * 2f64.powi(shift as i32),
        };
        Self::renormalized(aligned(self) + aligned(other), top)
    }

    fn neg(self) -> Self {
        Self {
            mantissa: -self.mantissa,
            exponent: self.exponent,
        }
    }

    fn is_zero(self) -> bool {
        self.mantissa == 0.0
    }

    fn log2_abs(self) -> f64 {
        self.mantissa.abs().log2() + self.exponent as f64
    }

    /// The value as a double, when it is zero or a normal finite double.
    fn normal(self) -> Option<f64> {
        if self.is_zero() {
            return Some(0.0);
        }
        // |value| lies in [2^(e−1), 2^e): normal from e − 1 = −1022, finite to
        // e = 1024. (2m)·2^(e−1) is exact, 2m in [1, 2).
        let exponent = self.exponent - 1;
        if !(-1022..=1023).contains(&exponent) {
            return None;
        }
        Some(2.0 * self.mantissa * f64::from_bits(((exponent + 1023) as u64) << 52))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collects nothing: the refusal comes before any element.
    struct Nowhere;

    impl RealizationSink for Nowhere {
        fn state_node(&mut self, index: usize) -> String {
            format!("x{index}")
        }

        fn add(&mut self, _: RealizationPart<'_>, _: Vec<String>, _: ElementKind) {}
    }

    #[test]
    fn a_coefficient_outside_the_double_range_after_balancing_is_refused_by_name() {
        // Ω = 2^498 balances the constant term; the coefficient of s is then
        // about 1e-450, which no double holds.
        let error = realize_rational_transfer(
            &RationalTransfer {
                numerator: &[1.0],
                denominator: &[1e300, 1e-300, 1.0],
                gain: 1.0,
                frequency: 1.0,
                input_offset: 0.0,
                initial_states: None,
            },
            &TransferInput::Expression("v(in)".to_string()),
            &mut Nowhere,
        )
        .unwrap_err();
        assert_eq!(
            error,
            RealizationError::OutOfRange(TransferQuantity::DenominatorCoefficient(1))
        );
        assert_eq!(
            error.to_string(),
            "the denominator's coefficient of s is outside the double-precision range even \
             after the transfer is balanced"
        );
    }
}
