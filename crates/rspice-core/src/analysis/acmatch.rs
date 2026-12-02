//! AC mismatch: the spread device mismatch puts on one output's AC response,
//! frequency by frequency, and which devices own it.
//!
//! `.ACMATCH` is `.DCMATCH`'s small-signal counterpart. It linearizes the AC
//! response, not the operating point: at every frequency of its sweep, each
//! statistical variable displaces the complex response `H(f)` by
//! `c_i(f) = dH(f)/dp_i * sigma_i`, and the variables' declared correlation
//! combines those displacements into a variance exactly as `.DCMATCH`
//! combines its real ones. The derivative is taken through the whole
//! analysis — the displaced operating point and the displaced small-signal
//! model together — so at a frequency far below every pole a contribution is
//! the derivative of the matching `.DCMATCH` contribution with respect to the
//! source the AC stimulus drives.
//!
//! A complex displacement has two parts that mean different things, so each
//! frequency reports three spreads:
//!
//! - **magnitude**: the part of `c_i` along the nominal response, which is
//!   what moves `|H|`;
//! - **phase**: the part across it, divided by `|H|`, which is what moves the
//!   phase of `H` (reported in degrees);
//! - **deviation**: the root-mean-square length of the whole complex
//!   displacement, `sqrt(E|dH|^2)`, which is the other two combined
//!   (`sigma_dev^2 = sigma_mag^2 + (|H| * sigma_phase)^2`).
//!
//! Magnitude and phase are first-order quantities, so they are stated only
//! where the nominal response is larger than its deviation. A balanced
//! output whose response exists only because of mismatch — the common-mode
//! rejection case — has a nominal response at or near zero: it has no
//! direction to measure a magnitude or phase change along, and its phase can
//! turn a full circle across the population. There only the deviation is
//! reported. That is why the deviation is kept beside the other two: it is
//! the one spread defined at every frequency, and each contributor's share
//! is its share of it.

use crate::analysis::dcmatch::DcMatchScope;
use crate::{Complex64, Value};

/// One statistical variable's displacement of the AC response.
#[derive(Debug, Clone, PartialEq)]
pub struct AcMatchContributor {
    /// The mismatch scope that draws the variable, or the design for a
    /// process variable, as `.DCMATCH` reports it.
    pub instance: String,
    /// Canonical (upper-case) statistical parameter name.
    pub parameter: String,
    pub scope: DcMatchScope,
    /// Standard deviation of the parameter itself.
    pub sigma_parameter: Value,
    /// At each frequency of the sweep, `dH/dp * sigma_parameter`: the complex
    /// displacement of the response one standard deviation produces, in the
    /// output's unit. Its part along the nominal response moves the
    /// magnitude and its part across it moves the phase.
    pub contributions: Vec<Complex64>,
    /// At each frequency, this variable's Euler allocation of the deviation
    /// variance. Signed, as `.DCMATCH`'s shares are: a correlated partner can
    /// cancel a variable, and its share is then negative.
    pub shares: Vec<Value>,
}

impl AcMatchContributor {
    /// The largest share magnitude this variable reaches over the sweep: what
    /// it is ranked by and what the card's `THRESHOLD` is compared against.
    pub fn peak_share(&self) -> Value {
        self.shares
            .iter()
            .fold(0.0, |peak: Value, share| peak.max(share.abs()))
    }
}

/// The response and its spread at one frequency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AcMatchPoint {
    pub frequency: Value,
    /// The AC response with every statistical variable at its nominal value.
    pub nominal: Complex64,
    /// `sqrt(E|dH|^2)`: the spread of the complex response, defined at every
    /// frequency.
    pub sigma_deviation: Value,
    /// The spread of `|H|`. `None` where the nominal response is no larger
    /// than `sigma_deviation`.
    pub sigma_magnitude: Option<Value>,
    /// The spread of the phase of `H`, in degrees. `None` where the nominal
    /// response is no larger than `sigma_deviation`.
    pub sigma_phase_degrees: Option<Value>,
}

/// What one authored `.ACMATCH` card produced.
#[derive(Debug, Clone, PartialEq)]
pub struct AcMatchResult {
    /// The probe as the deck spelled it, for example `V(OUT,IN)` or `I(V1)`.
    pub output: String,
    /// The multiple of sigma the card asked the report to quote.
    pub sigma_multiplier: Value,
    /// One point per frequency of the card's sweep, in sweep order.
    pub points: Vec<AcMatchPoint>,
    /// Contributors retained by the card's `CONTRIBUTORS` and `THRESHOLD`
    /// limits, largest peak share first.
    pub contributors: Vec<AcMatchContributor>,
    /// How many contributors the analysis evaluated, including any the
    /// card's limits dropped.
    pub evaluated_contributors: usize,
    /// How many `correlate` statements entered the mismatch variance.
    pub applied_correlations_mismatch: usize,
    /// How many `correlate` statements entered the process variance.
    pub applied_correlations_process: usize,
}

impl AcMatchResult {
    /// Physical unit of the authored voltage or branch-current probe.
    pub fn output_unit(&self) -> crate::signal_unit::SignalUnit {
        if self.output.starts_with('I') {
            crate::signal_unit::SignalUnit::Ampere
        } else {
            crate::signal_unit::SignalUnit::Volt
        }
    }

    /// Numeric storage retained by this result, including every contributor.
    pub fn retained_value_count(&self) -> usize {
        Self::value_count(self.points.len(), self.contributors.len())
    }

    /// Frequency, complex nominal and three spreads per point; per
    /// contributor, its parameter sigma and a complex contribution and a
    /// share at every point.
    pub(crate) fn value_count(points: usize, contributors: usize) -> usize {
        points
            .saturating_mul(6)
            .saturating_add(contributors.saturating_mul(points.saturating_mul(3).saturating_add(1)))
    }
}
