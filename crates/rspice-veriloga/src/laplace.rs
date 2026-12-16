//! Laplace (s-domain) filter implementation for Verilog-A
//!
//! This module provides state-space representations for continuous-time
//! transfer functions in the s-domain, supporting both pole-zero and
//! numerator-denominator forms.
//!
//! ## Theory
//!
//! For a transfer function H(s) = N(s)/D(s), we convert to state-space form:
//!   dx/dt = A*x + B*u
//!   y = C*x + D*u
//!
//! The controllable canonical form is used for the conversion.
//!
//! ## Time Integration
//!
//! The filter consumes the transient solver's active companion rule. For
//! coefficients `(g, p, o, q)` this is:
//!
//! ```text
//! xdot[n] = g*x[n] - p*x[n-1] - o*x[n-2] - q*xdot[n-1]
//! (g*I - A)*x[n] = p*x[n-1] + o*x[n-2] + q*xdot[n-1] + B*u[n]
//! ```
//!
//! This supports Backward Euler, trapezoidal, and variable-step Gear-2 with
//! the same accepted/candidate transaction boundary as the circuit solver.

use num_complex::Complex64;
use rspice_veriloga_runtime::PortableMath as _;
use rspice_veriloga_runtime::arithmetic::ArithmeticError;
use rspice_veriloga_runtime::polynomial::bounded_complex_polynomial_ratio;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

use crate::complex_arithmetic::{divide_complex, multiply_complex};
use crate::vm::IntegrationCoefficients;

/// A malformed transfer function or a Laplace evaluation that cannot be
/// represented faithfully in `f64`.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum LaplaceError {
    /// The authored pole/zero or coefficient definition is invalid.
    #[error("invalid Laplace transfer function: {0}")]
    InvalidDefinition(String),
    /// A state-space system has no unique solution at the requested point.
    #[error("singular Laplace {0} system")]
    SingularSystem(&'static str),
    /// Runtime inputs or arithmetic cannot produce a finite, faithful value.
    #[error("invalid Laplace evaluation: {0}")]
    InvalidEvaluation(String),
}

impl LaplaceError {
    /// Whether the refusal depends on the point the solver handed the device.
    ///
    /// Only [`Self::InvalidEvaluation`] does: it is raised for the filter's
    /// runtime input and the arithmetic on it, which is the iterate. A
    /// malformed transfer function and a state-space system with no unique
    /// solution are properties of the authored poles, zeros and coefficients —
    /// Verilog-AMS 2023 requires every `laplace_*` argument but the input to
    /// be a constant expression — so both refuse identically at every point,
    /// and retrying one spends the whole convergence ladder to report the
    /// message it already had.
    #[inline]
    pub fn is_iterate_dependent(&self) -> bool {
        matches!(self, Self::InvalidEvaluation(_))
    }
}

/// Convert (re, im) root pairs into real polynomial coefficients in
/// ascending powers of s. Errors when the roots do not form conjugate pairs.
pub fn roots_to_polynomial(roots: &[(f64, f64)]) -> Result<Vec<f64>, String> {
    StateSpaceFilter::roots_to_polynomial_ascending(roots).map_err(|error| error.to_string())
}

/// Expand the Verilog-AMS Laplace factors `1 - s/root`, with `s` for
/// roots at the origin, into ascending coefficients. The generic root
/// polynomial and Zi conversion intentionally retain their monic convention.
pub(crate) fn laplace_roots_to_polynomial(roots: &[(f64, f64)]) -> Result<Vec<f64>, LaplaceError> {
    let coefficients = StateSpaceFilter::roots_to_polynomial_ascending(roots)?;
    let origin_roots = roots
        .iter()
        .filter(|&&(re, im)| re == 0.0 && im == 0.0)
        .count();
    // The first coefficient after the explicit powers of s is the product
    // of the negated nonzero roots. Dividing by it normalizes every factor
    // without dividing an origin root by zero or dropping its power of s.
    let normalization = coefficients[origin_roots];
    if normalization == 0.0 {
        return Err(LaplaceError::InvalidDefinition(
            "Laplace root normalization underflows f64".into(),
        ));
    }
    coefficients
        .into_iter()
        .enumerate()
        .map(|(index, coefficient)| {
            checked_ratio(
                coefficient,
                normalization,
                &format!("normalized Laplace root coefficient {index}"),
            )
        })
        .collect()
}

/// DC gain of language-level Laplace root factors, including origin roots.
pub(crate) fn checked_laplace_pole_zero_dc_gain(
    gain: f64,
    zeros: &[(f64, f64)],
    poles: &[(f64, f64)],
) -> Result<f64, LaplaceError> {
    let numerator = laplace_roots_to_polynomial(zeros)?[0];
    let denominator = laplace_roots_to_polynomial(poles)?[0];
    let numerator = checked_definition_product(gain, numerator, "Laplace root DC numerator")?;
    checked_ratio(numerator, denominator, "Laplace root DC gain")
}

/// Return the real zero-frequency gain of a pole-zero transfer function.
///
/// The root arrays contain `(real, imaginary)` pairs and must describe real
/// polynomials: every non-real root therefore needs a conjugate partner.  The
/// constant term is obtained from the same checked root expansion used to
/// construct the runtime state-space realization, so Jacobian lowering cannot
/// reinterpret the flattened real/imaginary storage as independent roots.
pub(crate) fn checked_pole_zero_dc_gain(
    gain: f64,
    zeros: &[(f64, f64)],
    poles: &[(f64, f64)],
) -> Result<f64, LaplaceError> {
    if !gain.is_finite() {
        return Err(LaplaceError::InvalidDefinition(
            "pole-zero DC gain factor must be finite".into(),
        ));
    }

    let zero_constant = checked_root_constant_term("zero", zeros)?;
    let pole_constant = checked_root_constant_term("pole", poles)?;
    let numerator = checked_definition_product(gain, zero_constant, "pole-zero DC numerator")?;
    checked_ratio(numerator, pole_constant, "pole-zero DC gain")
}

fn checked_root_constant_term(
    role: &'static str,
    roots: &[(f64, f64)],
) -> Result<f64, LaplaceError> {
    let constant = StateSpaceFilter::roots_to_polynomial_ascending(roots)?
        .first()
        .copied()
        .unwrap_or(1.0);
    if !constant.is_finite() {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{role} root DC product is non-finite"
        )));
    }
    if constant == 0.0
        && roots
            .iter()
            .all(|(real, imaginary)| *real != 0.0 || *imaginary != 0.0)
    {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{role} root DC product underflows f64"
        )));
    }
    Ok(constant)
}

const PIVOT_RELATIVE_TOLERANCE: f64 = 16.0 * f64::EPSILON;
const ROOT_RELATIVE_TOLERANCE: f64 = 64.0 * f64::EPSILON;

/// State-space filter representation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateSpaceFilter {
    /// State matrix A (n x n)
    a: Vec<Vec<f64>>,
    /// Input matrix B (n x 1)
    b: Vec<f64>,
    /// Output matrix C (1 x n)
    c: Vec<f64>,
    /// Feedthrough coefficient D (scalar)
    d: f64,
    /// Exact checked zero-frequency action retained from the authored
    /// transfer function. Arbitrary state-space systems and legacy
    /// serialized artifacts fall back to the realization solve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transfer_function_dc_gain: Option<f64>,
    /// Authored coefficients in ascending powers, before normalization and
    /// state-space rounding. AC evaluation needs no state realization solve.
    /// Arbitrary matrices and older serialized filters use the matrix path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transfer_function: Option<TransferFunctionCoefficients>,
    /// Explicit LRM 4.5.11 epsilon, in units of the dynamic output Cx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_abstol: Option<f64>,
    /// Candidate state vector for the in-flight timestep
    state: Vec<f64>,
    /// Physical derivative of the in-flight state candidate.
    state_derivative: Vec<f64>,
    /// State at the last accepted timestep
    state_prev: Vec<f64>,
    /// State at the accepted timestep before [`Self::state_prev`].
    state_older: Vec<f64>,
    /// Physical state derivative at the last accepted timestep.
    derivative_prev: Vec<f64>,
    /// Whether `state` was successfully recreated by the current complete
    /// device evaluation pass.
    #[serde(skip)]
    candidate_valid: bool,
    /// An operating-point candidate seeds both accepted value-history lanes
    /// instead of advancing them as a transient sample.
    #[serde(skip)]
    candidate_seeds_history: bool,
    /// System order
    order: usize,
}

/// A borrowed view of a filter's state-space matrices:
/// `dx/dt = A x + B u`, `y = C x + D u`.
pub(crate) struct StateSpaceRealization<'a> {
    pub(crate) a: &'a [Vec<f64>],
    pub(crate) b: &'a [f64],
    pub(crate) c: &'a [f64],
    pub(crate) d: f64,
}

/// Accepted dynamic state for a compiled Laplace realization. The immutable
/// realization matrices remain in the compiled device and are shape-checked
/// before these values are injected.
#[derive(Debug, Clone, PartialEq)]
pub struct LaplaceCheckpoint {
    pub state: Vec<f64>,
    pub older_state: Vec<f64>,
    pub derivative: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TransferFunctionCoefficients {
    numerator: Vec<f64>,
    denominator: Vec<f64>,
}

/// A state’s contribution to the dynamic output over one candidate step.
pub(crate) struct LaplaceOutputState {
    pub weight: f64,
    pub current: f64,
    pub previous: f64,
    pub older: f64,
    pub slope: f64,
    pub previous_slope: f64,
}

impl StateSpaceFilter {
    /// Create a new state-space filter from coefficients
    pub fn new(a: Vec<Vec<f64>>, b: Vec<f64>, c: Vec<f64>, d: f64) -> Result<Self, LaplaceError> {
        let order = b.len();
        let state = vec![0.0; order];
        let state_derivative = vec![0.0; order];
        let state_prev = vec![0.0; order];
        let state_older = vec![0.0; order];
        let derivative_prev = vec![0.0; order];

        let filter = Self {
            a,
            b,
            c,
            d,
            transfer_function_dc_gain: None,
            transfer_function: None,
            state,
            state_derivative,
            state_prev,
            state_older,
            derivative_prev,
            output_abstol: None,
            candidate_valid: false,
            candidate_seeds_history: false,
            order,
        };
        filter.validate_structure()?;
        Ok(filter)
    }

