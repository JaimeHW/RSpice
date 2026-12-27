//! Generated transport sites retain the accepted queue on the instance.
//! A trial snapshot has constant size, independent of the delay horizon.

use super::{
    DelayBuffer, DelayCandidate, DelayCheckpoint, DelayConfiguration, DelayEvaluation,
    MAX_DELAY_HISTORY_SAMPLES,
};
use crate::{
    GeneratedEvalContext, GeneratedFrequencyResponse, PortableMath as _, histories::Lanes,
};

const TAG: f64 = 3.;
const SAMPLED_TAG: f64 = 6.;

#[derive(Clone, Debug)]
pub struct GeneratedDelay {
    slot: usize,
    bounded: bool,
    buffer: DelayBuffer,
    signal_delay: Option<f64>,
    failed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DelayTrial {
    candidate: Option<DelayCandidate>,
    signal_delay: Option<f64>,
    failed: bool,
}

impl GeneratedDelay {
    pub(crate) fn set_sampled_input(&mut self) {
        self.buffer.set_sampled_input();
    }

    /// Rebind the input waveform after resolving generated model parameters.
    pub fn configure_sampled_input(&mut self, sampled: bool) {
        self.buffer.configure_sampled_input(sampled);
    }

    // Older continuous histories may have discarded a sampled input's
    // left limits. Never interpret them as a sampled checkpoint.
    fn tag(&self) -> f64 {
        if self.buffer.sampled_input {
            SAMPLED_TAG
        } else {
            TAG
        }
    }

    pub(crate) fn new(slot: usize, bounded: bool) -> Self {
        Self {
            slot,
            bounded,
            buffer: DelayBuffer::new(8),
            signal_delay: None,
            failed: false,
        }
    }
    pub(crate) fn reset(&mut self) {
        self.buffer.clear();
        self.signal_delay = None;
        self.failed = false;
    }
    pub(crate) fn begin_evaluation(&mut self) {
        self.buffer.begin_evaluation();
        self.failed = false;
    }
    pub(crate) fn capture_trial(&self) -> DelayTrial {
        DelayTrial {
            candidate: self.buffer.candidate,
            signal_delay: self.signal_delay,
            failed: self.failed,
        }
    }
    pub(crate) fn restore_trial(&mut self, t: &DelayTrial) {
        self.buffer.candidate = t.candidate;
        self.signal_delay = t.signal_delay;
        self.failed = t.failed;
    }
    pub(crate) fn validate_commit(&self, time: f64) -> Result<(), String> {
        if self.failed {
            return Err(format!(
                "absdelay site {} failed during evaluation",
                self.slot
            ));
        }
        self.buffer
            .validate_commit(time)
            .map_err(|e| format!("absdelay site {}: {e}", self.slot))
    }
    pub(crate) fn commit(&mut self) {
        self.buffer.apply_validated_commit();
    }
    pub(crate) fn next_event_time(&self, time: f64) -> Result<Option<f64>, String> {
        if self.buffer.left_limits.is_empty() {
            return Ok(None);
        }
        self.buffer
            .next_discontinuity_after(time)
            .map_err(|e| format!("absdelay site {}: {e}", self.slot))
    }
    pub fn candidate_value(&self) -> Option<f64> {
        self.buffer.candidate_value()
    }
    pub fn declare_step(&mut self, right: f64) -> Result<(), String> {
        self.buffer.declare_candidate_step(right)
    }
    pub fn declare_corner(&mut self) {
        self.buffer.declare_candidate_corner();
    }
    pub fn event_arrives_at(&self, time: f64) -> Result<bool, String> {
        self.buffer.event_arrives_at(time)
    }

    pub(crate) fn validate_checkpoint_ready(&self) -> Result<(), String> {
        self.buffer.validate_checkpoint_ready()
    }

