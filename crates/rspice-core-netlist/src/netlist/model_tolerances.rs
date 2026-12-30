//! The spreads PSpice's `DEV` and `LOT` state on a model card's parameters.
//!
//! `BF=100 DEV=10% LOT=5%` says how far one device's gain lies from its
//! neighbour's and how far a whole lot's gain lies from the data sheet's. A
//! Monte Carlo run draws them; every other analysis reads the card as if they
//! were not there. The rules are those of the PSpice A/D Reference Guide,
//! product version 16.5, pages 41, 61, 62 and 73.

use std::collections::HashSet;

use rspice_core_base::statistical_draws::{
    self, Draw, DrawDistribution, DrawKind, DrawOwner, DrawSpread, VariedQuantity,
};

use super::spectre_statistics::{inverse_standard_normal_cdf, standard_normal_cdf};
use super::{ModelDef, ParametricValue, SimulationOptions};
use crate::Value;

/// How many sigmas from its nominal a `GAUSS` spread is cut off at.
pub const TOLERANCE_GAUSS_CUTOFF: Value = 3.0;

/// Which devices share one number of a spread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModelToleranceScope {
    /// `DEV`: every device that uses the model has its own.
    Device,
    /// `LOT`: all devices that use the model have the same one.
    Lot,
}

impl ModelToleranceScope {
    /// The word a model card writes.
    #[must_use]
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Device => "DEV",
            Self::Lot => "LOT",
        }
    }
}

/// One `DEV` or `LOT` spread of one model parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelTolerance {
    /// The card that states it, by the name the deck knows it under. A copy
    /// of the card for one subcircuit instance keeps this name, so a lot
    /// stays one lot across the instances.
    pub card: String,
    /// Upper-case parameter name.
    pub parameter: String,
    pub scope: ModelToleranceScope,
    /// `DEV/3`: which of ten numbered generators the spread takes its number
    /// from, so spreads that name the same one move together.
    pub generator: Option<u8>,
    /// The distribution the card names, upper case; `None` takes the deck's
    /// default.
    pub distribution: Option<String>,
    /// The spread: in percent of the parameter's value, or in its own unit.
    pub value: ParametricValue,
    pub percent: bool,
}

/// `.DISTRIBUTION name (deviation, probability) ...`: a density the deck
/// draws itself, linear between its points, over deviations from -1 to 1.
#[derive(Debug, Clone, PartialEq)]
pub struct ToleranceDistribution {
    /// Upper-case name.
    pub name: String,
    points: Vec<(Value, Value)>,
}

impl ToleranceDistribution {
    /// A distribution through `points`, or why they describe none.
    pub fn new(name: &str, points: Vec<(Value, Value)>) -> Result<Self, String> {
        let name = name.to_ascii_uppercase();
        let refuse = |reason: &str| Err(format!("Distribution {name} {reason}"));
        if points.len() < 2 {
            return refuse("needs at least two (deviation, probability) points");
        }
        if points
            .iter()
            .any(|(deviation, _)| !(-1.0..=1.0).contains(deviation))
        {
            return refuse("has a deviation outside -1 to 1");
        }
        if points.windows(2).any(|pair| pair[1].0 < pair[0].0) {
            return refuse("must list its deviations in rising order");
        }
        if points
            .iter()
            .any(|(_, probability)| !(probability.is_finite() && *probability >= 0.0))
        {
            return refuse("has a probability that is negative or not a number");
        }
        let distribution = Self { name, points };
        if distribution.area() <= 0.0 {
            return Err(format!(
                "Distribution {} gives every deviation the probability zero",
                distribution.name
            ));
        }
        Ok(distribution)
    }

