//! Accepted transport-delay history shared by native and Verilog-A devices.
//!
//! The numerical and frozen-definition contract is the existing `absdelay`
//! implementation. Moving it below the language compiler lets native devices
//! use the same candidate coefficients and accepted-state lifecycle without
//! enabling a Verilog-A compiler feature. Delay interpolation error control and
//! delayed breakpoint scheduling remain responsibilities of the owning solver.

use std::collections::VecDeque;

use crate::arithmetic::{product_div, product_sum_div, sum_products_ratio};

mod generated;
pub(crate) use generated::DelayTrial;
pub use generated::GeneratedDelay;
mod slope;
pub use slope::DelayTimeSide;
mod event;
pub use event::{DelayEvent, DelayEventArrival, DelayEventOrder};
mod error;
mod storage;
mod trajectory;
pub use error::DelayAcceptanceError;
pub use trajectory::DelayTrajectory;

/// A clamped delayed time, held exactly as two binary64
/// words. Rounding the absolute target alone can lose a physical delay or
/// select the opposite side of an accepted interpolation knot.
#[derive(Clone, Copy)]
struct DelayTarget {
    high: f64,
    low: f64,
    prehistory: bool,
}

impl DelayTarget {
    fn new(time: f64, delay: f64) -> Self {
        if time <= delay {
            return Self {
                high: 0.0,
                low: 0.0,
                prehistory: time < delay,
            };
        }
        // Error-free TwoDiff. All operands are finite and 0 < delay < time,
        // so the high difference and reconstruction cannot overflow.
        let high = time - delay;
        let recovered_delay = time - high;
        let recovered_time = high + recovered_delay;
        let low = (time - recovered_time) + (recovered_delay - delay);
        Self {
            high,
            low,
            prehistory: false,
        }
    }

    fn at_or_after(self, sample: f64) -> bool {
        !self.prehistory && (self.high > sample || (self.high == sample && self.low >= 0.0))
    }

    fn after(self, sample: f64) -> f64 {
        (self.high - sample) + self.low
    }

    fn before(self, sample: f64) -> f64 {
        (sample - self.high) - self.low
    }

    /// Retain cancellation before rounding either interpolation weight or
    /// large absolute-time products. This uses the shared exact scalar
    /// arithmetic only when opposite-sign endpoints can cancel.
    fn interpolate_cancellation(
        self,
        left_time: f64,
        left_value: f64,
        right_time: f64,
        right_value: f64,
    ) -> Result<f64, String> {
        sum_products_ratio(
            [
                (self.high, right_value),
                (self.low, right_value),
                (-left_time, right_value),
                (right_time, left_value),
                (-self.high, left_value),
                (-self.low, left_value),
            ]
            .into_iter(),
            [(right_time, 1.0), (left_time, -1.0)].into_iter(),
        )
        .map_err(|error| {
            format!("absdelay interpolation cancellation is not representable: {error:?}")
        })
    }
}

/// Maximum number of accepted sample records retained by one `absdelay` site,
/// counting ordinary right samples, separate left limits and known-order records.
///
/// The time horizon is normally the tighter bound, but an adaptive solver can
/// accept arbitrarily many points inside a finite interval. Refusing an
/// over-budget candidate is preferable to either unbounded allocation or
/// silently discarding interpolation data.
pub const MAX_DELAY_HISTORY_SAMPLES: usize = 1_048_576;

/// The definition frozen by the first accepted transient evaluation.
///
/// With the optional `maxdelay` omitted, Verilog-A freezes `td` itself. With
/// `maxdelay` present, `td` remains a runtime input but is clamped to the
/// accepted maximum.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DelayConfiguration {
    Fixed { delay: f64 },
    Bounded { max_delay: f64 },
}

impl DelayConfiguration {
    fn retention(self) -> f64 {
        match self {
            Self::Fixed { delay } => delay,
            Self::Bounded { max_delay } => max_delay,
        }
    }
}

/// A speculative transport-delay sample and the definition it would freeze
/// if this is the first accepted evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DelayCandidate {
    clock_consistent: bool,
    time: f64,
    value: f64,
    left_limit: Option<f64>,
    event_order: Option<u32>,
    configuration: DelayConfiguration,
}

/// Temporary trial state displaced by a speculative event pass. The pass
/// can read, but never commits, the same accepted samples.
pub struct DelayProposal(Option<DelayCandidate>, EventProbe);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct EventProbe {
    outgoing_arrivals: bool,
    incoming_value: Option<f64>,
}

/// A transport-delay candidate's exact local interpolation action.
///
/// Accepted history and the frozen definition are constants. The two
/// coefficients are with respect to the current `expr` and `td` arguments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayEvaluation {
    pub output: f64,
    pub input_coefficient: f64,
    pub delay_coefficient: f64,
    // Retain the interval until applying both operand derivatives: the mixed
    // coefficient itself can overflow even when its action is representable.
    mixed_input_delay_numerator: f64,
    times: [f64; 2],
}

impl DelayEvaluation {
    fn span(&self) -> f64 {
        self.times[1] - self.times[0]
    }

    // A rounded time difference can turn a finite ratio into an overflow
    // or hide an actual overflow. Recheck the highest exponent bin from
    // both timestamps, as well as products that cancel or exceed the range.
    #[cold]
    fn exact_ratio<const N: usize>(&self, terms: [(f64, f64); N]) -> Result<f64, String> {
        let [start, end] = self.times;
        sum_products_ratio(terms.into_iter(), [(end, 1.), (start, -1.)].into_iter())
            .map_err(|err| format!("absdelay derivative is not representable: {err:?}"))
    }

    /// Apply the mixed input/delay partial to two derivative operands.
    ///
    /// Within one interpolation segment the candidate is bilinear in its
    /// current input and delay. Its pure second partials and all third partials
    /// vanish. At knots this uses the same one-sided branch as the value and
    /// first partials. Held history, fixed/clamped timing, static probes and
    /// the time-zero anchor have no mixed action.
    pub fn apply_mixed_derivative(
        &self,
        input_derivative: f64,
        delay_derivative: f64,
    ) -> Result<f64, String> {
        if !input_derivative.is_finite() || !delay_derivative.is_finite() {
            return Err("absdelay mixed derivative operands must be finite".into());
        }
        if self.mixed_input_delay_numerator == 0.0 {
            return Ok(0.0);
        }
        let signed_input = self.mixed_input_delay_numerator * input_derivative;
        let result = product_div(signed_input, delay_derivative, self.span());
        if result.abs() < 0.5 * f64::MAX {
            Ok(result)
        } else {
            self.exact_ratio([(signed_input, delay_derivative)])
        }
    }
}

/// The action requested from a transient or settled delay segment.
#[derive(Debug, Clone, Copy)]
pub enum DelayAction {
    Value,
    /// Derivatives of the current input and delay in the same direction.
    First {
        input: f64,
        delay: f64,
    },
    /// The two factors of the mixed input/delay partial.
    Mixed {
        input: f64,
        delay: f64,
    },
}

impl DelayAction {
    /// No direction requests the signal itself. A first or mixed derivative
    /// uses the input and delay components of the supplied direction.
    #[inline]
    pub fn from_direction(direction: Option<[f64; 2]>, mixed: bool) -> Self {
        match direction {
            None => Self::Value,
            Some([input, delay]) if mixed => Self::Mixed { input, delay },
            Some([input, delay]) => Self::First { input, delay },
        }
    }
}

