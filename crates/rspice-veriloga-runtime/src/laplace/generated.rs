//! Fixed-width history and stamping interface for offline Laplace sites.
//! Model matrices are immutable and excluded from both snapshot formats.

use super::{LaplaceError, StateSpaceFilter};
use crate::{GeneratedDdtCoefficients, GeneratedEvalContext};

// The envelope fixes the order of all families and the number of operators.
// Keep the family, slot and realization width inside every record as well.
const LAPLACE_TAG: f64 = 1.0;

#[derive(Debug, Clone)]
pub struct GeneratedLaplace {
    filter: StateSpaceFilter,
    work: super::RealSolve,
    slot: usize,
    dc_gain: f64,
    // A fixed transfer depends only on the companion rule, not the input
    // or accepted history. Keep the action across Newton passes.
    rule_gain: Option<(GeneratedDdtCoefficients, f64)>,
    // The generated code owns these static arrays. Retain their exact
    // unnormalized values for direct checkpoint validation.
    numerator: &'static [f64],
    denominator: &'static [f64],
}

impl GeneratedLaplace {
    /// Coefficients in the descending order used by StateSpaceFilter.
    pub fn new(
        slot: usize,
        numerator: &'static [f64],
        denominator: &'static [f64],
    ) -> Result<Self, String> {
        let build = || -> Result<Self, LaplaceError> {
            let filter = StateSpaceFilter::from_transfer_function(numerator, denominator)?;
            let dc_gain = filter.dc_output(1.0)?;
            Ok(Self {
                work: super::RealSolve::new(filter.order),
                filter,
                slot,
                dc_gain,
                rule_gain: None,
                numerator,
                denominator,
            })
        };
        build().map_err(|e| format!("laplace site {slot}: {e}"))
    }

    /// The optional fourth argument controls the dynamic output Cx. The
    /// parameter and nature pass has already frozen a finite positive value.
    pub fn with_abstol(mut self, abstol: f64) -> Self {
        self.filter.set_output_abstol(Some(abstol));
        self
    }

    pub fn truncation_limit(
        &self,
        rule: GeneratedDdtCoefficients,
        dt: f64,
        previous_dt: f64,
        reltol: f64,
    ) -> Option<f64> {
        self.filter.truncation_limit(rule, dt, previous_dt, reltol)
    }

    pub fn begin_evaluation(&mut self) {
        self.filter.begin_evaluation();
    }

    pub fn reset(&mut self) {
        self.filter.reset();
    }

    pub fn validate_commit(&self) -> Result<(), String> {
        self.filter
            .validate_commit()
            .map_err(|e| format!("laplace site {}: {e}", self.slot))
    }

    pub fn commit(&mut self) {
        self.filter.commit();
    }

    pub fn promote_operating_point_candidate(&mut self) {
        self.filter.promote_operating_point_candidate();
    }

    fn refuse(&self, ctx: &GeneratedEvalContext<'_>, e: LaplaceError) -> f64 {
        let reason = match e {
            LaplaceError::InvalidDefinition(_) => "invalid transfer function",
            LaplaceError::SingularSystem(_) => "singular filter system",
            LaplaceError::InvalidEvaluation(_) => "non-finite or unrepresentable filter action",
        };
        ctx.report_operator_error("laplace", self.slot, reason, e.is_iterate_dependent())
    }

    /// A DC solve seeds history, while a frozen read must leave the solver's
    /// retained candidate intact.
    pub fn evaluate(
        &mut self,
        ctx: &GeneratedEvalContext<'_>,
        rule: GeneratedDdtCoefficients,
        input: f64,
    ) -> f64 {
        let result = if !ctx.dynamic_operators_enabled() {
            self.filter.static_dae_output(input)
        } else if !ctx.analysis_tran() {
            self.filter.dc_output(input)
        } else if rule.active {
            self.filter.step_using(input, rule, &mut self.work)
        } else {
            self.filter.dc_candidate_using(input, &mut self.work)
        };
        result.unwrap_or_else(|e| self.refuse(ctx, e))
    }

    /// Read-only small-signal inputs and output queries share the exact
    /// equilibrium action, including range-protected multiplication.
    pub fn observe(&self, ctx: &GeneratedEvalContext<'_>, input: f64) -> f64 {
        self.filter
            .dc_output(input)
            .unwrap_or_else(|e| self.refuse(ctx, e))
    }

    /// All columns of the Newton Jacobian share this input action.
    pub fn gain(&mut self, ctx: &GeneratedEvalContext<'_>, rule: GeneratedDdtCoefficients) -> f64 {
        if !ctx.dynamic_operators_enabled() {
            return self.filter.d;
        }
        if !rule.active || !ctx.analysis_tran() {
            return self.dc_gain;
        }
        if let Some((cached, gain)) = self.rule_gain
            && cached == rule
        {
            return gain;
        }
        match self.filter.gain_using(rule, &mut self.work) {
            Ok(gain) => {
                self.rule_gain = Some((rule, gain));
                gain
            }
            Err(e) => self.refuse(ctx, e),
        }
    }
    pub fn dc_gain(&self) -> f64 {
        self.dc_gain
    }
    pub fn response(&self, omega: f64) -> Result<(f64, f64), LaplaceError> {
        self.filter.transfer_at(omega)
    }

