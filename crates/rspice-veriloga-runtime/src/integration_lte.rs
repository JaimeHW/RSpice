//! Local truncation estimates in the units of the optional VAMS operator
//! tolerances. Shared by the compiled, interpreted and generated devices.

use super::GeneratedDdtCoefficients;

/// Extra accepted data of one explicitly controlled integration site.
/// A derivative needs a third old charge. An integral needs a second old
/// input. Neither can be recovered reliably from the output, particularly
/// after wrapping or when integrating a small signal on top of a large IC.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IntegrationHistory {
    pub previous_dt: f64,
    pub older_dt: f64,
    pub sample: f64,
}

/// Estimated absolute local error and the width the controller would choose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IntegrationEstimate {
    pub error: f64,
    pub limit: f64,
}

/// The bound that controls one trial, with enough detail to explain why
/// the trial could not be accepted under its requested error budget.
#[derive(Debug, Clone, Copy)]
pub struct IntegrationBound {
    pub operator: &'static str,
    pub slot: usize,
    pub tolerance: f64,
    pub estimate: IntegrationEstimate,
}

impl std::fmt::Display for IntegrationBound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} slot {} tolerance {:e}, estimated {} error {:e}, suggested step {:e} s",
            self.operator,
            self.slot,
            self.tolerance,
            if self.operator == "ddt" {
                "output"
            } else {
                "input"
            },
            self.estimate.error,
            self.estimate.limit
        )
    }
}

/// Trial samples read from existing candidate and accepted state. A reset
/// invalidates the smooth interval. When released, the first sample starts
/// a fresh input history without using the value held during the reset.
#[derive(Clone, Copy, Debug)]
pub enum IntegrationSample {
    Derivative([f64; 3]),
    Integral([f64; 2]),
    Resettable([f64; 2]),
}

impl IntegrationHistory {
    pub fn estimate(
        self,
        sample: IntegrationSample,
        rule: GeneratedDdtCoefficients,
        dt: f64,
        tolerance: f64,
    ) -> Option<IntegrationEstimate> {
        match sample {
            IntegrationSample::Derivative(values) => self.ddt(rule, dt, values, tolerance),
            IntegrationSample::Resettable(_) if self.previous_dt == 0.0 => None,
            IntegrationSample::Integral(inputs) | IntegrationSample::Resettable(inputs) => {
                self.idt(rule, dt, inputs, tolerance)
            }
        }
    }

    pub fn accept_sample(&mut self, sample: Option<IntegrationSample>, dt: f64) {
        let retired = match sample {
            Some(IntegrationSample::Derivative(values)) => values[2],
            Some(IntegrationSample::Resettable(inputs)) if self.previous_dt == 0.0 => inputs[0],
            Some(IntegrationSample::Integral(inputs) | IntegrationSample::Resettable(inputs)) => {
                inputs[1]
            }
            None => {
                *self = Self::default();
                return;
            }
        };
        self.accept(dt, retired);
    }

    pub fn valid(self) -> bool {
        self.previous_dt.is_finite()
            && self.previous_dt >= 0.0
            && self.older_dt.is_finite()
            && self.older_dt >= 0.0
            && self.sample.is_finite()
    }

    /// Save the sample the ordinary state rotation is about to retire.
    pub fn accept(&mut self, dt: f64, sample: f64) {
        self.older_dt = self.previous_dt;
        self.previous_dt = dt;
        self.sample = sample;
    }

    /// Estimate the error of the companion rate by differencing the input,
    /// independently of any alternating trapezoidal error in previous rates.
    pub fn ddt(
        self,
        rule: GeneratedDdtCoefficients,
        h: f64,
        [now, previous, older]: [f64; 3],
        abstol: f64,
    ) -> Option<IntegrationEstimate> {
        let p = self.previous_dt;
        if !rule.active || h <= 0.0 || p <= 0.0 {
            return None;
        }
        let slope = |a: f64, b: f64, dt: f64| {
            let d = a - b;
            if d.is_finite() {
                d / dt
            } else {
                a / dt - b / dt
            }
        };
        let s0 = slope(now, previous, h);
        let s1 = slope(previous, older, p);
        let delta = s0 - s1;
        // h times the second divided difference estimates h q'' / 2.
        let first = (h / (h + p) * delta).abs();
        let pp = self.older_dt;
        let w = rule.previous_derivative_scale;
        let gear = rule.older_value_scale != 0.0;
        if pp <= 0.0 || (!gear && w == 0.0) {
            return estimate(h, abstol, first, false);
        }
        // h(h+p) times the third divided difference is the BDF2 rate
        // defect. Trapezoidal's coefficient is h² instead. The blended
        // companion uses their weighted mean, with w the trapezoidal part.
        let s2 = slope(older, self.sample, pp);
        let third = h / (h + p + pp) * (delta - (h + p) / (p + pp) * (s1 - s2));
        let (be, second) = weights(w, gear, h, p);
        estimate(h, abstol, be * first + second * third.abs(), be == 0.0)
    }

