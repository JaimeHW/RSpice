//! Solver lifecycle for a generated zi_* call. The original coefficient or
//! root operands are evaluated once per instance, with the same expansion
//! and validation as the VM. Ordinary trial snapshots never copy a delay line.

use super::{Candidate, ZiFilter, ZiFilterError, ZiRuntimeLayout};
use crate::{
    GeneratedEvalContext, GeneratedFrequencyResponse,
    histories::{Lanes, write_u64},
};

const TAG: f64 = 2.;

#[derive(Debug, Clone)]
pub struct GeneratedZi {
    layout: ZiRuntimeLayout,
    filter: ZiFilter,
    verify_on_use: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ZiTrial {
    frozen: bool,
    seen: bool,
    candidate: Option<Candidate>,
}

impl GeneratedZi {
    pub(crate) fn new(layout: ZiRuntimeLayout) -> Result<Self, String> {
        layout
            .validate_operand_budget()
            .map_err(|e| e.to_string())?;
        let filter = ZiFilter::unfrozen_placeholder(
            layout.numerator.coefficient_count(),
            layout.denominator.coefficient_count(),
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            layout,
            filter,
            verify_on_use: false,
        })
    }
    pub fn set_analog_step_floor(&mut self, floor: f64) {
        self.filter.set_analog_step_floor(floor);
    }
    pub(crate) fn reset(&mut self) {
        self.filter.invalidate_definition();
        self.verify_on_use = false;
    }
    pub(crate) fn begin_evaluation(&mut self) {
        self.filter.begin_evaluation();
    }
    pub(crate) fn capture_trial(&self) -> ZiTrial {
        ZiTrial {
            frozen: self.filter.definition_frozen,
            seen: self.filter.transient_seen,
            candidate: self.filter.candidate.clone(),
        }
    }
    pub(crate) fn restore_trial(&mut self, trial: &ZiTrial) {
        if !trial.frozen && self.filter.definition_frozen {
            self.reset();
        }
        self.filter.transient_seen = trial.seen;
        self.filter.candidate.clone_from(&trial.candidate);
    }
    pub(crate) fn validate_commit(&self, time: f64) -> Result<(), String> {
        self.filter
            .validate_commit(time)
            .map_err(|e| self.diagnostic(e))
    }
    pub(crate) fn commit(&mut self, time: f64) {
        self.filter.apply_validated_commit(time);
    }
    pub(crate) fn next_event_time(&self, time: f64) -> Result<Option<f64>, String> {
        self.filter
            .participates_in_transient_schedule()
            .then(|| {
                self.filter
                    .next_event_time(time)
                    .map_err(|e| self.diagnostic(e))
            })
            .transpose()
    }
    pub(crate) fn validate_checkpoint_ready(&self) -> Result<(), String> {
        self.filter
            .validate_checkpoint_ready()
            .map_err(|e| self.diagnostic(e))
    }
    fn diagnostic(&self, e: ZiFilterError) -> String {
        format!("zi site {}: {e}", self.layout.filter_id)
    }
    fn refuse(&self, ctx: &GeneratedEvalContext<'_>, e: ZiFilterError) -> f64 {
        let reason = match &e {
            ZiFilterError::InvalidDefinition(_) => {
                "invalid coefficients, period or transition (a direct contribution requires positive transition time)"
            }
            ZiFilterError::SingularDc => "undefined equilibrium at z=1",
            ZiFilterError::InvalidState(_) => {
                "incompatible sampled history or coefficient definition"
            }
            ZiFilterError::InvalidEvaluation(_) => {
                "invalid sample action or missed edge. Land on the next filter breakpoint"
            }
        };
        ctx.report_operator_error(
            "zi",
            self.layout.filter_id,
            reason,
            e.is_iterate_dependent(),
        )
    }
    fn definition_matches(&self, other: &ZiFilter) -> bool {
        let a = &self.filter;
        a.num.len() == other.num.len()
            && a.den.len() == other.den.len()
            && a.num
                .iter()
                .chain(&a.den)
                .chain([&a.period, &a.first_transition])
                .zip(
                    other
                        .num
                        .iter()
                        .chain(&other.den)
                        .chain([&other.period, &other.first_transition]),
                )
                .all(|(x, y)| x.to_bits() == y.to_bits())
    }

    /// Freeze lazily. The closure constructs the potentially large definition
    /// array only on the first pass or to verify a restored clock.
    fn resolve<const N: usize>(
        &self,
        definition: impl FnOnce() -> [f64; N],
    ) -> Result<Option<ZiFilter>, ZiFilterError> {
        if self.filter.definition_frozen && !self.verify_on_use {
            return Ok(None);
        }
        let filter = self.filter.frozen_definition(self.layout, &definition())?;
        if self.verify_on_use {
            if !self.definition_matches(&filter) {
                return Err(ZiFilterError::InvalidState(
                    "restored zi definition differs from the current instance".into(),
                ));
            }
            return Ok(None);
        }
        Ok(Some(filter))
    }

    /// A frozen evaluation can inspect a static DAE sample or H(1) without
    /// replacing an in-flight candidate. The same checked scalar action is
    /// used for a DC value and for each column of its Jacobian.
    pub fn observe<const DERIVATIVE: bool, const N: usize>(
        &self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        input: f64,
        transition: f64,
        definition: impl FnOnce() -> [f64; N],
    ) -> f64 {
        let result = self.resolve(definition).and_then(|temporary| {
            let filter = temporary.as_ref().unwrap_or(&self.filter);
            if !ctx.dynamic_operators_enabled() || ctx.analysis_tran() {
                let output = filter.static_dae_output(
                    input,
                    time,
                    transition,
                    self.layout.direct_assignment,
                )?;
                Ok(if DERIVATIVE { 0. } else { output })
            } else {
                filter.eval_derivative_with_constraint(
                    input,
                    time,
                    false,
                    transition,
                    self.layout.direct_assignment,
                )
            }
        });
        result.unwrap_or_else(|e| self.refuse(ctx, e))
    }

