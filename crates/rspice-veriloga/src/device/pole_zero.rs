//! Optional pole-zero pencils measured at a frozen AC operating point.
//!
//! The ordinary descriptor remains exact in `s`. A sampled study uses a
//! different variable, `u = z - 1`, so the existing DC extraction at u=0
//! still evaluates H(1). A Padé study stays in s but introduces artificial
//! roots. Neither result can be used as an exact `SmallSignalDescriptor`.

use super::VerilogADevice;
use crate::small_signal::{Cut, Transfer};
use crate::vm::{DescriptorEntry, VmError};

/// Opt-in pole-zero extraction method for non-rational analog operators.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PzMethod {
    /// Difference-equation targets, restricted to frequencies below Nyquist.
    Sampled {
        /// Highest physical frequency of interest, in Hz.
        max_frequency_hz: f64,
    },
    /// Replace each transport delay by (1−sτ/2)/(1+sτ/2).
    DelayPade {
        /// Highest physical frequency of interest, in Hz.
        max_frequency_hz: f64,
        /// Maximum absolute complex response error for each delay operator.
        max_operator_error: f64,
    },
}

/// One site that determines how to interpret a specialized descriptor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PzOperator {
    /// A frozen `zi_*` difference equation in the z domain.
    Sampled {
        /// Compiled filter slot within the instance.
        filter: usize,
        /// Sample period in seconds.
        period_s: f64,
        /// First sample time in seconds.
        first_sample_s: f64,
        /// Transient output ramp width, excluded from the target sequence.
        transition_s: f64,
    },
    /// A first-order Padé realization in the s domain.
    DelayPade {
        /// Compiled buffer slot within the instance.
        buffer: usize,
        /// Effective delay at the operating point in seconds.
        delay_s: f64,
        /// Dimensionless complex-response error bound for this operator.
        /// A circuit containing feedback can amplify this error.
        operator_error_bound: f64,
    },
}

/// A `G + u C` pencil with u defined by the requested pole-zero method.
#[derive(Debug, PartialEq)]
pub struct PzStudyDescriptor {
    /// Requested interpretation of the pencil.
    pub method: PzMethod,
    /// Number of extra unknowns following the circuit unknowns.
    pub state_count: usize,
    /// Sparse coefficients in the requested variable.
    pub entries: Vec<DescriptorEntry>,
    /// Frozen sampling clocks or approximation bounds for this instance.
    pub operators: Vec<PzOperator>,
}

impl PzMethod {
    /// Check user inputs before spending work on linearization.
    pub fn validate(self) -> Result<(), VmError> {
        let frequency = match self {
            Self::Sampled { max_frequency_hz } => max_frequency_hz,
            Self::DelayPade {
                max_frequency_hz,
                max_operator_error,
            } => {
                if !max_operator_error.is_finite()
                    || max_operator_error <= 0.0
                    || max_operator_error >= 2.0
                {
                    return Err(VmError::InvalidRuntimeConfiguration(
                        "Padé operator tolerance must be finite and strictly between 0 and 2"
                            .into(),
                    ));
                }
                max_frequency_hz
            }
        };
        if !frequency.is_finite() || frequency <= 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(
                "pole-zero study requires a finite positive frequency limit in Hz".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn inspect(
        self,
        cut: Cut,
        transfer: &Transfer,
        transition_s: f64,
    ) -> Result<Option<PzOperator>, VmError> {
        match (self, cut, transfer) {
            (Self::Sampled { max_frequency_hz }, Cut::Zi(filter), Transfer::Zi(_, zi)) => {
                let (_, _, period_s, first_sample_s) = zi.definition();
                if !transition_s.is_finite() || transition_s < 0.0 || transition_s >= period_s {
                    return Err(VmError::InvalidRuntimeConfiguration(format!(
                        "zi filter {filter} needs a nonnegative transition width below its period for a settled sample target"
                    )));
                }
                let nyquist_hz = 0.5 / period_s;
                if !nyquist_hz.is_finite() || max_frequency_hz >= nyquist_hz {
                    return Err(VmError::InvalidRuntimeConfiguration(format!(
                        "zi filter {filter} requires a band strictly below Nyquist ({nyquist_hz} Hz) to exclude aliases"
                    )));
                }
                Ok(Some(PzOperator::Sampled {
                    filter,
                    period_s,
                    first_sample_s,
                    transition_s,
                }))
            }
            (Self::Sampled { .. }, _, _) => Err(VmError::NonRationalOperator(
                "continuous dynamics in a sampled pole-zero study; a lifted realization is required",
            )),
            (
                Self::DelayPade {
                    max_frequency_hz,
                    max_operator_error,
                },
                Cut::Delay { buffer, delay },
                _,
            ) => {
                // For x = omega * delay >= 0 the phase lag error is
                // x - 2 atan(x/2) = integral_0^x t^2/(4+t^2) dt <= x^3/12.
                // Chord length is bounded by angle. Round every positive
                // factor upwards, including subnormal products.
                if !delay.is_finite() || delay < 0.0 || delay * 0.5 * 2.0 != delay {
                    return Err(VmError::InvalidRuntimeConfiguration(format!(
                        "absdelay buffer {buffer} has an unrepresentable half delay"
                    )));
                }
                let operator_error_bound = if delay == 0.0 {
                    0.0
                } else {
                    let x = ((max_frequency_hz * delay).next_up()
                        * std::f64::consts::TAU.next_up())
                    .next_up();
                    (((x * x).next_up() * x).next_up() / 12.0).next_up()
                };
                if operator_error_bound > max_operator_error {
                    return Err(VmError::InvalidRuntimeConfiguration(format!(
                        "absdelay buffer {buffer} ({delay} s) Padé operator bound {operator_error_bound:e} exceeds {max_operator_error:e} at {max_frequency_hz} Hz"
                    )));
                }
                Ok(Some(PzOperator::DelayPade {
                    buffer,
                    delay_s: delay,
                    operator_error_bound,
                }))
            }
            (Self::DelayPade { .. }, Cut::Zi(_), _) => Err(VmError::NonRationalOperator(
                "zi_* in a continuous Padé study",
            )),
            (Self::DelayPade { .. }, _, _) => Ok(None),
        }
    }
}

impl VerilogADevice {
    /// Extract the local pencil without advancing transient history.
    ///
    /// The caller must validate that every instance uses the same clock in
    /// sampled mode and that all other circuit equations are algebraic.
    pub fn try_pz_study_descriptor(
        &mut self,
        circuit_voltages: &[f64],
        method: PzMethod,
    ) -> Result<PzStudyDescriptor, VmError> {
        method.validate()?;
        let (descriptor, operators) = self.measure_pz_descriptor(circuit_voltages, Some(method))?;
        Ok(PzStudyDescriptor {
            method,
            state_count: descriptor.states.len(),
            entries: descriptor.entries,
            operators,
        })
    }
}