    /// Create from numerator and denominator polynomials (descending powers of s).
    ///
    /// H(s) = (b_n*s^n + ... + b_1*s + b_0) / (a_m*s^m + ... + a_1*s + a_0)
    ///
    /// Improper transfer functions are refused because this state-space
    /// realization has no input-derivative channel. Silently truncating their
    /// numerator would produce a different circuit.
    pub fn from_transfer_function(
        numerator: &[f64],
        denominator: &[f64],
    ) -> Result<Self, LaplaceError> {
        validate_finite_coefficients("numerator", numerator)?;
        validate_finite_coefficients("denominator", denominator)?;

        let denominator = trim_leading_zeros(denominator);
        if denominator.is_empty() {
            return Err(LaplaceError::InvalidDefinition(
                "denominator polynomial is identically zero".into(),
            ));
        }
        let numerator = trim_leading_zeros(numerator);
        let numerator = if numerator.is_empty() {
            &[0.0][..]
        } else {
            numerator
        };
        let transfer_function_dc_gain = if denominator.last() == Some(&0.0) {
            None
        } else {
            Some(checked_ratio(
                numerator.last().copied().unwrap_or(0.0),
                denominator.last().copied().unwrap_or(0.0),
                "transfer-function DC gain",
            )?)
        };

        let numerator_degree = if numerator == [0.0] {
            0
        } else {
            numerator.len() - 1
        };
        let denominator_degree = denominator.len() - 1;
        if numerator != [0.0] && numerator_degree > denominator_degree {
            return Err(LaplaceError::InvalidDefinition(format!(
                "improper transfer function: numerator degree {numerator_degree} exceeds denominator degree {denominator_degree}; input derivatives are not supported"
            )));
        }

        if denominator_degree == 0 {
            let gain = checked_ratio(
                numerator.last().copied().unwrap_or(0.0),
                denominator[0],
                "static gain",
            )?;
            return Ok(Self {
                a: vec![],
                b: vec![],
                c: vec![],
                d: gain,
                transfer_function_dc_gain,
                transfer_function: None,
                state: vec![],
                state_derivative: vec![],
                state_prev: vec![],
                state_older: vec![],
                derivative_prev: vec![],
                output_abstol: None,
                candidate_valid: false,
                candidate_seeds_history: false,
                order: 0,
            });
        }

        let leading_denominator = denominator[0];
        let denom_norm = denominator
            .iter()
            .enumerate()
            .map(|(index, coefficient)| {
                checked_ratio(
                    *coefficient,
                    leading_denominator,
                    &format!("normalized denominator coefficient {index}"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;

        let mut num_norm = vec![0.0; denominator.len()];
        let offset = denominator.len() - numerator.len();
        for (index, coefficient) in numerator.iter().enumerate() {
            num_norm[offset + index] = checked_ratio(
                *coefficient,
                leading_denominator,
                &format!("normalized numerator coefficient {index}"),
            )?;
        }

        let n = denominator_degree;
        let mut a_matrix = vec![vec![0.0; n]; n];
        let mut b_vec = vec![0.0; n];
        let mut c_vec = vec![0.0; n];

        for (i, row) in a_matrix.iter_mut().enumerate().take(n - 1) {
            row[i + 1] = 1.0;
        }
        for i in 0..n {
            a_matrix[n - 1][i] = -denom_norm[n - i];
        }
        b_vec[n - 1] = 1.0;

        let d_scalar = num_norm[0];
        for i in 0..n {
            let product = num_norm[0] * denom_norm[n - i];
            let value = num_norm[n - i] - product;
            if !product.is_finite() || !value.is_finite() {
                return Err(LaplaceError::InvalidDefinition(
                    "state-space realization overflowed while combining coefficients".into(),
                ));
            }
            c_vec[i] = value;
        }

        let filter = Self {
            a: a_matrix,
            b: b_vec,
            c: c_vec,
            d: d_scalar,
            transfer_function_dc_gain,
            transfer_function: Some(TransferFunctionCoefficients {
                numerator: numerator.iter().rev().copied().collect(),
                denominator: denominator.iter().rev().copied().collect(),
            }),
            state: vec![0.0; n],
            state_derivative: vec![0.0; n],
            state_prev: vec![0.0; n],
            state_older: vec![0.0; n],
            derivative_prev: vec![0.0; n],
            output_abstol: None,
            candidate_valid: false,
            candidate_seeds_history: false,
            order: n,
        };
        filter.validate_structure()?;
        Ok(filter)
    }

    /// Create from poles and zeros with gain
    ///
    /// H(s) = gain * prod(s - zeros) / prod(s - poles)
    pub fn from_poles_zeros(
        poles: &[Complex64],
        zeros: &[Complex64],
        gain: f64,
    ) -> Result<Self, LaplaceError> {
        if !gain.is_finite() {
            return Err(LaplaceError::InvalidDefinition(
                "pole-zero gain must be finite".into(),
            ));
        }
        if poles.is_empty() && zeros.is_empty() {
            return Ok(Self {
                a: vec![],
                b: vec![],
                c: vec![],
                d: gain,
                transfer_function_dc_gain: Some(gain),
                transfer_function: None,
                state: vec![],
                state_derivative: vec![],
                state_prev: vec![],
                state_older: vec![],
                derivative_prev: vec![],
                output_abstol: None,
                candidate_valid: false,
                candidate_seeds_history: false,
                order: 0,
            });
        }

        // Convert poles/zeros to polynomial coefficients
        let numerator = Self::roots_to_poly(zeros)?;
        let denominator = Self::roots_to_poly(poles)?;

        // Scale numerator by gain
        let scaled_num = numerator
            .iter()
            .map(|coefficient| {
                let scaled = coefficient * gain;
                if scaled.is_finite() && (scaled != 0.0 || *coefficient == 0.0 || gain == 0.0) {
                    Ok(scaled)
                } else {
                    Err(LaplaceError::InvalidDefinition(
                        "pole-zero gain scaling overflowed or underflowed".into(),
                    ))
                }
            })
            .collect::<Result<Vec<_>, _>>()?;

        Self::from_transfer_function(&scaled_num, &denominator)
    }

    /// Convert roots to polynomial coefficients (descending powers)
    fn roots_to_poly(roots: &[Complex64]) -> Result<Vec<f64>, LaplaceError> {
        if roots.is_empty() {
            return Ok(vec![1.0]);
        }

        validate_conjugate_roots(roots)?;
        let mut poly = vec![Complex64::new(1.0, 0.0)];
        let mut magnitude_bound = vec![1.0];
        for root in roots {
            let mut new_poly = vec![Complex64::new(0.0, 0.0); poly.len() + 1];
            let mut new_bound = vec![0.0; magnitude_bound.len() + 1];
            for (i, &coeff) in poly.iter().enumerate() {
                new_poly[i] += coeff;
                new_poly[i + 1] -= coeff * *root;
                new_bound[i] += magnitude_bound[i];
                new_bound[i + 1] += magnitude_bound[i] * root.re.va_hypot(root.im);
            }
            if new_poly
                .iter()
                .any(|coefficient| !coefficient.re.is_finite() || !coefficient.im.is_finite())
                || new_bound.iter().any(|bound| !bound.is_finite())
            {
                return Err(LaplaceError::InvalidDefinition(
                    "root expansion overflowed".into(),
                ));
            }
            poly = new_poly;
            magnitude_bound = new_bound;
        }

        poly.into_iter()
            .zip(magnitude_bound)
            .enumerate()
            .map(|(index, (coefficient, bound))| {
                let tolerance = ROOT_RELATIVE_TOLERANCE * bound;
                if coefficient.im.abs() > tolerance {
                    Err(LaplaceError::InvalidDefinition(format!(
                        "root expansion produced a non-real coefficient at index {index} (imaginary residual {})",
                        coefficient.im
                    )))
                } else {
                    Ok(coefficient.re)
                }
            })
            .collect()
    }

    /// Convert (re, im) root pairs to real polynomial coefficients in
    /// ascending powers of s, validating that complex roots cancel.
    pub fn roots_to_polynomial_ascending(roots: &[(f64, f64)]) -> Result<Vec<f64>, LaplaceError> {
        let complex_roots: Vec<Complex64> = roots
            .iter()
            .map(|&(re, im)| Complex64::new(re, im))
            .collect();

        let mut descending = Self::roots_to_poly(&complex_roots)?;
        descending.reverse();
        Ok(descending)
    }

    /// Create a unity gain passthrough filter
    pub fn unity_gain() -> Self {
        Self {
            a: vec![],
            b: vec![],
            c: vec![],
            d: 1.0,
            transfer_function_dc_gain: Some(1.0),
            transfer_function: None,
            state: vec![],
            state_derivative: vec![],
            state_prev: vec![],
            state_older: vec![],
            derivative_prev: vec![],
            output_abstol: None,
            candidate_valid: false,
            candidate_seeds_history: false,
            order: 0,
        }
    }

    /// Create a first-order lowpass filter with cutoff frequency
    /// H(s) = omega_c / (s + omega_c)
    #[cfg(test)]
    pub fn lowpass_first_order(cutoff_hz: f64) -> Result<Self, LaplaceError> {
        let omega_c = 2.0 * PI * cutoff_hz;
        Self::from_transfer_function(&[omega_c], &[1.0, omega_c])
    }

    /// Create a differentiator with time constant tau
    /// H(s) = tau*s / (tau*s + 1)
    #[cfg(test)]
    pub fn differentiator(tau: f64) -> Result<Self, LaplaceError> {
        Self::from_transfer_function(&[tau, 0.0], &[tau, 1.0])
    }

    /// Create an integrator with time constant tau (leaky)
    /// H(s) = 1 / (tau*s + 1)
    pub fn integrator(tau: f64) -> Result<Self, LaplaceError> {
        Self::from_transfer_function(&[1.0], &[tau, 1.0])
    }

    /// Evaluate an in-flight Backward Euler candidate.
    ///
    /// This compatibility entrypoint constructs the same companion rule used
    /// by [`IntegrationCoefficients::backward_euler`] and delegates to
    /// [`Self::step_with_integration`].
    pub fn step(&mut self, input: f64, timestep: f64) -> Result<f64, LaplaceError> {
        // Preserve the historical order-zero API contract: a purely static
        // transfer has no timestep to validate.
        if self.order == 0 {
            let unit = IntegrationCoefficients::backward_euler(1.0)
                .map_err(|error| LaplaceError::InvalidEvaluation(error.to_string()))?;
            return self.step_with_integration(input, unit);
        }
        if !timestep.is_finite() || timestep <= 0.0 {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "transient timestep must be finite and positive, got {timestep}"
            )));
        }
        // A positive finite interval the rule can represent is always active,
        // so the constructor's refusal is the only remaining way to fail.
        let coefficients = IntegrationCoefficients::backward_euler(timestep)
            .map_err(|error| LaplaceError::InvalidEvaluation(error.to_string()))?;
        self.step_with_integration(input, coefficients)
    }

    /// Evaluate an in-flight candidate using the solver's exact companion
    /// rule.
    ///
    /// For
    ///
    /// ```text
    /// x_dot[n] = g*x[n] - p*x[n-1] - o*x[n-2] - q*x_dot[n-1]
    /// ```
    ///
    /// and the state equation `x_dot = A*x + B*u`, this solves
    ///
    /// ```text
    /// (g*I - A)*x[n] = p*x[n-1] + o*x[n-2] + q*x_dot[n-1] + B*u[n]
    /// ```
    ///
    /// Repeated calls always start from accepted history and replace the
    /// speculative candidate, so rejected Newton passes cannot advance the
    /// filter.
    pub fn step_with_integration(
        &mut self,
        input: f64,
        coefficients: IntegrationCoefficients,
    ) -> Result<f64, LaplaceError> {
        self.candidate_valid = false;
        self.candidate_seeds_history = false;
        self.validate_structure()?;
        validate_integration_coefficients(coefficients)?;
        if !input.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(
                "input must be finite".into(),
            ));
        }
        if self.order == 0 {
            return checked_product(self.d, input, "static output");
        }

        let output = self.step_checked(input, coefficients)?;
        self.candidate_valid = true;
        Ok(output)
    }

