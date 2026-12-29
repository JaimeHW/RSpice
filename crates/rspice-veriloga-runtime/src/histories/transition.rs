//! Piecewise-linear transitions for generated devices. A trial shares the
//! accepted event queue with the common timing filter until a schedule changes.

use super::Lanes;
use crate::{
    GeneratedEvalContext, GeneratedFrequencyResponse,
    timing_filters::{
        PendingTransitionCheckpoint, TransitionAdjustment, TransitionCheckpoint, TransitionFilter,
        TransitionGain, TransitionSegmentCheckpoint,
    },
};

const TAG: f64 = 5.;

#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedTransition {
    slot: usize,
    tolerance: Option<f64>,
    filter: TransitionFilter,
    // One stamp can read a delayed site for every active derivative column.
    // Reuse the exact candidate's local action without copying its queue.
    linearization: Option<([u64; 5], TransitionGain)>,
}

impl GeneratedTransition {
    pub(super) fn new(slot: usize, tolerance: Option<f64>) -> Self {
        let mut filter = TransitionFilter::new();
        filter.set_time_tolerance(tolerance);
        Self {
            slot,
            tolerance,
            filter,
            linearization: None,
        }
    }

    pub(super) fn reset(&mut self) {
        self.filter.reset_analysis();
        self.linearization = None;
    }

    pub(super) fn begin_evaluation(&mut self) {
        self.filter.begin_evaluation();
        self.linearization = None;
    }

    pub(super) fn validate_commit(&self, time: f64) -> Result<(), String> {
        self.filter
            .validate_commit(time)
            .map_err(|e| format!("transition site {}: {e}", self.slot))
    }

    pub(super) fn commit(&mut self) {
        self.filter.commit();
        self.linearization = None;
    }

    pub(super) fn promote(&mut self) {
        self.filter.promote_operating_point_candidate();
        self.linearization = None;
    }

    pub(super) fn next_event_time(&self, time: f64) -> Option<f64> {
        self.filter.next_event_time(time)
    }

    pub(super) fn validate_checkpoint_ready(&self) -> Result<(), String> {
        self.filter.validate_checkpoint_ready()
    }

    pub(super) fn set_input_step_origin(&mut self, origin: Option<f64>) {
        if self.filter.set_input_step_origin(origin) {
            self.linearization = None;
        }
    }

    pub(super) fn candidate_refinement_time(&self) -> Option<f64> {
        self.filter.candidate_refinement_time()
    }

    fn checked(&self, ctx: &GeneratedEvalContext<'_>, value: Result<f64, String>) -> f64 {
        match value {
            Ok(x) if x.is_finite() => x,
            _ => ctx.report_operator_error(
                "transition", self.slot,
                "expected finite input and slope, nonnegative delay, rise and fall, and an ordered finite event schedule",
                true,
            )
        }
    }

    pub fn evaluate(
        &mut self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        point: [f64; 4],
        direction: Option<[f64; 1]>,
    ) -> f64 {
        if !ctx.dynamic_operators_enabled() || ctx.analysis_smallsig() {
            return self.observe(ctx, time, point, direction);
        }
        let [x, delay, rise, fall] = point;
        let result = if ctx.analysis_tran() {
            let key = [time, x, delay, rise, fall].map(f64::to_bits);
            if let Some([dx]) = direction {
                match self.linearization {
                    Some((prior, gain)) if key == prior => Ok(gain.apply(dx)),
                    _ => self
                        .filter
                        .eval_derivative(x, dx, time, delay, rise, fall, 2),
                }
            } else {
                self.linearization = None;
                self.filter
                    .eval_with_gain(x, time, delay, rise, fall)
                    .map(|(output, gain)| {
                        self.linearization = Some((key, gain));
                        output
                    })
            }
        } else if let Some([dx]) = direction {
            self.filter
                .eval_derivative(x, dx, time, delay, rise, fall, 0)
        } else {
            self.filter.eval_operating_point(x, time, delay, rise, fall)
        };
        self.checked(ctx, result)
    }

    pub fn observe(
        &self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        point: [f64; 4],
        direction: Option<[f64; 1]>,
    ) -> f64 {
        let [x, delay, rise, fall] = point;
        let result = if ctx.dynamic_operators_enabled() && !ctx.analysis_tran() {
            // The small-signal approximation is unity, including in AC noise.
            TransitionFilter::validate_operands(x, time, delay, rise, fall)
                .map(|()| direction.map_or(x, |[dx]| dx))
        } else {
            self.filter
                .static_dae_with_input_coefficient(x, time, delay, rise, fall)
                .map(|value| direction.map_or(value.output, |[dx]| dx * value.input_coefficient))
        };
        self.checked(ctx, result)
    }

    pub(super) fn write_accepted(&self, out: &mut Vec<f64>) {
        let s = self.filter.checkpoint();
        out.extend([
            TAG,
            self.slot as f64,
            self.tolerance.unwrap_or(-1.),
            s.input,
            s.output,
            s.time,
            f64::from(s.initialized),
        ]);
        if let Some(a) = s.active {
            out.push(if a.adjustment.is_some() { 2. } else { 1. });
            out.extend([a.origin_time, a.origin_value, a.destination, a.end_time]);
            if let Some(slope) = a.adjustment {
                out.extend([slope.reference, slope.width]);
            }
        } else {
            out.push(0.);
        }
        out.push(s.pending.len() as f64);
        for p in s.pending {
            out.extend([p.start_time, p.destination, p.rise_time, p.fall_time]);
        }
    }