    pub fn evaluate<const DERIVATIVE: bool, const N: usize>(
        &mut self,
        ctx: &GeneratedEvalContext<'_>,
        time: f64,
        input: f64,
        transition: f64,
        definition: impl FnOnce() -> [f64; N],
    ) -> f64 {
        if !ctx.dynamic_operators_enabled() {
            return self.observe::<DERIVATIVE, N>(ctx, time, input, transition, definition);
        }
        match self.resolve(definition) {
            Ok(Some(filter)) => self.filter = filter,
            Ok(None) => self.verify_on_use = false,
            Err(e) => return self.refuse(ctx, e),
        }
        let result = if DERIVATIVE || !ctx.analysis_tran() {
            self.filter.eval_derivative_with_constraint(
                input,
                time,
                ctx.analysis_tran(),
                transition,
                self.layout.direct_assignment,
            )
        } else {
            self.filter.eval_with_transition_constraint(
                input,
                time,
                true,
                transition,
                self.layout.direct_assignment,
            )
        };
        result.unwrap_or_else(|e| self.refuse(ctx, e))
    }

    fn header(&self) -> [f64; 7] {
        let l = self.layout;
        [
            TAG,
            l.filter_id as f64,
            l.numerator.definition_len() as f64,
            f64::from(l.numerator.is_roots()),
            l.denominator.definition_len() as f64,
            f64::from(l.denominator.is_roots()),
            f64::from(l.direct_assignment),
        ]
    }
    pub(crate) fn write_accepted(&self, out: &mut Vec<f64>) {
        out.extend(self.header());
        let f = &self.filter;
        out.push(f64::from(f.definition_frozen));
        if !f.definition_frozen {
            return;
        }
        for data in [&f.num, &f.den, &f.x_hist, &f.y_hist] {
            out.extend_from_slice(data);
        }
        out.extend([
            f.period,
            f.first_transition,
            f.held,
            f.ramp_start_time,
            f.ramp_end_time,
            f.ramp_start_value,
        ]);
        write_u64(out, f.next_sample_index);
        out.push(f64::from(f.accepted_time.is_some()));
        if let Some(time) = f.accepted_time {
            out.push(time);
        }
        out.extend([f64::from(f.transient_active), f64::from(f.transient_seen)]);
    }
    pub(crate) fn read_accepted(&self, r: &mut Lanes<'_>) -> Result<Self, String> {
        for expected in self.header() {
            r.expect(expected, "zi layout")?;
        }
        let mut site = Self::new(self.layout)?;
        site.filter.step_floor = self.filter.step_floor;
        if !r.flag()? {
            return Ok(site);
        }
        let f = &mut site.filter;
        f.definition_frozen = true;
        for data in [&mut f.num, &mut f.den, &mut f.x_hist, &mut f.y_hist] {
            for x in data {
                *x = r.value()?;
            }
        }
        f.period = r.value()?;
        f.first_transition = r.value()?;
        f.held = r.value()?;
        f.ramp_start_time = r.value()?;
        f.ramp_end_time = r.value()?;
        f.ramp_start_value = r.value()?;
        f.next_sample_index = r.u64()?;
        f.accepted_time = if r.flag()? { Some(r.value()?) } else { None };
        f.transient_active = r.flag()?;
        f.transient_seen = r.flag()?;
        f.validate_integrity().map_err(|e| self.diagnostic(e))?;
        if self.filter.definition_frozen && !self.definition_matches(f) {
            return Err(format!(
                "zi site {} coefficient mismatch",
                self.layout.filter_id
            ));
        }
        site.verify_on_use = true;
        Ok(site)
    }
}

impl GeneratedFrequencyResponse for GeneratedZi {
    fn report_component_underflow(&self) -> bool {
        true
    }

    fn response_at(&self, omega: f64) -> Result<(f64, f64), &'static str> {
        self.response_at_hz(omega / std::f64::consts::TAU)
    }

    fn response_at_hz(&self, frequency: f64) -> Result<(f64, f64), &'static str> {
        self.filter
            .frequency_response_rectangular(frequency)
            .map_err(|_| "singular or unrepresentable zi response")
    }

    fn response_scaled_at(&self, omega: f64) -> Result<crate::arithmetic::Phasor, &'static str> {
        self.response_scaled_at_hz(omega / std::f64::consts::TAU)
    }

    fn response_scaled_at_hz(
        &self,
        frequency: f64,
    ) -> Result<crate::arithmetic::Phasor, &'static str> {
        self.filter
            .frequency_response_scaled(frequency)
            .map_err(|_| "singular or unrepresentable zi response")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_zi_preserves_small_components_for_later_gain() {
        let site = GeneratedZi {
            layout: ZiRuntimeLayout::unit_coefficients(0),
            filter: ZiFilter::new(vec![1e-200], vec![1e200], 1.).unwrap(),
            verify_on_use: false,
        };
        for response in [site.response_scaled_at(1.), site.response_scaled_at_hz(0.5)] {
            let value = response.unwrap().finish(1e250);
            assert!((value.re / 1e-150 - 1.).abs() < 2e-15);
            assert_eq!(value.im, 0.);
        }
        assert!(site.response_scaled_at(-1.).is_err());
    }
}