    /// Return the exact coefficient of the current input in a Backward Euler
    /// transient evaluation at `timestep`.
    ///
    /// For the realization evaluated by [`Self::step`], the coefficient is
    ///
    /// ```text
    /// D + h*C*(I - h*A)^(-1)*B
    /// ```
    ///
    /// This is intentionally distinct from the DC gain. It is a read-only
    /// calculation: neither accepted state nor an in-flight candidate is
    /// changed, so callers can use it during Newton linearization without
    /// affecting transactionality.
    #[cfg(test)]
    pub fn backward_euler_input_gain(&self, timestep: f64) -> Result<f64, LaplaceError> {
        self.validate_structure()?;
        // Preserve the historical order-zero API contract: a purely static
        // transfer has no timestep to validate.
        if self.order == 0 {
            return checked_product(self.d, 1.0, "static transient input gain");
        }
        if !timestep.is_finite() || timestep <= 0.0 {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "transient timestep must be finite and positive, got {timestep}"
            )));
        }
        // As in `step`: past the positivity check the only remaining failure is
        // an interval the companion rule refuses to represent.
        let coefficients = IntegrationCoefficients::backward_euler(timestep)
            .map_err(|error| LaplaceError::InvalidEvaluation(error.to_string()))?;
        self.transient_input_gain(coefficients)
    }

    /// Return the exact coefficient of the current input under the supplied
    /// companion rule. This is read-only and therefore safe to use from every
    /// Newton/Jacobian evaluation path.
    pub fn transient_input_gain(
        &self,
        coefficients: IntegrationCoefficients,
    ) -> Result<f64, LaplaceError> {
        self.validate_structure()?;
        validate_integration_coefficients(coefficients)?;
        if self.order == 0 {
            return checked_product(self.d, 1.0, "static transient input gain");
        }

        let (matrix, scale) = self.integration_matrix(coefficients)?;
        let rhs = self
            .b
            .iter()
            .map(|coefficient| coefficient / scale)
            .collect::<Vec<_>>();
        if rhs.iter().any(|value| !value.is_finite()) {
            return Err(LaplaceError::InvalidEvaluation(
                "transient input-gain right-hand side overflowed".into(),
            ));
        }

        let state_gain = solve_real_system(matrix, rhs, "transient")?;
        checked_state_output(&self.c, &state_gain, self.d, 1.0)
    }

    /// Evaluate and publish a DC-equilibrium candidate for transient startup.
    ///
    /// The equilibrium is solved into temporary storage and becomes eligible
    /// for [`Self::commit`] only after both the solve and output evaluation
    /// complete successfully. Repeated Newton passes therefore replace the
    /// candidate, while a failed or skipped final pass cannot commit stale
    /// state. Order-zero filters remain stateless.
    pub(crate) fn dc_candidate(&mut self, input: f64) -> Result<f64, LaplaceError> {
        self.candidate_valid = false;
        self.candidate_seeds_history = false;
        let (equilibrium, output) = self.dc_equilibrium(input)?;
        if let Some(equilibrium) = equilibrium {
            self.state.copy_from_slice(&equilibrium);
            self.state_derivative.fill(0.0);
            self.candidate_valid = true;
            self.candidate_seeds_history = true;
        }
        Ok(output)
    }

    /// Observe y = C*x + D*u with the settled internal state held fixed.
    ///
    /// A static DAE observation removes derivative equations; it must neither
    /// integrate the input again nor replace the retained state with a DC solve.
    /// Before candidate evaluation, the accepted state is the available snapshot.
    pub(crate) fn static_dae_output(&self, input: f64) -> Result<f64, LaplaceError> {
        self.validate_structure()?;
        if !input.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(
                "input must be finite".into(),
            ));
        }
        let state = if self.candidate_valid {
            &self.state
        } else {
            &self.state_prev
        };
        checked_state_output(&self.c, state, self.d, input)
    }

    /// The realization `(A, B, C, D)` this filter integrates in transient,
    /// for a caller that exports its states as descriptor columns.
    pub(crate) fn realization(&self) -> Result<StateSpaceRealization<'_>, LaplaceError> {
        self.validate_structure()?;
        Ok(StateSpaceRealization {
            a: &self.a,
            b: &self.b,
            c: &self.c,
            d: self.d,
        })
    }

    /// Differentiate only the direct input term of a static DAE observation.
    pub(crate) fn static_dae_input_action(
        &self,
        input_derivative: f64,
    ) -> Result<f64, LaplaceError> {
        self.validate_structure()?;
        checked_product(self.d, input_derivative, "static DAE input action")
    }

    /// A stateless realization only multiplies the current input by D. The
    /// front end still validates epsilon, but there is no integration error
    /// to control. Omission preserves the solver's existing timestep policy.
    pub(crate) fn set_output_abstol(&mut self, abstol: Option<f64>) {
        self.output_abstol = abstol.filter(|_| self.order != 0);
    }

    pub(crate) fn output_abstol(&self) -> Option<f64> {
        self.output_abstol
    }

    /// Read the converged candidate once, before commit. The state coordinates
    /// depend on the realization and can have different units. Project through
    /// C before comparing to epsilon and leave the algebraic D*u out entirely.
    /// A rejected candidate never enters the accepted differences.
    pub(crate) fn truncation_limit(
        &self,
        rule: IntegrationCoefficients,
        dt: f64,
        previous_dt: f64,
        reltol: f64,
    ) -> Option<f64> {
        let abstol = self.output_abstol?;
        if !self.candidate_valid || self.candidate_seeds_history || !rule.active {
            return None;
        }
        let states = self
            .c
            .iter()
            .enumerate()
            .map(|(i, &weight)| LaplaceOutputState {
                weight,
                current: self.state[i],
                previous: self.state_prev[i],
                older: self.state_older[i],
                slope: self.state_derivative[i],
                previous_slope: self.derivative_prev[i],
            });
        Self::output_truncation_limit(rule, dt, previous_dt, reltol, abstol, states)
    }

    /// Both the local realization and a solver-coupled output use the
    /// error of Cx, independent of feedthrough or state coordinates.
    pub(crate) fn output_truncation_limit(
        rule: IntegrationCoefficients,
        dt: f64,
        previous_dt: f64,
        reltol: f64,
        abstol: f64,
        states: impl Iterator<Item = LaplaceOutputState>,
    ) -> Option<f64> {
        let trap = rule.previous_derivative_scale != 0.0;
        let second_order = (trap || rule.older_value_scale != 0.0) && previous_dt > 0.0;
        let mut current = 0.0;
        let mut previous = 0.0;
        let mut slope_change = 0.0;
        let mut old_defect = 0.0;
        for state in states {
            current += state.weight * state.current;
            previous += state.weight * state.previous;
            slope_change += state.weight * (dt * (state.slope - state.previous_slope));
            if second_order {
                old_defect += state.weight
                    * (previous_dt * state.previous_slope - (state.previous - state.older));
            }
        }
        let tolerance = abstol + reltol * current.abs().max(previous.abs());
        let error = if second_order {
            // Reconstruct the previous slope change from the endpoint and
            // the secant. For trapezoidal this is exactly p*(y'_n-y'_{n-1}).
            // Subtract it at the current width h to estimate
            // h^2*(h+p)*d³y/dt³/2. Convert that to the local output defect:
            // h^3*d³y/dt³/12 for trapezoidal, h*(h+p)*d³y/dt³/(6*a0) for BDF2.
            let ratio = dt / previous_dt;
            let difference = slope_change - 2.0 * ratio * ratio * old_defect;
            if trap {
                difference.abs() * (dt / (dt + previous_dt)) / 6.0
            } else {
                difference.abs() / (3.0 * (dt * rule.derivative_scale))
            }
        } else {
            // Backward Euler: h^2*y''/2.
            0.5 * slope_change.abs()
        };
        if error == 0.0 {
            return None;
        }
        let budget = tolerance / error;
        let factor = if second_order {
            budget.va_cbrt()
        } else {
            budget.sqrt()
        };
        // The solver retries limits at or below 90% of this width. Keep
        // severe retries bounded even across a discontinuous input.
        let limit = dt * (0.9 * factor).max(0.1);
        log::trace!(
            "Laplace LTE dt={dt:e} abstol={abstol:e} tolerance={tolerance:e} error={error:e} limit={limit:e}"
        );
        Some(limit)
    }

    /// Commit the most recently evaluated candidate.
    pub fn commit(&mut self) {
        if self.candidate_valid {
            if self.candidate_seeds_history {
                self.state_older.clone_from(&self.state);
                self.derivative_prev.fill(0.0);
            } else {
                self.state_older.clone_from(&self.state_prev);
                self.derivative_prev.clone_from(&self.state_derivative);
            }
            self.state_prev.clone_from(&self.state);
            self.candidate_valid = false;
            self.candidate_seeds_history = false;
        }
    }

    /// Promote a successfully evaluated transient operating-point candidate
    /// when the solver activates its first integration rule.
    pub(crate) fn promote_operating_point_candidate(&mut self) {
        if self.candidate_valid && self.candidate_seeds_history {
            self.commit();
        }
    }

    /// Start one complete device evaluation pass by invalidating any state
    /// candidate left by the preceding pass.
    pub(crate) fn begin_evaluation(&mut self) {
        self.candidate_valid = false;
        self.candidate_seeds_history = false;
    }

    /// Validate the candidate that would be committed, without mutation.
    pub(crate) fn validate_commit(&self) -> Result<(), LaplaceError> {
        self.validate_structure()?;
        if self.candidate_valid
            && (self.state.iter().any(|value| !value.is_finite())
                || self.state_derivative.iter().any(|value| !value.is_finite()))
        {
            return Err(LaplaceError::InvalidEvaluation(
                "Laplace candidate state or derivative is not finite".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn checkpoint(&self) -> LaplaceCheckpoint {
        LaplaceCheckpoint {
            state: self.state_prev.clone(),
            older_state: self.state_older.clone(),
            derivative: self.derivative_prev.clone(),
        }
    }

    pub(crate) fn validate_checkpoint_ready(&self) -> Result<(), LaplaceError> {
        self.validate_structure()?;
        if self.candidate_valid {
            return Err(LaplaceError::InvalidEvaluation(
                "Laplace filter has an in-flight Newton candidate".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn validate_checkpoint(
        &self,
        checkpoint: &LaplaceCheckpoint,
    ) -> Result<(), LaplaceError> {
        self.validate_structure()?;
        if checkpoint.state.len() != self.order {
            return Err(LaplaceError::InvalidDefinition(format!(
                "checkpoint state length is {}, expected {}",
                checkpoint.state.len(),
                self.order
            )));
        }
        if checkpoint.older_state.len() != self.order || checkpoint.derivative.len() != self.order {
            return Err(LaplaceError::InvalidDefinition(format!(
                "checkpoint older-state/derivative lengths are {}/{}, expected {}/{}",
                checkpoint.older_state.len(),
                checkpoint.derivative.len(),
                self.order,
                self.order
            )));
        }
        if checkpoint
            .state
            .iter()
            .chain(&checkpoint.older_state)
            .chain(&checkpoint.derivative)
            .any(|value| !value.is_finite())
        {
            return Err(LaplaceError::InvalidDefinition(
                "checkpoint state history contains a non-finite value".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn restore_checkpoint(&mut self, checkpoint: &LaplaceCheckpoint) {
        self.state_prev.copy_from_slice(&checkpoint.state);
        self.state_older.copy_from_slice(&checkpoint.older_state);
        self.derivative_prev.copy_from_slice(&checkpoint.derivative);
        self.state.copy_from_slice(&checkpoint.state);
        self.state_derivative
            .copy_from_slice(&checkpoint.derivative);
        self.candidate_valid = false;
        self.candidate_seeds_history = false;
    }

    fn step_checked(
        &mut self,
        input: f64,
        coefficients: IntegrationCoefficients,
    ) -> Result<f64, LaplaceError> {
        let candidate = self.solve_candidate(input, coefficients)?;
        let output = checked_state_output(&self.c, &candidate, self.d, input)?;
        let derivative = self.physical_derivative(&candidate, input)?;
        self.state.copy_from_slice(&candidate);
        self.state_derivative.copy_from_slice(&derivative);
        Ok(output)
    }

    /// Read the output of a frozen noise-transfer stage without cloning its
    /// matrices and accepted histories or publishing a Newton candidate.
    pub(crate) fn noise_output(&self, input: f64, dt: f64) -> Result<(f64, f64), LaplaceError> {
        if self.order == 0 {
            return Ok((self.d, checked_product(self.d, input, "static output")?));
        }
        let coefficients = IntegrationCoefficients::backward_euler(dt)
            .map_err(|error| LaplaceError::InvalidEvaluation(error.to_string()))?;
        let candidate = self.solve_candidate(input, coefficients)?;
        Ok((
            self.d,
            checked_state_output(&self.c, &candidate, self.d, input)?,
        ))
    }

    fn solve_candidate(
        &self,
        input: f64,
        coefficients: IntegrationCoefficients,
    ) -> Result<Vec<f64>, LaplaceError> {
        let (matrix, scale) = self.integration_matrix(coefficients)?;
        let previous_scale = coefficients.previous_value_scale / scale;
        let older_scale = coefficients.older_value_scale / scale;
        let derivative_scale = coefficients.previous_derivative_scale / scale;

        let rhs = (0..self.order)
            .map(|index| {
                let history = older_scale.mul_add(
                    self.state_older[index],
                    previous_scale * self.state_prev[index],
                );
                let history = derivative_scale.mul_add(self.derivative_prev[index], history);
                (self.b[index] / scale).mul_add(input, history)
            })
            .collect::<Vec<_>>();
        if rhs.iter().any(|value| !value.is_finite()) {
            return Err(LaplaceError::InvalidEvaluation(
                "transient right-hand side overflowed".into(),
            ));
        }

        solve_real_system(matrix, rhs, "transient")
    }

    fn integration_matrix(
        &self,
        coefficients: IntegrationCoefficients,
    ) -> Result<(Vec<Vec<f64>>, f64), LaplaceError> {
        let scale = self
            .a
            .iter()
            .flatten()
            .chain(&self.b)
            .map(|value| value.abs())
            .chain([
                coefficients.derivative_scale.abs(),
                coefficients.previous_value_scale.abs(),
                coefficients.older_value_scale.abs(),
                coefficients.previous_derivative_scale.abs(),
            ])
            .fold(0.0_f64, f64::max);
        if !scale.is_finite() || scale == 0.0 {
            return Err(LaplaceError::InvalidEvaluation(
                "transient state equation has an invalid scaling factor".into(),
            ));
        }
        let mut matrix = vec![vec![0.0; self.order]; self.order];
        for (i, row) in matrix.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                *cell = if i == j {
                    coefficients.derivative_scale / scale
                } else {
                    0.0
                };
                *cell -= self.a[i][j] / scale;
                if !cell.is_finite() {
                    return Err(LaplaceError::InvalidEvaluation(
                        "transient state matrix overflowed".into(),
                    ));
                }
            }
        }
        Ok((matrix, scale))
    }

    fn physical_derivative(&self, state: &[f64], input: f64) -> Result<Vec<f64>, LaplaceError> {
        let mut derivative = Vec::with_capacity(self.order);
        for (row_index, row) in self.a.iter().enumerate() {
            let scale = row
                .iter()
                .map(|value| value.abs())
                .chain(std::iter::once(self.b[row_index].abs()))
                .fold(0.0_f64, f64::max);
            if scale == 0.0 {
                derivative.push(0.0);
                continue;
            }
            if !scale.is_finite() {
                return Err(LaplaceError::InvalidEvaluation(
                    "transient derivative has an invalid scaling factor".into(),
                ));
            }
            let normalized = row
                .iter()
                .zip(state)
                .fold(0.0, |sum, (&coefficient, &value)| {
                    (coefficient / scale).mul_add(value, sum)
                });
            let normalized = (self.b[row_index] / scale).mul_add(input, normalized);
            let value = normalized * scale;
            if !value.is_finite() {
                return Err(LaplaceError::InvalidEvaluation(
                    "transient state derivative overflowed".into(),
                ));
            }
            derivative.push(value);
        }
        Ok(derivative)
    }

    /// Get DC output (s=0) for a given input
    pub fn dc_output(&self, input: f64) -> Result<f64, LaplaceError> {
        self.validate_structure()?;
        if !input.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(
                "input must be finite".into(),
            ));
        }
        if let Some(gain) = self.transfer_function_dc_gain {
            return checked_product(gain, input, "DC output");
        }
        self.dc_equilibrium(input).map(|(_, output)| output)
    }

    fn dc_equilibrium(&self, input: f64) -> Result<(Option<Vec<f64>>, f64), LaplaceError> {
        self.validate_structure()?;
        if !input.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(
                "input must be finite".into(),
            ));
        }
        if self.order == 0 {
            return checked_product(self.d, input, "DC output").map(|output| (None, output));
        }

        let matrix = self
            .a
            .iter()
            .map(|row| row.iter().map(|value| -*value).collect())
            .collect();
        let rhs = self.b.iter().map(|value| *value * input).collect();
        let equilibrium = solve_real_system(matrix, rhs, "DC equilibrium")?;
        let output = if let Some(gain) = self.transfer_function_dc_gain {
            checked_product(gain, input, "DC output")?
        } else {
            checked_state_output(&self.c, &equilibrium, self.d, input)?
        };
        Ok((Some(equilibrium), output))
    }

    /// Reset all accepted and speculative state to zero for a new analysis.
    /// The compiled state-space realization remains unchanged.
    pub fn reset(&mut self) {
        self.state.fill(0.0);
        self.state_derivative.fill(0.0);
        self.state_prev.fill(0.0);
        self.state_older.fill(0.0);
        self.derivative_prev.fill(0.0);
        self.candidate_valid = false;
        self.candidate_seeds_history = false;
    }

    /// Set initial state
    pub fn set_initial_state(&mut self, initial: &[f64]) -> Result<(), LaplaceError> {
        self.validate_structure()?;
        if initial.len() != self.order {
            return Err(LaplaceError::InvalidDefinition(format!(
                "initial-state length {} does not match filter order {}",
                initial.len(),
                self.order
            )));
        }
        if initial.iter().any(|value| !value.is_finite()) {
            return Err(LaplaceError::InvalidDefinition(
                "initial state must contain only finite values".into(),
            ));
        }
        self.state.copy_from_slice(initial);
        self.state_derivative.fill(0.0);
        self.state_prev.copy_from_slice(initial);
        self.state_older.copy_from_slice(initial);
        self.derivative_prev.fill(0.0);
        self.candidate_valid = false;
        self.candidate_seeds_history = false;
        Ok(())
    }

    /// Compute the rectangular frequency response `H(j*2*pi*f)` at `freq_hz`.
    ///
    /// Returning the rectangular value directly avoids the avoidable
    /// magnitude/phase round trip needed by AC matrix stamping.
    pub fn frequency_response_rectangular(&self, freq_hz: f64) -> Result<(f64, f64), LaplaceError> {
        self.validate_structure()?;
        if !freq_hz.is_finite() || freq_hz < 0.0 {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "frequency must be finite and nonnegative, got {freq_hz}"
            )));
        }
        let omega = 2.0 * PI * freq_hz;
        if !omega.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "angular frequency overflows f64 for {freq_hz} Hz"
            )));
        }

        if self.order == 0 {
            return Ok((self.d, 0.0));
        }

        if let Some(transfer) = &self.transfer_function {
            let [real, imaginary] = bounded_complex_polynomial_ratio(
                &transfer.numerator,
                &transfer.denominator,
                [0.0, omega],
            )
            .map_err(|error| match error {
                ArithmeticError::ZeroDenominator => {
                    LaplaceError::SingularSystem("frequency-response")
                }
                ArithmeticError::Underflow => LaplaceError::InvalidEvaluation(
                    "frequency-response component underflows f64".into(),
                ),
                ArithmeticError::Overflow { .. } => LaplaceError::InvalidEvaluation(
                    "frequency-response component overflows f64".into(),
                ),
                other => LaplaceError::InvalidEvaluation(format!(
                    "frequency-response polynomial evaluation failed: {other:?}"
                )),
            })?;
            return Ok((real, imaginary));
        }

        // Evaluate H(jw) = C * (jwI - A)^(-1) * B + D directly from the
        // state-space form so the response stays consistent with the runtime
        // filter realization instead of relying on reconstructed polynomials.
        let state = solve_complex_system(&self.a, &self.b, omega)?;

        let mut response = Complex64::new(self.d, 0.0);
        for (&c, state_value) in self.c.iter().zip(state.iter()) {
            response += Complex64::new(c, 0.0) * *state_value;
        }

        if !response.re.is_finite() || !response.im.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(
                "frequency response is non-finite".into(),
            ));
        }
        Ok((response.re, response.im))
    }

    /// `H(jω)` at a signed angular frequency, as `(re, im)`. A real filter's
    /// response at `-ω` is the conjugate of its response at `ω`.
    pub fn transfer_at(&self, omega: f64) -> Result<(f64, f64), LaplaceError> {
        if !omega.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "angular frequency must be finite, got {omega}"
            )));
        }
        let (real, imaginary) = self.frequency_response_rectangular(omega.abs() / (2.0 * PI))?;
        Ok(if omega < 0.0 {
            (real, -imaginary)
        } else {
            (real, imaginary)
        })
    }

    /// `(H(jω₁) - H(jω₀)) / (j(ω₁ - ω₀))`, or `dH/d(jω)` at `ω₀` when the two
    /// are equal, as `(re, im)`.
    ///
    /// The resolvent identity `R(s₁) - R(s₀) = (s₀ - s₁) R(s₁) R(s₀)`, with
    /// `R(s) = (sI - A)⁻¹`, gives the difference as `-C R(s₁) R(s₀) B`
    /// without subtracting two responses, so it keeps its accuracy however
    /// close the two frequencies are.
    pub fn transfer_divided_difference(
        &self,
        omega0: f64,
        omega1: f64,
    ) -> Result<(f64, f64), LaplaceError> {
        self.validate_structure()?;
        if !omega0.is_finite() || !omega1.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "angular frequencies must be finite, got {omega0} and {omega1}"
            )));
        }
        if self.order == 0 {
            return Ok((0.0, 0.0));
        }
        let first = solve_complex_system(&self.a, &self.b, omega0)?;
        let second = solve_complex_resolvent(&self.a, first, omega1)?;
        let mut difference = Complex64::new(0.0, 0.0);
        for (&c, value) in self.c.iter().zip(&second) {
            difference -= Complex64::new(c, 0.0) * *value;
        }
        if !difference.re.is_finite() || !difference.im.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(
                "frequency-response difference is non-finite".into(),
            ));
        }
        Ok((difference.re, difference.im))
    }

    /// Compute frequency-response magnitude and phase at `freq_hz`.
    #[cfg(test)]
    pub fn frequency_response(&self, freq_hz: f64) -> Result<(f64, f64), LaplaceError> {
        let (real, imag) = self.frequency_response_rectangular(freq_hz)?;
        let response = Complex64::new(real, imag);
        let magnitude = response.re.va_hypot(response.im);
        let phase = response.im.va_atan2(response.re);
        if !magnitude.is_finite() || !phase.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(
                "frequency response magnitude or phase is non-finite".into(),
            ));
        }
        Ok((magnitude, phase))
    }

    fn validate_structure(&self) -> Result<(), LaplaceError> {
        if let Some(transfer) = &self.transfer_function {
            if transfer.denominator.len().checked_sub(1) != Some(self.order)
                || transfer.numerator.is_empty()
                || transfer.numerator.len() > transfer.denominator.len()
                || transfer.denominator.last() == Some(&0.0)
            {
                return Err(LaplaceError::InvalidDefinition(
                    "retained transfer coefficients do not match the filter order".into(),
                ));
            }
            validate_finite_coefficients("retained numerator", &transfer.numerator)?;
            validate_finite_coefficients("retained denominator", &transfer.denominator)?;
        }
        let dimensions_match = self.a.len() == self.order
            && self.a.iter().all(|row| row.len() == self.order)
            && self.b.len() == self.order
            && self.c.len() == self.order
            && self.state.len() == self.order
            && self.state_derivative.len() == self.order
            && self.state_prev.len() == self.order
            && self.state_older.len() == self.order
            && self.derivative_prev.len() == self.order;
        if !dimensions_match {
            return Err(LaplaceError::InvalidDefinition(format!(
                "state-space dimensions do not match declared order {}",
                self.order
            )));
        }
        if !self.d.is_finite()
            || self
                .transfer_function_dc_gain
                .is_some_and(|gain| !gain.is_finite())
            || self
                .a
                .iter()
                .flatten()
                .chain(self.b.iter())
                .chain(self.c.iter())
                .chain(self.state.iter())
                .chain(self.state_derivative.iter())
                .chain(self.state_prev.iter())
                .chain(self.state_older.iter())
                .chain(self.derivative_prev.iter())
                .any(|value| !value.is_finite())
        {
            return Err(LaplaceError::InvalidDefinition(
                "state-space matrices, states, and feedthrough must be finite".into(),
            ));
        }
        Ok(())
    }
}