    fn segments(&self) -> impl DoubleEndedIterator<Item = ((Value, Value), (Value, Value))> + '_ {
        self.points
            .windows(2)
            .map(|pair| (pair[0], pair[1]))
            .filter(|((from, _), (to, _))| to > from)
    }

    fn area(&self) -> Value {
        self.segments()
            .map(|((from, p0), (to, p1))| 0.5 * (p0 + p1) * (to - from))
            .sum()
    }

    /// The deviation below which `fraction` of the distribution lies.
    fn quantile(&self, fraction: Value) -> Value {
        let mut left = fraction.clamp(0.0, 1.0) * self.area();
        let mut end = self.points[0].0;
        for ((from, p0), (to, p1)) in self.segments() {
            let width = to - from;
            let area = 0.5 * (p0 + p1) * width;
            if area <= 0.0 {
                continue;
            }
            if left <= area {
                // The area up to `s` is p0*s + (p1-p0)*s^2/(2*width).
                let root = (p0 * p0 + 2.0 * (p1 - p0) * left / width).max(0.0).sqrt();
                let reach = p0 + root;
                let s = if reach > 0.0 { 2.0 * left / reach } else { 0.0 };
                return from + s.min(width);
            }
            left -= area;
            end = to;
        }
        end
    }

    /// The lowest and the highest deviation the distribution can give.
    fn ends(&self) -> (Value, Value) {
        let mut possible = self
            .segments()
            .filter(|((_, p0), (_, p1))| p0 + p1 > 0.0)
            .map(|((from, _), (to, _))| (from, to));
        let first = possible.next().unwrap_or((0.0, 0.0));
        let last = possible.next_back().unwrap_or(first);
        (first.0, last.1)
    }
}

/// The law one spread's number follows, in units of the spread's value.
#[derive(Debug, Clone, PartialEq)]
pub enum ToleranceLaw {
    /// Uniform over plus or minus the value.
    Uniform,
    /// Gaussian with the value as one sigma, cut off at three.
    Gaussian,
    /// A `.DISTRIBUTION` of the deck.
    Listed(ToleranceDistribution),
}

impl ToleranceLaw {
    /// The deviation below which `fraction` of the law lies, for a fraction
    /// between zero and one.
    #[must_use]
    pub fn quantile(&self, fraction: Value) -> Value {
        match self {
            Self::Uniform => 2.0 * fraction - 1.0,
            Self::Gaussian => {
                let tail = standard_normal_cdf(-TOLERANCE_GAUSS_CUTOFF);
                inverse_standard_normal_cdf(tail + fraction * (1.0 - 2.0 * tail))
                    .clamp(-TOLERANCE_GAUSS_CUTOFF, TOLERANCE_GAUSS_CUTOFF)
            }
            Self::Listed(distribution) => distribution.quantile(fraction),
        }
    }

    /// The two deviations a worst-case run takes: the value itself for the
    /// built-in laws, one sigma for `GAUSS` (PSpice User Guide, product
    /// version 17.2-2016, page 611), and the ends of a `.DISTRIBUTION`.
    #[must_use]
    pub fn worst_ends(&self) -> (Value, Value) {
        match self {
            Self::Uniform | Self::Gaussian => (-1.0, 1.0),
            Self::Listed(distribution) => distribution.ends(),
        }
    }
}

/// The Monte Carlo trial an elaboration draws `DEV` and `LOT` spreads for.
/// An elaboration without one reads every card as if it stated none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToleranceTrial {
    pub seed: u64,
    /// Zero-based trial number.
    pub run: u64,
    /// How the trials spread over each law.
    pub sampling: super::SpectreSampling,
    /// Whether the `DEV` spreads are drawn.
    pub device: bool,
    /// Whether the `LOT` spreads are drawn.
    pub lot: bool,
    /// Whether each spread takes one of its ends, as a worst-case study does.
    pub ends: bool,
}

impl ToleranceTrial {
    /// The deviation `tolerance` takes for `device` in this trial, in units
    /// of the spread's value. Spreads that name the same generator take the
    /// same random number: across the models of a lot for `LOT`, across the
    /// parameters of one device for `DEV`.
    #[must_use]
    pub fn deviation(&self, law: &ToleranceLaw, tolerance: &ModelTolerance, device: &str) -> Value {
        let device = match tolerance.scope {
            ModelToleranceScope::Device => device,
            ModelToleranceScope::Lot => "",
        };
        let number = match tolerance.generator {
            Some(generator) => format!("/{generator}"),
            None => format!("{}\u{1f}{}", tolerance.card, tolerance.parameter),
        };
        let key = format!("{}\u{1f}{device}\u{1f}{number}", tolerance.scope.keyword());
        let sampling = if self.ends {
            super::SpectreSampling::Random
        } else {
            self.sampling
        };
        let fraction =
            super::spectre_statistics::keyed_fraction(self.seed, self.run, sampling, &key);
        if self.ends {
            let (low, high) = law.worst_ends();
            if fraction < 0.5 { low } else { high }
        } else {
            law.quantile(fraction)
        }
    }

