//! Checked rate-limiter access for generated models. The shared filter owns
//! both the accepted ramp and the exact local derivative at a clamp.

use crate::{
    GeneratedEvalContext, GeneratedFrequencyResponse,
    histories::Lanes,
    timing_contract::{NormalizedSlewRates, normalize_slew_rates},
    timing_filters::{SlewCheckpoint, SlewFilter},
};

const TAG: f64 = 4.;

#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedSlew {
    slot: usize,
    filter: SlewFilter,
    signal_gain: f64,
}

impl GeneratedSlew {
    pub(crate) fn new(slot: usize) -> Self {
        Self {
            slot,
            filter: SlewFilter::new(),
            signal_gain: 1.,
        }
    }
    pub(crate) fn reset(&mut self) {
        self.filter.reset_analysis();
        self.signal_gain = 1.;
    }
    pub(crate) fn begin_evaluation(&mut self) {
        self.filter.begin_evaluation();
    }
    pub(crate) fn capture_trial(&self) -> Self {
        self.clone()
    }
    pub(crate) fn restore_trial(&mut self, t: &Self) {
        self.clone_from(t);
    }
    pub(crate) fn validate_commit(&self, time: f64) -> Result<(), String> {
        self.filter
            .validate_commit(time)
            .map_err(|e| format!("slew site {}: {e}", self.slot))
    }
    pub(crate) fn commit(&mut self) {
        self.filter.commit();
    }
    pub(crate) fn promote(&mut self) {
        self.filter.promote_operating_point_candidate();
    }
    pub(crate) fn next_event_time(&self, time: f64) -> Option<f64> {
        self.filter.next_corner_time(time)
    }
    pub(crate) fn validate_checkpoint_ready(&self) -> Result<(), String> {
        self.filter.validate_checkpoint_ready()
    }

    fn invalid(&self, ctx: &GeneratedEvalContext<'_>) -> f64 {
        ctx.report_operator_error("slew",self.slot,"expected a finite input, positive rising rate, negative falling rate and nonnegative time",true)
    }
    pub fn evaluate(
        &mut self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        point: [f64; 3],
        direction: Option<[f64; 3]>,
    ) -> f64 {
        if !ctx.dynamic_operators_enabled() {
            return self.observe(ctx, time, point, direction);
        }
        let [x, rise, fall] = point;
        let Ok(NormalizedSlewRates::Limited(rates)) = normalize_slew_rates(Some(rise), Some(fall))
        else {
            return self.invalid(ctx);
        };
        if !x.is_finite() || !time.is_finite() || time < 0. {
            return self.invalid(ctx);
        }
        let result = if ctx.analysis_tran() {
            match direction {
                Some([dx, dr, df]) => self.filter.eval_derivative(x, dx, dr, df, time, rates),
                None => self.filter.eval(x, time, rates),
            }
        } else if ctx.analysis_smallsig() {
            self.signal_gain = self.filter.small_signal_input_gain();
            direction.map_or(x, |d| self.signal_gain * d[0])
        } else {
            direction.map_or_else(|| self.filter.eval_operating_point(x, time), |d| d[0])
        };
        if result.is_finite() {
            result
        } else {
            self.invalid(ctx)
        }
    }
    pub fn observe(
        &self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        point: [f64; 3],
        direction: Option<[f64; 3]>,
    ) -> f64 {
        let [x, rise, fall] = point;
        if normalize_slew_rates(Some(rise), Some(fall)).is_err() {
            return self.invalid(ctx);
        }
        if ctx.dynamic_operators_enabled() && !ctx.analysis_tran() {
            return direction.map_or(x, |d| d[0] * self.filter.small_signal_input_gain());
        }
        match direction {
            Some([dx, dr, df]) => self.filter.static_dae_derivative(x, dx, dr, df, time),
            None => self
                .filter
                .static_dae_with_input_coefficient(x, time)
                .map(|e| e.output),
        }
        .unwrap_or_else(|_| self.invalid(ctx))
    }
    pub(crate) fn write_accepted(&self, out: &mut Vec<f64>) {
        let s = self.filter.checkpoint();
        out.extend([
            TAG,
            self.slot as f64,
            s.output,
            s.input,
            s.input_slope,
            s.prev_time,
            f64::from(s.initialized),
            f64::from(s.next_corner_time.is_some()),
        ]);
        if let Some(t) = s.next_corner_time {
            out.push(t);
        }
    }
    pub(crate) fn read_accepted(&self, r: &mut Lanes<'_>) -> Result<Self, String> {
        r.expect(TAG, "slew kind")?;
        r.expect(self.slot as f64, "slew slot")?;
        let s = SlewCheckpoint {
            output: r.value()?,
            input: r.value()?,
            input_slope: r.value()?,
            prev_time: r.value()?,
            initialized: r.flag()?,
            next_corner_time: if r.flag()? { Some(r.value()?) } else { None },
        };
        SlewFilter::validate_checkpoint(&s)?;
        let mut site = Self::new(self.slot);
        site.filter.restore_checkpoint(&s);
        Ok(site)
    }
}

impl GeneratedFrequencyResponse for GeneratedSlew {
    fn response_at(&self, _: f64) -> Result<(f64, f64), &'static str> {
        Ok((self.signal_gain, 0.))
    }
}