fn validate_integration_coefficients(
    coefficients: IntegrationCoefficients,
) -> Result<(), LaplaceError> {
    coefficients.validate().map_err(|error| {
        LaplaceError::InvalidEvaluation(format!("invalid integration coefficients: {error}"))
    })?;
    if !coefficients.active {
        return Err(LaplaceError::InvalidEvaluation(
            "transient integration coefficients must be active".into(),
        ));
    }
    Ok(())
}

fn solve_complex_system(
    a: &[Vec<f64>],
    b: &[f64],
    omega: f64,
) -> Result<Vec<Complex64>, LaplaceError> {
    solve_complex_resolvent(
        a,
        b.iter().map(|&value| Complex64::new(value, 0.0)).collect(),
        omega,
    )
}

/// Solve `(jω I - A) x = rhs`.
fn solve_complex_resolvent(
    a: &[Vec<f64>],
    mut rhs: Vec<Complex64>,
    omega: f64,
) -> Result<Vec<Complex64>, LaplaceError> {
    let n = rhs.len();
    if n == 0 {
        return Ok(Vec::new());
    }

    let mut mat = vec![vec![Complex64::new(0.0, 0.0); n]; n];

    for i in 0..n {
        for j in 0..n {
            let imag = if i == j { omega } else { 0.0 };
            mat[i][j] = Complex64::new(-a[i][j], imag);
        }
    }

    for k in 0..n {
        let mut pivot_row = None;
        let mut best_ratio = 0.0;
        for (row_idx, row) in mat.iter().enumerate().skip(k) {
            let row_scale = row
                .iter()
                .skip(k)
                .map(|value| complex_scale(*value))
                .fold(0.0_f64, f64::max);
            if row_scale == 0.0 || !row_scale.is_finite() {
                continue;
            }
            let ratio = complex_scale(row[k]) / row_scale;
            if ratio > best_ratio {
                best_ratio = ratio;
                pivot_row = Some(row_idx);
            }
        }

        if best_ratio <= PIVOT_RELATIVE_TOLERANCE * (n - k) as f64 {
            return Err(LaplaceError::SingularSystem("frequency-response"));
        }

        let pivot_row = pivot_row.ok_or(LaplaceError::SingularSystem("frequency-response"))?;

        if pivot_row != k {
            mat.swap(k, pivot_row);
            rhs.swap(k, pivot_row);
        }

        let pivot = mat[k][k];
        let pivot_row_values = mat[k].clone();
        let rhs_pivot = rhs[k];
        for row_idx in (k + 1)..n {
            let factor =
                checked_complex_ratio(mat[row_idx][k], pivot, "frequency-response elimination")?;
            mat[row_idx][k] = Complex64::new(0.0, 0.0);
            for col_idx in (k + 1)..n {
                mat[row_idx][col_idx] -= multiply_complex(factor, pivot_row_values[col_idx]);
            }
            rhs[row_idx] -= multiply_complex(factor, rhs_pivot);
            if !complex_is_finite(rhs[row_idx])
                || mat[row_idx].iter().any(|value| !complex_is_finite(*value))
            {
                return Err(LaplaceError::InvalidEvaluation(
                    "frequency-response solve overflowed".into(),
                ));
            }
        }
    }

    let mut solution = vec![Complex64::new(0.0, 0.0); n];
    for row_idx in (0..n).rev() {
        let pivot = mat[row_idx][row_idx];
        let row_scale = mat[row_idx]
            .iter()
            .skip(row_idx)
            .map(|value| complex_scale(*value))
            .fold(0.0_f64, f64::max);
        if row_scale == 0.0
            || complex_scale(pivot) / row_scale <= PIVOT_RELATIVE_TOLERANCE * (n - row_idx) as f64
        {
            return Err(LaplaceError::SingularSystem("frequency-response"));
        }
        let mut sum = rhs[row_idx];
        for col_idx in (row_idx + 1)..n {
            sum -= multiply_complex(mat[row_idx][col_idx], solution[col_idx]);
        }
        solution[row_idx] =
            checked_complex_ratio(sum, pivot, "frequency-response back substitution")?;
    }

    Ok(solution)
}