    /// Estimate the integral error divided by h, in units of the integrand.
    /// This also applies to idtmod. The input is continuous across a wrap
    /// even when two adjacent reported phases are nearly a period apart.
    pub fn idt(
        self,
        rule: GeneratedDdtCoefficients,
        h: f64,
        [now, previous]: [f64; 2],
        abstol: f64,
    ) -> Option<IntegrationEstimate> {
        if !rule.active || h <= 0.0 {
            return None;
        }
        let p = self.previous_dt;
        let w = rule.previous_derivative_scale;
        let gear = rule.older_value_scale != 0.0;
        let delta = now - previous;
        let first = 0.5 * delta.abs();
        if p <= 0.0 || (!gear && w == 0.0) {
            return estimate(h, abstol, first, false);
        }
        // The second divided difference of the input is y'''/2.
        // Divide the derivative residual by a0 to recover integral error,
        // then divide by h. For pure trapezoidal this gives h² y''' / 12.
        let third = (delta - h / p * (previous - self.sample)) / 3.0;
        let (be, second) = weights(w, gear, h, p);
        let error = (be * first + second * third.abs()) / (h * rule.derivative_scale);
        estimate(h, abstol, error, be == 0.0)
    }
}

fn weights(w: f64, gear: bool, h: f64, p: f64) -> (f64, f64) {
    let trap = w * (h / (h + p));
    if gear {
        (0.0, (1.0 - w + trap).abs())
    } else {
        ((1.0 - w).abs(), trap.abs())
    }
}

fn estimate(h: f64, abstol: f64, error: f64, quadratic: bool) -> Option<IntegrationEstimate> {
    if error == 0.0 {
        return None;
    }
    let ratio = abstol / error;
    let factor = if quadratic { ratio.sqrt() } else { ratio };
    // The transient host retries a bound at or below 90% of this width.
    let limit = h * (0.9 * factor).max(0.1);
    Some(IntegrationEstimate { error, limit })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unequal_width_derivative_and_integral_errors_have_rate_units() {
        // Ending at zero, h = 1/4, p = 1/2, pp = 1. Exact local
        // companion defects from t³ (ddt) and t² (integrand).
        let h = 0.25;
        let p = 0.5;
        for (a0, a1, a2, w, expected_ddt, expected_idt) in [
            (8.0, 8.0, 0.0, 1.0, 1.0 / 16., 1.0 / 96.),
            (16. / 3., 6., -2. / 3., 0., 3.0 / 16., 3.0 / 64.),
            (20. / 3., 7., -1. / 3., 0.5, 2.0 / 16., 1.0 / 40.),
        ] {
            let rule = GeneratedDdtCoefficients {
                active: true,
                derivative_scale: a0,
                previous_value_scale: a1,
                older_value_scale: a2,
                previous_derivative_scale: w,
            };
            let mut history = IntegrationHistory {
                previous_dt: p,
                older_dt: 1.0,
                sample: -343. / 64.,
            };
            let ddt = history
                .ddt(rule, h, [0., -1. / 64., -27. / 64.], expected_ddt / 4.)
                .unwrap();
            assert!((ddt.error - expected_ddt).abs() < 1e-15, "{ddt:?}");
            assert!((ddt.limit - 0.45 * h).abs() < 1e-15, "{ddt:?}");
            history.sample = 9. / 16.;
            let idt = history
                .idt(rule, h, [0., 1. / 16.], expected_idt / 4.)
                .unwrap();
            assert!((idt.error - expected_idt).abs() < 1e-15, "{idt:?}");
            assert!((idt.limit - 0.45 * h).abs() < 1e-15, "{idt:?}");
        }
        let be = GeneratedDdtCoefficients {
            active: true,
            derivative_scale: 4.,
            previous_value_scale: 4.,
            older_value_scale: 0.,
            previous_derivative_scale: 0.,
        };
        let history = IntegrationHistory {
            previous_dt: p,
            older_dt: 0.,
            sample: 0.,
        };
        let ddt = history
            .ddt(be, h, [0., 1. / 16., 9. / 16.], h / 2.)
            .unwrap();
        assert_eq!(ddt.error, h);
        assert_eq!(ddt.limit, 0.45 * h);
        let idt = history.idt(be, h, [0., -h], h / 4.).unwrap();
        assert_eq!(idt.error, h / 2.);
        assert_eq!(idt.limit, 0.45 * h);
        assert_eq!(history.ddt(be, h, [0., -0.25, -0.75], 1e-40), None);
        assert_eq!(history.idt(be, h, [1e20, 1e20], 1e-40), None);
    }
}
