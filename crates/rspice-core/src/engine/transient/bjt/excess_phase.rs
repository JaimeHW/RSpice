//! The excess phase of a Gummel-Poon transistor in a transient.
//!
//! PTF holds back the forward transport current F. In time it is the network
//! of Weil and McNamee that VBIC's TD also has, with `T = PTF*pi/180*TF`:
//!
//! ```text
//! T * x1' = F - x2        (T / 3) * x2' = x1 - x2        x2 / F = 1 / (1 + s*T + (s*T)^2 / 3)
//! ```
//!
//! The network sees the circuit through F alone, so it needs no unknown of the
//! matrix: a step takes F as a straight line in time and advances both states
//! by the exact solution for that line.

/// The accepted network of one transistor. A trial step reads it and never
/// changes it; only an accepted step replaces it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::engine::transient) struct ExcessPhaseState {
    pub time: f64,
    /// The network's time constant T.
    pub delay: f64,
    /// F as the next step leaves it.
    pub input: f64,
    /// x1 and x2, in amperes.
    pub states: [f64; 2],
    /// The accepted step before this one and the F it started from, or zero
    /// where no step leads to `input` smoothly.
    pub previous_dt: f64,
    pub previous_input: f64,
}

/// What a trial step to a given F leaves the collector with.
pub(in crate::engine::transient) struct ExcessPhaseStep {
    pub states: [f64; 2],
    /// x2 - F at the end of the step: what the network adds to the transport
    /// current the device already carries.
    pub correction: f64,
    /// The derivative of `correction` with respect to that F.
    pub correction_slope: f64,
}

impl ExcessPhaseState {
    /// A network at rest at `time` with a steady F behind it.
    pub(in crate::engine::transient) fn at_rest(
        time: f64,
        delay: f64,
        input: f64,
    ) -> Result<Self, String> {
        let state = Self {
            time,
            delay,
            input,
            states: [input; 2],
            previous_dt: 0.0,
            previous_input: 0.0,
        };
        state.validate()?;
        Ok(state)
    }

    pub(in crate::engine::transient) fn validate(&self) -> Result<(), String> {
        let values = [
            self.time,
            self.delay,
            self.input,
            self.states[0],
            self.states[1],
            self.previous_dt,
            self.previous_input,
        ];
        if !values.iter().all(|value| value.is_finite())
            || self.time < 0.0
            || self.delay <= 0.0
            || self.previous_dt < 0.0
            || self.previous_dt > self.time
            || (self.previous_dt == 0.0 && self.previous_input != 0.0)
        {
            return Err("the accepted excess-phase state is not valid".into());
        }
        Ok(())
    }

    /// The step to `time` that ends at `input`.
    ///
    /// With `a` the step in units of T, `d` the states less the F they start
    /// from, `M = [[0, -1], [3, -3]]` and `E = exp(a*M)`, the states less the
    /// F they end at are `E*d - dF*v`, where `v = (1/a)*(1 - E)*[2/3, 1]` is
    /// the lag behind a ramp of unit height. A steady F therefore holds
    /// settled states to the last bit. At `a = 0` the states stay and only F
    /// moves.
    pub(in crate::engine::transient) fn step(
        &self,
        time: f64,
        input: f64,
    ) -> Result<ExcessPhaseStep, String> {
        const OMEGA: f64 = 0.866_025_403_784_438_6;
        let a = (time - self.time) / self.delay;
        if a.is_nan() || a < 0.0 || !input.is_finite() {
            return Err("an excess-phase step needs a finite current and a later time".into());
        }
        let rise = input - self.input;
        let [d1, d2] = self.states.map(|state| state - self.input);
        // By then the start has decayed below 1e-32 of what it was.
        let (settled, lag) = if a > 50.0 {
            ([0.0; 2], [2.0 / (3.0 * a), 1.0 / a])
        } else {
            let decay = (-1.5 * a).exp();
            let (sin, cos) = (OMEGA * a).sin_cos();
            let (even, odd) = (decay * cos, decay * sin / OMEGA);
            let settled = [
                even * d1 + odd * (1.5 * d1 - d2),
                even * d2 + odd * (3.0 * d1 - 1.5 * d2),
            ];
            // 1 - decay*cos without the subtraction that loses a short step.
            let half = (0.5 * OMEGA * a).sin();
            let gone = 2.0 * half * half - (-1.5 * a).exp_m1() * cos;
            let lag = if a > 0.0 {
                [2.0 * gone / (3.0 * a), (gone - 0.5 * odd) / a]
            } else {
                [1.0; 2]
            };
            (settled, lag)
        };
        let offset = [settled[0] - lag[0] * rise, settled[1] - lag[1] * rise];
        let states = offset.map(|offset| input + offset);
        if !states.iter().chain(&offset).all(|value| value.is_finite()) {
            return Err("an excess-phase current is too large to represent".into());
        }
        Ok(ExcessPhaseStep {
            states,
            correction: offset[1],
            correction_slope: -lag[1],
        })
    }

    /// This network after the accepted step to `time` that ended at `input`.
    pub(in crate::engine::transient) fn advanced(
        &self,
        time: f64,
        input: f64,
    ) -> Result<Self, String> {
        let next = Self {
            time,
            delay: self.delay,
            input,
            states: self.step(time, input)?.states,
            previous_dt: time - self.time,
            previous_input: self.input,
        };
        next.validate()?;
        Ok(next)
    }

    /// This network with F jumping to `input` at its time. The states keep
    /// their values, and what F did before says nothing about the next step.
    pub(in crate::engine::transient) fn after_jump(&self, input: f64) -> Self {
        Self {
            input,
            previous_dt: 0.0,
            previous_input: 0.0,
            ..*self
        }
    }

    /// The rate of the delayed current x2, in amperes per second.
    pub(in crate::engine::transient) fn output_rate(&self) -> f64 {
        3.0 * (self.states[0] - self.states[1]) / self.delay
    }

    /// The error the step to `time` makes in the states by taking F for a
    /// straight line, in amperes. None before a second step gives F a
    /// curvature.
    ///
    /// F leaves the line by `F''/2 * s*(h - s)`. Each state weighs that by
    /// its response to an impulse, which never exceeds 1/T and whose first
    /// moment is T within 5 %, so the error of a state is at most
    /// `F''/2 * h * min(h^2 / (6*T), T)` within the same 5 %.
    fn straight_line_error(&self, time: f64, input: f64) -> Option<f64> {
        if self.previous_dt == 0.0 {
            return None;
        }
        let dt = time - self.time;
        let a = dt / self.delay;
        let bend =
            (input - self.input) - (self.input - self.previous_input) * (dt / self.previous_dt);
        let short = (a * a / 6.0).min(1.0);
        Some((bend * (self.delay / (dt + self.previous_dt)) * short).abs())
    }

    /// The step, in units of the proposed one to `time`, whose
    /// [`Self::straight_line_error`] is `tolerance`.
    pub(in crate::engine::transient) fn straight_line_scale(
        &self,
        time: f64,
        input: f64,
        tolerance: f64,
    ) -> Option<f64> {
        let error = self.straight_line_error(time, input)?;
        if error == 0.0 {
            return Some(f64::INFINITY);
        }
        // The error grows as h^3 below h = sqrt(6)*T and as h above it.
        let a = (time - self.time) / self.delay;
        let short = (a * a / 6.0).min(1.0);
        let knee = 6.0_f64.sqrt() / a;
        let linear = short * (tolerance / error);
        Some(if linear > knee {
            linear
        } else {
            (linear * knee * knee).cbrt()
        })
    }
}

#[cfg(test)]
pub(super) mod tests;