fn validate_finite_coefficients(label: &str, coefficients: &[f64]) -> Result<(), LaplaceError> {
    for (index, coefficient) in coefficients.iter().enumerate() {
        if !coefficient.is_finite() {
            return Err(LaplaceError::InvalidDefinition(format!(
                "{label} coefficient {index} must be finite"
            )));
        }
    }
    Ok(())
}

fn trim_leading_zeros(values: &[f64]) -> &[f64] {
    let first_nonzero = values.iter().position(|value| *value != 0.0);
    first_nonzero.map_or(&[], |index| &values[index..])
}

fn checked_ratio(numerator: f64, denominator: f64, context: &str) -> Result<f64, LaplaceError> {
    if denominator == 0.0 {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{context} has a zero denominator"
        )));
    }
    let result = numerator / denominator;
    if !result.is_finite() {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{context} is outside the representable f64 range"
        )));
    }
    if result == 0.0 && numerator != 0.0 {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{context} underflows f64"
        )));
    }
    Ok(result)
}

fn checked_definition_product(left: f64, right: f64, context: &str) -> Result<f64, LaplaceError> {
    if !left.is_finite() || !right.is_finite() {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{context} contains a non-finite factor"
        )));
    }
    let result = left * right;
    if !result.is_finite() {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{context} is outside the representable f64 range"
        )));
    }
    if result == 0.0 && left != 0.0 && right != 0.0 {
        return Err(LaplaceError::InvalidDefinition(format!(
            "{context} underflows f64"
        )));
    }
    Ok(result)
}

fn checked_product(left: f64, right: f64, context: &str) -> Result<f64, LaplaceError> {
    let result = left * right;
    if !result.is_finite() {
        return Err(LaplaceError::InvalidEvaluation(format!(
            "{context} is non-finite"
        )));
    }
    if result == 0.0 && left != 0.0 && right != 0.0 {
        return Err(LaplaceError::InvalidEvaluation(format!(
            "{context} underflows f64"
        )));
    }
    Ok(result)
}

fn relative_match(left: f64, right: f64) -> bool {
    if left == right {
        return true;
    }
    let scale = left.abs().max(right.abs());
    scale != 0.0 && (left - right).abs() <= ROOT_RELATIVE_TOLERANCE * scale
}

fn validate_conjugate_roots(roots: &[Complex64]) -> Result<(), LaplaceError> {
    let mut paired = vec![false; roots.len()];
    for (index, root) in roots.iter().enumerate() {
        if !root.re.is_finite() || !root.im.is_finite() {
            return Err(LaplaceError::InvalidDefinition(format!(
                "root {index} must have finite real and imaginary parts"
            )));
        }
        if paired[index] {
            continue;
        }
        if root.im == 0.0 {
            paired[index] = true;
            continue;
        }
        let mut candidates = roots
            .iter()
            .enumerate()
            .skip(index + 1)
            .filter(|(candidate_index, _)| !paired[*candidate_index]);
        // A nearby root may have its own exact partner later in the array.
        // Consuming it first can strand a valid pair and make acceptance
        // depend on input order. Preserve exact pairs before using tolerance.
        let conjugate = candidates
            .clone()
            .find(|(_, candidate)| root.re == candidate.re && root.im == -candidate.im)
            .or_else(|| {
                candidates.find(|(_, candidate)| {
                    relative_match(root.re, candidate.re) && relative_match(root.im, -candidate.im)
                })
            })
            .map(|(candidate_index, _)| candidate_index);
        let Some(conjugate_index) = conjugate else {
            return Err(LaplaceError::InvalidDefinition(format!(
                "complex root {index} ({}, {}) has no conjugate partner",
                root.re, root.im
            )));
        };
        paired[index] = true;
        paired[conjugate_index] = true;
    }
    Ok(())
}

fn solve_real_system(
    mut matrix: Vec<Vec<f64>>,
    mut rhs: Vec<f64>,
    context: &'static str,
) -> Result<Vec<f64>, LaplaceError> {
    let n = rhs.len();
    if matrix.len() != n || matrix.iter().any(|row| row.len() != n) {
        return Err(LaplaceError::InvalidEvaluation(format!(
            "{context} state-space dimensions are inconsistent"
        )));
    }
    if matrix
        .iter()
        .flatten()
        .chain(rhs.iter())
        .any(|value| !value.is_finite())
    {
        return Err(LaplaceError::InvalidEvaluation(format!(
            "{context} system contains a non-finite value"
        )));
    }

    for k in 0..n {
        let mut pivot_row = None;
        let mut best_ratio = 0.0;
        for (row_index, row) in matrix.iter().enumerate().skip(k) {
            let row_scale = row
                .iter()
                .skip(k)
                .map(|value| value.abs())
                .fold(0.0_f64, f64::max);
            if row_scale == 0.0 {
                continue;
            }
            let ratio = row[k].abs() / row_scale;
            if ratio > best_ratio {
                best_ratio = ratio;
                pivot_row = Some(row_index);
            }
        }
        if best_ratio <= PIVOT_RELATIVE_TOLERANCE * (n - k) as f64 {
            return Err(LaplaceError::SingularSystem(context));
        }
        let pivot_row = pivot_row.ok_or(LaplaceError::SingularSystem(context))?;
        if pivot_row != k {
            matrix.swap(k, pivot_row);
            rhs.swap(k, pivot_row);
        }

        let pivot = matrix[k][k];
        let pivot_values = matrix[k].clone();
        let pivot_rhs = rhs[k];
        for row_index in (k + 1)..n {
            let factor = matrix[row_index][k] / pivot;
            matrix[row_index][k] = 0.0;
            for column_index in (k + 1)..n {
                matrix[row_index][column_index] -= factor * pivot_values[column_index];
            }
            rhs[row_index] -= factor * pivot_rhs;
            if !rhs[row_index].is_finite()
                || matrix[row_index].iter().any(|value| !value.is_finite())
            {
                return Err(LaplaceError::InvalidEvaluation(format!(
                    "{context} solve overflowed"
                )));
            }
        }
    }

    let mut solution = vec![0.0; n];
    for row_index in (0..n).rev() {
        let row_scale = matrix[row_index]
            .iter()
            .skip(row_index)
            .map(|value| value.abs())
            .fold(0.0_f64, f64::max);
        let pivot = matrix[row_index][row_index];
        if row_scale == 0.0
            || pivot.abs() / row_scale <= PIVOT_RELATIVE_TOLERANCE * (n - row_index) as f64
        {
            return Err(LaplaceError::SingularSystem(context));
        }
        let mut sum = rhs[row_index];
        for (coefficient, solved) in matrix[row_index]
            .iter()
            .zip(solution.iter())
            .skip(row_index + 1)
        {
            sum -= coefficient * solved;
        }
        solution[row_index] = sum / pivot;
        if !solution[row_index].is_finite() {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "{context} solution is non-finite"
            )));
        }
    }
    Ok(solution)
}

fn checked_state_output(
    c: &[f64],
    state: &[f64],
    feedthrough: f64,
    input: f64,
) -> Result<f64, LaplaceError> {
    let mut output = feedthrough * input;
    for (coefficient, value) in c.iter().zip(state.iter()) {
        output = coefficient.mul_add(*value, output);
    }
    if output.is_finite() {
        Ok(output)
    } else {
        Err(LaplaceError::InvalidEvaluation(
            "state-space output is non-finite".into(),
        ))
    }
}

fn complex_is_finite(value: Complex64) -> bool {
    value.re.is_finite() && value.im.is_finite()
}

fn complex_scale(value: Complex64) -> f64 {
    value.re.abs().max(value.im.abs())
}

fn checked_complex_ratio(
    numerator: Complex64,
    denominator: Complex64,
    context: &str,
) -> Result<Complex64, LaplaceError> {
    use rspice_veriloga_runtime::arithmetic::sum_products_is_zero;

    if !complex_is_finite(numerator)
        || !complex_is_finite(denominator)
        || denominator == Complex64::new(0.0, 0.0)
    {
        return Err(LaplaceError::InvalidEvaluation(format!(
            "{context} has an invalid divisor or numerator"
        )));
    }
    let mut result = divide_complex(numerator, denominator);
    for (component, terms) in [
        (
            &mut result.re,
            [
                (numerator.re, denominator.re),
                (numerator.im, denominator.im),
            ],
        ),
        (
            &mut result.im,
            [
                (numerator.im, denominator.re),
                (-numerator.re, denominator.im),
            ],
        ),
    ] {
        if !component.is_finite() {
            return Err(LaplaceError::InvalidEvaluation(format!(
                "{context} result overflows f64"
            )));
        }
        if *component == 0.0 {
            if !sum_products_is_zero(terms.into_iter()).map_err(|error| {
                LaplaceError::InvalidEvaluation(format!(
                    "{context} cancellation check failed: {error:?}"
                ))
            })? {
                return Err(LaplaceError::InvalidEvaluation(format!(
                    "{context} nonzero result underflows f64"
                )));
            }
            *component = 0.0;
        }
    }
    Ok(result)
}

/// Laplace transform filter type
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LaplaceFilter {
    /// Pole-zero form: H(s) = gain * prod(s-zeros) / prod(s-poles)
    PoleZero {
        gain: f64,
        poles: Vec<Complex64>,
        zeros: Vec<Complex64>,
    },
    /// Numerator-denominator form: H(s) = N(s)/D(s)
    NumDen {
        numerator: Vec<f64>,
        denominator: Vec<f64>,
    },
}

impl LaplaceFilter {
    /// Convert to state-space representation
    pub fn to_state_space(&self) -> Result<StateSpaceFilter, LaplaceError> {
        match self {
            LaplaceFilter::PoleZero { gain, poles, zeros } => {
                StateSpaceFilter::from_poles_zeros(poles, zeros, *gain)
            }
            LaplaceFilter::NumDen {
                numerator,
                denominator,
            } => StateSpaceFilter::from_transfer_function(numerator, denominator),
        }
    }

