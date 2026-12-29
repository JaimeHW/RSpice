//! Accepted and trial state of transition and rate-limited slew operators.

use crate::rate_limit::RateLimitIterate;
use crate::timing_contract::SlewRateMagnitudes;
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::Arc;

/// A stateful operator's speculative primal result and its exact local
/// coefficient with respect to the current input argument.
///
/// The coefficient follows the same branch decisions as `output`. It does not
/// include derivatives through accepted history, time, delay, or rate
/// arguments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatefulEvaluation {
    pub output: f64,
    pub input_coefficient: f64,
}

/// Keep the two clock factors until the input direction is known. A
/// rounded unit coefficient can underflow even when the action is finite.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TransitionGain {
    elapsed: f64,
    width: f64,
}

impl TransitionGain {
    const ZERO: Self = Self {
        elapsed: 0.,
        width: 1.,
    };
    const UNITY: Self = Self {
        elapsed: 1.,
        width: 1.,
    };

    #[inline]
    fn apply(self, direction: f64) -> f64 {
        if self.width == 1. {
            self.elapsed * direction
        } else {
            crate::arithmetic::product_div(self.elapsed, direction, self.width)
        }
    }

    fn evaluation(self, output: f64) -> StatefulEvaluation {
        StatefulEvaluation {
            output,
            input_coefficient: self.elapsed / self.width,
        }
    }
}

