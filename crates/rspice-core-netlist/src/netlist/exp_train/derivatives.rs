//! Regular derivatives on either side of EXP corners. Charge impulses from
//! ideal steps belong to the event equations, separately from these tails.

use super::{DecayGroup, ExpTrain, ExpTrainDialect, Value};
use crate::netlist::ExpTimingRule;
use rspice_veriloga_runtime::arithmetic::ScaledValue as S;

// A step's nth derivative is the remaining decay divided by tau^n, with
// alternating sign. Apply that sign and the voltage/current span only once.
fn finish([low, high]: [Value; 2], weight: S, order: u32) -> Option<Value> {
    let span = S::new(high).plus(S::new(-low));
    let value = span.multiply(weight).binary64();
    value.is_finite().then_some(if order.is_multiple_of(2) {
        -value
    } else {
        value
    })
}

fn decay(log: Value, tau: Value, order: u32) -> S {
    if tau == 0.0 {
        S::new(0.0)
    } else if log.abs() < 700.0 {
        S::new(log.exp()).divide(S::new(tau).powu(order))
    } else {
        // The decay alone may underflow even when the derivative is large.
        // Scale the nth root before taking its power.
        let root = S::new((0.25 * log / Value::from(order)).exp()).powu(4);
        root.divide(S::new(tau)).powu(order)
    }
}

fn difference([a, b]: [Value; 2], [tau1, tau2]: [Value; 2], log_gap: Value, order: u32) -> S {
    let dt = tau2 - tau1;
    if tau1 > 0.0 && dt.abs() <= 0.25 * tau1 && a.is_finite() && b.is_finite() {
        // The difference of two nearly identical scaled decays depends on
        // their log ratio, including the nth powers of the time constants.
        let gap = if log_gap.is_finite() { log_gap } else { a - b };
        let ratio = Value::from(order).mul_add((dt / tau1).ln_1p(), gap);
        if ratio > 0.0 {
            decay(a, tau1, order).multiply(S::new(-(-ratio).exp_m1()))
        } else {
            decay(b, tau2, order).multiply(S::new(ratio.exp_m1()))
        }
    } else {
        decay(a, tau1, order).plus(decay(b, tau2, order).negated())
    }
}

fn pulse(
    [td1, tau1, td2, tau2]: [Value; 4],
    time: Value,
    [rise, fall]: [bool; 2],
    order: u32,
) -> S {
    let exponent = |td: Value, tau: Value| {
        let age = time - td;
        if age.is_infinite() && td.is_finite() {
            td / tau - time / tau
        } else {
            -age.max(0.0) / tau
        }
    };
    match (rise && tau1 != 0.0, fall && tau2 != 0.0) {
        (false, false) => S::new(0.0),
        (true, false) => decay(exponent(td1, tau1), tau1, order),
        (false, true) => decay(exponent(td2, tau2), tau2, order).negated(),
        (true, true) => {
            let logs = [exponent(td1, tau1), exponent(td2, tau2)];
            // Preserve an onset gap lost when forming the two ages.
            let gap = ((tau1 - tau2) / tau2).mul_add((time - td2).max(0.0), td1 - td2) / tau1;
            difference(logs, [tau1, tau2], gap, order)
        }
    }
}

impl ExpTimingRule {
    /// One-sided regular derivative of a six-field EXP with resolved timing.
    #[doc(hidden)]
    pub fn higher_derivative(
        self,
        levels: [Value; 2],
        timing: [Value; 4],
        time: Value,
        left: bool,
        order: usize,
    ) -> Option<Value> {
        let order = u32::try_from(order).ok().filter(|n| *n >= 2)?;
        let [td1, _, td2, _] = timing;
        let active = |td| time > td || (!left && time == td);
        if !active(self.first_edge(td1, td2)) {
            return Some(0.0);
        }
        let weight = pulse(timing, time, [active(td1), active(td2)], order);
        finish(levels, weight, order)
    }
}

impl ExpTrain {
    /// One-sided regular derivative of a repeating EXP at a physical clock.
    #[doc(hidden)]
    pub fn higher_derivative(&self, time: Value, left: bool, order: usize) -> Option<Value> {
        let order = u32::try_from(order).ok().filter(|n| *n >= 2)?;
        let active = self.effective_playback(time);
        active
            .as_ref()
            .unwrap_or(self)
            .scaled_derivative(time, left, order)
    }

    pub(super) fn scaled_derivative(&self, time: Value, left: bool, order: u32) -> Option<Value> {
        let weight = match self.dialect {
            ExpTrainDialect::Qspice => {
                let Some(phase) = self.qspice_elapsed(time, super::SampleSide::limit(left)) else {
                    return Some(0.0);
                };
                let term = |t: &Self| {
                    pulse(
                        [0.0, t.tau1, t.td2, t.tau2],
                        phase.age,
                        [true, phase.falling],
                        order,
                    )
                };
                if phase.quartered {
                    term(&self.quarter_clock()).multiply(S::new(0.25).powu(order))
                } else {
                    term(self)
                }
            }
            ExpTrainDialect::Ltspice if self.large_ltspice_clock(time) => self
                .quarter_clock()
                .ltspice_derivative(time * 0.25, left, order)
                .multiply(S::new(0.25).powu(order)),
            ExpTrainDialect::Ltspice => self.ltspice_derivative(time, left, order),
        };
        finish([self.v1, self.v2], weight, order)
    }

    fn ltspice_derivative(&self, time: Value, left: bool, order: u32) -> S {
        // Include settled tails too: division by tau^n can make derivatives
        // significant long after a step's value has rounded to its plateau.
        let mut total = S::new(0.0);
        let mut accumulate = |scale, group| {
            let term = match group {
                DecayGroup::Both { logs, delta, .. } => {
                    difference(logs, [self.tau1.max(0.0), self.tau2.max(0.0)], delta, order)
                }
                DecayGroup::One { log, tau } => decay(log, tau.max(0.0), order),
            };
            total = total.plus(term.multiply(S::new(scale)));
        };
        self.visit_ltspice_groups(self.grid(), time, left, &mut accumulate);
        if let Some(spacing) = self.short_gap()
            && let Some(gap) = self.active_gap(time, left, spacing)
        {
            self.visit_ltspice_groups(gap.grid, time, left, accumulate);
        }
        total
    }
}