    /// Evaluate DC gain
    pub fn dc_gain(&self) -> Result<f64, LaplaceError> {
        match self {
            LaplaceFilter::PoleZero { gain, poles, zeros } => {
                let zeros = zeros
                    .iter()
                    .map(|root| (root.re, root.im))
                    .collect::<Vec<_>>();
                let poles = poles
                    .iter()
                    .map(|root| (root.re, root.im))
                    .collect::<Vec<_>>();
                checked_pole_zero_dc_gain(*gain, &zeros, &poles)
            }
            LaplaceFilter::NumDen { .. } => self.to_state_space()?.dc_output(1.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trapezoidal(derivative_scale: f64) -> IntegrationCoefficients {
        IntegrationCoefficients {
            active: true,
            derivative_scale,
            previous_value_scale: derivative_scale,
            older_value_scale: 0.0,
            previous_derivative_scale: 1.0,
        }
    }

    fn gear2(
        derivative_scale: f64,
        previous_value_scale: f64,
        older_value_scale: f64,
    ) -> IntegrationCoefficients {
        IntegrationCoefficients {
            active: true,
            derivative_scale,
            previous_value_scale,
            older_value_scale,
            previous_derivative_scale: 0.0,
        }
    }

    fn compile_filter(expression: &str) -> crate::CompileResult<crate::CompiledModel> {
        let source = format!(
            r#"
`include "disciplines.vams"
module laplace_validation(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ {expression};
endmodule
"#
        );
        crate::VerilogACompiler::new(crate::CompilerOptions::default()).compile(&source)
    }

    #[test]
    fn all_laplace_forms_resolve_epsilon_without_changing_the_transfer() {
        for expression in [
            "laplace_nd(V(p,n), '{1}, '{1,1}, 1u)",
            "laplace_np(V(p,n), '{1}, '{-1,0}, Voltage)",
            "laplace_zd(V(p,n),, '{1,1}, V)",
            "laplace_zp(V(p,n),, '{-1,0}, 2e-6 / 2)",
        ] {
            let model = compile_filter(expression).unwrap();
            let filter = &model.laplace_filters[0];
            assert_eq!(filter.output_abstol(), Some(1e-6), "{expression}");
            let (real, imag) = filter.transfer_at(1.0).unwrap();
            assert!((real - 0.5).abs() < 1e-14 && (imag + 0.5).abs() < 1e-14);
        }
        for expression in [
            "laplace_nd(V(p,n), '{1}, '{1,1})",
            "laplace_nd(V(p,n), '{2}, '{1}, 1e-12)",
        ] {
            let model = compile_filter(expression).unwrap();
            assert_eq!(model.laplace_filters[0].output_abstol(), None);
        }
    }

    #[test]
    fn laplace_access_uses_the_root_and_named_derived_nature_uses_its_own_abstol() {
        let source = r#"
nature Precise : Voltage; abstol=3e-9; endnature
module lp(p,n); inout p,n; electrical p,n;
  analog begin
    I(p,n) <+ laplace_nd(V(p,n), '{1}, '{1,1}, V);
    I(p,n) <+ laplace_nd(V(p,n), '{1}, '{1,1}, Precise);
  end
endmodule"#;
        let model = crate::VerilogACompiler::default().compile(source).unwrap();
        let mut scales: Vec<_> = model
            .laplace_filters
            .iter()
            .map(|filter| filter.output_abstol().unwrap())
            .collect();
        scales.sort_by(f64::total_cmp);
        assert_eq!(scales, [3e-9, 1e-6]);
    }

    #[test]
    fn invalid_laplace_tolerance_points_at_the_operand_even_for_static_gain() {
        for operand in [
            "0",
            "-1p",
            "1e300 * 1e300",
            "V(p,n)",
            "$abstime",
            "NoNature",
            r#""V""#,
            "'{1}",
        ] {
            let source = format!(
                "module lp(p,n); inout p,n; electrical p,n; analog I(p,n) <+ laplace_nd(V(p,n), '{{1}}, '{{1}}, {operand}); endmodule"
            );
            let Err(crate::CompileError::Semantic(error)) =
                crate::VerilogACompiler::default().compile(&source)
            else {
                panic!("expected a semantic refusal for {operand}");
            };
            assert!(
                error.to_string().contains("laplace_nd tolerance"),
                "{error}"
            );
            assert_eq!(error.span.start as usize, source.rfind(operand).unwrap());
        }
        for expression in [
            "laplace_nd(V(p,n), '{1})",
            "laplace_zp(V(p,n),, '{-1,0}, 1u, 1u)",
        ] {
            let error = compile_filter(expression).unwrap_err();
            assert!(error.to_string().contains("expects 3..4"), "{error}");
        }
    }

    #[test]
    fn laplace_error_scale_uses_dynamic_output_and_only_accepted_history() {
        // 3 + 2/(1+s) at a unit BE step: x=1/2, Cx=1, y=4. The
        // projected Euler defect is 1/2 and the effective scale is .03.
        let mut model = compile_filter("laplace_nd(V(p,n), '{5,3}, '{1,1}, 0.01)").unwrap();
        let filter = &mut model.laplace_filters[0];
        let be = IntegrationCoefficients::backward_euler(1.0).unwrap();
        for input in [10.0, 1.0] {
            filter.step_with_integration(input, be).unwrap();
            let limit = filter.truncation_limit(be, 1.0, 0.0, 0.02).unwrap();
            let expected = 0.9 * ((0.01 + 0.02 * input) / (0.5 * input)).sqrt();
            assert!((limit - expected).abs() < 1e-14);
        }
        filter.commit();
        assert!(filter.truncation_limit(be, 1.0, 1.0, 0.02).is_none());
        for (rule, error) in [
            (trapezoidal(2.0), 1.0 / 18.0),
            (gear2(1.5, 2.0, -0.5), 2.0 / 15.0),
        ] {
            filter.step_with_integration(1.0, rule).unwrap();
            let limit = filter.truncation_limit(rule, 1.0, 1.0, 0.0).unwrap();
            let expected = 0.9 * (0.01_f64 / error).cbrt();
            assert!((limit - expected).abs() < 1e-14);
        }
    }

    #[test]
    fn tiny_well_scaled_coefficients_and_pivots_are_supported() {
        let filter = StateSpaceFilter::from_transfer_function(&[1.0e-300], &[1.0e-300, 1.0e-300])
            .expect("common coefficient scaling is valid");
        let dc = filter.dc_output(1.0).expect("finite DC equilibrium");
        assert!((dc - 1.0).abs() <= 8.0 * f64::EPSILON);

        let solution = solve_complex_system(&[vec![-1.0e-300]], &[1.0e-300], 0.0)
            .expect("a tiny, well-scaled system is nonsingular");
        assert!((solution[0].re - 1.0).abs() <= 8.0 * f64::EPSILON);
    }

    #[test]
    fn transient_input_gain_matches_backward_euler_finite_difference() {
        let mut filter = StateSpaceFilter::integrator(1.0).expect("first-order filter");
        filter
            .set_initial_state(&[0.25])
            .expect("matching initial state");

        let timestep = 0.5;
        let gain = filter
            .backward_euler_input_gain(timestep)
            .expect("finite Backward Euler input gain");
        assert!((gain - 1.0 / 3.0).abs() <= 8.0 * f64::EPSILON);
        assert_ne!(gain, filter.dc_output(1.0).expect("finite DC gain"));

        let epsilon = 1.0e-6;
        let upper = filter
            .step(0.75 + epsilon, timestep)
            .expect("upper candidate");
        let lower = filter
            .step(0.75 - epsilon, timestep)
            .expect("lower candidate");
        let finite_difference = (upper - lower) / (2.0 * epsilon);
        assert!((finite_difference - gain).abs() <= 1.0e-9);
    }

    #[test]
    fn generalized_companion_rules_advance_exact_accepted_history() {
        let mut filter = StateSpaceFilter::integrator(1.0).expect("first-order low-pass");

        let backward_euler =
            IntegrationCoefficients::backward_euler(0.5).expect("a representable interval");
        let first = filter
            .step_with_integration(1.0, backward_euler)
            .expect("Backward Euler candidate");
        assert!((first - 1.0 / 3.0).abs() <= 8.0 * f64::EPSILON);
        // Repeated Newton evaluation must start from accepted history rather
        // than integrating the preceding speculative candidate.
        assert_eq!(
            filter
                .step_with_integration(1.0, backward_euler)
                .expect("replacement Backward Euler candidate")
                .to_bits(),
            first.to_bits()
        );
        filter.commit();
        assert_eq!(filter.checkpoint().older_state, vec![0.0]);
        assert!((filter.checkpoint().derivative[0] - 2.0 / 3.0).abs() <= 8.0 * f64::EPSILON);

        let trap = trapezoidal(4.0);
        let second = filter
            .step_with_integration(2.0, trap)
            .expect("trapezoidal candidate");
        assert!((second - 0.8).abs() <= 16.0 * f64::EPSILON);
        filter.commit();
        let after_trap = filter.checkpoint();
        assert!((after_trap.state[0] - 0.8).abs() <= 16.0 * f64::EPSILON);
        assert!((after_trap.older_state[0] - 1.0 / 3.0).abs() <= 16.0 * f64::EPSILON);
        assert!((after_trap.derivative[0] - 1.2).abs() <= 16.0 * f64::EPSILON);

        let third = filter
            .step_with_integration(3.0, gear2(3.0, 4.0, -1.0))
            .expect("Gear-2 candidate");
        assert!((third - 22.0 / 15.0).abs() <= 32.0 * f64::EPSILON);
        filter.commit();
        let after_gear = filter.checkpoint();
        assert!((after_gear.state[0] - 22.0 / 15.0).abs() <= 32.0 * f64::EPSILON);
        assert!((after_gear.older_state[0] - 0.8).abs() <= 16.0 * f64::EPSILON);
        assert!((after_gear.derivative[0] - 23.0 / 15.0).abs() <= 32.0 * f64::EPSILON);
    }

    #[test]
    fn generalized_input_gain_matches_each_companion_rule_and_is_read_only() {
        let mut filter = StateSpaceFilter::integrator(1.0).expect("first-order low-pass");
        filter
            .set_initial_state(&[0.25])
            .expect("matching initial state");

        for (coefficients, expected) in [
            (
                IntegrationCoefficients::backward_euler(0.5).expect("a representable interval"),
                1.0 / 3.0,
            ),
            (trapezoidal(4.0), 1.0 / 5.0),
            (gear2(3.0, 4.0, -1.0), 1.0 / 4.0),
        ] {
            let before = filter.checkpoint();
            let gain = filter
                .transient_input_gain(coefficients)
                .expect("finite companion-rule input gain");
            assert!((gain - expected).abs() <= 8.0 * f64::EPSILON);

            let epsilon = 1.0e-6;
            let upper = filter
                .step_with_integration(0.75 + epsilon, coefficients)
                .expect("upper candidate");
            let lower = filter
                .step_with_integration(0.75 - epsilon, coefficients)
                .expect("lower candidate");
            assert!(((upper - lower) / (2.0 * epsilon) - gain).abs() <= 1.0e-9);
            assert_eq!(filter.checkpoint(), before);
        }
    }

    #[test]
    fn failed_candidate_cannot_replace_multistep_history() {
        let mut filter = StateSpaceFilter::integrator(1.0).expect("first-order low-pass");
        filter
            .set_initial_state(&[0.25])
            .expect("matching initial state");
        let accepted = filter.checkpoint();

        filter
            .step_with_integration(1.0, trapezoidal(4.0))
            .expect("finite speculative candidate");
        filter
            .step_with_integration(f64::NAN, trapezoidal(4.0))
            .expect_err("failed replacement must invalidate the candidate");
        filter.commit();

        assert_eq!(filter.checkpoint(), accepted);
    }

    #[test]
    fn transient_input_gain_is_read_only_and_includes_feedthrough() {
        let mut filter = StateSpaceFilter::differentiator(1.0).expect("first-order filter");
        filter
            .set_initial_state(&[0.25])
            .expect("matching initial state");
        filter.step(0.75, 0.5).expect("in-flight candidate");

        let state_before = filter.state.clone();
        let accepted_before = filter.state_prev.clone();
        let candidate_valid_before = filter.candidate_valid;
        let gain = filter
            .backward_euler_input_gain(0.5)
            .expect("finite Backward Euler input gain");

        assert!((gain - 2.0 / 3.0).abs() <= 8.0 * f64::EPSILON);
        assert_eq!(filter.state, state_before);
        assert_eq!(filter.state_prev, accepted_before);
        assert_eq!(filter.candidate_valid, candidate_valid_before);
    }

    #[test]
    fn transient_input_gain_uses_step_timestep_validation() {
        let dynamic = StateSpaceFilter::integrator(1.0).expect("first-order filter");
        for timestep in [0.0, -1.0, f64::INFINITY, f64::NAN] {
            assert!(matches!(
                dynamic.backward_euler_input_gain(timestep),
                Err(LaplaceError::InvalidEvaluation(_))
            ));
        }

        let static_filter = StateSpaceFilter::unity_gain();
        assert_eq!(
            static_filter
                .backward_euler_input_gain(f64::NAN)
                .expect("order-zero step ignores timestep"),
            1.0
        );
    }

    #[test]
    fn checked_pole_zero_dc_gain_preserves_real_root_pairs() {
        let gain = checked_pole_zero_dc_gain(3.0, &[(-2.0, 0.0)], &[(-4.0, 0.0)])
            .expect("ordinary real roots define a finite DC gain");
        assert_eq!(gain.to_bits(), 1.5_f64.to_bits());
    }

    #[test]
    fn checked_pole_zero_dc_gain_uses_conjugate_pair_magnitudes() {
        let gain = checked_pole_zero_dc_gain(
            2.0,
            &[(-1.0, 2.0), (-1.0, -2.0)],
            &[(-3.0, 4.0), (-3.0, -4.0)],
        )
        .expect("conjugate roots define real constant terms");
        assert!((gain - 0.4).abs() <= 8.0 * f64::EPSILON);
    }

    #[test]
    fn pole_zero_filter_dc_gain_matches_state_space_equilibrium() {
        for filter in [
            LaplaceFilter::PoleZero {
                gain: 3.0,
                zeros: vec![Complex64::new(-2.0, 0.0)],
                poles: vec![Complex64::new(-4.0, 0.0)],
            },
            LaplaceFilter::PoleZero {
                gain: 2.0,
                zeros: vec![Complex64::new(-1.0, 2.0), Complex64::new(-1.0, -2.0)],
                poles: vec![Complex64::new(-3.0, 4.0), Complex64::new(-3.0, -4.0)],
            },
        ] {
            let checked = filter.dc_gain().expect("checked pole-zero DC gain");
            let equilibrium = filter
                .to_state_space()
                .and_then(|state_space| state_space.dc_output(1.0))
                .expect("state-space DC equilibrium");
            assert!((checked - equilibrium).abs() <= 16.0 * f64::EPSILON);
        }
    }

    #[test]
    fn checked_pole_zero_dc_gain_rejects_invalid_root_definitions() {
        for (zeros, poles, expected) in [
            (vec![(1.0, 2.0)], vec![(-1.0, 0.0)], "no conjugate partner"),
            (
                vec![(f64::NAN, 0.0)],
                vec![(-1.0, 0.0)],
                "must have finite real and imaginary parts",
            ),
            (vec![(-1.0, 0.0)], vec![(0.0, 0.0)], "zero denominator"),
        ] {
            let error = checked_pole_zero_dc_gain(1.0, &zeros, &poles)
                .expect_err("invalid pole-zero definition must fail closed");
            assert!(
                matches!(error, LaplaceError::InvalidDefinition(_)),
                "unexpected error type: {error:?}"
            );
            assert!(
                error.to_string().contains(expected),
                "expected '{expected}' in diagnostic, got: {error}"
            );
        }
    }

    #[test]
    fn state_space_constructor_rejects_malformed_or_nonfinite_storage() {
        for result in [
            StateSpaceFilter::new(vec![], vec![1.0], vec![1.0], 0.0),
            StateSpaceFilter::new(vec![vec![0.0]], vec![1.0], vec![], 0.0),
            StateSpaceFilter::new(vec![vec![f64::NAN]], vec![1.0], vec![1.0], 0.0),
            StateSpaceFilter::new(vec![], vec![], vec![], f64::INFINITY),
        ] {
            assert!(result.is_err());
        }
    }

    #[test]
    fn legacy_serialized_dc_gain_is_ignored_in_favor_of_checked_equilibrium() {
        let filter = StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 0.0])
            .expect("transient integrator definition");
        let mut serialized = serde_json::to_value(&filter).expect("serialize state-space filter");
        assert!(serialized.get("dc_gain").is_none());
        serialized
            .as_object_mut()
            .expect("filter serializes as an object")
            .insert("dc_gain".into(), serde_json::json!(1.0));
        let restored: StateSpaceFilter =
            serde_json::from_value(serialized).expect("legacy extra field remains compatible");
        assert!(matches!(
            restored.dc_output(1.0),
            Err(LaplaceError::SingularSystem("DC equilibrium"))
        ));
    }

    #[test]
    fn serialization_never_persists_an_in_flight_candidate() {
        let mut filter = StateSpaceFilter::integrator(1.0).expect("filter definition");
        filter
            .step(2.0, 0.25)
            .expect("produce a speculative transient candidate");
        assert!(filter.candidate_valid);
        assert_ne!(filter.state, filter.state_prev);

        let serialized = serde_json::to_value(&filter).expect("serialize state-space filter");
        assert!(serialized.get("candidate_valid").is_none());
        let mut restored: StateSpaceFilter =
            serde_json::from_value(serialized).expect("deserialize state-space filter");
        assert!(!restored.candidate_valid);

        let accepted_before = restored.state_prev.clone();
        restored.commit();
        assert_eq!(restored.state_prev, accepted_before);
        restored
            .validate_checkpoint_ready()
            .expect("deserialization must not recreate an in-flight candidate");
    }

    #[test]
    fn dc_candidate_commits_only_the_final_successful_pass() {
        let mut filter = StateSpaceFilter::integrator(1.0).expect("filter definition");
        assert_eq!(filter.checkpoint().state, vec![0.0]);

        assert_eq!(filter.dc_candidate(4.0).expect("first DC candidate"), 4.0);
        assert_eq!(filter.state, vec![4.0]);
        assert_eq!(filter.checkpoint().state, vec![0.0]);

        assert_eq!(
            filter.dc_candidate(6.0).expect("replacement DC candidate"),
            6.0
        );
        filter.commit();
        assert_eq!(filter.checkpoint().state, vec![6.0]);

        filter.dc_candidate(7.0).expect("speculative DC candidate");
        filter
            .dc_candidate(f64::NAN)
            .expect_err("a failed final pass must invalidate the prior candidate");
        filter.commit();
        assert_eq!(filter.checkpoint().state, vec![6.0]);

        filter
            .dc_candidate(8.0)
            .expect("candidate before skipped pass");
        filter.begin_evaluation();
        filter.commit();
        assert_eq!(filter.checkpoint().state, vec![6.0]);

        assert_eq!(filter.dc_output(9.0).expect("read-only DC output"), 9.0);
        filter.commit();
        assert_eq!(filter.checkpoint().state, vec![6.0]);
    }

    #[test]
    fn dc_candidate_is_atomic_and_order_zero_remains_stateless() {
        let mut singular = StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 0.0])
            .expect("ideal integrator is valid for transient analysis");
        singular
            .set_initial_state(&[7.0])
            .expect("matching accepted state");
        let before = singular.state.clone();
        singular
            .dc_candidate(1.0)
            .expect_err("singular DC equilibrium must fail");
        assert_eq!(singular.state, before);
        assert!(!singular.candidate_valid);
        singular.commit();
        assert_eq!(singular.checkpoint().state, vec![7.0]);

        let mut output_overflow =
            StateSpaceFilter::new(vec![vec![-1.0]], vec![1.0], vec![f64::MAX], f64::MAX)
                .expect("finite state-space realization");
        output_overflow
            .set_initial_state(&[5.0])
            .expect("matching accepted state");
        output_overflow
            .dc_candidate(1.0)
            .expect_err("non-finite output must not publish the solved equilibrium");
        assert_eq!(output_overflow.state, vec![5.0]);
        assert!(!output_overflow.candidate_valid);

        let mut stateless = StateSpaceFilter::unity_gain();
        assert_eq!(stateless.dc_candidate(3.0).unwrap(), 3.0);
        assert!(!stateless.candidate_valid);
        stateless.commit();
        assert!(stateless.checkpoint().state.is_empty());
    }

    #[test]
    fn scaled_complex_division_handles_both_f64_extremes() {
        for value in [f64::from_bits(1), f64::MAX] {
            let quotient = checked_complex_ratio(
                Complex64::new(value, value),
                Complex64::new(value, value),
                "test division",
            )
            .expect("equal finite complex values have a representable quotient");
            assert_eq!(quotient.re.to_bits(), 1.0_f64.to_bits());
            assert_eq!(quotient.im.to_bits(), 0.0_f64.to_bits());
        }

        let error = checked_complex_ratio(
            Complex64::new(f64::from_bits(1), 0.0),
            Complex64::new(f64::MAX, 0.0),
            "test division",
        )
        .expect_err("a true nonzero quotient below f64 must fail closed");
        assert!(error.to_string().contains("underflows"));
    }

    #[test]
    fn laplace_root_factors_are_normalized_and_retain_origin_zeros() {
        for (roots, expected) in [
            (vec![], vec![1.0]),
            (vec![(-2.0, 0.0)], vec![1.0, 0.5]),
            (vec![(2.0, 0.0)], vec![1.0, -0.5]),
            (vec![(-1.0, 1.0), (-1.0, -1.0)], vec![1.0, 1.0, 0.5]),
            (
                vec![(0.0, 0.0), (-2.0, 0.0), (0.0, 0.0)],
                vec![0.0, 0.0, 1.0, 0.5],
            ),
        ] {
            assert_eq!(laplace_roots_to_polynomial(&roots).unwrap(), expected);
        }
        assert_eq!(
            checked_laplace_pole_zero_dc_gain(1.0, &[(-2.0, 0.0)], &[(-4.0, 0.0)]).unwrap(),
            1.0
        );
        assert_eq!(
            checked_laplace_pole_zero_dc_gain(1.0, &[(0.0, 0.0)], &[(-4.0, 0.0)]).unwrap(),
            0.0
        );
        assert!(checked_laplace_pole_zero_dc_gain(1.0, &[], &[(0.0, 0.0)]).is_err());
    }

    #[test]
    fn exact_conjugate_root_pairs_are_independent_of_array_order() {
        let mut roots = [
            -1.0,
            -1.0 - 50.0 * f64::EPSILON,
            -1.0 - 100.0 * f64::EPSILON,
        ]
        .into_iter()
        .flat_map(|real| [Complex64::new(real, 1.0), Complex64::new(real, -1.0)])
        .collect::<Vec<_>>();
        let expected = StateSpaceFilter::roots_to_poly(&roots).unwrap();
        fn check_permutations(roots: &mut [Complex64], offset: usize, expected: &[f64]) {
            if offset == roots.len() {
                let actual = StateSpaceFilter::roots_to_poly(roots)
                    .expect("every exact conjugate pair remains present after permutation");
                assert_eq!(actual.len(), expected.len());
                for (actual, expected) in actual.iter().zip(expected) {
                    assert!((actual / expected - 1.0).abs() <= 16.0 * f64::EPSILON);
                }
                return;
            }
            for next in offset..roots.len() {
                roots.swap(offset, next);
                check_permutations(roots, offset + 1, expected);
                roots.swap(offset, next);
            }
        }
        check_permutations(&mut roots, 0, &expected);
    }

    #[test]
    fn authored_ac_response_survives_internal_state_underflow_and_overflow() {
        let filter =
            StateSpaceFilter::from_transfer_function(&[0.1, 0.15, 0.3], &[-0.05, -0.075, 1.0])
                .unwrap();
        let frequency = 1e-200;
        let (real, imaginary) = filter.frequency_response_rectangular(frequency).unwrap();
        assert!((real / 0.3 - 1.0).abs() <= 8.0 * f64::EPSILON);
        assert!((imaginary / (0.1725 * (2.0 * PI * frequency)) - 1.0).abs() <= 8.0 * f64::EPSILON);

        // Both polynomial evaluations overflow ordinary binary64 at this
        // frequency, while each final response component is representable.
        let filter =
            StateSpaceFilter::from_transfer_function(&[0.3, 0.1, 1.0], &[1.0, 1.0, 1.0]).unwrap();
        let frequency = 1e200;
        let (real, imaginary) = filter.frequency_response_rectangular(frequency).unwrap();
        assert_eq!(real, 0.3);
        assert!((imaginary / (0.2 / (2.0 * PI * frequency)) - 1.0).abs() <= 8.0 * f64::EPSILON);
    }

    #[test]
    fn authored_ac_response_preserves_exact_zeros_poles_and_final_range_errors() {
        let zero =
            StateSpaceFilter::from_transfer_function(&[1.0, 0.0, 1.0], &[1.0, 1.0, 1.0]).unwrap();
        assert_eq!(
            zero.frequency_response_rectangular(1.0 / (2.0 * PI))
                .unwrap(),
            (0.0, 0.0)
        );
        let pole = StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 0.0, 1.0]).unwrap();
        assert!(matches!(
            pole.frequency_response_rectangular(1.0 / (2.0 * PI)),
            Err(LaplaceError::SingularSystem("frequency-response"))
        ));
        let underflow = StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 1.0, 1.0]).unwrap();
        assert!(
            underflow
                .frequency_response_rectangular(1e200)
                .unwrap_err()
                .to_string()
                .contains("underflows")
        );
    }

    #[test]
    fn authored_transfer_survives_serialization_and_legacy_matrix_fallback() {
        let filter =
            StateSpaceFilter::from_transfer_function(&[0.3, 0.1, 1.0], &[1.0, 1.0, 1.0]).unwrap();
        let mut serialized = serde_json::to_value(&filter).unwrap();
        let restored: StateSpaceFilter = serde_json::from_value(serialized.clone()).unwrap();
        for frequency in [1e-200, 0.125, 0.373, 1e200] {
            assert_eq!(
                restored.frequency_response_rectangular(frequency).unwrap(),
                filter.frequency_response_rectangular(frequency).unwrap()
            );
        }
        serialized
            .as_object_mut()
            .unwrap()
            .remove("transfer_function");
        let legacy: StateSpaceFilter = serde_json::from_value(serialized.clone()).unwrap();
        let expected = filter.frequency_response_rectangular(0.125).unwrap();
        let actual = legacy.frequency_response_rectangular(0.125).unwrap();
        assert!((actual.0 / expected.0 - 1.0).abs() <= 32.0 * f64::EPSILON);
        assert!((actual.1 / expected.1 - 1.0).abs() <= 32.0 * f64::EPSILON);

        serialized["transfer_function"] =
            serde_json::json!({"numerator": [1.0], "denominator": [1.0]});
        let malformed: StateSpaceFilter = serde_json::from_value(serialized).unwrap();
        assert!(malformed.frequency_response_rectangular(0.125).is_err());
    }

    #[test]
    fn frequency_response_preserves_components_with_disparate_ranges() {
        let filter = StateSpaceFilter::new(
            vec![vec![-1.0, 0.0], vec![-1e-100, -1.0]],
            vec![1.0, 1e308],
            vec![0.0, 1.0],
            0.0,
        )
        .expect("finite two-state realization");
        let (real, imaginary) = filter
            .frequency_response_rectangular(1e-100 / (2.0 * PI))
            .expect("both final response components are representable");
        assert!((real / 1e308 - 1.0).abs() <= 8.0 * f64::EPSILON);
        assert!((imaginary / (-1e208) - 1.0).abs() <= 8.0 * f64::EPSILON);
    }

    #[test]
    fn frequency_response_handles_large_finite_systems_and_rejects_omega_overflow() {
        let filter = StateSpaceFilter::new(vec![vec![-f64::MAX]], vec![f64::MAX], vec![1.0], 0.0)
            .expect("finite extreme state-space filter");
        let finite_frequency = f64::MAX / (2.0 * PI);
        let (magnitude, phase) = filter
            .frequency_response(finite_frequency)
            .expect("scaled complex solve remains representable");
        assert!(magnitude.is_finite() && phase.is_finite());

        let error = filter
            .frequency_response(f64::MAX)
            .expect_err("2*pi*f overflow must be diagnosed");
        assert!(error.to_string().contains("angular frequency overflows"));
    }

    #[test]
    fn rectangular_frequency_response_preserves_phase_without_polar_round_trip() {
        let filter = StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 1.0])
            .expect("unit low-pass filter");
        let frequency = 1.0 / (2.0 * PI);
        let (real, imag) = filter
            .frequency_response_rectangular(frequency)
            .expect("finite corner response");
        assert!((real - 0.5).abs() <= 8.0 * f64::EPSILON);
        assert!((imag + 0.5).abs() <= 8.0 * f64::EPSILON);

        let (magnitude, phase) = filter
            .frequency_response(frequency)
            .expect("polar compatibility response");
        assert!((magnitude - std::f64::consts::FRAC_1_SQRT_2).abs() <= 8.0 * f64::EPSILON);
        assert!((phase + PI / 4.0).abs() <= 8.0 * f64::EPSILON);
    }

    #[test]
    fn improper_transfer_functions_are_refused_without_panicking() {
        let result = std::panic::catch_unwind(|| {
            StateSpaceFilter::from_transfer_function(&[1.0, 2.0], &[0.5])
        });
        let error = result
            .expect("validation must not panic")
            .expect_err("improper transfer functions require input derivatives");
        assert!(error.to_string().contains("improper transfer function"));
    }

    #[test]
    fn zero_frequency_pole_reports_singular_dc_equilibrium() {
        let filter = StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 0.0])
            .expect("an integrator is valid for transient analysis");
        let error = filter
            .dc_output(1.0)
            .expect_err("an ideal integrator has no finite DC equilibrium");
        assert!(matches!(
            error,
            LaplaceError::SingularSystem("DC equilibrium")
        ));
    }

    #[test]
    fn legacy_ir_laplace_nd_derivative_retains_the_primal_site_and_definition() {
        use crate::ir::arena::{ExprArena, Heavy, Node};
        use crate::ir::{DerivativeWrt, LaplaceSiteId, autodiff};

        let arena = &mut ExprArena::new();
        let site = LaplaceSiteId::from_span(crate::source::Span::dummy());
        let expr = arena.push(Node::Voltage(0, u32::MAX));
        let expression = arena.push_heavy(Heavy::LaplaceND {
            site,
            abstol: Some(1e-8),
            expr,
            numerator: vec![1.0e-310],
            denominator: vec![1.0e-310, 1.0],
        });
        let raw = autodiff::differentiate(arena, expression, &DerivativeWrt::Voltage(0));
        let derivative = autodiff::simplify(arena, raw);

        let Node::Heavy(_, heavy) = *arena.node(derivative) else {
            panic!("Laplace ND derivative must retain an explicit state-site action");
        };
        let Heavy::LaplaceNDDerivative {
            site: derivative_site,
            abstol,
            expr,
            numerator,
            denominator,
        } = arena.heavy(heavy)
        else {
            panic!("Laplace ND derivative must retain an explicit state-site action");
        };
        assert_eq!(*abstol, Some(1e-8));
        assert_eq!(
            *derivative_site,
            LaplaceSiteId::from_span(crate::source::Span::dummy())
        );
        assert!(matches!(*arena.node(*expr), Node::Const(1.0)));
        assert_eq!(*numerator, vec![1.0e-310]);
        assert_eq!(*denominator, vec![1.0e-310, 1.0]);
    }

    #[test]
    fn legacy_ir_laplace_zp_derivative_retains_the_primal_site_and_definition() {
        use crate::ir::arena::{ExprArena, Heavy, Node};
        use crate::ir::{DerivativeWrt, LaplaceSiteId, autodiff};

        let zeros = vec![(-1.0, 2.0), (-1.0, -2.0)];
        let poles = vec![(-3.0, 4.0), (-3.0, -4.0)];

        let arena = &mut ExprArena::new();
        let site = LaplaceSiteId::from_span(crate::source::Span::dummy());
        let expr = arena.push(Node::Voltage(0, u32::MAX));
        let expression = arena.push_heavy(Heavy::LaplaceZP {
            site,
            abstol: Some(1e-8),
            expr,
            zeros: zeros.clone(),
            poles: poles.clone(),
            gain: 2.0,
        });
        let raw = autodiff::differentiate(arena, expression, &DerivativeWrt::Voltage(0));
        let derivative = autodiff::simplify(arena, raw);

        let Node::Heavy(_, heavy) = *arena.node(derivative) else {
            panic!("Laplace ZP derivative must retain an explicit state-site action");
        };
        let Heavy::LaplaceZPDerivative {
            site: derivative_site,
            abstol,
            expr,
            zeros: derivative_zeros,
            poles: derivative_poles,
            gain,
        } = arena.heavy(heavy)
        else {
            panic!("Laplace ZP derivative must retain an explicit state-site action");
        };
        assert_eq!(*abstol, Some(1e-8));
        assert_eq!(
            *derivative_site,
            LaplaceSiteId::from_span(crate::source::Span::dummy())
        );
        assert!(matches!(*arena.node(*expr), Node::Const(1.0)));
        assert_eq!(*derivative_zeros, zeros);
        assert_eq!(*derivative_poles, poles);
        assert_eq!(*gain, 2.0);
    }

    #[test]
    fn origin_poles_allocate_only_uncancelled_solver_states() {
        for (numerator, denominator, unknowns) in [
            ("1", "0,1", 1),
            ("1", "0,0,1", 2),
            ("0,1", "0,0,1", 1),
            ("0,1", "0,1", 0),
            ("0", "0,1", 0),
            ("1", "1e-15,1", 0),
        ] {
            let model = compile_filter(&format!(
                "laplace_nd(V(p,n),'{{{numerator}}},'{{{denominator}}})"
            ))
            .unwrap();
            assert_eq!(
                model.internal_state_nodes.len(),
                unknowns,
                "{numerator} / {denominator}"
            );
        }
    }

    #[cfg(not(feature = "native"))]
    #[test]
    fn interpreter_returns_the_output_and_dc_constraint_for_a_coupled_pole() {
        let model = compile_filter("laplace_nd(V(p,n),'{2},'{0,1})").unwrap();
        let mut device =
            crate::device::VerilogADevice::try_new("coupled", std::sync::Arc::new(model), &[1, 0])
                .unwrap();
        device.try_set_internal_node_indices(&[2]).unwrap();
        device.update_all_voltages(&[3.0, 4.0]);
        // I(p,n) = x, and x' - 2 V(p,n) = 0 is a separate solver row.
        assert_eq!(device.try_evaluate().unwrap(), [4.0, -6.0]);
    }

    #[test]
    fn singular_dynamic_solve_does_not_reuse_stale_state() {
        let mut filter = StateSpaceFilter::new(vec![vec![1.0]], vec![1.0], vec![1.0], 0.0)
            .expect("well-formed state-space filter");
        filter
            .set_initial_state(&[7.0])
            .expect("matching finite initial state");
        let error = filter
            .step(1.0, 1.0)
            .expect_err("I - hA is exactly singular");
        assert!(matches!(error, LaplaceError::SingularSystem("transient")));
        assert_eq!(filter.state, vec![7.0]);
        assert_eq!(filter.state_prev, vec![7.0]);
    }

    #[test]
    fn roots_with_only_a_cancelled_imaginary_sum_are_refused() {
        let error = roots_to_polynomial(&[(1.0, 2.0), (3.0, -2.0)])
            .expect_err("equal and opposite imaginary parts are not enough");
        assert!(error.contains("no conjugate partner"));
    }

    #[test]
    fn ordinary_laplace_calls_report_improper_shapes_without_panicking() {
        for expression in [
            "laplace_nd(V(p, n), '{1.0, 2.0}, '{0.5})",
            "laplace_zp(V(p, n), '{-1.0, 0.0, -2.0, 0.0}, '{-3.0, 0.0})",
        ] {
            let result = std::panic::catch_unwind(|| compile_filter(expression));
            let error = result
                .expect("compile validation must not panic")
                .expect_err("improper Laplace shape must fail compilation");
            assert!(
                error.to_string().contains("improper transfer function"),
                "unexpected diagnostic: {error}"
            );
        }
    }

    #[test]
    fn ordinary_laplace_zp_call_rejects_nonconjugate_roots() {
        let error =
            compile_filter("laplace_zp(V(p, n), '{1.0, 2.0, 3.0, -2.0}, '{-1.0, 0.0, -2.0, 0.0})")
                .expect_err("nonconjugate roots cannot define a real transfer function");
        assert!(
            error.to_string().contains("no conjugate partner"),
            "unexpected diagnostic: {error}"
        );
    }

    #[test]
    fn ordinary_laplace_call_accepts_tiny_common_scaling() {
        compile_filter("laplace_nd(V(p, n), '{1.0e-300}, '{1.0e-300, 1.0e-300})")
            .expect("absolute coefficient magnitude must not decide validity");
    }
}