/// The slope of a readjusted transition is measured from the original
/// reference, while the line passes through the actual interruption point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionAdjustment {
    pub reference: f64,
    pub width: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionSegmentCheckpoint {
    pub origin_time: f64,
    pub origin_value: f64,
    pub destination: f64,
    pub end_time: f64,
    pub adjustment: Option<TransitionAdjustment>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PendingTransitionCheckpoint {
    pub start_time: f64,
    pub destination: f64,
    pub rise_time: f64,
    pub fall_time: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct TransitionState {
    input: f64,
    output: f64,
    time: f64,
    active: Option<TransitionSegmentCheckpoint>,
    // Most Newton trials have no delayed edges. Keep that case free of
    // allocations and reference counting. A present queue is nonempty.
    pending: Option<Arc<VecDeque<PendingTransitionCheckpoint>>>,
    initialized: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransitionCheckpoint {
    pub input: f64,
    pub output: f64,
    pub time: f64,
    pub active: Option<TransitionSegmentCheckpoint>,
    pub pending: Vec<PendingTransitionCheckpoint>,
    pub initialized: bool,
}

impl TransitionState {
    fn pending(&self) -> &VecDeque<PendingTransitionCheckpoint> {
        static EMPTY: VecDeque<PendingTransitionCheckpoint> = VecDeque::new();
        self.pending.as_deref().unwrap_or(&EMPTY)
    }
}

/// Transition filter state for piecewise-linear signal smoothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransitionFilter {
    committed: TransitionState,
    candidate: TransitionState,
    /// Immutable per-site timing policy, restored with the compiled model.
    time_tol: Option<f64>,
    /// Earliest corner missed by this trial. Never part of accepted history.
    candidate_refinement: Option<f64>,
    // A stamp often differentiates the same trial for several columns.
    // Input and time already live on the candidate. Keep only the timing
    // arguments and the local slope alongside it, never in accepted state.
    linearization: Option<([u64; 3], TransitionGain)>,
    candidate_valid: bool,
    /// The accepted time a discrete value the analog block reads stepped at,
    /// while the interval leaving it is solved; see
    /// [`Self::set_input_step_origin`]. An input of the trial, not accepted
    /// history.
    input_step_origin: Option<f64>,
}

impl TransitionFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_time_tolerance(&mut self, seconds: Option<f64>) {
        self.time_tol = seconds;
    }

    pub fn candidate_refinement_time(&self) -> Option<f64> {
        self.candidate_refinement.filter(|_| self.candidate_valid)
    }

    /// State that the discrete values the analog block reads stepped at the
    /// accepted time `origin`, or that none did (`None`).
    ///
    /// A discrete value that steps at a timepoint is read at its left limit
    /// there, and the new value from the first instant after it, so the
    /// filter first sees the change one interval later. The change belongs to
    /// the accepted point: dating it at the evaluation time would start the
    /// transition one step late, where a D/A bridge's ramp starts at its edge.
    /// So an input change seen while `origin` is stated, and not already seen
    /// at `origin` itself, starts its transition at `origin` (plus the delay).
    /// A change the continuous solution makes in that one interval is dated
    /// there too, which is within the interval it was seen in.
    /// Answers whether the stated origin changed.
    pub fn set_input_step_origin(&mut self, origin: Option<f64>) -> bool {
        let changed = self.input_step_origin.map(f64::to_bits) != origin.map(f64::to_bits);
        if changed {
            self.linearization = None;
            self.input_step_origin = origin;
        }
        changed
    }

    /// Update the filter with new input and return filtered output.
    #[inline]
    pub fn eval(
        &mut self,
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<f64, String> {
        self.eval_with_gain(input, time, delay, rise_time, fall_time)
            .map(|(output, _)| output)
    }

    /// Evaluate a transition candidate and expose its exact local input
    /// coefficient without changing accepted history.
    #[inline]
    pub fn eval_with_input_coefficient(
        &mut self,
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<StatefulEvaluation, String> {
        self.eval_with_gain(input, time, delay, rise_time, fall_time)
            .map(|(output, gain)| gain.evaluation(output))
    }

    #[inline]
    fn eval_with_gain(
        &mut self,
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<(f64, TransitionGain), String> {
        let (state, gain, refinement) =
            self.candidate_evaluation(&self.committed, input, time, delay, rise_time, fall_time)?;
        self.candidate = state;
        self.candidate_refinement = refinement;
        self.linearization = Some(([delay, rise_time, fall_time].map(f64::to_bits), gain));
        self.candidate_valid = true;
        Ok((self.candidate.output, gain))
    }

    /// Sample an input change at a solved landing. The previous edge can
    /// still be in flight, even when this is the first sample since it
    /// began. Apply any instantaneous action at the landing without
    /// advancing the committed queue or replacing the incoming candidate.
    pub fn event_sample(
        &self,
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<StatefulEvaluation, String> {
        self.candidate_evaluation(
            self.event_state(time),
            input,
            time,
            delay,
            rise_time,
            fall_time,
        )
        .map(|(state, gain, _)| gain.evaluation(state.output))
    }

    /// Apply the input direction to the same read-only landing as event_sample.
    pub fn event_sample_derivative(
        &self,
        input: f64,
        input_derivative: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<f64, String> {
        Self::validate_direction(input_derivative)?;
        self.candidate_evaluation(
            self.event_state(time),
            input,
            time,
            delay,
            rise_time,
            fall_time,
        )
        .map(|(_, gain, _)| gain.apply(input_derivative))
    }

    fn event_state(&self, time: f64) -> &TransitionState {
        if self.candidate_valid && self.candidate.time == time {
            &self.candidate
        } else {
            &self.committed
        }
    }

    /// Observe the settled trajectory without accepting an input change or
    /// advancing/cancelling its event queue. A quiet instantaneous definition
    /// retains its direct algebraic input path.
    pub fn static_dae_with_input_coefficient(
        &self,
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<StatefulEvaluation, String> {
        Self::validate_operands(input, time, delay, rise_time, fall_time)?;
        let state = if self.candidate_valid {
            &self.candidate
        } else {
            &self.committed
        };
        if !state.initialized || state.time.to_bits() != time.to_bits() {
            return Err(format!(
                "static observation requires a settled transition state at time {time}"
            ));
        }
        if !state.output.is_finite() {
            return Err("static transition output must be finite".into());
        }
        let direct = delay == 0.0
            && rise_time == 0.0
            && fall_time == 0.0
            && state.active.is_none()
            && state.pending.is_none()
            && state.output == state.input;
        Ok(StatefulEvaluation {
            output: if direct { input } else { state.output },
            input_coefficient: if direct { 1.0 } else { 0.0 },
        })
    }

    pub fn static_dae_derivative(
        &self,
        input: f64,
        input_derivative: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<f64, String> {
        Self::validate_direction(input_derivative)?;
        self.static_dae_with_input_coefficient(input, time, delay, rise_time, fall_time)
            .map(|evaluation| evaluation.input_coefficient * input_derivative)
    }

    /// Read-only exact local Jacobian action for one transition candidate.
    ///
    /// Transient evaluation reuses a matching trial or computes the same
    /// branch from accepted history. A new ramp has zero gain at its start.
    /// A step dated at an earlier accepted point can already be partway
    /// through the ramp. Operating-point and small-signal analyses use the
    /// LRM unity approximation.
    #[inline]
    pub fn eval_derivative(
        &self,
        input: f64,
        input_derivative: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
        analysis_type: u8,
    ) -> Result<f64, String> {
        Self::validate_direction(input_derivative)?;
        match analysis_type {
            2 => {
                if let Some((timing, gain)) = self.linearization
                    && time.to_bits() == self.candidate.time.to_bits()
                    && input.to_bits() == self.candidate.input.to_bits()
                    && timing == [delay, rise_time, fall_time].map(f64::to_bits)
                {
                    return Ok(gain.apply(input_derivative));
                }
                self.candidate_evaluation(&self.committed, input, time, delay, rise_time, fall_time)
                    .map(|(_, gain, _)| gain.apply(input_derivative))
            }
            0 | 1 | 3 | 4 => {
                Self::validate_operands(input, time, delay, rise_time, fall_time)?;
                Ok(input_derivative)
            }
            _ => Err(format!(
                "transition derivative received invalid analysis type {analysis_type}"
            )),
        }
    }

    fn validate_direction(input_derivative: f64) -> Result<(), String> {
        if !input_derivative.is_finite() {
            return Err(format!(
                "transition input derivative must be finite, got {input_derivative}"
            ));
        }
        Ok(())
    }

    #[inline]
    fn settled_gain(
        state: &TransitionState,
        input: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> TransitionGain {
        if delay == 0.0
            && rise_time == 0.0
            && fall_time == 0.0
            && state.active.is_none()
            && state.pending.is_none()
            && state.output == input
        {
            TransitionGain::UNITY
        } else {
            TransitionGain::ZERO
        }
    }

    #[inline]
    fn candidate_evaluation(
        &self,
        start: &TransitionState,
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<(TransitionState, TransitionGain, Option<f64>), String> {
        Self::validate_operands(input, time, delay, rise_time, fall_time)?;
        let mut state = start.clone();
        if !state.initialized {
            state = TransitionState {
                input,
                output: input,
                time,
                active: None,
                pending: state.pending,
                initialized: true,
            };
            return Ok((state, TransitionGain::UNITY, None));
        }
        if time < state.time {
            return Err(format!(
                "transition candidate time {time} precedes accepted time {}",
                state.time
            ));
        }

        // A change the stated step origin explains starts there; see
        // `set_input_step_origin`.
        let dated = self
            .input_step_origin
            .filter(|origin| input != state.input && *origin >= state.time && *origin < time);
        let target = dated.unwrap_or(time);
        if state.pending.is_some() {
            Self::advance_to(&mut state, target)?;
        } else if state.active.is_some() {
            Self::advance_segment(&mut state, target)?;
        } else {
            state.time = target;
        }
        if input == state.input {
            let gain = Self::settled_gain(&state, input, delay, rise_time, fall_time);
            return Ok((state, gain, None));
        }
        let event = |start_time| PendingTransitionCheckpoint {
            start_time,
            destination: input,
            rise_time,
            fall_time,
        };
        state.input = input;
        // An undelayed change at the evaluation time supersedes every
        // pending edge. There is no interval left to refine or advance.
        if delay == 0.0 && dated.is_none() {
            state.pending = None;
            let gain = Self::apply_transition(&mut state, event(time), time)?;
            return Ok((state, gain, None));
        }
        let mut gain = TransitionGain::ZERO;
        let mut start_time = state.time + delay;
        // A positive delay can round onto the current clock tick. A
        // finite ramp starts at the old output, but a jump must wait
        // until the next representable instant.
        if delay > 0.0 && start_time == state.time {
            let ramp = if input > state.output {
                rise_time
            } else {
                fall_time
            };
            if ramp == 0.0 {
                start_time = state.time.next_up();
            }
        }
        if !start_time.is_finite() {
            return Err("transition delay produces a non-finite event time".into());
        }
        let event = event(start_time);
        if start_time == state.time {
            state.pending = None;
            gain = Self::apply_transition(&mut state, event, time)?;
        } else {
            let pending = Arc::make_mut(state.pending.get_or_insert_with(Arc::default));
            while pending
                .back()
                .is_some_and(|scheduled| scheduled.start_time >= start_time)
            {
                pending.pop_back();
            }
            pending.push_back(event);
        }
        let mut refinement = None;
        if let Some(origin) = dated {
            // A discrete step becomes visible one trial after its timestamp.
            // Its newly scheduled corner may already be inside that trial.
            // Check before advance_to consumes the delayed event or finishes
            // the segment. Known future corners always land exactly.
            if let Some(tolerance) = self.time_tol {
                refinement =
                    Self::next_corner(&state, origin).filter(|corner| time - corner > tolerance);
            }
            if state.pending.is_some() {
                // The new edge is last. Older edges can have the same
                // destination without depending on this trial's input.
                gain = Self::advance_to(&mut state, time)?;
            } else {
                Self::advance_segment(&mut state, time)?;
            }
        }
        state.time = time;
        Ok((state, gain, refinement))
    }

    #[inline]
    pub fn validate_operands(
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<(), String> {
        if !input.is_finite() {
            return Err(format!("transition input must be finite, got {input}"));
        }
        if !time.is_finite() || time < 0.0 {
            return Err(format!(
                "transition evaluation time must be finite and non-negative, got {time}"
            ));
        }
        #[inline]
        fn check(name: &str, value: f64) -> Result<(), String> {
            if value.is_finite() && value >= 0.0 {
                Ok(())
            } else {
                Err(format!(
                    "transition {name} must be finite and non-negative, got {value}"
                ))
            }
        }
        check("delay", delay)?;
        check("rise time", rise_time)?;
        check("fall time", fall_time)
    }

    #[inline]
    fn output_at(state: &TransitionState, time: f64) -> Result<f64, String> {
        let Some(active) = state.active else {
            return Ok(state.output);
        };
        // Repeated evaluations at a landing must give the stored value.
        if time == state.time {
            return Ok(state.output);
        }
        if time >= active.end_time {
            return Ok(active.destination);
        }
        let start = active.origin_value;
        let end = active.destination;
        if let Some(slope) = active.adjustment {
            return Self::adjusted_output(active.origin_time, start, end, slope, time);
        }
        let duration = active.end_time - active.origin_time;
        // Measure from the closer endpoint. The other weight can round to
        // one while a small remaining signal is still representable.
        if duration.is_finite()
            && (start == 0.0 || end == 0.0 || start.is_sign_negative() == end.is_sign_negative())
        {
            let elapsed = time - active.origin_time;
            let remaining = active.end_time - time;
            let (distance, near, far) = if elapsed <= remaining {
                (elapsed, start, end)
            } else {
                (remaining, end, start)
            };
            if near == 0.0 {
                return Ok(crate::arithmetic::product_div(distance, far, duration));
            }
            let weight = distance / duration;
            if weight.is_normal() {
                return Ok(weight.mul_add(far - near, near));
            }
        } else if duration.is_finite() && active.origin_time >= 0.0 && (end - start).is_finite() {
            // For a bipolar ramp, dividing after the sum avoids rounding
            // the weights separately. Nonnegative ordered times let us
            // recover each subtraction residual with two operations.
            let elapsed = time - active.origin_time;
            let remaining = active.end_time - time;
            let left = start * remaining;
            let right = end * elapsed;
            let sum = left + right;
            let larger = left.abs().max(right.abs());
            // Leave room for second-order rounding terms. Use scaled
            // interpolation when they may underflow, or cancellation
            // would amplify them near the zero crossing.
            if larger > f64::MIN_POSITIVE / (f64::EPSILON * f64::EPSILON)
                && larger.is_finite()
                && sum.abs() > 64.0 * f64::EPSILON * larger
            {
                let corrected = if sum.abs() >= 0.5 * larger {
                    sum
                } else {
                    // Opposite products within a factor of two subtract
                    // exactly. Correct their low terms and both time differences.
                    let dl = (active.end_time - remaining) - time;
                    let dr = (time - elapsed) - active.origin_time;
                    let low = start.mul_add(remaining, -left) + end.mul_add(elapsed, -right);
                    sum + (low + (start * dl + end * dr))
                };
                let result = corrected / duration;
                if (result >= start && result <= end) || (result >= end && result <= start) {
                    return Ok(result);
                }
            }
        }
        crate::arithmetic::interpolate_ramp(active.origin_time, active.end_time, time, start, end)
            .map_err(|error| format!("transition ramp is not representable: {error:?}"))
    }

    /// Round the new trailing corner once. Rounding the duration first
    /// can move a corner across the tick used for a later interruption.
    #[inline]
    fn adjusted_end_time(
        time: f64,
        at: f64,
        target: f64,
        reference: f64,
        width: f64,
    ) -> Result<f64, String> {
        const SAFE_MIN: f64 = f64::MIN_POSITIVE / (f64::EPSILON * f64::EPSILON);
        let span = target - reference;
        let product = width * (target - at);
        let remaining = product / span;
        // The two differences, product and quotient contribute at most
        // four rounding errors. If the endpoints of a conservative
        // interval land on the same tick there is no rounding ambiguity.
        if remaining < time * 0.125
            && product.is_normal()
            && remaining.is_normal()
            && span.is_finite()
        {
            let bound = 4.0 * f64::EPSILON * remaining;
            let below = time + (remaining - bound);
            if below == time + (remaining + bound) {
                return Ok(below);
            }
        }
        // Correct the estimate using the residual in the original units.
        // The subtraction errors are exact for finite ordered magnitudes.
        let estimate = time + remaining;
        if estimate > SAFE_MIN
            && estimate.is_finite()
            && product.abs() > SAFE_MIN
            && product.abs() < f64::MAX * 0.5
            && span.is_finite()
            && remaining.is_normal()
        {
            fn low_difference(x: f64, y: f64, diff: f64) -> f64 {
                if x.abs() >= y.abs() {
                    (x - diff) - y
                } else {
                    x - (diff + y)
                }
            }
            let elapsed = estimate - time;
            let lo_elapsed = (estimate - elapsed) - time;
            let lo_span = low_difference(target, reference, span);
            let distance = target - at;
            let lo_distance = low_difference(target, at, distance);
            let remainder = (-elapsed).mul_add(span, product);
            let product_error = width.mul_add(distance, -product);
            if product_error == 0.0
                && remainder == 0.0
                && lo_distance == 0.0
                && lo_span == 0.0
                && lo_elapsed == 0.0
            {
                return Ok(estimate);
            }
            let remainder = remainder + product_error + (lo_distance * width - lo_span * elapsed)
                - lo_elapsed * span;
            let correction = remainder / span;
            // Each retained low term has size O(epsilon * estimate)
            // in time units. Allow for rounding the products, the four
            // additions and the final division, plus the omitted product
            // of the low terms in elapsed and span.
            let bound = (32.0 * f64::EPSILON * f64::EPSILON) * estimate;
            let low = estimate + (correction - bound);
            if low == estimate + (correction + bound) {
                return Ok(low);
            }
        }
        crate::arithmetic::sum_products_ratio(
            [
                (time, target),
                (-time, reference),
                (width, target),
                (-width, at),
            ]
            .into_iter(),
            [(target, 1.), (reference, -1.)].into_iter(),
        )
        .map_err(|error| format!("transition corner is not representable: {error:?}"))
    }

    /// Apply the prescribed slope at the interruption itself (VAMS 4.5.8).
    /// The rounded trailing corner is a scheduling boundary. Recomputing a
    /// slope from its distance to a rounded virtual origin can change the
    /// output by a large fraction of a short transition.
    #[inline]
    fn adjusted_output(
        start_time: f64,
        start: f64,
        end: f64,
        slope: TransitionAdjustment,
        time: f64,
    ) -> Result<f64, String> {
        let elapsed = time - start_time;
        let weight = elapsed / slope.width;
        let span = end - slope.reference;
        let result = span.mul_add(weight, start);
        if weight.is_normal() && span.is_finite() {
            let in_range = |v| (v >= start && v <= end) || (v >= end && v <= start);
            if result.abs() >= 0.75 * start.abs()
                && (result.is_sign_negative() == start.is_sign_negative() || start == 0.0)
            {
                if in_range(result) {
                    return Ok(result);
                }
            } else {
                // On a reversal, correct both subtractions and the quotient
                // before the small result magnifies their rounding errors.
                // Leave near-complete cancellation and underflow to the
                // exact path. The remaining errors are second order in eps.
                const SAFE_MIN: f64 = f64::MIN_POSITIVE / (f64::EPSILON * f64::EPSILON);
                if result.abs() > 64.0 * f64::EPSILON * start.abs()
                    && elapsed > SAFE_MIN
                    && weight > SAFE_MIN
                    && start.abs() > SAFE_MIN
                    && start_time >= 0.0
                {
                    let low_elapsed = (time - elapsed) - start_time;
                    let low_span = if end.abs() >= slope.reference.abs() {
                        (end - span) - slope.reference
                    } else {
                        end - (span + slope.reference)
                    };
                    let residual = (-weight).mul_add(slope.width, elapsed) + low_elapsed;
                    let corrected = result + (span * (residual / slope.width) + low_span * weight);
                    if in_range(corrected) {
                        return Ok(corrected);
                    }
                }
            }
        }
        // Recover cancellation and extreme scales without forming either
        // the rate or the time differences in binary64.
        crate::arithmetic::sum_products_ratio(
            [
                (start, slope.width),
                (end, time),
                (-end, start_time),
                (-slope.reference, time),
                (slope.reference, start_time),
            ]
            .into_iter(),
            [(slope.width, 1.)].into_iter(),
        )
        .map_err(|error| format!("transition slope is not representable: {error:?}"))
    }

    /// Return the gain from the last queued destination at the trial time.
    fn advance_to(state: &mut TransitionState, time: f64) -> Result<TransitionGain, String> {
        let mut gain = TransitionGain::ZERO;
        while let Some(queue) = &mut state.pending {
            let event = queue[0];
            if event.start_time > time {
                gain = TransitionGain::ZERO;
                break;
            }
            if queue.len() == 1 {
                state.pending = None;
            } else {
                Arc::make_mut(queue).pop_front();
            }
            Self::advance_segment(state, event.start_time)?;
            gain = Self::apply_transition(state, event, time)?;
        }

        Self::advance_segment(state, time)?;
        Ok(gain)
    }

    #[inline]
    fn advance_segment(state: &mut TransitionState, time: f64) -> Result<(), String> {
        state.output = Self::output_at(state, time)?;
        if state.active.is_some_and(|active| time >= active.end_time) {
            state.active = None;
        }
        state.time = time;
        Ok(())
    }

    /// Apply one transition at its exact leading corner. The interruption
    /// rules follow VAMS-2023 4.5.8: continuing in the same direction uses
    /// the original origin to establish the new slope, while reversing uses
    /// the original destination. The resulting line is shifted through the
    /// interruption point so repeated interruptions retain the required
    /// effective origin. Return the local gain at the requested trial time.
    #[inline]
    fn apply_transition(
        state: &mut TransitionState,
        event: PendingTransitionCheckpoint,
        time: f64,
    ) -> Result<TransitionGain, String> {
        let output = state.output;
        if event.destination == output {
            let interrupted = state.active.take().is_some();
            state.output = event.destination;
            // At an exact cancellation, a finite ramp still has zero gain
            // at its leading corner. Infinitesimal interruptions finish
            // immediately after it. From rest the neighboring ramps take
            // their full width, using the slower side at a kink.
            let width = event.rise_time.max(event.fall_time);
            return Ok(if width == 0.0 {
                TransitionGain::UNITY
            } else if time == event.start_time {
                TransitionGain::ZERO
            } else if interrupted || time >= event.start_time + width {
                TransitionGain::UNITY
            } else {
                let end = event.start_time + width;
                TransitionGain {
                    elapsed: time - event.start_time,
                    width: if end.is_finite() {
                        end - event.start_time
                    } else {
                        width
                    },
                }
            });
        }

        let transition_time = if event.destination > output {
            event.rise_time
        } else {
            event.fall_time
        };
        if transition_time == 0.0 {
            state.active = None;
            state.output = event.destination;
            return Ok(TransitionGain::UNITY);
        }

        let reference = match state.active {
            Some(active) if event.start_time < active.end_time => {
                let was_rising = active.destination > active.origin_value;
                let reverses = if was_rising {
                    event.destination < output
                } else {
                    event.destination > output
                };
                if reverses {
                    active.destination
                } else {
                    active
                        .adjustment
                        .map_or(active.origin_value, |slope| slope.reference)
                }
            }
            _ => output,
        };
        let adjustment = (reference != output).then_some(TransitionAdjustment {
            reference,
            width: transition_time,
        });
        let mut end_time = if adjustment.is_none() {
            event.start_time + transition_time
        } else {
            Self::adjusted_end_time(
                event.start_time,
                output,
                event.destination,
                reference,
                transition_time,
            )?
        };
        if end_time == event.start_time {
            end_time = event.start_time.next_up();
        }
        if !end_time.is_finite() || end_time <= event.start_time {
            return Err("transition interruption produced an invalid corner time".into());
        }
        state.active = Some(TransitionSegmentCheckpoint {
            origin_time: event.start_time,
            origin_value: output,
            destination: event.destination,
            end_time,
            adjustment,
        });
        state.output = output;
        Ok(if time == event.start_time {
            TransitionGain::ZERO
        } else if time >= end_time {
            TransitionGain::UNITY
        } else {
            // From rest the endpoints are fixed. Use the same clock
            // interval as output_at, even on a ramp only a few ticks wide.
            // On interruption the origin moves with the destination:
            // only the slope since this edge changes, by 1 / T.
            let width = if reference == output {
                end_time - event.start_time
            } else {
                transition_time
            };
            TransitionGain {
                elapsed: time - event.start_time,
                width,
            }
        })
    }

    /// Record the final operating-point Newton candidate. It becomes the
    /// accepted transient seed only when the engine activates integration.
    pub fn eval_operating_point(
        &mut self,
        input: f64,
        time: f64,
        delay: f64,
        rise_time: f64,
        fall_time: f64,
    ) -> Result<f64, String> {
        Self::validate_operands(input, time, delay, rise_time, fall_time)?;
        self.candidate.input = input;
        self.candidate.output = input;
        self.candidate.time = time;
        self.candidate.active = None;
        self.candidate.pending = None;
        self.candidate.initialized = true;
        self.candidate_refinement = None;
        self.linearization = None;
        self.candidate_valid = true;
        Ok(input)
    }

    pub fn promote_operating_point_candidate(&mut self) {
        if self.candidate_valid {
            self.committed = self.candidate.clone();
        }
        self.candidate = self.committed.clone();
        self.candidate_valid = false;
        self.linearization = None;
    }

    pub fn commit(&mut self) {
        if self.candidate_valid {
            self.committed = self.candidate.clone();
            self.candidate_valid = false;
            self.linearization = None;
        }
    }

    /// Discard a candidate produced by an earlier complete device pass.
    pub fn begin_evaluation(&mut self) {
        self.candidate_valid = false;
        self.linearization = None;
    }

    /// Validate the candidate that would be committed, without mutation.
    pub fn validate_commit(&self, accepted_time: f64) -> Result<(), String> {
        if !self.candidate_valid {
            return Ok(());
        }
        let state = &self.candidate;
        Self::validate_state(
            state.input,
            state.output,
            state.time,
            state.initialized,
            state.active,
            state.pending().iter(),
        )?;
        if self.candidate.time != accepted_time {
            return Err(format!(
                "transition candidate time {} does not equal accepted time {accepted_time}",
                self.candidate.time
            ));
        }
        Ok(())
    }

    /// Clear accepted and speculative transition history for a new analysis.
    pub fn reset_analysis(&mut self) {
        *self = Self {
            time_tol: self.time_tol,
            ..Self::default()
        };
    }

    pub fn checkpoint(&self) -> TransitionCheckpoint {
        Self::checkpoint_from_state(&self.committed)
    }

    fn checkpoint_from_state(state: &TransitionState) -> TransitionCheckpoint {
        TransitionCheckpoint {
            input: state.input,
            output: state.output,
            time: state.time,
            active: state.active,
            pending: state.pending().iter().copied().collect(),
            initialized: state.initialized,
        }
    }

    /// Exact accepted leading/trailing corner strictly after `time`.
    pub fn next_event_time(&self, time: f64) -> Option<f64> {
        Self::next_corner(&self.committed, time)
    }

    fn next_corner(state: &TransitionState, time: f64) -> Option<f64> {
        let next = state.pending.as_deref().and_then(VecDeque::front);
        if next.is_some_and(|event| event.start_time <= time) {
            return Self::projected_corner(state, time);
        }
        Self::visible_corner(state, next, time)
    }

    fn visible_corner(
        state: &TransitionState,
        next: Option<&PendingTransitionCheckpoint>,
        time: f64,
    ) -> Option<f64> {
        let trailing = state.active.map(|s| s.end_time).filter(|&t| t > time);
        match next {
            Some(edge) if edge.start_time > time => {
                Some(trailing.map_or(edge.start_time, |t| t.min(edge.start_time)))
            }
            _ => trailing,
        }
    }

    // A host can ask at a landing before committing it. An interruption can
    // move the trailing corner. Replay just the due edges without cloning
    // or consuming the accepted queue.
    #[cold]
    fn projected_corner(state: &TransitionState, time: f64) -> Option<f64> {
        let mut projected = TransitionState {
            time: state.time,
            output: state.output,
            active: state.active,
            ..TransitionState::default()
        };
        for event in state.pending() {
            if event.start_time > time {
                return Self::visible_corner(&projected, Some(event), time);
            }
            Self::advance_segment(&mut projected, event.start_time).ok()?;
            Self::apply_transition(&mut projected, *event, event.start_time).ok()?;
        }
        Self::visible_corner(&projected, None, time)
    }

    pub fn validate_checkpoint_ready(&self) -> Result<(), String> {
        if self.candidate_valid {
            return Err("transition has an in-flight Newton candidate".into());
        }
        Ok(())
    }

    pub fn validate_checkpoint(checkpoint: &TransitionCheckpoint) -> Result<(), String> {
        Self::validate_state(
            checkpoint.input,
            checkpoint.output,
            checkpoint.time,
            checkpoint.initialized,
            checkpoint.active,
            checkpoint.pending.iter(),
        )
    }

    // The speculative queue is shared with the accepted state. Validation
    // can visit it directly without materializing a persistent checkpoint.
    fn validate_state<'a>(
        input: f64,
        output: f64,
        time: f64,
        initialized: bool,
        active: Option<TransitionSegmentCheckpoint>,
        pending: impl ExactSizeIterator<Item = &'a PendingTransitionCheckpoint>,
    ) -> Result<(), String> {
        if [input, output, time].iter().any(|value| !value.is_finite()) {
            return Err("transition accepted state is not finite".into());
        }
        if time < 0.0 {
            return Err("transition accepted time is negative".into());
        }
        if !initialized && (active.is_some() || pending.len() != 0) {
            return Err("uninitialized transition contains active or pending state".into());
        }
        if let Some(active) = active
            && ([
                active.origin_time,
                active.origin_value,
                active.destination,
                active.end_time,
            ]
            .iter()
            .any(|value| !value.is_finite())
                || active.end_time <= time
                || active.end_time <= active.origin_time
                || active.origin_time > time)
        {
            return Err("transition active segment has invalid corners".into());
        }
        if let Some(segment) = active
            && let Some(slope) = segment.adjustment
            && (!slope.reference.is_finite()
                || !slope.width.is_finite()
                || slope.width <= 0.0
                || segment.origin_time < 0.0
                || !((slope.reference < segment.origin_value
                    && segment.origin_value < segment.destination)
                    || (slope.reference > segment.origin_value
                        && segment.origin_value > segment.destination)))
        {
            return Err("transition adjustment has an invalid slope or starting point".into());
        }
        let mut previous = time;
        for event in pending {
            if [
                event.start_time,
                event.destination,
                event.rise_time,
                event.fall_time,
            ]
            .iter()
            .any(|value| !value.is_finite())
                || event.start_time <= previous
                || event.rise_time < 0.0
                || event.fall_time < 0.0
            {
                return Err("transition pending queue is invalid or unordered".into());
            }
            previous = event.start_time;
        }
        Ok(())
    }

    pub fn restore_checkpoint(&mut self, checkpoint: &TransitionCheckpoint) {
        self.committed = TransitionState {
            input: checkpoint.input,
            output: checkpoint.output,
            time: checkpoint.time,
            active: checkpoint.active,
            pending: (!checkpoint.pending.is_empty())
                .then(|| Arc::new(checkpoint.pending.iter().copied().collect())),
            initialized: checkpoint.initialized,
        };
        self.candidate = self.committed.clone();
        self.candidate_refinement = None;
        self.candidate_valid = false;
        self.linearization = None;
        self.input_step_origin = None;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SlewState {
    /// The input itself, bit for bit, where the output follows it.
    output: f64,
    input: f64,
    /// How fast the input moved in the step to `prev_time`.
    input_slope: f64,
    prev_time: f64,
    /// When a rate-limited output will reach its input if the input goes on as
    /// it moved in the step to `prev_time`; `None` where the output follows,
    /// or the input runs ahead of it. The transient engine lands on this
    /// corner, where the output turns from its ramp onto the input.
    next_corner_time: Option<f64>,
    initialized: bool,
}

/// How many ulps of the signal a crossing may be short of its input.
/// An input that ramps at exactly the slew rate stays within it. Without the
/// window rounding alone decides at every point whether such an output is
/// limited, and each time it is, puts the next corner an ulp ahead.
const CAUGHT_UP_ULPS: f64 = 64.0;

impl SlewState {
    /// Which edge of its window holds the output at `time`, and its value
    /// there: `Greater` for an input above the window, `Less` for one below
    /// it, `Equal` where the output reaches the input.
    #[inline]
    fn reach(&self, input: f64, time: f64, rates: SlewRateMagnitudes) -> (Ordering, f64) {
        let step = time - self.prev_time;
        let (side, slope) = if input > self.output {
            (Ordering::Greater, rates.rise)
        } else if input < self.output {
            (Ordering::Less, -rates.fall)
        } else {
            return (Ordering::Equal, input);
        };
        // Compare the input to the reachable edge directly. A finite edge
        // can have an unrepresentable displacement across zero.
        let delta = slope * step;
        let edge = if delta.is_finite() {
            self.output + delta
        } else {
            slope.mul_add(step, self.output)
        };
        if (input <= edge && side == Ordering::Greater) || (input >= edge && side == Ordering::Less)
        {
            return (Ordering::Equal, input);
        }
        let gap = (input - edge).abs();
        let scale = self.output.abs().max(edge.abs());
        // Time rounding can hide a catch-up only if it lands on this
        // very tick. A tolerance proportional to the absolute epoch
        // could otherwise swallow a complete, resolvable ramp.
        if gap <= CAUGHT_UP_ULPS * f64::EPSILON * scale
            || (gap <= (f64::EPSILON * time) * slope.abs() && time + gap / slope.abs() == time)
        {
            return (Ordering::Equal, input);
        }
        (side, edge)
    }

    fn input_slope_to(&self, input: f64, time: f64) -> f64 {
        let change = input - self.input;
        let step = time - self.prev_time;
        if change == 0.0 {
            change
        } else if change.is_finite() {
            change / step
        } else {
            crate::arithmetic::exact_sum_div(&[input, -self.input], step)
        }
    }

    /// When an output held at `edge` on `side` at `time` reaches its input.
    ///
    /// The input is taken to go on at the slope of the step from this state.
    /// One that moved away at least as fast as the output can follow has
    /// either jumped, and stands still from now on, or it ramps, and the
    /// output never reaches it. It ramps if it was ahead of the output
    /// already, or moved half as fast before. An instant already announced
    /// then stays, and no new one is added: it only gets later, and once the
    /// input slows down its slope tells.
    #[inline]
    fn catch_up(
        &self,
        input: f64,
        edge: f64,
        time: f64,
        side: Ordering,
        rates: SlewRateMagnitudes,
        input_slope: f64,
    ) -> Option<f64> {
        let (away, rate) = match side {
            Ordering::Greater => (1.0, rates.rise),
            Ordering::Less => (-1.0, rates.fall),
            Ordering::Equal => return None,
        };
        let slope = away * input_slope;
        let closing = if slope < rate {
            rate - slope
        } else if away * (self.input - self.output) > 0.0 || 2.0 * away * self.input_slope >= slope
        {
            return self.next_corner_time.filter(|corner| *corner > time);
        } else {
            rate
        };
        let gap = (input - edge).abs();
        let duration = if gap.is_finite() && closing.is_finite() {
            gap / closing
        } else if slope < rate {
            // Multiply both sides of gap / (rate - slope) by the
            // observed step before either difference overflows.
            let step = time - self.prev_time;
            crate::arithmetic::sum_products_ratio(
                [(away * input, step), (-away * edge, step)].into_iter(),
                [(rate, step), (-away, input), (away, self.input)].into_iter(),
            )
            .ok()?
        } else {
            crate::arithmetic::exact_sum_div(&[input, -edge], rate).abs()
        };
        Some(time + duration).filter(|corner| corner.is_finite() && *corner > time)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlewCheckpoint {
    pub output: f64,
    pub input: f64,
    pub input_slope: f64,
    pub prev_time: f64,
    pub next_corner_time: Option<f64>,
    pub initialized: bool,
}

impl SlewCheckpoint {
    /// Whether the output is still on its way to the input.
    pub fn is_rate_limited(&self) -> bool {
        self.output != self.input
    }
}

/// Slew rate filter for limiting rate of change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlewFilter {
    committed: SlewState,
    candidate: SlewState,
    candidate_valid: bool,
    /// Set while the Newton solve of a time step runs. No checkpoint holds it.
    solve: Option<SolveIterates>,
}

/// What a slew filter knows of the Newton solve it is evaluated in; see
/// [`crate::rate_limit`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SolveIterates {
    /// The solves of the linear system so far.
    iterate: u64,
    last: Option<RateLimitIterate>,
}

impl SlewFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Update the filter with new input, limiting slew rate.
    pub fn eval(&mut self, input: f64, time: f64, rates: SlewRateMagnitudes) -> f64 {
        self.eval_with_input_coefficient(input, time, rates).output
    }

    /// Evaluate a slew candidate and expose its exact local input coefficient
    /// without changing accepted history.
    ///
    /// In a Newton solve that has just stepped over the window the output may
    /// move in, the answer is the line inside the window
    /// ([`crate::rate_limit`]). The candidate is the filter's own output even
    /// then.
    pub fn eval_with_input_coefficient(
        &mut self,
        input: f64,
        time: f64,
        rates: SlewRateMagnitudes,
    ) -> StatefulEvaluation {
        let (state, evaluation, side) = self.candidate_evaluation(input, time, rates);
        self.candidate = state;
        self.candidate_valid = true;
        if let Some(solve) = &mut self.solve {
            let iterate = RateLimitIterate::after(solve.last, solve.iterate, time, side);
            solve.last = Some(iterate);
            if iterate.on_line() {
                return StatefulEvaluation {
                    output: input,
                    input_coefficient: 1.0,
                };
            }
        }
        evaluation
    }

    /// The Newton solve of a time step begins: no iterate of it came before.
    pub fn begin_newton_solve(&mut self) {
        self.solve = Some(SolveIterates::default());
    }

    /// The linear system has been solved, so the next evaluation is another
    /// iterate.
    pub fn next_newton_iterate(&mut self) {
        if let Some(solve) = &mut self.solve {
            solve.iterate += 1;
        }
    }

    /// The Newton solve is over. The filter answers with its own output.
    pub fn end_newton_solve(&mut self) {
        self.solve = None;
    }

    /// Go on in the solve `other` is evaluated in, of which this filter is an
    /// earlier image. The iterates are counted by the solve; the record of the
    /// last one is the image's.
    pub fn continue_newton_solve_of(&mut self, other: &Self) {
        self.solve = other.solve.map(|solve| SolveIterates {
            iterate: solve.iterate,
            last: self.solve.and_then(|solve| solve.last),
        });
    }

    /// Whether the last evaluation answered with the line instead of the
    /// filter's own output.
    pub fn stands_on_its_line(&self) -> bool {
        self.solve
            .and_then(|solve| solve.last)
            .is_some_and(|iterate| iterate.on_line())
    }

    /// A simultaneous event has no time in which to move a finite-rate
    /// output, even when the incoming ramp has caught its target.
    pub fn event_sample(&self, time: f64) -> Option<f64> {
        (self.candidate_valid && self.candidate.prev_time == time).then_some(self.candidate.output)
    }

    /// Hold the settled rate-limited trajectory while preserving the
    /// algebraic input path of a segment that has caught up to its target.
    pub fn static_dae_with_input_coefficient(
        &self,
        input: f64,
        time: f64,
    ) -> Result<StatefulEvaluation, String> {
        if !input.is_finite() || !time.is_finite() || time < 0.0 {
            return Err("static slew input and non-negative time must be finite".into());
        }
        let state = if self.candidate_valid {
            &self.candidate
        } else {
            &self.committed
        };
        if !state.initialized || state.prev_time.to_bits() != time.to_bits() {
            return Err(format!(
                "static observation requires a settled slew state at time {time}"
            ));
        }
        if !state.output.is_finite()
            || state
                .next_corner_time
                .is_some_and(|corner| !corner.is_finite() || corner <= time)
        {
            return Err("static slew state has an invalid output or catch-up corner".into());
        }
        let direct = state.output == state.input;
        Ok(StatefulEvaluation {
            output: if direct { input } else { state.output },
            input_coefficient: if direct { 1.0 } else { 0.0 },
        })
    }

    pub fn static_dae_derivative(
        &self,
        input: f64,
        input_derivative: f64,
        positive_rate_derivative: f64,
        negative_rate_derivative: f64,
        time: f64,
    ) -> Result<f64, String> {
        if ![
            input_derivative,
            positive_rate_derivative,
            negative_rate_derivative,
        ]
        .iter()
        .all(|value| value.is_finite())
        {
            return Err("static slew derivatives must be finite".into());
        }
        self.static_dae_with_input_coefficient(input, time)
            .map(|evaluation| evaluation.input_coefficient * input_derivative)
    }

    fn candidate_evaluation(
        &self,
        input: f64,
        time: f64,
        rates: SlewRateMagnitudes,
    ) -> (SlewState, StatefulEvaluation, Ordering) {
        let mut state = self.committed;
        if !state.initialized {
            state = SlewState {
                output: input,
                input,
                input_slope: 0.0,
                prev_time: time,
                next_corner_time: None,
                initialized: true,
            };
            return (
                state,
                StatefulEvaluation {
                    output: input,
                    input_coefficient: 1.0,
                },
                Ordering::Equal,
            );
        }
        let dt = time - state.prev_time;
        if dt <= 0.0 {
            return (
                state,
                StatefulEvaluation {
                    output: state.output,
                    input_coefficient: 0.0,
                },
                Ordering::Equal,
            );
        }

        let (side, output) = state.reach(input, time, rates);
        let input_slope = state.input_slope_to(input, time);
        let next_corner_time = if side == Ordering::Equal {
            None
        } else {
            state.catch_up(input, output, time, side, rates, input_slope)
        };
        state = SlewState {
            output,
            input,
            // Only the next step's ramp-versus-jump comparison uses this
            // history. A steeper jump still needs a finite checkpoint.
            input_slope: if input_slope.is_infinite() {
                f64::MAX.copysign(input_slope)
            } else {
                input_slope
            },
            prev_time: time,
            next_corner_time,
            initialized: true,
        };
        let input_coefficient = if side == Ordering::Equal { 1.0 } else { 0.0 };
        (
            state,
            StatefulEvaluation {
                output,
                input_coefficient,
            },
            side,
        )
    }

    /// Evaluate the exact local derivative of the current candidate without
    /// changing accepted or speculative state. Rate derivatives retain their
    /// source-level signs. Where the evaluation answers with the line, this is
    /// the line's derivative.
    pub fn eval_derivative(
        &self,
        input: f64,
        input_derivative: f64,
        positive_rate_derivative: f64,
        negative_rate_derivative: f64,
        time: f64,
        rates: SlewRateMagnitudes,
    ) -> f64 {
        if !self.committed.initialized {
            return input_derivative;
        }
        let dt = time - self.committed.prev_time;
        if dt <= 0.0 {
            return 0.0;
        }
        let (side, _) = self.committed.reach(input, time, rates);
        let on_line = self.solve.is_some_and(|solve| {
            RateLimitIterate::after(solve.last, solve.iterate, time, side).on_line()
        });
        match side {
            Ordering::Greater if !on_line => positive_rate_derivative * dt,
            Ordering::Less if !on_line => negative_rate_derivative * dt,
            _ => input_derivative,
        }
    }

    /// Record the final operating-point Newton candidate without changing
    /// accepted history. It is promoted only when integration becomes active.
    pub fn eval_operating_point(&mut self, input: f64, time: f64) -> f64 {
        self.candidate = SlewState {
            output: input,
            input,
            input_slope: 0.0,
            prev_time: time,
            next_corner_time: None,
            initialized: true,
        };
        self.candidate_valid = true;
        input
    }

    pub fn promote_operating_point_candidate(&mut self) {
        if self.candidate_valid
            && self.candidate.output.is_finite()
            && self.candidate.prev_time.is_finite()
        {
            self.committed = self.candidate;
        }
        self.candidate = self.committed;
        self.candidate_valid = false;
    }

    pub fn commit(&mut self) {
        if self.candidate_valid {
            self.committed = self.candidate;
            self.candidate_valid = false;
        }
    }

    /// Discard a candidate produced by an earlier complete device pass.
    pub fn begin_evaluation(&mut self) {
        self.candidate_valid = false;
    }

    /// Validate the candidate that would be committed, without mutation.
    pub fn validate_commit(&self, accepted_time: f64) -> Result<(), String> {
        if !self.candidate_valid {
            return Ok(());
        }
        Self::validate_checkpoint(&SlewCheckpoint {
            output: self.candidate.output,
            input: self.candidate.input,
            input_slope: self.candidate.input_slope,
            prev_time: self.candidate.prev_time,
            next_corner_time: self.candidate.next_corner_time,
            initialized: self.candidate.initialized,
        })?;
        if self.candidate.prev_time != accepted_time {
            return Err(format!(
                "slew candidate time {} does not equal accepted time {accepted_time}",
                self.candidate.prev_time
            ));
        }
        Ok(())
    }

    /// Clear accepted and speculative slew history for a new analysis.
    pub fn reset_analysis(&mut self) {
        *self = Self::default();
    }

    pub fn checkpoint(&self) -> SlewCheckpoint {
        SlewCheckpoint {
            output: self.committed.output,
            input: self.committed.input,
            input_slope: self.committed.input_slope,
            prev_time: self.committed.prev_time,
            next_corner_time: self.committed.next_corner_time,
            initialized: self.committed.initialized,
        }
    }

    /// The announced catch-up corner strictly after `time`, if the latest
    /// accepted slew segment has one.
    pub fn next_corner_time(&self, time: f64) -> Option<f64> {
        self.committed
            .next_corner_time
            .filter(|corner| corner.is_finite() && *corner > time)
    }

    /// Accepted local gain used when a caller intentionally carries transient
    /// state into AC/noise. A still-active rate-limited segment is determined
    /// entirely by history and has zero gain from the current input; a settled
    /// or fresh operating point follows the input with unity gain.
    pub fn small_signal_input_gain(&self) -> f64 {
        if self.committed.output != self.committed.input {
            0.0
        } else {
            1.0
        }
    }

    pub fn validate_checkpoint_ready(&self) -> Result<(), String> {
        if self.candidate_valid {
            return Err("slew has an in-flight Newton candidate".into());
        }
        Ok(())
    }

    pub fn validate_checkpoint(checkpoint: &SlewCheckpoint) -> Result<(), String> {
        if [
            checkpoint.output,
            checkpoint.input,
            checkpoint.input_slope,
            checkpoint.prev_time,
        ]
        .iter()
        .any(|value| !value.is_finite())
        {
            return Err("slew accepted state is not finite".into());
        }
        if checkpoint.next_corner_time.is_some_and(|corner| {
            !corner.is_finite()
                || corner <= checkpoint.prev_time
                || !checkpoint.initialized
                || !checkpoint.is_rate_limited()
        }) {
            return Err(
                "slew catch-up corner must be finite, strictly future, and of a limited output"
                    .into(),
            );
        }
        Ok(())
    }

    pub fn restore_checkpoint(&mut self, checkpoint: &SlewCheckpoint) {
        self.committed = SlewState {
            output: checkpoint.output,
            input: checkpoint.input,
            input_slope: checkpoint.input_slope,
            prev_time: checkpoint.prev_time,
            next_corner_time: checkpoint.next_corner_time,
            initialized: checkpoint.initialized,
        };
        self.candidate = self.committed;
        self.candidate_valid = false;
        self.solve = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{SlewFilter, SlewRateMagnitudes, TransitionFilter};

    const TEST_SLEW_RATES: SlewRateMagnitudes = SlewRateMagnitudes {
        rise: 0.5,
        fall: 0.5,
    };

    #[test]
    fn empty_transition_queue_needs_no_storage_across_newton_retries() {
        let mut filter = TransitionFilter::new();
        for x in [1., 2., 0.] {
            filter.eval_operating_point(x, 0., 0., 1., 1.).unwrap();
            assert!(filter.candidate.pending.is_none());
        }
        filter.promote_operating_point_candidate();
        for x in [0., 1., 2.] {
            filter.eval(x, 1., 0., 1., 1.).unwrap();
            filter.validate_commit(1.).unwrap();
            assert!(filter.candidate.pending.is_none());
        }
    }

    #[test]
    fn a_speculative_last_edge_leaves_the_accepted_queue_intact() {
        let mut filter = seeded_transition(0.);
        filter.eval(1., 1., 1., 1., 1.).unwrap();
        filter.commit();
        let accepted = filter.committed.pending.clone().unwrap();
        filter.eval(1., 2., 1., 1., 1.).unwrap();
        assert!(filter.candidate.pending.is_none());
        assert_eq!(filter.next_event_time(1.), Some(2.));
        filter.eval(1., 1.5, 1., 1., 1.).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &accepted,
            filter.candidate.pending.as_ref().unwrap()
        ));
    }

    #[test]
    fn restoring_a_transition_forgets_an_abandoned_discrete_step() {
        let mut filter = seeded_transition(0.);
        let saved = filter.checkpoint();
        filter.set_input_step_origin(Some(0.));
        assert_eq!(filter.eval(1., 0.5, 0., 1., 1.).unwrap(), 0.5);
        filter.restore_checkpoint(&saved);
        assert_eq!(filter.eval(1., 0.5, 0., 1., 1.).unwrap(), 0.);
    }

    #[test]
    fn transition_candidate_reports_branch_exact_input_coefficient() {
        let mut transition = TransitionFilter::default();
        transition
            .eval_operating_point(0.0, 0.0, 0.0, 2.0, 2.0)
            .unwrap();
        transition.promote_operating_point_candidate();
        let accepted_before = transition.checkpoint();

        let before_start = transition
            .eval_with_input_coefficient(1.0, 1.0, 1.0, 2.0, 2.0)
            .unwrap();
        assert_eq!(before_start.output, 0.0);
        assert_eq!(before_start.input_coefficient, 0.0);
        assert_eq!(transition.checkpoint(), accepted_before);

        let ramp_start = transition
            .eval_with_input_coefficient(1.0, 1.0, 0.0, 2.0, 2.0)
            .unwrap();
        assert_eq!(ramp_start.output, 0.0);
        assert_eq!(ramp_start.input_coefficient, 0.0);

        let instantaneous = transition
            .eval_with_input_coefficient(1.0, 1.0, 0.0, 0.0, 0.0)
            .unwrap();
        assert_eq!(instantaneous.output, 1.0);
        assert_eq!(instantaneous.input_coefficient, 1.0);
    }

    #[test]
    fn unchanged_transition_target_has_no_current_input_coefficient() {
        let mut transition = TransitionFilter::default();
        transition
            .eval_operating_point(1.0, 0.0, 0.0, 1.0, 1.0)
            .unwrap();
        transition.promote_operating_point_candidate();
        transition.eval(1.0, 1.0, 0.0, 0.0, 0.0).unwrap();
        transition.commit();

        let evaluation = transition
            .eval_with_input_coefficient(1.0, 2.0, 0.0, 1.0, 1.0)
            .unwrap();
        assert_eq!(evaluation.output, 1.0);
        assert_eq!(evaluation.input_coefficient, 0.0);
    }

    #[test]
    fn transition_interpolates_from_the_original_endpoints() {
        let sample = |start, initial, target, time, width| {
            let mut filter = seeded_transition(initial);
            filter.set_input_step_origin(Some(start));
            filter.eval(target, time, 0., width, width).unwrap()
        };
        // At the nearest binary64 value to one third the line has
        // not quite crossed zero. 3 * time rounded separately loses it.
        assert_eq!(sample(0., -1., 2., 1. / 3., 1.), -f64::EPSILON / 4.);
        assert_eq!(sample(1e-22, -1e21, 1e21, 0.5, 1.), -0.1);
        // Rounding the product before division must not move the
        // first sample outside the ramp's endpoints.
        assert_eq!(sample(0., -0.1, 1., f64::from_bits(1), 0.1), -0.1);
        assert_eq!(sample(0., f64::MAX, -f64::MAX, 0.75, 1.), -0.5 * f64::MAX);
        let huge = 2.0_f64.powi(1000);
        let tiny = 2.0_f64.powi(-80);
        assert_eq!(sample(0., 0., huge, tiny, huge), tiny);
        // At the final tick before the corner, subtracting two nearly
        // equal full-scale values would corrupt the remaining signal.
        let time = 1.0_f64.next_down();
        assert_eq!(sample(0., 1e300, 0., time, 1.), (1. - time) * 1e300);
    }

    #[test]
    fn dated_transition_keeps_a_direction_after_the_unit_gain_underflows() {
        let mut filter = seeded_transition(0.);
        filter.set_input_step_origin(Some(0.));
        let width = 2.0_f64.powi(1000);
        let time = 2.0_f64.powi(-80);
        let before = filter.clone();
        assert_eq!(
            filter
                .event_sample(width, time, 0., width, width)
                .unwrap()
                .input_coefficient,
            0.
        );
        assert_eq!(
            filter.event_sample_derivative(width, width, time, 0., width, width),
            Ok(time)
        );
        assert_eq!(
            filter.eval_derivative(width, -width, time, 0., width, width, 2),
            Ok(-time)
        );
        assert_eq!(filter, before);
        // A delayed edge that starts inside the trial follows the same path.
        assert_eq!(
            filter.eval_derivative(width, width, time, time / 2., width, width, 2),
            Ok(time / 2.)
        );
    }

    #[test]
    fn transition_derivative_is_branch_exact_and_read_only() {
        let transition = seeded_transition(0.0);
        let accepted = transition.checkpoint();

        assert_eq!(
            transition.eval_derivative(1.0, 3.0, 1.0, 1.0, 2.0, 2.0, 2),
            Ok(0.0),
            "delayed output depends only on accepted history"
        );
        assert_eq!(
            transition.eval_derivative(1.0, 3.0, 1.0, 0.0, 2.0, 2.0, 2),
            Ok(0.0),
            "a finite active ramp depends only on accepted history"
        );
        assert_eq!(
            transition.eval_derivative(1.0, 3.0, 1.0, 0.0, 0.0, 0.0, 2),
            Ok(3.0),
            "an instantaneous transition tracks the current input"
        );
        let direct = seeded_transition(1.0);
        for _ in 0..16 {
            assert_eq!(
                direct.eval_derivative(1.0, 3.0, 1.0, 0.0, 0.0, 0.0, 2),
                Ok(3.0),
                "an unchanged direct transition must retain a nonsingular Jacobian"
            );
        }
        for analysis_type in [0, 1, 3, 4] {
            assert_eq!(
                transition.eval_derivative(1.0, 3.0, 1.0, 1.0, 2.0, 2.0, analysis_type),
                Ok(3.0),
                "analysis {analysis_type} must use unity small-signal action"
            );
        }
        assert_eq!(transition.checkpoint(), accepted);

        let mut cancelling = seeded_transition(0.0);
        cancelling.eval(2.0, 0.0, 0.0, 2.0, 2.0).unwrap();
        cancelling.commit();
        cancelling.eval(2.0, 1.0, 0.0, 2.0, 2.0).unwrap();
        cancelling.commit();
        let active = cancelling.checkpoint();
        assert_eq!(active.output, 1.0);
        assert!(active.active.is_some());
        assert_eq!(
            cancelling.eval_derivative(1.0, 3.0, 1.0, 0.0, 0.0, 0.0, 2),
            Ok(3.0),
            "an instantaneous history cancellation still maps output directly to input"
        );
        assert_eq!(cancelling.checkpoint(), active);
    }

    fn seeded_transition(value: f64) -> TransitionFilter {
        let mut filter = TransitionFilter::default();
        filter
            .eval_operating_point(value, 0.0, 0.0, 1.0, 1.0)
            .unwrap();
        filter.promote_operating_point_candidate();
        filter
    }

    #[test]
    fn transition_keeps_ordered_pending_transport_events_and_cancels_only_later_work() {
        let mut filter = seeded_transition(0.0);
        filter.eval(1.0, 0.1, 2.0, 1.0, 1.0).unwrap();
        filter.commit();
        filter.eval(0.0, 0.2, 2.0, 1.0, 1.0).unwrap();
        filter.commit();
        filter.eval(2.0, 0.3, 1.85, 1.0, 1.0).unwrap();
        filter.commit();

        let checkpoint = filter.checkpoint();
        let starts: Vec<_> = checkpoint
            .pending
            .iter()
            .map(|event| event.start_time)
            .collect();
        assert_eq!(starts, vec![2.1, 2.15]);
        assert_eq!(filter.next_event_time(0.3), Some(2.1));

        assert_eq!(filter.eval(2.0, 2.1, 1.85, 1.0, 1.0), Ok(0.0));
        filter.commit();
        assert_eq!(filter.next_event_time(2.1), Some(2.15));
        let output = filter.eval(2.0, 2.15, 1.85, 1.0, 1.0).unwrap();
        assert!((output - 0.05).abs() < 1.0e-12, "output={output}");
        filter.commit();
        assert_eq!(filter.next_event_time(2.15), Some(3.125));
    }

    #[test]
    fn transition_lookahead_tracks_queued_reversals_without_consuming_them() {
        let mut filter = seeded_transition(0.);
        for (time, input) in [(0.25, 1.), (0.5, 0.)] {
            filter.eval(input, time, 1., 1., 1.).unwrap();
            filter.commit();
        }
        let saved = filter.checkpoint();
        // The fall at 1.5 interrupts the rise a quarter of the way up.
        assert_eq!(filter.next_event_time(1.25), Some(1.5));
        assert_eq!(filter.next_event_time(1.5), Some(1.75));
        assert_eq!(filter.next_event_time(1.75), None);
        assert_eq!(filter.next_event_time(0.5), Some(1.25));
        assert_eq!(filter.checkpoint(), saved);
    }

    #[test]
    fn transition_interruption_uses_lrm_origin_and_destination_slope_rules() {
        let mut continuing = seeded_transition(0.0);
        continuing.eval(1.0, 1.0, 0.0, 2.0, 2.0).unwrap();
        continuing.commit();
        assert_eq!(continuing.eval(2.0, 2.0, 0.0, 4.0, 4.0), Ok(0.5));
        continuing.commit();
        assert_eq!(continuing.next_event_time(2.0), Some(5.0));
        assert_eq!(continuing.eval(2.0, 3.0, 0.0, 4.0, 4.0), Ok(1.0));

        let mut reversing = seeded_transition(0.0);
        reversing.eval(2.0, 1.0, 0.0, 4.0, 4.0).unwrap();
        reversing.commit();
        assert_eq!(reversing.eval(-1.0, 2.0, 0.0, 2.0, 2.0), Ok(0.5));
        reversing.commit();
        assert_eq!(reversing.next_event_time(2.0), Some(3.0));
        assert_eq!(reversing.eval(-1.0, 2.5, 0.0, 2.0, 2.0), Ok(-0.25));
    }

    #[test]
    fn immediate_transition_cancels_pending_work_and_exact_target_cancels_active_ramp() {
        let mut filter = seeded_transition(0.0);
        filter.eval(1.0, 1.0, 5.0, 2.0, 2.0).unwrap();
        filter.commit();
        filter.eval(2.0, 2.0, 5.0, 2.0, 2.0).unwrap();
        filter.commit();
        assert_eq!(filter.checkpoint().pending.len(), 2);

        filter.eval(3.0, 3.0, 0.0, 2.0, 2.0).unwrap();
        filter.commit();
        assert!(filter.checkpoint().pending.is_empty());
        assert_eq!(filter.next_event_time(3.0), Some(5.0));
        assert_eq!(filter.eval(1.5, 4.0, 0.0, 2.0, 2.0), Ok(1.5));
        filter.commit();
        assert_eq!(filter.next_event_time(4.0), None);
    }

    /// A discrete input that stepped at the accepted point is first seen one
    /// interval later; with the step's origin stated, the change starts its
    /// transition (and its delay) at the origin, and the output moves with
    /// its destination by the fraction of the ramp elapsed. Without one, or
    /// once the change has been seen, a change starts where it is seen.
    #[test]
    fn transition_dates_a_change_at_the_stated_step_origin() {
        let accepted_at_one = |delay: f64| {
            let mut filter = seeded_transition(0.0);
            filter.eval(0.0, 1.0, delay, 1.0, 1.0).unwrap();
            filter.commit();
            filter
        };
        let mut dated = accepted_at_one(0.0);
        dated.set_input_step_origin(Some(1.0));
        let evaluation = dated
            .eval_with_input_coefficient(1.0, 1.25, 0.0, 1.0, 1.0)
            .unwrap();
        assert_eq!(evaluation.output, 0.25);
        assert_eq!(evaluation.input_coefficient, 0.25);
        dated.commit();
        assert_eq!(dated.next_event_time(1.25), Some(2.0));
        assert_eq!(dated.eval(1.0, 1.5, 0.0, 1.0, 1.0), Ok(0.5));

        let mut delayed = accepted_at_one(0.5);
        delayed.set_input_step_origin(Some(1.0));
        assert_eq!(delayed.eval(1.0, 1.25, 0.5, 1.0, 1.0), Ok(0.0));
        delayed.commit();
        assert_eq!(delayed.next_event_time(1.25), Some(1.5));

        let mut undated = accepted_at_one(0.0);
        assert_eq!(undated.eval(1.0, 1.25, 0.0, 1.0, 1.0), Ok(0.0));
        undated.commit();
        assert_eq!(undated.next_event_time(1.25), Some(2.25));

        // An origin before the filter's own accepted time explains nothing
        // this filter has not already seen.
        let mut seen = accepted_at_one(0.0);
        seen.set_input_step_origin(Some(0.5));
        assert_eq!(seen.eval(1.0, 1.25, 0.0, 1.0, 1.0), Ok(0.0));
    }

    #[test]
    fn dated_transition_differentiates_only_the_new_part_of_an_interrupted_ramp() {
        let mut filter = seeded_transition(0.0);
        filter.eval(2.0, 1.0, 0.0, 4.0, 2.0).unwrap();
        filter.commit();
        assert_eq!(filter.eval(2.0, 2.0, 0.0, 4.0, 2.0), Ok(0.5));
        filter.commit();
        filter.set_input_step_origin(Some(2.0));
        let accepted = filter.checkpoint();

        for (input, delay, gain) in [(3.0, 0.0, 0.125), (-1.0, 0.0, 0.25), (-1.0, 0.25, 0.125)] {
            let step = 1.0 / 65536.0;
            let plus = filter.eval(input + step, 2.5, delay, 4.0, 2.0).unwrap();
            let minus = filter.eval(input - step, 2.5, delay, 4.0, 2.0).unwrap();
            assert!(((plus - minus) / (2.0 * step) - gain).abs() < 1e-9);
            let trial = filter
                .eval_with_input_coefficient(input, 2.5, delay, 4.0, 2.0)
                .unwrap();
            assert_eq!(trial.input_coefficient, gain);
            assert_eq!(
                filter.eval_derivative(input, 3.0, 2.5, delay, 4.0, 2.0, 2),
                Ok(3.0 * gain)
            );
        }
        assert_eq!(filter.checkpoint(), accepted);
    }

    #[test]
    fn dated_transition_does_not_differentiate_an_older_edge_to_the_same_target() {
        let mut filter = seeded_transition(0.0);
        filter.eval(2.0, 1.0, 0.0, 4.0, 4.0).unwrap();
        filter.commit();
        filter.eval(-1.0, 2.0, 3.0, 4.0, 4.0).unwrap();
        filter.commit();
        filter.set_input_step_origin(Some(2.0));

        // The returning edge replaces the pending fall. Until time 3 the
        // accepted ramp alone drives the output, even at the same target.
        for (time, gain) in [(2.5, 0.0), (3.0, 0.0), (3.25, 0.0625), (5.5, 1.0)] {
            let trial = filter
                .eval_with_input_coefficient(2.0, time, 1.0, 4.0, 4.0)
                .unwrap();
            assert_eq!(trial.output, f64::min((time - 1.0) * 0.5, 2.0));
            assert_eq!(trial.input_coefficient, gain, "time {time}");
        }
    }

    #[test]
    fn dated_gain_uses_the_ramps_representable_width() {
        for (start, delay, width) in [
            (1.0, 0.0, 1.5 * f64::EPSILON),
            (1.0, 0.25, 1e-12),
            (1.0, 0.0, 1e-9),
        ] {
            let mut filter = seeded_transition(0.);
            filter.set_input_step_origin(Some(start));
            let time = start + delay + width * 0.5;
            for input in [-1., 1.] {
                let trial = filter
                    .eval_with_input_coefficient(input, time, delay, width, width)
                    .unwrap();
                assert_eq!(trial.input_coefficient, trial.output / input);
                assert_eq!(
                    filter.eval_derivative(input, 2., time, delay, width, width, 2),
                    Ok(2. * trial.input_coefficient)
                );
            }
        }
    }

    #[test]
    fn dated_gain_at_an_exact_cancellation_matches_neighboring_trials() {
        let mut ramp = seeded_transition(0.);
        ramp.eval(1., 0., 0., 1., 1.).unwrap();
        ramp.commit();
        let mut held = seeded_transition(0.);
        held.eval(1., 0.125, 1., 1., 1.).unwrap();
        held.commit();
        // The delayed target meets the rising output exactly at its leading
        // corner. In the other case it cancels a later edge while still flat.
        for (mut filter, input, delay, gain) in [(ramp, 0.5, 0.25, 0.), (held, 0., 0., 0.25)] {
            filter.set_input_step_origin(Some(0.25));
            let eval = |filter: &mut TransitionFilter, x| {
                filter
                    .eval_with_input_coefficient(x, 0.5, delay, 1., 1.)
                    .unwrap()
            };
            let step = 1. / 65536.;
            let slope = (eval(&mut filter, input + step).output
                - eval(&mut filter, input - step).output)
                / (2. * step);
            assert_eq!(slope, gain);
            assert_eq!(eval(&mut filter, input).input_coefficient, gain);
        }
    }

    #[test]
    fn a_delay_or_ramp_shorter_than_a_clock_tick_survives_restart() {
        let tiny = 1e-17;
        let next = 1.0_f64.next_up();
        // A delayed jump cannot act at its input timestamp. A finite
        // ramp starts at the old value and can end at the next instant.
        for (delay, ramp) in [(tiny, 0.), (0., tiny), (tiny, tiny)] {
            let mut filter = seeded_transition(0.);
            assert_eq!(filter.eval(1., 1., delay, ramp, ramp), Ok(0.));
            filter.validate_commit(1.).unwrap();
            filter.commit();
            assert_eq!(filter.next_event_time(1.), Some(next));
            let saved = filter.checkpoint();
            TransitionFilter::validate_checkpoint(&saved).unwrap();
            let mut restored = TransitionFilter::default();
            restored.restore_checkpoint(&saved);
            for device in [&mut filter, &mut restored] {
                assert_eq!(device.eval(1., next, delay, ramp, ramp), Ok(1.));
                device.validate_commit(next).unwrap();
            }
        }
    }

    #[test]
    fn a_rounded_delay_starts_a_finite_ramp_without_an_early_jump() {
        let mut filter = seeded_transition(0.);
        assert_eq!(filter.eval(1., 1., 1e-17, 1., 1.), Ok(0.));
        filter.validate_commit(1.).unwrap();
        filter.commit();
        assert_eq!(filter.next_event_time(1.), Some(2.));
        assert_eq!(filter.eval(1., 1.25, 1e-17, 1., 1.), Ok(0.25));
    }

    #[test]
    fn transition_uses_bounded_fractions_when_the_slope_overflows() {
        let mut filter = seeded_transition(-f64::MAX);
        assert_eq!(filter.eval(f64::MAX, 1., 0., 1., 1.), Ok(-f64::MAX));
        filter.commit();
        assert_eq!(filter.eval(f64::MAX, 1.5, 0., 1., 1.), Ok(0.));
        assert_eq!(filter.eval(-f64::MAX, 1.5, 0., 1., 1.), Ok(0.));
        filter.commit();
        assert_eq!(filter.next_event_time(1.5), Some(2.));
        assert_eq!(
            filter.eval(-f64::MAX, 1.75, 0., 1., 1.),
            Ok(-0.5 * f64::MAX)
        );
    }

    #[test]
    fn transition_derivatives_reuse_only_the_matching_uncommitted_trial() {
        let mut filter = seeded_transition(0.);
        filter.set_input_step_origin(Some(0.));
        let stamp = |f: &mut TransitionFilter| f.eval(1., 0.5, 0.25, 1., 2.).unwrap();
        let slope = |f: &TransitionFilter| f.eval_derivative(1., 2., 0.5, 0.25, 1., 2., 2).unwrap();
        let start = filter.checkpoint();
        assert_eq!(stamp(&mut filter), 0.25);
        assert_eq!(slope(&filter), 0.5);
        assert_eq!(
            filter.eval_derivative(1., 2., 0.75, 0.25, 1., 2., 2),
            Ok(1.)
        );
        assert_eq!(
            filter.eval_derivative(-1., 2., 0.5, 0.25, 1., 2., 2),
            Ok(0.25)
        );
        assert_eq!(filter.eval_derivative(1., 2., 0.5, 0., 1., 2., 2), Ok(1.));
        assert_eq!(
            filter.eval_derivative(1., 2., 0.5, 0.25, 2., 2., 2),
            Ok(0.25)
        );
        assert!(
            filter
                .eval_derivative(1., f64::NAN, 0.5, 0.25, 1., 2., 2)
                .is_err()
        );
        assert_eq!(
            filter.event_sample_derivative(1., 2., 0.5, 0.25, 1., 2.),
            Ok(0.)
        );
        assert_eq!(slope(&filter), 0.5);
        filter.set_input_step_origin(None);
        assert_eq!(slope(&filter), 0.);
        filter.set_input_step_origin(Some(0.));
        stamp(&mut filter);
        filter.commit();
        assert_eq!(slope(&filter), 0.);
        filter.restore_checkpoint(&start);
        filter.set_input_step_origin(Some(0.));
        stamp(&mut filter);
        filter.restore_checkpoint(&start);
        assert_eq!(slope(&filter), 0.);
    }

    #[test]
    fn interrupted_ramp_retains_the_residual_on_both_sides_of_zero() {
        let mut edge = seeded_transition(0.);
        edge.eval(1., 0., 0., 1., 1.).unwrap();
        edge.commit();
        edge.set_input_step_origin(Some(0.25));
        // At a quarter volt, reverse toward -0.1 using a three-second
        // fall from 1 V. Round (0.25 * 3 + (-0.1 - 1) * (t - 0.25)) / 3
        // only after summing the expanded products.
        let crossing = 41. / 44.;
        let offset = 1. / 32768.;
        for t in [crossing - offset, crossing, crossing + offset] {
            let expected = crate::arithmetic::sum_products_ratio(
                [(1., 1.), (-0.1, t), (0.1, 0.25), (-1., t)].into_iter(),
                [(3., 1.)].into_iter(),
            )
            .unwrap();
            let actual = edge.eval(-0.1, t, 0., 3., 3.).unwrap();
            assert!(
                actual.to_bits().abs_diff(expected.to_bits()) <= 2,
                "t={t}: {actual} vs {expected}"
            );
        }
    }

    #[test]
    fn interrupted_corner_rounds_the_absolute_time_only_once() {
        let mut filter = seeded_transition(0.);
        filter.eval(1., 0., 0., 1., 1.).unwrap();
        filter.commit();
        filter.eval(0.75, 0.25, 0., 0.5, 0.5).unwrap();
        filter.commit();
        // The remaining duration is one third. Rounding that duration
        // before adding a quarter lands one tick too early.
        let end = 7.0_f64 / 12.;
        assert_eq!(filter.next_event_time(0.25), Some(end));
        assert!(filter.eval(0.75, end.next_down(), 0., 0.5, 0.5).unwrap() < 0.75);
        assert_eq!(filter.eval(0.75, end, 0., 0.5, 0.5), Ok(0.75));
    }

    #[test]
    fn interrupted_slopes_run_from_the_actual_landing_even_at_large_clock_times() {
        let mut filter = seeded_transition(0.);
        filter.eval(1., 0.875, 0., 0.5, 0.5).unwrap();
        filter.commit();
        let tick = f64::EPSILON;
        let width = 4. * tick;
        // First land at 0.25 V. Continuing from reference 0 or reversing
        // from reference 1 moves exactly half a volt at the next tick.
        for (target, expected) in [(2., 0.75), (-1., -0.25)] {
            let mut edge = filter.clone();
            edge.set_input_step_origin(Some(1.));
            let sample = edge
                .eval_with_input_coefficient(target, 1. + tick, 0., width, width)
                .unwrap();
            assert_eq!((sample.output, sample.input_coefficient), (expected, 0.25));
            assert_eq!(edge.eval(target, 1., 0., width, width), Ok(0.25));
            edge.commit();
            assert_eq!(edge.eval(target, 1. + tick, 0., width, width), Ok(expected));
        }
        // A second change in the same direction still refers back to 0 V.
        filter.eval(2., 1., 0., width, width).unwrap();
        filter.commit();
        assert_eq!(filter.eval(3., 1. + tick, 0., 12. * tick, width), Ok(0.75));
        filter.commit();
        assert_eq!(filter.eval(3., 1. + 2. * tick, 0., width, width), Ok(1.));
    }

    #[test]
    fn an_interrupted_ramp_keeps_its_value_at_a_rounded_corner() {
        let mut filter = seeded_transition(0.);
        filter.eval(1., 0.75, 0., 1., 1.).unwrap();
        filter.commit();
        filter.eval(2., 0.875, 0.125, 1e-17, 1e-17).unwrap();
        filter.commit();
        assert_eq!(filter.eval(2., 1., 0.125, 1e-17, 1e-17), Ok(0.25));
        filter.commit();
        assert_eq!(filter.eval(2., 1., 0.125, 1e-17, 1e-17), Ok(0.25));
        assert_eq!(
            filter.eval(2., 1.0_f64.next_up(), 0.125, 1e-17, 1e-17),
            Ok(2.)
        );
    }

    #[test]
    fn transition_rejects_invalid_timing_without_mutating_accepted_history() {
        let mut filter = seeded_transition(0.0);
        let accepted = filter.checkpoint();
        for result in [
            filter.eval(1.0, 1.0, -1.0, 1.0, 1.0),
            filter.eval(1.0, 1.0, 0.0, f64::NAN, 1.0),
            filter.eval(1.0, 1.0, 0.0, 1.0, f64::INFINITY),
        ] {
            assert!(result.is_err());
            assert_eq!(filter.checkpoint(), accepted);
        }
    }

    #[test]
    fn slew_candidate_reports_branch_exact_input_coefficient() {
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 0.0);
        slew.promote_operating_point_candidate();
        let accepted_before = slew.checkpoint();

        let saturated = slew.eval_with_input_coefficient(1.0, 1.0, TEST_SLEW_RATES);
        assert_eq!(saturated.output, 0.5);
        assert_eq!(saturated.input_coefficient, 0.0);
        assert_eq!(slew.checkpoint(), accepted_before);

        let unsaturated = slew.eval_with_input_coefficient(0.25, 1.0, TEST_SLEW_RATES);
        assert_eq!(unsaturated.output, 0.25);
        assert_eq!(unsaturated.input_coefficient, 1.0);

        let boundary = slew.eval_with_input_coefficient(0.5, 1.0, TEST_SLEW_RATES);
        assert_eq!(boundary.output, 0.5);
        assert_eq!(boundary.input_coefficient, 1.0);

        let no_time_advance = slew.eval_with_input_coefficient(1.0, 0.0, TEST_SLEW_RATES);
        assert_eq!(no_time_advance.output, 0.0);
        assert_eq!(no_time_advance.input_coefficient, 0.0);

        let epsilon = 1.0e-6;
        let upper = slew.eval(0.25 + epsilon, 1.0, TEST_SLEW_RATES);
        let lower = slew.eval(0.25 - epsilon, 1.0, TEST_SLEW_RATES);
        let finite_difference = (upper - lower) / (2.0 * epsilon);
        assert!((finite_difference - unsaturated.input_coefficient).abs() <= 1.0e-9);
    }

    #[test]
    fn slew_direct_transient_start_seeds_from_first_input() {
        let mut slew = SlewFilter::default();
        let evaluation = slew.eval_with_input_coefficient(7.0, 0.0, TEST_SLEW_RATES);
        assert_eq!(evaluation.output, 7.0);
        assert_eq!(evaluation.input_coefficient, 1.0);
        slew.commit();

        let falling = slew.eval_with_input_coefficient(0.0, 1.0, TEST_SLEW_RATES);
        assert_eq!(falling.output, 6.5);
        assert_eq!(falling.input_coefficient, 0.0);
    }

    #[test]
    fn slew_operating_point_promotion_seeds_first_transient_candidate() {
        let mut slew = SlewFilter::default();
        assert_eq!(slew.eval_operating_point(5.0, 0.0), 5.0);
        slew.promote_operating_point_candidate();

        let candidate = slew.eval_with_input_coefficient(10.0, 0.25, TEST_SLEW_RATES);
        assert_eq!(candidate.output, 5.125);
        assert_eq!(candidate.input_coefficient, 0.0);
    }

    #[test]
    fn a_short_slew_at_a_late_time_keeps_its_resolvable_steps() {
        let tick = f64::EPSILON;
        let rate = 1. / (32. * tick);
        let rates = SlewRateMagnitudes {
            rise: rate,
            fall: rate,
        };
        for input in [-1., 1.] {
            let mut slew = SlewFilter::default();
            slew.eval_operating_point(0., 1.);
            slew.promote_operating_point_candidate();
            for step in 1..=8 {
                let time = 1. + (step * 4) as f64 * tick;
                let sample = slew.eval_with_input_coefficient(input, time, rates);
                assert_eq!(sample.output, input * step as f64 / 8.);
                let gain = f64::from(step == 8);
                assert_eq!(sample.input_coefficient, gain);
                assert_eq!(slew.eval_derivative(input, 1., 0., 0., time, rates), gain);
                slew.validate_commit(time).unwrap();
                slew.commit();
                assert_eq!(
                    slew.next_corner_time(time),
                    (step < 8).then_some(1. + 32. * tick)
                );
            }
        }
    }

    #[test]
    fn slew_keeps_finite_edges_and_corners_across_overflowing_intermediates() {
        let scale = 2_f64.powi(1023);
        let rates = SlewRateMagnitudes {
            rise: scale,
            fall: scale,
        };
        for sign in [-1., 1.] {
            let mut slew = SlewFilter::default();
            // The change of input and the product of rate and step overflow.
            slew.eval_operating_point(-sign * scale, 0.);
            slew.promote_operating_point_candidate();
            assert_eq!(slew.eval(sign * 1.5 * scale, 2., rates), sign * scale);
            slew.validate_commit(2.).unwrap();
            slew.commit();
            assert_eq!(slew.next_corner_time(2.), Some(2.5));
            assert_eq!(slew.checkpoint().input_slope, sign * 1.25 * scale);

            // Even when the slope itself overflows, the approaching
            // input meets the limited output at a representable instant.
            slew.eval_operating_point(0., 2.);
            slew.promote_operating_point_candidate();
            for (at, input, expected, next) in [(2.5, 1.5, 0.5, 3.5), (2.625, 1.125, 0.625, 2.75)] {
                assert_eq!(
                    slew.eval(sign * input * scale, at, rates),
                    sign * expected * scale
                );
                slew.validate_commit(at).unwrap();
                slew.commit();
                assert_eq!(slew.next_corner_time(at), Some(next));
            }
        }
    }

    #[test]
    fn slew_persists_exact_rising_and_falling_catch_up_corners() {
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 0.0);
        slew.promote_operating_point_candidate();

        assert_eq!(slew.eval(2.0, 1.0, TEST_SLEW_RATES), 0.5);
        assert_eq!(slew.next_corner_time(1.0), None, "candidate is speculative");
        slew.validate_commit(1.0).unwrap();
        slew.commit();
        assert_eq!(slew.next_corner_time(1.0), Some(4.0));

        assert_eq!(slew.eval(-1.0, 2.0, TEST_SLEW_RATES), 0.0);
        slew.validate_commit(2.0).unwrap();
        slew.commit();
        assert_eq!(slew.next_corner_time(2.0), Some(4.0));
    }

    /// An output a few ulps short of its input has reached it: `time` plus a
    /// catch-up that short is `time` itself, which acceptance would refuse as
    /// a corner that is not ahead.
    #[test]
    fn slew_a_rounding_short_of_its_input_follows_it() {
        let rates = SlewRateMagnitudes {
            rise: 1.0e6,
            fall: 1.0e6,
        };
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 1.5e-6);
        slew.promote_operating_point_candidate();
        let time: f64 = 1.6e-6;
        let reach: f64 = 1.0e6 * (time - 1.5e-6);
        let input = (0..4).fold(reach, |value, _| value.next_up());
        assert_eq!(time + (input - reach) / 1.0e6, time);
        let evaluation = slew.eval_with_input_coefficient(input, time, rates);
        assert_eq!(evaluation.output, input);
        assert_eq!(evaluation.input_coefficient, 1.0);
        assert_eq!(slew.eval_derivative(input, 3.0, 4.0, 5.0, time, rates), 3.0);
        slew.validate_commit(time).unwrap();
        slew.commit();
        assert_eq!(slew.next_corner_time(time), None);
        assert_eq!(slew.small_signal_input_gain(), 1.0);
    }

    /// Follow `input` from time zero to `stop` in steps of at most `step`,
    /// landing on every corner the filter announces, as the engine does.
    fn follow(input: impl Fn(f64) -> f64, step: f64, stop: f64) -> Vec<(f64, f64)> {
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(input(0.0), 0.0);
        slew.promote_operating_point_candidate();
        let mut points = vec![(0.0, input(0.0))];
        let mut time = 0.0;
        while time < stop {
            let next = (time + step).min(stop);
            time = slew.next_corner_time(time).map_or(next, |c| c.min(next));
            points.push((time, slew.eval(input(time), time, TEST_SLEW_RATES)));
            slew.validate_commit(time).unwrap();
            slew.commit();
            assert!(points.len() < 200, "{points:?}");
        }
        points
    }

    /// The input leaps to 1 and then ramps down through the rising output,
    /// which from there on falls at its own rate or follows. A ramp at
    /// exactly that rate used to put each corner an ulp after the last one.
    #[test]
    fn slew_catches_a_moving_input_once_whatever_its_slope() {
        for ratio in [0.0, 0.5, 0.9, 0.999, 1.0, 1.001, 1.01, 1.1, 1.5, 4.0] {
            let slope = 0.5 * ratio;
            let input = |time: f64| if time > 0.0 { 1.0 - slope * time } else { 0.0 };
            let points = follow(input, 0.05, 6.0);
            let meeting = 1.0 / (0.5 + slope);
            assert!(
                points
                    .iter()
                    .any(|&(time, _)| (time - meeting).abs() <= 1.0e-12),
                "{ratio}: no point at the meeting {meeting}"
            );
            for &(time, output) in &points {
                let exact = if time <= meeting {
                    0.5 * time
                } else {
                    0.5 * meeting - (0.5 * (time - meeting)).min(slope * (time - meeting))
                };
                assert!(
                    (output - exact).abs() <= 1.0e-12,
                    "{ratio}: {output} at {time}, expected {exact}"
                );
            }
            // The start, 120 full steps, and one more for the meeting.
            assert!(points.len() <= 122, "{ratio}: {} points", points.len());
        }
    }

    /// While the input runs ahead no instant is announced that the output
    /// cannot meet, and once the input slows down its own slope tells.
    #[test]
    fn slew_announces_no_catch_up_with_an_input_that_runs_ahead() {
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 0.0);
        slew.promote_operating_point_candidate();
        let mut corner = |input: f64, time: f64| {
            slew.eval(input, time, TEST_SLEW_RATES);
            slew.commit();
            slew.next_corner_time(time)
        };
        // Limited from here on: the input may have jumped to 1.
        assert_eq!(corner(1.0, 1.0), Some(2.0));
        // It ramps on at twice the rate.
        assert_eq!(corner(1.5, 1.5), Some(2.0));
        assert_eq!(corner(2.0, 2.0), None);
        assert_eq!(corner(3.0, 3.0), None);
        // It goes on at half the rate, stands still, and comes back.
        assert_eq!(corner(3.25, 4.0), Some(9.0));
        assert_eq!(corner(3.25, 5.0), Some(6.5));
        assert_eq!(corner(3.125, 5.5), Some(6.0));
    }

    /// Following at 0.4, the input speeds up past the rate of 0.5: a ramp
    /// that bends. From rest the same input counts as a jump.
    #[test]
    fn slew_announces_no_catch_up_when_a_followed_input_speeds_up() {
        for (before, corner) in [(0.4, None), (0.0, Some(2.2))] {
            let mut slew = SlewFilter::default();
            slew.eval_operating_point(0.0, 0.0);
            slew.promote_operating_point_candidate();
            assert_eq!(slew.eval(before, 1.0, TEST_SLEW_RATES), before);
            slew.commit();
            slew.eval(before + 0.6, 2.0, TEST_SLEW_RATES);
            slew.commit();
            let announced = slew.next_corner_time(2.0);
            assert_eq!(announced.is_some(), corner.is_some());
            assert!(
                announced
                    .zip(corner)
                    .is_none_or(|(a, b)| (a - b).abs() < 1e-12)
            );
        }
    }

    #[test]
    fn slew_exact_corner_makes_long_and_split_steps_identical() {
        let seeded = || {
            let mut slew = SlewFilter::default();
            slew.eval_operating_point(0.0, 0.0);
            slew.promote_operating_point_candidate();
            slew
        };

        let mut long = seeded();
        assert_eq!(long.eval(1.0, 2.0, TEST_SLEW_RATES), 1.0);

        let mut split = seeded();
        assert_eq!(split.eval(1.0, 1.0, TEST_SLEW_RATES), 0.5);
        split.commit();
        assert_eq!(split.next_corner_time(1.0), Some(2.0));
        assert_eq!(split.eval(1.0, 2.0, TEST_SLEW_RATES), 1.0);

        assert_eq!(
            long.candidate.output.to_bits(),
            split.candidate.output.to_bits()
        );
        assert_eq!(long.candidate.next_corner_time, None);
        assert_eq!(split.candidate.next_corner_time, None);
    }

    #[test]
    fn slew_rejected_candidate_and_checkpoint_restore_preserve_accepted_corner() {
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 0.0);
        slew.promote_operating_point_candidate();
        slew.eval(1.0, 1.0, TEST_SLEW_RATES);
        slew.commit();
        let accepted = slew.checkpoint();
        assert_eq!(accepted.next_corner_time, Some(2.0));

        slew.begin_evaluation();
        slew.eval(-10.0, 1.5, TEST_SLEW_RATES);
        assert_eq!(slew.next_corner_time(1.0), Some(2.0));
        slew.begin_evaluation();

        let mut restored = SlewFilter::default();
        restored.restore_checkpoint(&accepted);
        assert_eq!(restored.next_corner_time(1.0), Some(2.0));
        assert_eq!(restored.checkpoint(), accepted);
    }

    /// A filter at zero that may move by 0.5 in the step to `time` 1.0, in a
    /// Newton solve whose first iterate is held at the upper edge.
    fn held_above_in_a_solve() -> SlewFilter {
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 0.0);
        slew.promote_operating_point_candidate();
        slew.begin_newton_solve();
        assert_eq!(slew.eval(10.0, 1.0, TEST_SLEW_RATES), 0.5);
        slew
    }

    #[test]
    fn slew_that_newton_steps_over_answers_with_its_line() {
        let mut slew = held_above_in_a_solve();
        slew.next_newton_iterate();
        // The derivative program may run before or after the value program.
        for _ in 0..2 {
            let slope = slew.eval_derivative(-10.0, 3.0, 4.0, 5.0, 1.0, TEST_SLEW_RATES);
            assert_eq!(slope, 3.0);
            let answer = slew.eval_with_input_coefficient(-10.0, 1.0, TEST_SLEW_RATES);
            assert_eq!((answer.output, answer.input_coefficient), (-10.0, 1.0));
            assert!(slew.stands_on_its_line());
            assert_eq!(slew.candidate.output, -0.5, "its state is its own output");
        }
        // The next iterate starts from the line, so either side stands.
        slew.next_newton_iterate();
        assert_eq!(slew.eval(-10.0, 1.0, TEST_SLEW_RATES), -0.5);
        assert!(!slew.stands_on_its_line());
    }

    #[test]
    fn slew_answers_with_its_own_output_outside_a_solve() {
        let mut slew = held_above_in_a_solve();
        slew.next_newton_iterate();
        assert_eq!(slew.eval(-10.0, 1.0, TEST_SLEW_RATES), -10.0);
        slew.end_newton_solve();
        for input in [-10.0, 10.0, -10.0] {
            let own = 0.5_f64.copysign(input);
            assert_eq!(slew.eval(input, 1.0, TEST_SLEW_RATES), own);
            assert!(!slew.stands_on_its_line());
        }
    }

    /// A line search goes back to the image of the last iterate before every
    /// point it tries. No solve led to those points, so each is compared with
    /// the iterate the image was taken at.
    #[test]
    fn slew_image_keeps_the_last_iterate_and_the_solve_its_count() {
        let mut slew = held_above_in_a_solve();
        let image = slew.clone();
        slew.next_newton_iterate();
        assert_eq!(slew.eval(-10.0, 1.0, TEST_SLEW_RATES), -10.0);
        for (probe, answer) in [(-5.0, -5.0), (5.0, 0.5), (-2.0, -2.0), (4.0, 0.5)] {
            let rejected = std::mem::replace(&mut slew, image.clone());
            slew.continue_newton_solve_of(&rejected);
            assert_eq!(slew.eval(probe, 1.0, TEST_SLEW_RATES), answer);
        }
        // The search ended above the window, so below it is a step over it.
        slew.next_newton_iterate();
        assert_eq!(slew.eval(-10.0, 1.0, TEST_SLEW_RATES), -10.0);
    }

    #[test]
    fn slew_derivative_is_branch_exact_and_read_only() {
        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 0.0);
        slew.promote_operating_point_candidate();
        let accepted = slew.checkpoint();

        assert_eq!(
            slew.eval_derivative(10.0, 3.0, 4.0, 5.0, 0.5, TEST_SLEW_RATES),
            2.0,
            "rising saturation uses dt times the positive-rate derivative"
        );
        assert_eq!(
            slew.eval_derivative(-10.0, 3.0, 4.0, 5.0, 0.5, TEST_SLEW_RATES),
            2.5,
            "falling saturation uses dt times the authored negative-rate derivative"
        );
        assert_eq!(
            slew.eval_derivative(0.1, 3.0, 4.0, 5.0, 0.5, TEST_SLEW_RATES),
            3.0,
            "unsaturated branch uses the input derivative"
        );
        assert_eq!(slew.checkpoint(), accepted);
    }
}