    /// Mutable trial and accepted values only, using the host's existing
    /// contiguous rollback workspace. Sizes are fixed by the generated model.
    pub fn capture_rollback(&self, values: &mut Vec<f64>, flags: &mut Vec<bool>) {
        let f = &self.filter;
        for part in [
            &f.state,
            &f.state_derivative,
            &f.state_prev,
            &f.state_older,
            &f.derivative_prev,
        ] {
            values.extend_from_slice(part);
        }
        flags.extend([f.candidate_valid, f.candidate_seeds_history]);
    }
    pub fn restore_rollback(&mut self, values: &mut &[f64], flags: &mut &[bool]) {
        let f = &mut self.filter;
        for part in [
            &mut f.state,
            &mut f.state_derivative,
            &mut f.state_prev,
            &mut f.state_older,
            &mut f.derivative_prev,
        ] {
            let (data, remaining) = values.split_at(f.order);
            part.copy_from_slice(data);
            *values = remaining;
        }
        f.candidate_valid = flags[0];
        f.candidate_seeds_history = flags[1];
        *flags = &flags[2..];
    }

    pub fn validate_checkpoint_ready(&self) -> Result<(), String> {
        self.filter
            .validate_checkpoint_ready()
            .map_err(|e| format!("laplace site {}: {e}", self.slot))
    }

    fn header(&self) -> [f64; 6] {
        [
            LAPLACE_TAG,
            self.slot as f64,
            self.filter.order as f64,
            self.numerator.len() as f64,
            self.denominator.len() as f64,
            self.filter.output_abstol().unwrap_or(0.),
        ]
    }
    fn definition_width(&self) -> usize {
        self.header().len() + self.numerator.len() + self.denominator.len()
    }
    pub fn write_accepted(&self, out: &mut Vec<f64>) {
        let f = &self.filter;
        out.extend(self.header());
        out.extend_from_slice(self.numerator);
        out.extend_from_slice(self.denominator);
        out.extend_from_slice(&f.state_prev);
        out.extend_from_slice(&f.state_older);
        out.extend_from_slice(&f.derivative_prev);
    }

    /// Validate the entire envelope before restoring any site.
    pub fn check_accepted(&self, lanes: &mut &[f64]) -> Result<(), String> {
        let width = self.definition_width() + 3 * self.filter.order;
        let Some((record, tail)) = lanes.split_at_checked(width) else {
            return Err(format!(
                "laplace site {}: truncated accepted history",
                self.slot
            ));
        };
        let different_definition = self
            .header()
            .iter()
            .chain(self.numerator)
            .chain(self.denominator)
            .zip(record)
            .any(|(a, b)| a.to_bits() != b.to_bits());
        if different_definition
            || record[self.definition_width()..]
                .iter()
                .any(|v| !v.is_finite())
        {
            return Err(format!(
                "laplace site {}: incompatible accepted history",
                self.slot
            ));
        }
        *lanes = tail;
        Ok(())
    }

    pub fn restore_accepted(&mut self, lanes: &mut &[f64]) -> Result<(), String> {
        let record = *lanes;
        self.check_accepted(lanes)?;
        let record = &record[self.definition_width()..];
        let f = &mut self.filter;
        for (i, part) in [
            &mut f.state_prev,
            &mut f.state_older,
            &mut f.derivative_prev,
        ]
        .into_iter()
        .enumerate()
        {
            part.copy_from_slice(&record[i * f.order..(i + 1) * f.order]);
        }
        f.state.copy_from_slice(&f.state_prev);
        f.state_derivative.copy_from_slice(&f.derivative_prev);
        self.begin_evaluation();
        Ok(())
    }
}

impl crate::GeneratedFrequencyResponse for GeneratedLaplace {
    fn report_component_underflow(&self) -> bool {
        true
    }