    pub(super) fn read_accepted(&self, r: &mut Lanes<'_>) -> Result<Self, String> {
        r.expect(TAG, "transition kind")?;
        r.expect(self.slot as f64, "transition slot")?;
        r.expect(self.tolerance.unwrap_or(-1.), "transition tolerance")?;
        let mut s = TransitionCheckpoint {
            input: r.value()?,
            output: r.value()?,
            time: r.value()?,
            initialized: r.flag()?,
            active: match r.word()? {
                0 => None,
                tag @ (1 | 2) => Some(TransitionSegmentCheckpoint {
                    origin_time: r.value()?,
                    origin_value: r.value()?,
                    destination: r.value()?,
                    end_time: r.value()?,
                    adjustment: if tag == 2 {
                        Some(TransitionAdjustment {
                            reference: r.value()?,
                            width: r.value()?,
                        })
                    } else {
                        None
                    },
                }),
                _ => return Err("invalid generated transition segment tag".into()),
            },
            pending: Vec::new(),
        };
        let count = r.bounded_count(u32::MAX as usize, 4)?;
        s.pending
            .try_reserve_exact(count)
            .map_err(|_| "transition queue allocation failed")?;
        for _ in 0..count {
            s.pending.push(PendingTransitionCheckpoint {
                start_time: r.value()?,
                destination: r.value()?,
                rise_time: r.value()?,
                fall_time: r.value()?,
            });
        }
        TransitionFilter::validate_checkpoint(&s)?;
        let mut site = Self::new(self.slot, self.tolerance);
        site.filter.restore_checkpoint(&s);
        Ok(site)
    }
}

impl GeneratedFrequencyResponse for GeneratedTransition {
    fn response_at(&self, _: f64) -> Result<(f64, f64), &'static str> {
        Ok((1., 0.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_direction_keeps_the_ramp_clock_factors() {
        let ctx = GeneratedEvalContext::with_analysis(
            &[0.],
            300.15,
            1,
            crate::GeneratedAnalysisKind::Tran,
        );
        let mut site = GeneratedTransition::new(0, None);
        let width = 2.0_f64.powi(1000);
        let time = 2.0_f64.powi(-80);
        let point = [width, 0., width, width];
        site.evaluate(&ctx, 0., [0., 0., width, width], None);
        site.commit();
        site.set_input_step_origin(Some(0.));
        assert_eq!(site.evaluate(&ctx, time, point, Some([width])), time);
        assert_eq!(site.evaluate(&ctx, time, point, None), time);
        assert_eq!(site.evaluate(&ctx, time, point, Some([-width])), -time);
    }

    #[test]
    fn restore_keeps_an_interrupted_ramp_and_checks_its_slope() {
        let mut site = GeneratedTransition::new(0, None);
        let width = 4. * f64::EPSILON;
        for (time, x, t) in [(0., 0., 0.5), (0.875, 1., 0.5), (1., -1., width)] {
            site.filter.eval(x, time, 0., t, t).unwrap();
            site.commit();
        }
        let mut data = Vec::new();
        site.write_accepted(&mut data);
        let mut restored = site.read_accepted(&mut Lanes(&data)).unwrap();
        assert_eq!(
            restored
                .filter
                .eval(-1., 1.0_f64.next_up(), 0., width, width),
            Ok(-0.25)
        );
        // The adjustment reference and width precede the empty queue.
        for (offset, value) in [(3, -1.), (2, 0.), (2, -width)] {
            let mut bad = data.clone();
            bad[data.len() - offset] = value;
            assert!(site.read_accepted(&mut Lanes(&bad)).is_err());
        }
    }

    #[test]
    fn queue_restore_validates_corrupt_counts_order_and_timing() {
        let mut site = GeneratedTransition::new(0, Some(0.01));
        for (time, input) in [(0., 0.), (0.1, 2.), (0.2, 3.)] {
            site.filter.eval(input, time, 1., 0.25, 0.125).unwrap();
            site.validate_commit(time).unwrap();
            site.commit();
        }
        let mut data = Vec::new();
        site.write_accepted(&mut data);
        let restored = site.read_accepted(&mut Lanes(&data)).unwrap();
        assert_eq!(restored.filter.checkpoint(), site.filter.checkpoint());
        let count = data.len() - 1 - 2 * 4;
        assert_eq!(data[count], 2.);
        for (index, value) in [
            (0, TAG + 1.),
            (1, 1.),
            (2, 0.1),
            (count, f64::from(u32::MAX)),
            (count, 1.5),
            (count + 1, 0.1),
            (count + 5, data[count + 1]),
            (count + 6, f64::INFINITY),
            (count + 7, -1.),
        ] {
            let mut bad = data.clone();
            bad[index] = value;
            assert!(
                site.read_accepted(&mut Lanes(&bad)).is_err(),
                "lane {index}"
            );
        }
        for i in 0..data.len() {
            assert!(
                site.read_accepted(&mut Lanes(&data[..i])).is_err(),
                "truncated at {i}"
            );
        }
    }
}