    /// Move `card`'s parameters by the numbers this trial draws for `device`,
    /// and take the spreads off the card. `recorded` holds the numbers a trial
    /// that keeps what it draws has recorded.
    #[doc(hidden)]
    pub fn draw_into(
        &self,
        card: &mut ModelDef,
        options: &SimulationOptions,
        device: &str,
        recorded: &mut HashSet<(String, String)>,
    ) -> Result<(), String> {
        // Both spreads of a parameter are taken from its nominal and added.
        let mut shifts = Vec::<(String, Value, Value)>::new();
        for tolerance in std::mem::take(&mut card.tolerances) {
            let drawn = match tolerance.scope {
                ModelToleranceScope::Device => self.device,
                ModelToleranceScope::Lot => self.lot,
            };
            let ParametricValue::Resolved(width) = tolerance.value else {
                return Err(format!(
                    "The {} spread of {} in model {} has no value yet",
                    tolerance.scope.keyword(),
                    tolerance.parameter,
                    super::name_without_branches(&tolerance.card)
                ));
            };
            if !drawn || width == 0.0 {
                continue;
            }
            let law = options.tolerance_law(&tolerance)?;
            let deviation = self.deviation(&law, &tolerance, device);
            let (relative, absolute) = if tolerance.percent {
                (deviation * width / 100.0, 0.0)
            } else {
                (0.0, deviation * width)
            };
            self.record(
                card, &tolerance, &law, width, relative, absolute, device, recorded,
            );
            match shifts
                .iter_mut()
                .find(|(parameter, _, _)| *parameter == tolerance.parameter)
            {
                Some((_, r, a)) => {
                    *r += relative;
                    *a += absolute;
                }
                None => shifts.push((tolerance.parameter, relative, absolute)),
            }
        }
        for (parameter, relative, absolute) in shifts {
            for (_, value) in card
                .params
                .iter_mut()
                .filter(|(name, _)| name.eq_ignore_ascii_case(&parameter))
            {
                *value += *value * relative + absolute;
            }
            // A value that waits for the temperature is moved when it is known.
            for (_, expression) in card
                .expr_params
                .iter_mut()
                .filter(|(name, _)| name.eq_ignore_ascii_case(&parameter))
            {
                *expression = format!("(({expression})*{:e}+({absolute:e}))", 1.0 + relative);
            }
        }
        Ok(())
    }

    /// Record one number of a trial that keeps what it draws: a lot's under
    /// its card, a device's under the device.
    #[allow(clippy::too_many_arguments)]
    fn record(
        &self,
        card: &ModelDef,
        tolerance: &ModelTolerance,
        law: &ToleranceLaw,
        width: Value,
        relative: Value,
        absolute: Value,
        device: &str,
        recorded: &mut HashSet<(String, String)>,
    ) {
        if !statistical_draws::is_recording() {
            return;
        }
        let card_name = super::name_without_branches(&tolerance.card).into_owned();
        let (owner, kind, key) = match tolerance.scope {
            ModelToleranceScope::Lot => (
                DrawOwner::Model(card_name.clone()),
                DrawKind::Process,
                card_name,
            ),
            ModelToleranceScope::Device => (
                DrawOwner::Instance(device.to_owned()),
                DrawKind::Mismatch,
                device.to_owned(),
            ),
        };
        // A parameter with both spreads varies by two numbers, each of its own.
        let parameter = format!("{} {}", tolerance.parameter, tolerance.scope.keyword());
        if !recorded.insert((key, parameter.clone())) {
            return;
        }
        let nominal = card
            .params
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(&tolerance.parameter))
            .map(|&(_, value)| value);
        // A value still to be computed is recorded as the factor it moves by.
        let is_factor = nominal.is_none() && tolerance.percent;
        let base = if is_factor {
            1.0
        } else {
            nominal.unwrap_or(0.0)
        };
        let half = if tolerance.percent {
            base.abs() * width / 100.0
        } else {
            width
        };
        let distribution = match law {
            _ if self.ends => DrawDistribution::TwoPoint,
            ToleranceLaw::Uniform => DrawDistribution::Uniform,
            ToleranceLaw::Gaussian => DrawDistribution::Gaussian,
            ToleranceLaw::Listed(_) => DrawDistribution::Listed,
        };
        statistical_draws::record(|| Draw {
            quantity: VariedQuantity {
                parameter,
                owner,
                kind,
                distribution,
                spread: if distribution == DrawDistribution::Gaussian {
                    DrawSpread::StandardDeviation(half)
                } else {
                    DrawSpread::HalfRange(half)
                },
                percent: tolerance.percent.then_some(width),
                relative: is_factor,
                nominal: base,
            },
            value: base + base * relative + absolute,
        });
    }
}