    fn refusal(&self, ctx: &GeneratedEvalContext<'_>) -> f64 {
        ctx.report_operator_error("absdelay",self.slot,"invalid delay history, timing or interpolation action. Supply a nonnegative delay and an accepted time-zero sample",true)
    }
    fn action(e: DelayEvaluation, direction: Option<[f64; 2]>, mixed: bool) -> Result<f64, String> {
        let y = match direction {
            None => e.output,
            Some([dx, dt]) if mixed => e.apply_mixed_derivative(dx, dt)?,
            Some([dx, dt]) => e.delay_coefficient.mul_add(dt, e.input_coefficient * dx),
        };
        if y.is_finite() {
            Ok(y)
        } else {
            Err("unrepresentable absdelay action".into())
        }
    }

    /// In an equilibrium linearization the time-shift perturbation multiplies
    /// a zero slope. Only the input transfer carries a frequency factor.
    pub fn evaluate<const MIXED: bool>(
        &mut self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        point: [f64; 2],
        max: Option<f64>,
        direction: Option<[f64; 2]>,
    ) -> f64 {
        let [x, td] = point;
        if !ctx.dynamic_operators_enabled() {
            return self.observe::<MIXED>(ctx, time, point, max, direction);
        }
        let result = if ctx.analysis_tran() {
            self.buffer
                .eval_before_arrival_with_coefficients(time, x, td, max)
                .and_then(|evaluation| Self::action(evaluation, direction, MIXED))
        } else if !ctx.integration_operators_enabled() || direction.is_some() {
            self.buffer
                .small_signal_delay(time, x, td, max)
                .map(|delay| {
                    self.signal_delay = Some(delay);
                    if MIXED {
                        0.
                    } else {
                        direction.map_or(x, |d| d[0])
                    }
                })
        } else {
            self.buffer.eval_operating_point(time, x, td, max)
        };
        match result {
            Ok(y) if y.is_finite() => y,
            _ => {
                self.failed = true;
                self.refusal(ctx)
            }
        }
    }

    pub fn observe<const MIXED: bool>(
        &self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        point: [f64; 2],
        max: Option<f64>,
        direction: Option<[f64; 2]>,
    ) -> f64 {
        let [x, td] = point;
        let result = if !ctx.dynamic_operators_enabled() || ctx.analysis_tran() {
            self.buffer
                .static_dae_with_coefficients(time, x, td, max)
                .and_then(|evaluation| Self::action(evaluation, direction, MIXED))
        } else {
            self.buffer.small_signal_delay(time, x, td, max).map(|_| {
                if MIXED {
                    0.
                } else {
                    direction.map_or(x, |d| d[0])
                }
            })
        };
        result.unwrap_or_else(|_| self.refusal(ctx))
    }

    pub(crate) fn write_accepted(&self, out: &mut Vec<f64>) {
        let b = &self.buffer;
        out.extend([
            self.tag(),
            self.slot as f64,
            f64::from(self.bounded),
            f64::from(b.configuration.is_some()),
        ]);
        let Some(c) = b.configuration else {
            return;
        };
        out.push(c.retention());
        for data in [&b.samples, &b.left_limits] {
            out.push(data.len() as f64);
            for &(time, value) in data {
                out.extend([time, value]);
            }
        }
        out.push(b.event_orders.len() as f64);
        for &(time, order) in &b.event_orders {
            out.extend([time, f64::from(order)]);
        }
    }
    pub(crate) fn read_accepted(&self, r: &mut Lanes<'_>) -> Result<Self, String> {
        r.expect(self.tag(), "absdelay kind")?;
        r.expect(self.slot as f64, "absdelay slot")?;
        r.expect(f64::from(self.bounded), "absdelay definition")?;
        let mut site = Self::new(self.slot, self.bounded);
        if !r.flag()? {
            site.buffer.sampled_input = self.buffer.sampled_input;
            return Ok(site);
        }
        let horizon = r.value()?;
        let configuration = if self.bounded {
            DelayConfiguration::Bounded { max_delay: horizon }
        } else {
            DelayConfiguration::Fixed { delay: horizon }
        };
        let mut remaining = MAX_DELAY_HISTORY_SAMPLES;
        let mut count = |r: &mut Lanes<'_>| -> Result<usize, String> {
            let n = r.bounded_count(remaining, 2)?;
            remaining -= n;
            Ok(n)
        };
        let mut data = DelayCheckpoint {
            configuration: Some(configuration),
            ..Default::default()
        };
        for samples in [&mut data.samples, &mut data.left_limits] {
            let n = count(r)?;
            samples.reserve_exact(n);
            for _ in 0..n {
                samples.push((r.value()?, r.value()?));
            }
        }
        let n = count(r)?;
        data.event_orders.reserve_exact(n);
        for _ in 0..n {
            data.event_orders.push((r.value()?, r.word()?));
        }
        site.buffer = DelayBuffer::from_checkpoint(data)?;
        site.buffer.sampled_input = self.buffer.sampled_input;
        Ok(site)
    }
}