/// Keep the two endpoints until the requested action is known. The slope
/// alone may overflow or round to zero even when its action is ordinary.
struct DelaySegment {
    evaluation: DelayEvaluation,
    // The exact time weight numerator may need all three terms when
    // the current input and the moving delay act in opposite directions.
    input_terms: [f64; 3],
    delay_endpoints: [f64; 2],
}

impl DelaySegment {
    fn point(output: f64, input_coefficient: f64) -> Self {
        Self {
            evaluation: DelayEvaluation {
                output,
                input_coefficient,
                delay_coefficient: 0.,
                mixed_input_delay_numerator: 0.,
                times: [0., 1.],
            },
            input_terms: [input_coefficient, 0., 0.],
            delay_endpoints: [0.; 2],
        }
    }

    fn hold_input(&mut self) {
        self.input_terms = [0.; 3];
        self.evaluation.input_coefficient = 0.;
        self.evaluation.mixed_input_delay_numerator = 0.;
    }

    fn coefficients(mut self) -> Result<DelayEvaluation, String> {
        self.evaluation.delay_coefficient = self.apply(DelayAction::First {
            input: 0.,
            delay: 1.,
        })?;
        Ok(self.evaluation)
    }

    #[cold]
    fn exact_first(&self, input: f64, delay: f64) -> Result<f64, String> {
        let [time, offset, residue] = self.input_terms;
        let [left, right] = self.delay_endpoints;
        self.evaluation.exact_ratio([
            (time, input),
            (offset, input),
            (residue, input),
            (left, delay),
            (right, -delay),
        ])
    }

    #[inline(always)]
    fn apply(&self, action: DelayAction) -> Result<f64, String> {
        let (input, delay) = match action {
            DelayAction::Value => return Ok(self.evaluation.output),
            DelayAction::Mixed { input, delay } => {
                return self.evaluation.apply_mixed_derivative(input, delay);
            }
            DelayAction::First { input, delay } => (input, delay),
        };
        if !input.is_finite() || !delay.is_finite() {
            return Err("absdelay derivative operands must be finite".into());
        }
        let [left, right] = self.delay_endpoints;
        let span = self.evaluation.span();
        let [time, offset, residue] = self.input_terms;
        let input_numerator = (time + offset) + residue;
        let value = if delay == 0. || left == right {
            let weight = self.evaluation.input_coefficient;
            if weight.is_normal() || input_numerator == 0. {
                weight * input
            } else {
                product_div(input_numerator, input, span)
            }
        } else if input == 0. || input_numerator == 0. {
            let change = left - right;
            if change.is_finite() {
                product_div(change, delay, span)
            } else {
                product_sum_div(left, delay, right, -delay, span)
            }
        } else {
            // Both actions contribute. Divide once so an input term can
            // cancel the control term before either coefficient is rounded.
            let a = input_numerator * input;
            let b = (left - right) * delay;
            let numerator = a + b;
            // A normal sum rules out nonfinite products. Recover strong
            // cancellation before rounding either product or the time offset.
            if numerator.is_normal()
                && numerator.abs() >= 0.5 * a.abs()
                && numerator.abs() >= 0.5 * b.abs()
            {
                numerator / span
            } else {
                return self.exact_first(input, delay);
            }
        };
        if value.abs() < 0.5 * f64::MAX {
            Ok(value)
        } else {
            self.exact_first(input, delay)
        }
    }
}

/// A directly evaluated delayed-minus-present signal. The current-input
/// action retains its ratio until applied to a device derivative: rounding
/// a tiny interpolation weight first can erase a representable Jacobian.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayDifferenceEvaluation {
    pub output: f64,
    pub delay_coefficient: f64,
    input_numerator: f64,
    input_denominator: f64,
}

impl DelayDifferenceEvaluation {
    /// Apply the local current-input action to one device derivative.
    /// Accepted samples are constants; their derivatives do not propagate.
    pub fn apply_input_derivative(&self, derivative: f64) -> Result<f64, String> {
        if !derivative.is_finite() {
            return Err("transport correction input derivative must be finite".into());
        }
        let result = product_div(self.input_numerator, derivative, self.input_denominator);
        if !result.is_finite() {
            return Err("transport correction derivative is not representable".into());
        }
        Ok(result)
    }
}

/// Accepted/candidate state for the Verilog-A `absdelay` operator.
///
/// Accepted samples are strictly increasing and begin at time zero. The
/// candidate is separate so repeated Newton evaluations and rejected steps do
/// not mutate trajectory history. Accepted history is pruned to the configured
/// delay horizon while retaining the predecessor needed for exact linear
/// interpolation.
#[derive(Debug, Clone, PartialEq)]
pub struct DelayBuffer {
    trajectory: Option<DelayTrajectory>,
    /// Per-run proof from the bound instance. Never inferred from samples.
    bounded_constant: Option<f64>,
    /// The model proves this signal is held between instantaneous samples.
    sampled_input: bool,
    /// Set only while a disposable event image borrows the sample history.
    event_probe: EventProbe,
    samples: VecDeque<(f64, f64)>,
    left_limits: VecDeque<(f64, f64)>,
    event_orders: VecDeque<(f64, u32)>,
    configuration: Option<DelayConfiguration>,
    candidate: Option<DelayCandidate>,
}

/// Accepted transport-delay state. Speculative Newton candidates are never
/// part of a checkpoint.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DelayCheckpoint {
    pub configuration: Option<DelayConfiguration>,
    pub samples: Vec<(f64, f64)>,
    /// Left values at explicitly declared events; `samples` retains right values.
    /// Equal sides preserve a continuous corner that also needs an arrival.
    pub left_limits: Vec<(f64, f64)>,
    /// Sparse, explicitly supplied lower bounds on discontinuity order.
    /// Each time must identify a left-limit record. Missing metadata means
    /// unknown order, including events imported from older checkpoint formats.
    pub event_orders: Vec<(f64, u32)>,
}

impl DelayBuffer {
    /// Create a delay buffer with an allocation hint, not a retention limit.
    pub fn new(capacity: usize) -> Self {
        Self {
            trajectory: None,
            bounded_constant: None,
            sampled_input: false,
            event_probe: EventProbe::default(),
            samples: VecDeque::with_capacity(capacity.min(MAX_DELAY_HISTORY_SAMPLES)),
            left_limits: VecDeque::new(),
            event_orders: VecDeque::new(),
            configuration: None,
            candidate: None,
        }
    }