impl super::Netlist {
    /// The trial an elaboration draws the deck's spreads for: the one its
    /// caller set, or the trial the deck names, whose process part is the lot
    /// and whose mismatch part is each device's own.
    #[doc(hidden)]
    #[must_use]
    pub fn drawn_tolerance_trial(&self) -> Option<ToleranceTrial> {
        self.tolerance_trial.or_else(|| {
            let trial = self.spectre_statistics.trial?;
            Some(ToleranceTrial {
                seed: trial.seed,
                run: trial.run,
                sampling: trial.sampling,
                device: trial.mismatch,
                lot: trial.process,
                ends: false,
            })
        })
    }
}

impl super::SimulationOptions {
    /// The law `tolerance` follows in this deck. The error names the card,
    /// the parameter and the distribution no `.DISTRIBUTION` card defines.
    pub fn tolerance_law(&self, tolerance: &ModelTolerance) -> Result<ToleranceLaw, String> {
        let Some(name) = tolerance
            .distribution
            .as_deref()
            .or(self.tolerance_distribution.as_deref())
        else {
            return Ok(ToleranceLaw::Uniform);
        };
        match name {
            "UNIFORM" => Ok(ToleranceLaw::Uniform),
            "GAUSS" => Ok(ToleranceLaw::Gaussian),
            _ => self
                .tolerance_distributions
                .iter()
                .find(|distribution| distribution.name == name)
                .cloned()
                .map(ToleranceLaw::Listed)
                .ok_or_else(|| {
                    format!(
                        "The {} spread of {} in model {} follows the distribution {name}, \
                         which no .DISTRIBUTION line defines",
                        tolerance.scope.keyword(),
                        tolerance.parameter,
                        super::name_without_branches(&tolerance.card)
                    )
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(points: &[(Value, Value)]) -> ToleranceLaw {
        ToleranceLaw::Listed(ToleranceDistribution::new("d", points.to_vec()).unwrap())
    }

    /// The worked example of PSpice's reference guide: a random number of 0.3
    /// gives a deviation of -0.55.
    #[test]
    fn a_listed_distribution_gives_the_reference_guides_deviation() {
        let law = listed(&[(-1.0, 1.0), (0.5, 1.0), (0.5, 0.0), (1.0, 0.0)]);
        assert!((law.quantile(0.3) + 0.55).abs() < 1e-14);
        assert_eq!(law.worst_ends(), (-1.0, 0.5));
        assert_eq!(law.quantile(0.0), -1.0);
        assert_eq!(law.quantile(1.0), 0.5);
    }

    /// A triangle over -1..1 has the quantile sqrt(2u)-1 below its middle.
    #[test]
    fn a_sloping_distribution_is_inverted_exactly() {
        let law = listed(&[(-1.0, 0.0), (0.0, 1.0), (1.0, 0.0)]);
        for fraction in [0.02, 0.1, 0.32, 0.5] {
            let expected = (2.0 * fraction as Value).sqrt() - 1.0;
            assert!((law.quantile(fraction) - expected).abs() < 1e-14);
            assert!((law.quantile(1.0 - fraction) + expected).abs() < 1e-14);
        }
    }

    #[test]
    fn a_distribution_that_describes_nothing_is_refused_by_name() {
        for points in [
            vec![(0.0, 1.0)],
            vec![(-2.0, 1.0), (1.0, 1.0)],
            vec![(0.5, 1.0), (-0.5, 1.0)],
            vec![(-1.0, -1.0), (1.0, 1.0)],
            vec![(-1.0, 0.0), (1.0, 0.0)],
        ] {
            let error = ToleranceDistribution::new("odd", points).unwrap_err();
            assert!(error.contains("ODD"), "{error}");
        }
    }

    #[test]
    fn a_gaussian_spread_is_cut_at_three_sigma() {
        let law = ToleranceLaw::Gaussian;
        assert!(law.quantile(0.5).abs() < 1e-12);
        assert!((law.quantile(1e-15) + 3.0).abs() < 1e-6);
        assert!((law.quantile(1.0 - 1e-15) - 3.0).abs() < 1e-6);
        assert_eq!(law.worst_ends(), (-1.0, 1.0));
    }
}