    fn response_at(&self, omega: f64) -> Result<(f64, f64), &'static str> {
        self.response(omega)
            .map_err(|_| "singular or unrepresentable laplace response")
    }

    fn response_at_hz(&self, frequency: f64) -> Result<(f64, f64), &'static str> {
        self.filter
            .frequency_response_rectangular(frequency)
            .map_err(|_| "singular or unrepresentable laplace response")
    }

    fn response_scaled_at(&self, omega: f64) -> Result<crate::arithmetic::Phasor, &'static str> {
        self.filter
            .transfer_at_scaled(omega)
            .map_err(|_| "singular or unrepresentable laplace response")
    }

    fn response_scaled_at_hz(
        &self,
        frequency: f64,
    ) -> Result<crate::arithmetic::Phasor, &'static str> {
        self.filter
            .frequency_response_scaled(frequency)
            .map_err(|_| "singular or unrepresentable laplace response")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GeneratedAnalysisKind;

    #[test]
    fn generated_laplace_preserves_small_components_for_later_gain() {
        use crate::GeneratedFrequencyResponse;
        let site = GeneratedLaplace::new(0, &[1.], &[1., 1.]).unwrap();
        // 1/(1+s) has a real component of order 1e-400 here.
        for sign in [-1., 1.] {
            let value = site.response_scaled_at(sign * 1e200).unwrap().finish(1e200);
            assert!((value.re / 1e-200 - 1.).abs() < 2e-15);
            assert!((value.im + sign).abs() < 2e-15);
        }
        let value = site.response_scaled_at_hz(1e200).unwrap().finish(1e200);
        let tau = std::f64::consts::TAU;
        assert!((value.re / (1e-200 / (tau * tau)) - 1.).abs() < 2e-15);
        assert!((value.im + 1. / tau).abs() < 2e-15);
    }

    #[test]
    fn laplace_rejection_rollback_and_checkpoint_resume() {
        let make = || GeneratedLaplace::new(2, &[1.0], &[1.0, 1.0]).unwrap();
        let mut filter = make();
        let ctx =
            GeneratedEvalContext::with_analysis(&[0.0], 300.15, 1, GeneratedAnalysisKind::Tran);
        let inactive = GeneratedDdtCoefficients::inactive();
        let step = GeneratedDdtCoefficients::backward_euler(1.0).unwrap();
        // An ordinary DC sweep never installs a transient startup history,
        // even when the caller still has coefficients from the last step.
        let dc = GeneratedEvalContext::with_analysis(&[0.0], 300.15, 1, GeneratedAnalysisKind::Dc);
        assert_eq!(filter.evaluate(&dc, step, 4.), 4.);
        assert_eq!(filter.gain(&dc, step), 1.);
        filter.validate_checkpoint_ready().unwrap();
        filter.commit();
        assert_eq!(filter.evaluate(&ctx, step, 4.), 2.);
        filter.begin_evaluation();
        assert_eq!(filter.evaluate(&ctx, inactive, 1.0), 1.0);
        filter.promote_operating_point_candidate();
        assert_eq!(filter.evaluate(&ctx, step, 3.0), 2.0);
        assert_eq!(filter.gain(&ctx, step), 0.5);
        let changed = GeneratedDdtCoefficients::backward_euler(0.5).unwrap();
        assert_eq!(filter.gain(&ctx, changed), 1.0 / 3.0);
        let trap = GeneratedDdtCoefficients::from_companion_values(2.0, 2.0, 0.0, false, true, 0.5)
            .unwrap();
        assert_eq!(filter.gain(&ctx, trap), 0.2);
        assert_eq!(filter.gain(&ctx, step), 0.5);
        assert!(filter.validate_checkpoint_ready().is_err());
        let (mut v, mut f) = (Vec::new(), Vec::new());
        filter.capture_rollback(&mut v, &mut f);
        filter.begin_evaluation();
        assert_eq!(filter.evaluate(&ctx, step, 7.0), 4.0);
        let (mut values, mut flags) = (v.as_slice(), f.as_slice());
        filter.restore_rollback(&mut values, &mut flags);
        assert!(values.is_empty() && flags.is_empty());
        filter.validate_commit().unwrap();
        filter.commit();
        filter.validate_checkpoint_ready().unwrap();
        let mut lanes = Vec::new();
        filter.write_accepted(&mut lanes);
        let mut changed = GeneratedLaplace::new(2, &[1.0], &[0.5, 1.0]).unwrap();
        assert!(changed.restore_accepted(&mut lanes.as_slice()).is_err());
        let mut resumed = make();
        for i in 0..lanes.len() {
            let mut invalid = lanes.clone();
            invalid[i] = if i < 3 { 9.0 } else { f64::NAN };
            assert!(resumed.restore_accepted(&mut invalid.as_slice()).is_err());
            assert!(resumed.restore_accepted(&mut &lanes[..i]).is_err());
        }
        resumed.restore_accepted(&mut lanes.as_slice()).unwrap();
        for site in [&mut filter, &mut resumed] {
            assert_eq!(site.evaluate(&ctx, step, 4.0), 3.0);
            assert_eq!(site.response(1.0).unwrap(), (0.5, -0.5));
        }
        assert!(!ctx.evaluation_failed());
        assert_eq!(filter.evaluate(&ctx, step, f64::NAN), 0.0);
        assert!(matches!(
            ctx.take_evaluation_error(),
            Some(crate::GeneratedEvaluationError::Operator {
                slot: 2,
                iterate_dependent: true,
                ..
            })
        ));
    }
}