impl GeneratedFrequencyResponse for GeneratedDelay {
    fn response_at(&self, omega: f64) -> Result<(f64, f64), &'static str> {
        let response = self.response_scaled_at(omega)?.finish(1.);
        Ok((response.re, response.im))
    }

    fn response_scaled_at(&self, omega: f64) -> Result<crate::arithmetic::Phasor, &'static str> {
        use crate::arithmetic::{Phasor, ScaledValue};
        let delay = self
            .signal_delay
            .ok_or("unresolved absdelay frequency point")?;
        let phase = -omega * delay;
        if !phase.is_finite() {
            return Err("non-finite absdelay phase");
        }
        if !phase.is_normal() {
            return Ok(Phasor {
                re: ScaledValue::new(1.),
                im: ScaledValue::new(-omega).multiply(ScaledValue::new(delay)),
            });
        }
        let (im, re) = phase.va_sin_cos();
        let response = Phasor::new(re, im);
        if phase.abs() > 0.125 {
            // With angular input there is no exact cycle count. Retain the
            // residual of the product as a separate rotation: for long
            // delays the discarded angle can be many radians.
            let residual = (-omega).mul_add(delay, -phase);
            if residual != 0. {
                let (sin, cos) = residual.va_sin_cos();
                return Ok(response.multiply(Phasor::new(cos, sin)));
            }
        }
        Ok(response)
    }

    fn response_at_hz(&self, frequency: f64) -> Result<(f64, f64), &'static str> {
        let delay = self
            .signal_delay
            .ok_or("unresolved absdelay frequency point")?;
        crate::polynomial::delay_response(frequency, delay).map_err(|_| "non-finite absdelay phase")
    }

    fn response_scaled_at_hz(
        &self,
        frequency: f64,
    ) -> Result<crate::arithmetic::Phasor, &'static str> {
        let delay = self
            .signal_delay
            .ok_or("unresolved absdelay frequency point")?;
        crate::polynomial::delay_response_scaled(frequency, delay)
            .map_err(|_| "non-finite absdelay phase")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angular_frequency_uses_the_entire_product_and_retains_tiny_angles() {
        let mut delay = GeneratedDelay::new(0, false);
        delay.signal_delay = Some(0.1);
        // The exact binary64 operands give an extra 166.53345369...
        // radians beyond the rounded angular product 3e18.
        for sign in [-1., 1.] {
            let (re, im) = delay.response_at(sign * 3e19).unwrap();
            assert!((re - 0.3755532119155542).abs() < 2e-15);
            assert!((im - sign * 0.9268008335235305).abs() < 2e-15);
        }
        delay.signal_delay = Some(1e-250);
        let angular = delay.response_scaled_at(1e-150).unwrap().finish(1e250);
        let hertz = delay.response_scaled_at_hz(1e-150).unwrap().finish(1e250);
        assert_eq!(angular.re, 1e250);
        assert_eq!(hertz.re, 1e250);
        assert!((angular.im / -1e-150 - 1.).abs() < 2e-15);
        assert!((hertz.im / -1e-150 - std::f64::consts::TAU).abs() < 2e-15);
    }
}
