//! Finds the alternating mode of the trapezoidal differentiator in the
//! accepted history of a `ddt`. It reads that history and changes none of it.

use super::{CheckpointWordDecoder, CheckpointWordEncoder, DynamicChargeRotation};
use crate::vm::IntegrationCoefficients;

/// Extra accepted history behind a runtime device's ddt companions.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DdtHistory {
    pub(super) intervals: [f64; 2],
    pub(super) sites: Vec<DdtSite>,
}

/// What one `ddt` keeps beside the accepted companion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DdtSite {
    /// The charge three accepted points back.
    pub(super) third_back: f64,
    /// How many steps in a row the trapezoid has had its rate alternate.
    pub(super) alternations: u8,
    /// Whether it takes Gear's rule while the circuit takes the trapezoid.
    pub(super) gear: bool,
}

impl DdtHistory {
    pub(super) fn capture(
        intervals: [f64; 2],
        third_back: &[f64],
        rotation: &[DynamicChargeRotation],
        gear: impl Iterator<Item = bool>,
    ) -> Self {
        Self {
            intervals,
            sites: third_back
                .iter()
                .zip(rotation)
                .zip(gear)
                .map(|((&third_back, rotation), gear)| DdtSite {
                    third_back,
                    alternations: rotation.alternations,
                    gear,
                })
                .collect(),
        }
    }

    pub(super) fn encode(&self, encoder: &mut CheckpointWordEncoder) {
        for dt in self.intervals {
            encoder.float(dt);
        }
        encoder.word(self.sites.len() as u64);
        for site in &self.sites {
            encoder.float(site.third_back);
            encoder.word(u64::from(site.alternations));
            encoder.word(u64::from(site.gear));
        }
    }

    pub(super) fn decode(decoder: &mut CheckpointWordDecoder<'_>) -> Result<Self, String> {
        let intervals = [
            decoder.float("ddt previous interval")?,
            decoder.float("ddt older interval")?,
        ];
        let count = decoder.length("ddt charge histories", 3)?;
        let mut sites = Vec::with_capacity(count);
        for _ in 0..count {
            sites.push(DdtSite {
                third_back: decoder.float("ddt third-back charge")?,
                alternations: u8::try_from(decoder.word("ddt alternations")?)
                    .map_err(|_| "invalid ddt alternation count")?,
                gear: match decoder.word("ddt rule")? {
                    0 => false,
                    1 => true,
                    _ => return Err("invalid ddt rule".into()),
                },
            });
        }
        let history = Self { intervals, sites };
        if !history.valid() {
            return Err("invalid accepted ddt history".into());
        }
        Ok(history)
    }

    pub(super) fn valid(&self) -> bool {
        self.intervals.iter().all(|&h| h.is_finite() && h >= 0.0)
            && self.sites.iter().all(|site| site.third_back.is_finite())
    }
}

/// A change to BE, Gear, a damped companion or the DC rule breaks the run.
#[inline]
pub(super) fn interval(rule: IntegrationCoefficients) -> f64 {
    if rule.active
        && rule.previous_derivative_scale == 1.0
        && rule.previous_value_scale == rule.derivative_scale
        && rule.older_value_scale == 0.0
    {
        let h = 2.0 / rule.derivative_scale;
        if h.is_finite() && h > 0.0 {
            return h;
        }
    }
    0.0
}

/// Divided-difference weights shared by all the device's charge sites.
pub(super) struct Trapezoid {
    reciprocal: [f64; 3],
    weight: [f64; 2],
    roundoff: f64,
}

impl Trapezoid {
    #[inline]
    pub(super) fn new(h: f64, hp: f64, hpp: f64) -> Option<Self> {
        if h == 0.0 || hp == 0.0 || hpp == 0.0 {
            return None;
        }
        let reciprocal = [1.0 / h, 1.0 / hp, 1.0 / hpp];
        // Form a/(a+b) without overflowing the sum on very long steps.
        let weight = |a: f64, b: f64| 1.0 / (1.0 + b / a);
        Some(Self {
            reciprocal,
            weight: [weight(h, hp), weight(hp, hpp)],
            roundoff: 32.0 * f64::EPSILON / h.min(hp).min(hpp),
        })
    }

    /// Evaluate two adjacent departures from a quadratic through the charges.
    /// Under trapezoidal integration D[n] + D[n-1] = 2 s[n], where s is the
    /// interval secant. Any error in the seeded derivative therefore changes
    /// sign without decaying, even for a constant slope.
    /// Where the two alternate, return whether one quadratic explains both
    /// intervals to roundoff.
    #[inline]
    pub(super) fn alternates(
        &self,
        [q, previous, older, third]: [f64; 4],
        derivative: f64,
    ) -> Option<bool> {
        if derivative == 0.0 && q == previous && previous == older && older == third {
            return None;
        }
        let s = (q - previous) * self.reciprocal[0];
        let sp = (previous - older) * self.reciprocal[1];
        let spp = (older - third) * self.reciprocal[2];
        let scale = s.abs().max(sp.abs()).max(spp.abs());
        let change = s - sp;
        let prior_change = sp - spp;
        // Require a locally smooth input. Reject sign reversals in its slope
        // changes too, so a real oscillation riding on a ramp keeps its history.
        if !scale.is_finite()
            || (scale > 0.0 && change.abs().max(prior_change.abs()) >= 0.5 * scale)
        {
            return None;
        }
        let noise = self.roundoff
            * q.abs()
                .max(previous.abs())
                .max(older.abs())
                .max(third.abs());
        if change.is_sign_negative() != prior_change.is_sign_negative()
            && change.abs().min(prior_change.abs()) > noise
        {
            return None;
        }
        // Each estimate is the endpoint derivative of the interpolating
        // quadratic on two intervals, with their actual (possibly unequal) widths.
        let estimated = s + self.weight[0] * change;
        let prior = sp + self.weight[1] * prior_change;
        let error = derivative - estimated;
        let previous_error = (s - derivative) + (s - prior);
        let smaller = error.abs().min(previous_error.abs());
        // One part per million keeps harmless floating-point ripple out of the
        // detector. A non-decaying mode must have comparable amplitude on both
        // intervals, allowing up to a factor of two for a varying trend.
        if error.is_sign_negative() == previous_error.is_sign_negative()
            || smaller <= (1e-6 * scale).max(noise)
            || smaller <= 0.5 * error.abs().max(previous_error.abs())
        {
            return None;
        }
        // A quadratic's two endpoint derivatives average to the secant.
        // Adding the two defects cancels a pure alternating mode, leaving
        // only the disagreement between the adjacent quadratic fits.
        Some((error + previous_error).abs() <= noise)
    }
}