    /// Evaluate a delayed value without mutating accepted history.
    pub fn eval(
        &mut self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<f64, String> {
        self.eval_candidate(time, value, delay, max_delay, false, |segment| {
            segment.apply(DelayAction::Value)
        })
    }

    /// Validate and stage the analysis-wide delay definition at an
    /// equilibrium operating point while preserving the required unity DC
    /// value.  The first accepted point freezes omitted `maxdelay` to its
    /// authored `td`, or freezes the explicit maximum when present. Later
    /// frequency points only validate/read that definition and never append
    /// duplicate time-zero history.
    pub fn eval_operating_point(
        &mut self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<f64, String> {
        self.validate_runtime(time, value, delay, max_delay)?;
        let (configuration, _, _) = self.resolve_configuration(delay, max_delay)?;
        if self.configuration.is_none() {
            if time != 0.0 {
                return Err(format!(
                    "absdelay's first equilibrium definition must be established at time zero, got {time}"
                ));
            }
            self.candidate = Some(DelayCandidate {
                clock_consistent: true,
                time,
                value,
                left_limit: None,
                event_order: None,
                configuration,
            });
        } else {
            self.candidate = None;
        }
        Ok(value)
    }

    /// Read the effective transport delay for AC/noise without mutating
    /// accepted history. The result honors the definition frozen by the
    /// accepted operating point.
    pub fn small_signal_delay(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<f64, String> {
        self.validate_runtime(time, value, delay, max_delay)?;
        self.resolve_configuration(delay, max_delay)
            .map(|(_, effective, _)| effective)
    }

    /// Evaluate a candidate and expose exact current-input and delay
    /// coefficients without changing accepted history.
    pub fn eval_with_coefficients(
        &mut self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayEvaluation, String> {
        self.eval_candidate(
            time,
            value,
            delay,
            max_delay,
            false,
            DelaySegment::coefficients,
        )
    }

    /// [`Self::eval_with_coefficients`], reading the incoming side of a
    /// declared fixed-delay event whose exact arrival rounds onto `time`, as
    /// [`Self::difference_before_arrival`] does. A point landed on an event's
    /// arrival solves its left limit, as the point the event itself happened
    /// at did: the delayed step acts from the first instant after it.
    pub fn eval_before_arrival_with_coefficients(
        &mut self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayEvaluation, String> {
        self.eval_candidate(
            time,
            value,
            delay,
            max_delay,
            !self.event_probe.outgoing_arrivals,
            DelaySegment::coefficients,
        )
    }

    /// Stage a sample and evaluate only the requested action, using the
    /// incoming side at arrivals just like the coefficient interface.
    pub fn eval_before_arrival(
        &mut self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
        action: DelayAction,
    ) -> Result<f64, String> {
        self.eval_candidate(
            time,
            value,
            delay,
            max_delay,
            !self.event_probe.outgoing_arrivals,
            |segment| segment.apply(action),
        )
    }

    /// A sampled signal changes at the knot itself. Interpolation into the
    /// knot uses the preceding level, including when the delay is shorter
    /// than the solver step. The new level is the outgoing sample.
    pub fn set_sampled_input(&mut self) {
        self.sampled_input = true;
    }

    /// Rebind the hold proof after a change of instance parameters. A
    /// positive transition duration restores ordinary interpolation.
    pub fn configure_sampled_input(&mut self, sampled: bool) {
        self.sampled_input = sampled;
    }

    pub fn begin_event_probe(&mut self, outgoing: bool) -> DelayProposal {
        let saved = DelayProposal(self.candidate.take(), self.event_probe);
        self.event_probe = EventProbe {
            outgoing_arrivals: outgoing,
            incoming_value: saved
                .0
                .map(|sample| sample.left_limit.unwrap_or(sample.value)),
        };
        saved
    }

    /// Restore even on failed evaluation. The only result retained by the
    /// caller on success is the input level at the right of this edge.
    pub fn end_event_probe(&mut self, saved: DelayProposal) -> Option<f64> {
        let right = self.candidate_value();
        (self.candidate, self.event_probe) = (saved.0, saved.1);
        right
    }

    #[inline]
    fn eval_candidate<T>(
        &mut self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
        before_arrival: bool,
        finish: impl FnOnce(DelaySegment) -> Result<T, String>,
    ) -> Result<T, String> {
        self.validate_runtime(time, value, delay, max_delay)?;
        if self
            .samples
            .back()
            .is_some_and(|(accepted_time, _)| time < *accepted_time)
        {
            return Err(format!(
                "absdelay evaluation time {time} precedes the latest accepted sample at {}",
                self.samples.back().map_or(0.0, |sample| sample.0)
            ));
        }

        let (configuration, effective_delay, delay_scale) =
            self.resolve_configuration(delay, max_delay)?;
        let sampled_left = if self.sampled_input
            && (self.trajectory.is_some() || self.clock_delay(configuration).is_some())
        {
            self.samples
                .back()
                .filter(|&&(at, _)| at < time)
                .map(|&(_, level)| level)
        } else {
            None
        };
        let arriving = if let Some(path) = &self.trajectory {
            self.moving_limit(path, time).map(|level| (time, level))
        } else if before_arrival && self.clock_delay(configuration).is_some() {
            if self.clock_delay(configuration) != Some(effective_delay) {
                return Err(
                    "absdelay duration changed after planning a constant arrival clock".into(),
                );
            }
            self.arriving_event(time, effective_delay)?
        } else {
            None
        };
        let evaluation = match arriving {
            Some((_, left)) => DelaySegment::point(left, 0.),
            None => {
                // Interpolation into the incoming interval ends at its left
                // limit. The new value remains the outgoing sample and is
                // visible immediately only for zero delay.
                let held = self
                    .event_probe
                    .incoming_value
                    .or(sampled_left)
                    .filter(|_| effective_delay > 0.0);
                let mut evaluated = self.candidate_evaluation(
                    time,
                    held.unwrap_or(value),
                    effective_delay,
                    delay_scale,
                )?;
                if held.is_some() {
                    evaluated.hold_input();
                }
                evaluated
            }
        };
        let evaluation = finish(evaluation)?;
        self.candidate = Some(DelayCandidate {
            clock_consistent: self
                .trajectory
                .as_ref()
                .is_none_or(|path| path.agrees(time, effective_delay)),
            time,
            value,
            left_limit: sampled_left.filter(|level| level.to_bits() != value.to_bits()),
            event_order: None,
            configuration,
        });
        Ok(evaluation)
    }

    /// Read transport history with the settled current sample held fixed.
    /// A variable delay can move the read point through that history, but the
    /// observation cannot replace the sample or change its frozen definition.
    pub fn static_dae_with_coefficients(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayEvaluation, String> {
        self.static_segment(time, value, delay, max_delay)?
            .coefficients()
    }

    /// Apply a single action with the settled current sample held fixed.
    pub fn static_dae(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
        action: DelayAction,
    ) -> Result<f64, String> {
        self.static_segment(time, value, delay, max_delay)?
            .apply(action)
    }

    fn static_segment(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelaySegment, String> {
        let configuration = self
            .configuration
            .or_else(|| self.candidate.map(|sample| sample.configuration));
        Self::validate_runtime_configuration(configuration, time, value, delay, max_delay)?;
        let (_, effective_delay, delay_scale) =
            Self::resolve_frozen_configuration(configuration, delay, max_delay)?;
        let retained_value = match self.candidate {
            Some(sample) if sample.time.to_bits() == time.to_bits() => sample
                .left_limit
                .filter(|_| effective_delay > 0.0)
                .unwrap_or(sample.value),
            Some(sample) => {
                return Err(format!(
                    "absdelay candidate belongs to time {}, not observation time {time}",
                    sample.time
                ));
            }
            None => self
                .samples
                .back()
                .filter(|sample| sample.0.to_bits() == time.to_bits())
                .map(|sample| sample.1)
                .ok_or_else(|| {
                    format!("static observation requires a settled absdelay sample at time {time}")
                })?,
        };
        let mut evaluation =
            self.candidate_evaluation(time, retained_value, effective_delay, delay_scale)?;
        // Even when interpolation uses the in-flight endpoint, its value is
        // retained history in this observation rather than the new input.
        evaluation.hold_input();
        Ok(evaluation)
    }

    /// Read `delayed(value) - value` directly, without rounding the delayed
    /// value first. Neither accepted history nor a staged candidate changes.
    /// The owning device stages its input with `eval_with_coefficients` only
    /// when preparing the eventual accepted-state transaction.
    pub fn difference_with_coefficients(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayDifferenceEvaluation, String> {
        self.difference_evaluation(time, value, delay, max_delay, None, false)
    }

    /// Read the incoming side of any declared fixed-delay events whose exact
    /// arrivals round causally onto `time`. If several arrivals share this
    /// binary64 clock, the earliest event supplies the incoming value. The
    /// outgoing read remains the ordinary physical-time interpolation: it can
    /// already have advanced past the final event when the sum is inexact.
    /// No arrival at this clock means the ordinary candidate evaluation.
    pub fn difference_before_arrival(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayDifferenceEvaluation, String> {
        self.difference_evaluation(time, value, delay, max_delay, None, true)
    }

    /// Read a right-side Newton candidate with its already solved left limit
    /// held fixed. The incoming interpolation interval ends at `left`; its
    /// value does not acquire a derivative with respect to the right candidate.
    pub fn difference_at_discontinuity(
        &self,
        time: f64,
        left: f64,
        right: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayDifferenceEvaluation, String> {
        self.difference_at_discontinuity_on_side(
            time,
            left,
            right,
            delay,
            max_delay,
            DelayTimeSide::Outgoing,
        )
    }

    /// Read delayed-minus-present with an independently solved input endpoint
    /// held fixed, selecting the incoming or outgoing delayed-history side.
    /// This is also the physical F/J read after an incoming electrical solve:
    /// moving a present coordinate must not move its retained interpolation
    /// endpoint. The result is formed directly, preserving cancellation with
    /// the present input. No history or speculative sample is modified.
    pub fn difference_at_discontinuity_on_side(
        &self,
        time: f64,
        left: f64,
        right: f64,
        delay: f64,
        max_delay: Option<f64>,
        side: DelayTimeSide,
    ) -> Result<DelayDifferenceEvaluation, String> {
        if !left.is_finite() {
            return Err("delay left limit must be finite".into());
        }
        if let Some(&(accepted_time, accepted_right)) = self.samples.back()
            && time == accepted_time
            && left.to_bits() != self.left_value(time).unwrap_or(accepted_right).to_bits()
        {
            return Err("delay probe left limit differs from its accepted knot".into());
        }
        self.difference_evaluation(
            time,
            right,
            delay,
            max_delay,
            Some(left),
            side == DelayTimeSide::Incoming,
        )
    }

    fn difference_evaluation(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
        left_limit: Option<f64>,
        before_arrival: bool,
    ) -> Result<DelayDifferenceEvaluation, String> {
        self.validate_runtime(time, value, delay, max_delay)?;
        if self.samples.back().is_some_and(|sample| time < sample.0) {
            return Err("transport correction time precedes the latest accepted sample".into());
        }
        let (configuration, effective_delay, delay_scale) =
            self.resolve_configuration(delay, max_delay)?;
        if before_arrival && !matches!(configuration, DelayConfiguration::Fixed { .. }) {
            return Err(
                "variable-delay arrivals require the owning solver's delay trajectory".into(),
            );
        }
        if self.samples.is_empty() {
            if time != 0.0 {
                return Err("transport correction requires an accepted time-zero anchor".into());
            }
            return Ok(DelayDifferenceEvaluation {
                output: 0.0,
                delay_coefficient: 0.0,
                input_numerator: 0.0,
                input_denominator: 1.0,
            });
        }
        if before_arrival && let Some((_, left)) = self.arriving_event(time, effective_delay)? {
            let output = left - value;
            if !output.is_finite() {
                return Err("incoming transport correction is not representable".into());
            }
            return Ok(DelayDifferenceEvaluation {
                output,
                delay_coefficient: 0.0,
                input_numerator: -1.0,
                input_denominator: 1.0,
            });
        }
        let target = DelayTarget::new(time, effective_delay);
        let candidate = left_limit.map_or((time, value, 1.0), |left| (time, left, 0.0));
        let [left, right] = self.interpolation_endpoints(target, candidate);
        let result = match (left, right) {
            (Some((lt, lv, li)), Some((rt, rv, ri))) => {
                let interval = rt - lt;
                if !(interval.is_finite() && interval > 0.0) {
                    return Err("transport correction interval is not representable".into());
                }
                let from_right = target.before(rt).clamp(0.0, interval);
                let output = if ri == 1.0 {
                    // The right endpoint is the present input. Cancel it
                    // algebraically before applying the small delay fraction.
                    product_sum_div(lv, from_right, value, -from_right, interval)
                } else {
                    // Retain the target's low word and cancellation against
                    // the present input across an entirely accepted bracket.
                    sum_products_ratio(
                        [
                            (target.high, rv),
                            (target.low, rv),
                            (-lt, rv),
                            (rt, lv),
                            (-target.high, lv),
                            (-target.low, lv),
                            (-rt, value),
                            (lt, value),
                        ]
                        .into_iter(),
                        [(rt, 1.0), (lt, -1.0)].into_iter(),
                    )
                    .map_err(|error| {
                        format!("transport correction is not representable: {error:?}")
                    })?
                };
                let input_numerator = if ri == 1.0 {
                    -from_right
                } else if li == 1.0 {
                    -target.after(lt).clamp(0.0, interval)
                } else {
                    -interval
                };
                let delay_coefficient = if time <= effective_delay || delay_scale == 0.0 {
                    0.0
                } else {
                    -delay_scale * product_sum_div(rv, 1.0, lv, -1.0, interval)
                };
                DelayDifferenceEvaluation {
                    output,
                    delay_coefficient,
                    input_numerator,
                    input_denominator: interval,
                }
            }
            (Some((_, output, input)), None) | (None, Some((_, output, input))) => {
                DelayDifferenceEvaluation {
                    output: output - value,
                    delay_coefficient: 0.0,
                    input_numerator: input - 1.0,
                    input_denominator: 1.0,
                }
            }
            (None, None) => return Err("transport correction has no accepted anchor".into()),
        };
        if !result.output.is_finite() || !result.delay_coefficient.is_finite() {
            return Err("transport correction produced an unrepresentable result".into());
        }
        Ok(result)
    }

    fn validate_runtime(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<(), String> {
        Self::validate_runtime_configuration(self.configuration, time, value, delay, max_delay)
    }

    fn validate_runtime_configuration(
        configuration: Option<DelayConfiguration>,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<(), String> {
        if !time.is_finite() || time < 0.0 {
            return Err(format!(
                "absdelay evaluation time must be finite and non-negative, got {time}"
            ));
        }
        if !value.is_finite() {
            return Err(format!("absdelay input must be finite, got {value}"));
        }
        match (configuration, max_delay) {
            (None, maximum) => {
                Self::validate_delay(delay)?;
                if maximum.is_some_and(|value| !value.is_finite() || value <= 0.0) {
                    return Err(format!(
                        "absdelay maxdelay must be finite and strictly positive, got {}",
                        maximum.unwrap_or(f64::NAN)
                    ));
                }
            }
            (Some(DelayConfiguration::Fixed { .. }), None) => {
                // `td` is part of the accepted fixed operator definition. Its
                // current expression value is no longer a runtime operand.
            }
            (Some(DelayConfiguration::Bounded { .. }), Some(_)) => {
                // `td` remains dynamic, while the accepted maximum replaces
                // the current authored maxdelay value.
                Self::validate_delay(delay)?;
            }
            (Some(DelayConfiguration::Fixed { .. }), Some(_)) => {
                return Err(
                    "absdelay call changed from omitted maxdelay to present maxdelay after initialization"
                        .into(),
                );
            }
            (Some(DelayConfiguration::Bounded { .. }), None) => {
                return Err(
                    "absdelay call changed from present maxdelay to omitted maxdelay after initialization"
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn validate_delay(delay: f64) -> Result<(), String> {
        if !delay.is_finite() || delay <= 0.0 {
            return Err(format!(
                "absdelay td must be finite and strictly positive, got {delay}"
            ));
        }
        Ok(())
    }

    fn resolve_configuration(
        &self,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<(DelayConfiguration, f64, f64), String> {
        Self::resolve_frozen_configuration(self.configuration, delay, max_delay)
    }

    fn resolve_frozen_configuration(
        configuration: Option<DelayConfiguration>,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<(DelayConfiguration, f64, f64), String> {
        match (configuration, max_delay) {
            (None, None) => Ok((DelayConfiguration::Fixed { delay }, delay, 0.0)),
            (None, Some(maximum)) => {
                let effective = delay.min(maximum);
                let derivative = if delay < maximum { 1.0 } else { 0.0 };
                Ok((
                    DelayConfiguration::Bounded { max_delay: maximum },
                    effective,
                    derivative,
                ))
            }
            (Some(configuration @ DelayConfiguration::Fixed { delay: fixed }), None) => {
                Ok((configuration, fixed, 0.0))
            }
            (
                Some(configuration @ DelayConfiguration::Bounded { max_delay: maximum }),
                Some(_),
            ) => {
                let effective = delay.min(maximum);
                let derivative = if delay < maximum { 1.0 } else { 0.0 };
                Ok((configuration, effective, derivative))
            }
            (Some(DelayConfiguration::Fixed { .. }), Some(_)) => Err(
                "absdelay call changed from omitted maxdelay to present maxdelay after initialization"
                    .into(),
            ),
            (Some(DelayConfiguration::Bounded { .. }), None) => Err(
                "absdelay call changed from present maxdelay to omitted maxdelay after initialization"
                    .into(),
            ),
        }
    }

    fn candidate_evaluation(
        &self,
        time: f64,
        value: f64,
        effective_delay: f64,
        delay_scale: f64,
    ) -> Result<DelaySegment, String> {
        if self.samples.is_empty() {
            if time != 0.0 {
                return Err(format!(
                    "absdelay requires an accepted time-zero anchor before evaluation at {time}"
                ));
            }
            return Ok(DelaySegment::point(value, 1.));
        }

        let target = DelayTarget::new(time, effective_delay);
        let target_delay_derivative = if time > effective_delay {
            -delay_scale
        } else {
            // The time-zero clamp and its exact kink are deterministic: the
            // anchored branch has zero local delay derivative.
            0.0
        };
        self.interpolate(target, (time, value), target_delay_derivative)
    }

    fn interpolation_endpoints(
        &self,
        target: DelayTarget,
        candidate: (f64, f64, f64),
    ) -> [Option<(f64, f64, f64)>; 2] {
        // Accepted times are strictly increasing, including across the
        // deque's wrap. Find the first strictly later sample in logarithmic
        // time without copying or rotating the retained history. Equality
        // stays on the left so exact knots retain their right-hand slope.
        let right_index = self
            .samples
            .partition_point(|sample| target.at_or_after(sample.0));
        let mut left = right_index
            .checked_sub(1)
            .and_then(|index| self.samples.get(index))
            .map(|&(time, value)| (time, value, 0.0));
        let mut right = self
            .samples
            .get(right_index)
            .map(|&(time, value)| (time, self.left_value(time).unwrap_or(value), 0.0));
        if target.at_or_after(candidate.0) {
            left = Some(candidate);
        } else if right.is_none() {
            right = Some(candidate);
        }
        [left, right]
    }

    fn interpolate(
        &self,
        target: DelayTarget,
        candidate: (f64, f64),
        target_delay_derivative: f64,
    ) -> Result<DelaySegment, String> {
        let [left, right] = self.interpolation_endpoints(target, (candidate.0, candidate.1, 1.0));
        let segment = match (left, right) {
            (
                Some((left_time, left_value, left_input)),
                Some((right_time, right_value, right_input)),
            ) => {
                let interval = right_time - left_time;
                if !(interval.is_finite() && interval > 0.0) {
                    return Err("absdelay interpolation interval is not representable".into());
                }
                let from_left = target.after(left_time).clamp(0.0, interval);
                let from_right = target.before(right_time).clamp(0.0, interval);
                // Compute the smaller weight directly. Subtracting a weight
                // near one would discard the tiny but physically meaningful
                // contribution from the other endpoint.
                let nearer_left = from_left <= from_right;
                let (distance, near, far) = if nearer_left {
                    (from_left, left_value, right_value)
                } else {
                    (from_right, right_value, left_value)
                };
                let weight = distance / interval;
                let output = if left_value.to_bits() == right_value.to_bits() {
                    left_value
                } else if left_value != 0.0
                    && right_value != 0.0
                    && left_value.is_sign_negative() != right_value.is_sign_negative()
                {
                    target.interpolate_cancellation(
                        left_time,
                        left_value,
                        right_time,
                        right_value,
                    )?
                } else if !weight.is_normal() && distance != 0.0 {
                    // The weight can underflow before multiplication by a
                    // large endpoint would recover a representable signal.
                    (1.0 - weight).mul_add(near, product_div(distance, far, interval))
                } else {
                    // A single offset from the nearer endpoint keeps a
                    // nearly flat signal inside its interpolation bracket.
                    weight.mul_add(far - near, near)
                };
                // Only the candidate depends on the current input. Keep
                // the exact time difference for a moving delay action.
                let (input_coefficient, input_terms) = if right_input != 0.0 {
                    let w = if nearer_left { weight } else { 1. - weight };
                    (w, [target.high, -left_time, target.low])
                } else if left_input != 0.0 {
                    let w = if nearer_left { 1. - weight } else { weight };
                    (w, [right_time, -target.high, -target.low])
                } else {
                    (0., [0.; 3])
                };
                // Only a moving delay has an action on the time axis. Its
                // target is time - delay, so the endpoints enter as L - R.
                DelaySegment {
                    evaluation: DelayEvaluation {
                        output,
                        input_coefficient,
                        delay_coefficient: 0.,
                        mixed_input_delay_numerator: target_delay_derivative
                            * (right_input - left_input),
                        times: [left_time, right_time],
                    },
                    input_terms,
                    delay_endpoints: if target_delay_derivative == 0.0 {
                        [0.; 2]
                    } else {
                        [left_value, right_value]
                    },
                }
            }
            (Some((_, output, input_coefficient)), None)
            | (None, Some((_, output, input_coefficient))) => {
                DelaySegment::point(output, input_coefficient)
            }
            (None, None) => {
                return Err("absdelay has no time-zero anchor or candidate sample".into());
            }
        };
        if !segment.evaluation.output.is_finite()
            || !segment.evaluation.input_coefficient.is_finite()
        {
            return Err("absdelay interpolation produced an unrepresentable result".into());
        }
        Ok(segment)
    }

    /// Start one complete device evaluation pass, rolling back any earlier
    /// candidate from a rejected or incomplete Newton pass.
    pub fn begin_evaluation(&mut self) {
        self.candidate = None;
    }

    /// Validate the candidate that would be committed without mutation.
    pub fn validate_commit(&self, accepted_time: f64) -> Result<(), DelayAcceptanceError> {
        let Some(candidate) = self.candidate else {
            return Ok(());
        };
        self.validate_candidate_commit(candidate, accepted_time)
    }

    fn validate_candidate_commit(
        &self,
        candidate: DelayCandidate,
        accepted_time: f64,
    ) -> Result<(), DelayAcceptanceError> {
        if !candidate.clock_consistent {
            return Err(
                "absdelay control departed from its certified piecewise affine trajectory".into(),
            );
        }
        if candidate.time != accepted_time {
            return Err(format!(
                "delay candidate time {} does not equal accepted time {accepted_time}",
                candidate.time
            )
            .into());
        }
        if let Some((latest_time, _)) = self.samples.back() {
            if candidate.time <= *latest_time {
                return Err(format!(
                    "delay candidate time {} is not strictly after latest accepted time {latest_time}",
                    candidate.time
                ).into());
            }
        } else if candidate.time != 0.0 {
            return Err(format!(
                "delay's first accepted sample must be the time-zero anchor, got {}",
                candidate.time
            )
            .into());
        }
        if self
            .configuration
            .is_some_and(|accepted| accepted != candidate.configuration)
        {
            return Err("delay candidate configuration differs from accepted configuration".into());
        }

        let cutoff = Self::retention_cutoff(candidate.time, candidate.configuration);
        let retained = self.retained_sample_count(cutoff);
        let first = self
            .samples
            .get(self.samples.len() - retained)
            .map_or(candidate.time, |sample| sample.0);
        let retained_left =
            self.left_limits.len() - self.left_limits.partition_point(|sample| sample.0 < first);
        let retained_orders =
            self.event_orders.len() - self.event_orders.partition_point(|sample| sample.0 < first);
        let requested = retained
            .saturating_add(retained_left)
            .saturating_add(retained_orders)
            .saturating_add(1)
            .saturating_add(usize::from(candidate.left_limit.is_some()))
            .saturating_add(usize::from(candidate.event_order.is_some()));
        if requested > MAX_DELAY_HISTORY_SAMPLES {
            return Err(DelayAcceptanceError::RecordLimit {
                requested,
                limit: MAX_DELAY_HISTORY_SAMPLES,
            });
        }
        Ok(())
    }

    fn direct_sample(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayCandidate, DelayAcceptanceError> {
        self.validate_runtime(time, value, delay, max_delay)?;
        let (configuration, _, _) = self.resolve_configuration(delay, max_delay)?;
        Ok(DelayCandidate {
            clock_consistent: true,
            time,
            value,
            left_limit: None,
            event_order: None,
            configuration,
        })
    }

    /// Validate a native solver's accepted sample without staging it or
    /// copying retained history. This shares the VM commit contract.
    pub fn validate_sample(
        &self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<(), DelayAcceptanceError> {
        let sample = self.direct_sample(time, value, delay, max_delay)?;
        self.validate_candidate_commit(sample, time)
    }

    /// Append a selected accepted sample after validation. Failure preserves
    /// both accepted history and any staged VM candidate; success replaces
    /// that candidate with the sample selected by the caller.
    pub fn accept_sample(
        &mut self,
        time: f64,
        value: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<(), DelayAcceptanceError> {
        let sample = self.direct_sample(time, value, delay, max_delay)?;
        self.validate_candidate_commit(sample, time)?;
        self.reserve_accepted_sample(None)?;
        self.candidate = Some(sample);
        self.apply_validated_commit();
        Ok(())
    }

    fn discontinuity_sample(
        &self,
        time: f64,
        left: f64,
        right: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<DelayCandidate, DelayAcceptanceError> {
        self.event_sample(
            time,
            DelayEvent {
                left,
                right,
                order: DelayEventOrder::Unknown,
            },
            delay,
            max_delay,
        )
    }

    /// Atomically append a declared event with left and right limits. Equal
    /// values retain a continuous corner as an explicit event. The left
    /// value closes the incoming interval; the right value starts the outgoing
    /// interval and is selected exactly at the knot. A time-zero left value
    /// defines prehistory, including queries strictly before its delayed arrival.
    pub fn accept_discontinuity(
        &mut self,
        time: f64,
        left: f64,
        right: f64,
        delay: f64,
        max_delay: Option<f64>,
    ) -> Result<(), DelayAcceptanceError> {
        let sample = self.discontinuity_sample(time, left, right, delay, max_delay)?;
        self.reserve_accepted_sample(Some(DelayEventOrder::Unknown))?;
        self.candidate = Some(sample);
        self.apply_validated_commit();
        Ok(())
    }

    fn left_value(&self, time: f64) -> Option<f64> {
        let index = self.left_limits.partition_point(|sample| sample.0 < time);
        self.left_limits
            .get(index)
            .filter(|sample| sample.0 == time)
            .map(|sample| sample.1)
    }

    fn arriving_event(&self, time: f64, delay: f64) -> Result<Option<(f64, f64)>, String> {
        Ok(self
            .first_arrival(time, delay)?
            .map(|i| self.left_limits[i]))
    }

    fn first_arrival(&self, time: f64, delay: f64) -> Result<Option<usize>, String> {
        let previous = DelayTarget::new(time.next_down().max(0.0), delay);
        if self
            .samples
            .front()
            .is_some_and(|&(first, _)| first != 0.0 && !previous.at_or_after(first))
        {
            return Err(
                "incoming delay arrival requires a retained bracket before its represented event group"
                    .into(),
            );
        }
        let target = DelayTarget::new(time, delay);
        let first = self
            .left_limits
            .partition_point(|sample| previous.at_or_after(sample.0));
        Ok(self
            .left_limits
            .get(first)
            .filter(|sample| target.at_or_after(sample.0))
            .map(|_| first))
    }

    /// Next representable time at or after an accepted jump's exact fixed-delay
    /// arrival. The scheduler must land this event; interpolation-knot spacing
    /// itself is not an event and places no timestep-at-most-delay requirement.
    pub fn next_discontinuity_after(&self, time: f64) -> Result<Option<f64>, String> {
        if !time.is_finite() || time < 0.0 {
            return Err("delay arrival query time must be finite and non-negative".into());
        }
        let Some(configuration) = self.configuration else {
            return Ok(None);
        };
        if let Some(path) = &self.trajectory {
            return Ok(self.next_moving_event(path, time));
        }
        let delay = self
            .clock_delay(configuration)
            .ok_or("variable-delay arrivals require the owning solver's delay trajectory")?;
        let target = DelayTarget::new(time, delay);
        let index = self
            .left_limits
            .partition_point(|sample| target.at_or_after(sample.0));
        let Some(&(source_time, _)) = self.left_limits.get(index) else {
            return Ok(None);
        };
        let high = source_time + delay;
        if !high.is_finite() {
            return Ok(None);
        }
        // Error-free TwoSum: round upward only if binary64 addition landed
        // before the physical arrival, including delays below the source ulp.
        let recovered_delay = high - source_time;
        let low = (source_time - (high - recovered_delay)) + (delay - recovered_delay);
        let arrival = if low > 0.0 { high.next_up() } else { high };
        Ok(arrival.is_finite().then_some(arrival))
    }

    /// Commit a candidate for direct users that do not use the VM's two-phase
    /// accepted-state transaction.
    pub fn commit(&mut self) -> Result<(), DelayAcceptanceError> {
        let Some(candidate) = self.candidate else {
            return Ok(());
        };
        self.validate_commit(candidate.time)?;
        self.apply_validated_commit();
        Ok(())
    }

    /// Apply a candidate after the VM has validated every device atomically.
    fn apply_validated_commit(&mut self) {
        let Some(candidate) = self.candidate.take() else {
            return;
        };
        if self.configuration.is_none() {
            self.configuration = Some(candidate.configuration);
        }
        self.samples.push_back((candidate.time, candidate.value));
        if let Some(left) = candidate.left_limit {
            self.left_limits.push_back((candidate.time, left));
        }
        if let Some(order) = candidate.event_order {
            self.event_orders.push_back((candidate.time, order));
        }
        self.prune(candidate.time, candidate.configuration);
    }

    fn retention_cutoff(time: f64, configuration: DelayConfiguration) -> f64 {
        // Preserve the incoming bracket for every physical arrival inside the
        // last represented clock interval, including a group of many events.
        // Keeping only the bracket at time-delay could discard its first left
        // limit before an accepted-point observation or checkpoint replay.
        let time = time.next_down().max(0.0);
        (time - configuration.retention()).max(0.0)
    }

    fn retained_sample_count(&self, cutoff: f64) -> usize {
        let removable = self
            .samples
            .iter()
            .zip(self.samples.iter().skip(1))
            .take_while(|(_, next)| next.0 < cutoff)
            .count();
        self.samples.len() - removable
    }

    fn prune(&mut self, accepted_time: f64, configuration: DelayConfiguration) {
        let cutoff = Self::retention_cutoff(accepted_time, configuration);
        while self.samples.len() >= 2 && self.samples[1].0 < cutoff {
            self.samples.pop_front();
        }
        if let Some(&(first, _)) = self.samples.front() {
            while self
                .left_limits
                .front()
                .is_some_and(|sample| sample.0 < first)
            {
                self.left_limits.pop_front();
            }
            while self
                .event_orders
                .front()
                .is_some_and(|sample| sample.0 < first)
            {
                self.event_orders.pop_front();
            }
        }
    }

    /// Clear accepted definition, history, and speculative state.
    pub fn clear(&mut self) {
        self.samples.clear();
        self.left_limits.clear();
        self.event_orders.clear();
        self.configuration = None;
        self.candidate = None;
    }

    /// Allocated sample slots, for solver memory accounting.
    #[cfg(any(test, feature = "test-support"))]
    pub fn allocation_capacity(&self) -> usize {
        self.samples.capacity() + self.left_limits.capacity() + self.event_orders.capacity()
    }

    /// Number of retained accepted samples; the candidate is excluded.
    pub fn accepted_sample_count(&self) -> usize {
        self.samples.len()
    }

    pub fn accepted_configuration(&self) -> Option<DelayConfiguration> {
        self.configuration
    }

    /// Install a duration evaluated from constants and instance parameters
    /// only. The authored maximum still controls history retention, clipping,
    /// and checkpoint validation.
    pub fn set_bounded_constant(&mut self, duration: Option<f64>) {
        self.trajectory = None;
        self.bounded_constant = duration.filter(|d| d.is_finite() && *d > 0.0);
    }

    /// Also check the accepted definition on resume and on inactive passes.
    pub fn unresolved_bounded_clock(&self) -> bool {
        self.trajectory.is_none()
            && self.bounded_constant.is_none()
            && matches!(
                self.configuration
                    .or(self.candidate.map(|c| c.configuration)),
                Some(DelayConfiguration::Bounded { .. })
            )
    }

    fn clock_delay(&self, configuration: DelayConfiguration) -> Option<f64> {
        match configuration {
            DelayConfiguration::Fixed { delay } => Some(delay),
            DelayConfiguration::Bounded { max_delay } => {
                self.bounded_constant.map(|d| d.min(max_delay))
            }
        }
    }

    pub fn has_arrival_clock(&self) -> bool {
        self.trajectory.is_some()
            || self
                .configuration
                .and_then(|c| self.clock_delay(c))
                .is_some()
    }

    /// Arrival or moving-control corner at exactly this output time.
    pub fn event_arrives_at(&self, time: f64) -> Result<bool, String> {
        if !time.is_finite() || time < 0. {
            return Err("delay arrival query time must be finite and non-negative".into());
        }
        if let Some(path) = &self.trajectory {
            return Ok(path.at_knot(time) || self.moving_limit(path, time).is_some());
        }
        match self.configuration.and_then(|c| self.clock_delay(c)) {
            Some(delay) if !self.left_limits.is_empty() => {
                Ok(self.arriving_event(time, delay)?.is_some())
            }
            _ => Ok(false),
        }
    }

    /// Whether an arrival requires a separate solve of the outgoing value.
    /// A continuous corner still needs a landing, but has no value step.
    /// If several events share one represented clock keep the restart.
    pub fn step_arrives_at(&self, time: f64) -> Result<bool, String> {
        if !time.is_finite() || time < 0. {
            return Err("delay arrival query time must be finite and non-negative".into());
        }
        if self.left_limits.is_empty() {
            return Ok(false);
        }
        let index = if let Some(path) = &self.trajectory {
            let Some((i, j)) = self.moving_arrivals(path, time) else {
                return Ok(false);
            };
            if i.abs_diff(j) > 1 {
                return Ok(true);
            }
            i.min(j)
        } else {
            let Some(delay) = self.configuration.and_then(|c| self.clock_delay(c)) else {
                return Ok(false);
            };
            let Some(i) = self.first_arrival(time, delay)? else {
                return Ok(false);
            };
            if self
                .left_limits
                .get(i + 1)
                .is_some_and(|&(t, _)| DelayTarget::new(time, delay).at_or_after(t))
            {
                return Ok(true);
            }
            i
        };
        let (source, left) = self.left_limits[index];
        let right = self.samples.partition_point(|&(t, _)| t < source);
        Ok(self.samples[right].1 != left)
    }

    /// The pending candidate's input sample, if a candidate is pending.
    pub fn candidate_value(&self) -> Option<f64> {
        self.candidate.map(|candidate| candidate.value)
    }

    /// Declare that the input steps at the pending candidate's instant: the
    /// candidate holds its left limit there, and `right` is the value the
    /// outgoing interval starts from.
    ///
    /// An analog event takes effect at its instant, after the point there
    /// solved the left limit, so the input the next interval reads is not the
    /// one this sample holds. Committed as an event, the step arrives exactly
    /// one fixed delay later, where the scheduler lands it
    /// ([`Self::next_discontinuity_after`]), instead of as a ramp to the next
    /// knot. A bounded delay keeps the ordinary knot: its arrival needs the
    /// owning solver's delay trajectory. A coincident discrete update may
    /// refine the right limit. Keep the original left limit in that case.
    pub fn declare_candidate_step(&mut self, right: f64) -> Result<(), String> {
        let Some(candidate) = self.candidate.as_mut() else {
            return Ok(());
        };
        if (self.trajectory.is_none()
            && self.bounded_constant.is_none()
            && !matches!(candidate.configuration, DelayConfiguration::Fixed { .. }))
            || right.to_bits() == candidate.value.to_bits()
        {
            return Ok(());
        }
        if !right.is_finite() {
            return Err(format!(
                "delay event right limit must be finite, got {right}"
            ));
        }
        candidate.left_limit.get_or_insert(candidate.value);
        candidate.value = right;
        Ok(())
    }

    /// Keep the candidate as an explicit continuous event, so that its
    /// arrival one delay later is a breakpoint
    /// ([`Self::next_discontinuity_after`]). For an accepted point at which
    /// the input may have a corner, such as a source waveform's breakpoint:
    /// the delayed corner then lands on a time point instead of being cut
    /// across by a step. Only a fixed delay schedules arrivals; nothing
    /// changes without a candidate or for a candidate that already is an
    /// event.
    pub fn declare_candidate_corner(&mut self) {
        let Some(candidate) = self.candidate.as_mut() else {
            return;
        };
        if (self.trajectory.is_some()
            || self.bounded_constant.is_some()
            || matches!(candidate.configuration, DelayConfiguration::Fixed { .. }))
            && candidate.left_limit.is_none()
        {
            candidate.left_limit = Some(candidate.value);
        }
    }

    /// Iterate accepted samples without allocating a checkpoint copy.
    pub fn accepted_samples(
        &self,
    ) -> impl DoubleEndedIterator<Item = (f64, f64)> + ExactSizeIterator + '_ {
        self.samples.iter().copied()
    }

    /// Accepted (time, left, right) knots, without copying retained history.
    pub fn accepted_knots(
        &self,
    ) -> impl DoubleEndedIterator<Item = (f64, f64, f64)> + ExactSizeIterator + '_ {
        self.samples
            .iter()
            .map(|&(time, right)| (time, self.left_value(time).unwrap_or(right), right))
    }

    /// Stored left limits only, in strictly increasing accepted-time order.
    pub fn accepted_left_limits(
        &self,
    ) -> impl DoubleEndedIterator<Item = (f64, f64)> + ExactSizeIterator + '_ {
        self.left_limits.iter().copied()
    }

    pub fn checkpoint(&self) -> DelayCheckpoint {
        DelayCheckpoint {
            configuration: self.configuration,
            samples: self.samples.iter().copied().collect(),
            left_limits: self.left_limits.iter().copied().collect(),
            event_orders: self.event_orders.iter().copied().collect(),
        }
    }

    pub fn validate_checkpoint_ready(&self) -> Result<(), String> {
        if self.candidate.is_some() {
            return Err("delay has an in-flight Newton candidate".into());
        }
        Ok(())
    }

    /// Check that a solver capture ends at its accepted time and retains the
    /// left interpolation bracket needed at that time. Runtime construction
    /// and restoration already enforce finite, strictly increasing samples.
    pub fn validate_accepted_time(&self, time: f64) -> Result<(), String> {
        self.validate_checkpoint_ready()?;
        let configuration = self
            .configuration
            .ok_or("delay history has no accepted definition")?;
        let &(last_time, _) = self
            .samples
            .back()
            .ok_or("delay history has no accepted samples")?;
        if !time.is_finite() || time < 0.0 || last_time.to_bits() != time.to_bits() {
            return Err("delay history does not end at the solver's accepted time".into());
        }
        let first_time = self.samples.front().expect("nonempty accepted history").0;
        if first_time != 0.0
            && !DelayTarget::new(time, configuration.retention()).at_or_after(first_time)
        {
            return Err("delay history is missing its retained interpolation bracket".into());
        }
        Ok(())
    }

    pub fn validate_checkpoint(checkpoint: &DelayCheckpoint) -> Result<(), String> {
        if checkpoint
            .samples
            .len()
            .saturating_add(checkpoint.left_limits.len())
            .saturating_add(checkpoint.event_orders.len())
            > MAX_DELAY_HISTORY_SAMPLES
        {
            return Err(format!(
                "delay checkpoint exceeds the supported {MAX_DELAY_HISTORY_SAMPLES} samples"
            ));
        }
        match checkpoint.configuration {
            Some(configuration) => {
                let retention = configuration.retention();
                if !retention.is_finite() || retention <= 0.0 {
                    return Err("delay checkpoint configuration is not finite and positive".into());
                }
                if checkpoint.samples.is_empty() {
                    return Err("configured delay checkpoint has no accepted samples".into());
                }
            }
            None if !checkpoint.samples.is_empty()
                || !checkpoint.left_limits.is_empty()
                || !checkpoint.event_orders.is_empty() =>
            {
                return Err("unconfigured delay checkpoint contains accepted samples".into());
            }
            None => return Ok(()),
        }
        let mut previous = None;
        for (index, &(time, value)) in checkpoint.samples.iter().enumerate() {
            if !time.is_finite() || !value.is_finite() {
                return Err(format!("delay sample {index} is not finite"));
            }
            if previous.is_some_and(|accepted| time <= accepted) {
                return Err(format!(
                    "delay sample times are not strictly increasing at sample {index}"
                ));
            }
            previous = Some(time);
        }
        if checkpoint
            .samples
            .first()
            .is_some_and(|sample| sample.0 < 0.0)
        {
            return Err("delay checkpoint contains a negative sample time".into());
        }
        let mut previous_left = None;
        for &(time, left) in &checkpoint.left_limits {
            if !time.is_finite()
                || !left.is_finite()
                || previous_left.is_some_and(|previous| time <= previous)
            {
                return Err("delay left limits must be finite and strictly increasing".into());
            }
            let index = checkpoint.samples.partition_point(|sample| sample.0 < time);
            let Some(&(right_time, _)) = checkpoint.samples.get(index) else {
                return Err("delay left limit has no accepted right sample".into());
            };
            if time.to_bits() != right_time.to_bits() {
                return Err("delay left limit must match an accepted right sample".into());
            }
            previous_left = Some(time);
        }
        Self::validate_event_orders(checkpoint)?;
        Ok(())
    }

    /// Validate and restore accepted state atomically. Invalid input leaves
    /// both accepted history and any current candidate unchanged.
    pub fn restore_checkpoint(&mut self, checkpoint: &DelayCheckpoint) -> Result<(), String> {
        Self::validate_checkpoint(checkpoint)?;
        self.reserve_restoration(checkpoint)
            .map_err(|error| format!("delay restoration allocation failed: {error}"))?;
        self.samples.clear();
        self.samples.extend(checkpoint.samples.iter().copied());
        self.left_limits.clear();
        self.left_limits
            .extend(checkpoint.left_limits.iter().copied());
        self.event_orders.clear();
        self.event_orders
            .extend(checkpoint.event_orders.iter().copied());
        self.configuration = checkpoint.configuration;
        self.candidate = None;
        Ok(())
    }

    /// Take a validated checkpoint's sample allocation without a second copy.
    pub fn from_checkpoint(checkpoint: DelayCheckpoint) -> Result<Self, String> {
        Self::validate_checkpoint(&checkpoint)?;
        Ok(Self {
            trajectory: None,
            bounded_constant: None,
            sampled_input: false,
            event_probe: EventProbe::default(),
            samples: checkpoint.samples.into(),
            left_limits: checkpoint.left_limits.into(),
            event_orders: checkpoint.event_orders.into(),
            configuration: checkpoint.configuration,
            candidate: None,
        })
    }
}

impl Default for DelayBuffer {
    fn default() -> Self {
        Self::new(1024) // Default to 1024 samples
    }
}
