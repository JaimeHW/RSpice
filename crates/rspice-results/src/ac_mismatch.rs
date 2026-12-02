//! Exact AC mismatch evidence: one output's spread at every frequency of a
//! sweep, and the ranked statistical variables that own it.
//!
//! `.ACMATCH` is `.DCMATCH` frequency by frequency, and its evidence keeps the
//! same promises: the card's trimming limits travel with the numbers, shares
//! are the engine's signed Euler allocations, and the list is in the engine's
//! rank order — here by the largest share a variable reaches over the sweep.
//!
//! Each frequency carries three spreads, because a complex response spreads
//! two ways:
//!
//! - `sigma_magnitude`, the spread of `|H|`;
//! - `sigma_phase_degrees`, the spread of the phase of `H`;
//! - `sigma_deviation`, the root-mean-square length of the complex
//!   displacement, which combines the two.
//!
//! Magnitude and phase are first-order quantities, stated only where the
//! nominal response is larger than its deviation; a balanced output whose
//! response exists only through mismatch has neither, and its deviation is
//! the spread. Each contribution is kept as its complex displacement, so a
//! reader can split it along and across the response at any frequency.

use crate::dc_mismatch::DcMismatchScopeEvidence;

/// One statistical variable's displacement of the AC response.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcMismatchContributorEvidence {
    /// Instance that drew the variable, or the design for a process variable.
    pub instance: String,
    /// Canonical statistical parameter name.
    pub parameter: String,
    pub scope: DcMismatchScopeEvidence,
    /// Standard deviation of the parameter itself.
    pub sigma_parameter: f64,
    /// Real part of `dH/dp * sigma_parameter` at each frequency.
    pub contribution_real: Vec<f64>,
    /// Imaginary part of the same displacement at each frequency.
    pub contribution_imaginary: Vec<f64>,
    /// This variable's signed Euler allocation of the deviation variance at
    /// each frequency.
    pub shares: Vec<f64>,
}

impl AcMismatchContributorEvidence {
    /// The largest share magnitude this variable reaches over the sweep: what
    /// it is ranked by and what the card's threshold is compared against.
    pub fn peak_share(&self) -> f64 {
        self.shares
            .iter()
            .fold(0.0, |peak: f64, share| peak.max(share.abs()))
    }
}

/// What one `.ACMATCH` run answered.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcMismatchEvidence {
    /// The probe as the engine spelled it back, for example `V(OUT,IN)`.
    pub output: String,
    /// `V` or `A`, decided by the probe rather than authored.
    pub output_unit: String,
    /// The sweep's frequencies, in hertz, in sweep order.
    pub frequencies: Vec<f64>,
    /// Real part of the response with every variable at its nominal value.
    pub nominal_real: Vec<f64>,
    /// Imaginary part of the same response.
    pub nominal_imaginary: Vec<f64>,
    /// `sqrt(E|dH|^2)` at each frequency, defined everywhere.
    pub sigma_deviation: Vec<f64>,
    /// The spread of `|H|`; `None` where the response is no larger than its
    /// deviation.
    pub sigma_magnitude: Vec<Option<f64>>,
    /// The spread of the phase of `H`, in degrees; `None` where the response
    /// is no larger than its deviation.
    pub sigma_phase_degrees: Vec<Option<f64>>,
    /// The multiple of sigma the card asked the report to quote.
    pub sigma_multiplier: f64,
    pub include_mismatch: bool,
    pub include_process: bool,
    /// The card's `CONTRIBUTORS`. Zero is "every contributor".
    pub contributor_limit: u64,
    /// The card's `THRESHOLD`, compared against each variable's peak share.
    pub threshold: f64,
    /// `correlate` statements the engine applied to the mismatch variance.
    pub applied_correlations_mismatch: u64,
    /// `correlate` statements the engine applied to the process variance.
    pub applied_correlations_process: u64,
    /// How many contributors the analysis evaluated, including those the
    /// card's limits dropped.
    pub evaluated_contributors: u64,
    /// Retained contributors, in the engine's rank order.
    pub contributors: Vec<AcMismatchContributorEvidence>,
}

/// How far the shares of an untrimmed list may sum from one at a frequency.
const SHARE_SUM_TOLERANCE: f64 = 1.0e-9;

impl AcMismatchEvidence {
    /// Retained contributors.
    pub fn retained_contributors(&self) -> u64 {
        self.contributors.len() as u64
    }

    /// True when the card's limits dropped a contributor the analysis
    /// evaluated.
    pub fn is_trimmed(&self) -> bool {
        self.retained_contributors() < self.evaluated_contributors
    }

    /// Refuse a report the engine could not have produced.
    ///
    /// The unit follows the probe; every per-frequency series has one value
    /// per frequency; the spreads are finite and nonnegative, with magnitude
    /// and phase stated together; the retained list is ranked and trimmed as
    /// the card says, from the scopes it selected; and an untrimmed list's
    /// shares sum to one wherever there is any spread.
    pub fn validate(&self) -> Result<(), String> {
        if self.output.trim().is_empty() {
            return Err("AC mismatch result has no output probe".to_owned());
        }
        let expected_unit = if self.output.trim_start().starts_with("I(") {
            "A"
        } else {
            "V"
        };
        if self.output_unit != expected_unit {
            return Err(format!(
                "AC mismatch output {} is reported in {} rather than {expected_unit}",
                self.output, self.output_unit
            ));
        }
        let points = self.frequencies.len();
        if points == 0 {
            return Err("AC mismatch result has no frequency".to_owned());
        }
        for (name, length) in [
            ("nominal real part", self.nominal_real.len()),
            ("nominal imaginary part", self.nominal_imaginary.len()),
            ("deviation sigma", self.sigma_deviation.len()),
            ("magnitude sigma", self.sigma_magnitude.len()),
            ("phase sigma", self.sigma_phase_degrees.len()),
        ] {
            if length != points {
                return Err(format!(
                    "AC mismatch {name} has {length} values for {points} frequencies"
                ));
            }
        }
        if self
            .frequencies
            .iter()
            .chain(&self.nominal_real)
            .chain(&self.nominal_imaginary)
            .chain([&self.sigma_multiplier, &self.threshold])
            .any(|value| !value.is_finite())
        {
            return Err("AC mismatch result has a non-finite quantity".to_owned());
        }
        if self.frequencies.iter().any(|frequency| *frequency < 0.0) {
            return Err("AC mismatch result has a negative frequency".to_owned());
        }
        for (index, deviation) in self.sigma_deviation.iter().enumerate() {
            let magnitude = self.sigma_magnitude[index];
            let phase = self.sigma_phase_degrees[index];
            if magnitude.is_some() != phase.is_some() {
                return Err(format!(
                    "AC mismatch states one of magnitude and phase spread at frequency {index}"
                ));
            }
            if [Some(*deviation), magnitude, phase]
                .into_iter()
                .flatten()
                .any(|sigma| !sigma.is_finite() || sigma < 0.0)
            {
                return Err(format!(
                    "AC mismatch has a negative or non-finite spread at frequency {index}"
                ));
            }
        }
        if self.sigma_multiplier <= 0.0 {
            return Err(format!(
                "AC mismatch quotes {} sigma, which is not a positive multiple",
                self.sigma_multiplier
            ));
        }
        if !(0.0..=1.0).contains(&self.threshold) {
            return Err(format!(
                "AC mismatch kept shares above {}, which is not a variance share in [0, 1]",
                self.threshold
            ));
        }
        if !self.include_mismatch && !self.include_process {
            return Err("AC mismatch result selects neither statistical scope".to_owned());
        }
        if self.retained_contributors() > self.evaluated_contributors {
            return Err(format!(
                "AC mismatch kept {} of {} evaluated contributors",
                self.retained_contributors(),
                self.evaluated_contributors
            ));
        }
        if self.contributor_limit > 0 && self.retained_contributors() > self.contributor_limit {
            return Err(format!(
                "AC mismatch kept {} contributors against a limit of {}",
                self.retained_contributors(),
                self.contributor_limit
            ));
        }

        let mut previous: Option<f64> = None;
        for row in &self.contributors {
            if row.instance.trim().is_empty() {
                return Err("AC mismatch contributor has no instance".to_owned());
            }
            if row.parameter.trim().is_empty() {
                return Err(format!(
                    "AC mismatch contributor {} has no parameter",
                    row.instance
                ));
            }
            if row.contribution_real.len() != points
                || row.contribution_imaginary.len() != points
                || row.shares.len() != points
            {
                return Err(format!(
                    "AC mismatch contributor {} {} does not have one value per frequency",
                    row.instance, row.parameter
                ));
            }
            if std::iter::once(&row.sigma_parameter)
                .chain(&row.contribution_real)
                .chain(&row.contribution_imaginary)
                .chain(&row.shares)
                .any(|value| !value.is_finite())
            {
                return Err(format!(
                    "AC mismatch contributor {} {} has a non-finite quantity",
                    row.instance, row.parameter
                ));
            }
            let selected = match row.scope {
                DcMismatchScopeEvidence::Mismatch => self.include_mismatch,
                DcMismatchScopeEvidence::Process => self.include_process,
            };
            if !selected {
                return Err(format!(
                    "AC mismatch lists a {} contributor the card did not ask for",
                    row.scope.tag()
                ));
            }
            let peak = row.peak_share();
            if peak < self.threshold {
                return Err(format!(
                    "AC mismatch kept {} {} at peak share {peak} under its own threshold {}",
                    row.instance, row.parameter, self.threshold
                ));
            }
            if previous.is_some_and(|previous| previous < peak) {
                return Err(format!(
                    "AC mismatch contributor {} {} is out of the engine's rank order",
                    row.instance, row.parameter
                ));
            }
            previous = Some(peak);
        }

        if !self.is_trimmed() {
            for (index, deviation) in self.sigma_deviation.iter().enumerate() {
                if *deviation == 0.0 {
                    continue;
                }
                let sum: f64 = self.contributors.iter().map(|row| row.shares[index]).sum();
                if (sum - 1.0).abs() > SHARE_SUM_TOLERANCE {
                    return Err(format!(
                        "AC mismatch lists every evaluated contributor, but their shares at \
                         frequency {index} sum to {sum} rather than one"
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(feature = "engine-evidence")]
impl AcMismatchEvidence {
    /// Retain one engine result with the card that produced it, refusing a
    /// report the engine could not have produced.
    pub fn from_engine(
        result: &rspice_core::analysis::AcMatchResult,
        card: &rspice_core::netlist::AcMatchCard,
    ) -> Result<Self, String> {
        use rspice_core::analysis::dcmatch::DcMatchScope;
        let count = |value: usize| {
            u64::try_from(value).map_err(|_| {
                "the AC mismatch report counted more contributors than can be retained".to_owned()
            })
        };
        let points = &result.points;
        let evidence = Self {
            output: result.output.clone(),
            output_unit: if result.output.starts_with("I(") {
                "A"
            } else {
                "V"
            }
            .to_owned(),
            frequencies: points.iter().map(|point| point.frequency).collect(),
            nominal_real: points.iter().map(|point| point.nominal.re).collect(),
            nominal_imaginary: points.iter().map(|point| point.nominal.im).collect(),
            sigma_deviation: points.iter().map(|point| point.sigma_deviation).collect(),
            sigma_magnitude: points.iter().map(|point| point.sigma_magnitude).collect(),
            sigma_phase_degrees: points
                .iter()
                .map(|point| point.sigma_phase_degrees)
                .collect(),
            sigma_multiplier: result.sigma_multiplier,
            include_mismatch: card.report.mismatch,
            include_process: card.report.process,
            contributor_limit: count(card.report.contributor_limit)?,
            threshold: card.report.threshold,
            applied_correlations_mismatch: count(result.applied_correlations_mismatch)?,
            applied_correlations_process: count(result.applied_correlations_process)?,
            evaluated_contributors: count(result.evaluated_contributors)?,
            contributors: result
                .contributors
                .iter()
                .map(|row| AcMismatchContributorEvidence {
                    instance: row.instance.clone(),
                    parameter: row.parameter.clone(),
                    scope: match row.scope {
                        DcMatchScope::Mismatch => DcMismatchScopeEvidence::Mismatch,
                        DcMatchScope::Process => DcMismatchScopeEvidence::Process,
                    },
                    sigma_parameter: row.sigma_parameter,
                    contribution_real: row.contributions.iter().map(|c| c.re).collect(),
                    contribution_imaginary: row.contributions.iter().map(|c| c.im).collect(),
                    shares: row.shares.clone(),
                })
                .collect(),
        };
        evidence.validate()?;
        Ok(evidence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two independent contributors over two frequencies: at the first the
    /// response is real and one variable owns the spread; at the second the
    /// response is zero, so only the deviation is stated.
    fn evidence() -> AcMismatchEvidence {
        let row = |instance: &str, real: [f64; 2], imaginary: [f64; 2], shares: [f64; 2]| {
            AcMismatchContributorEvidence {
                instance: instance.to_owned(),
                parameter: "DVTH".to_owned(),
                scope: DcMismatchScopeEvidence::Mismatch,
                sigma_parameter: 5.0e-3,
                contribution_real: real.to_vec(),
                contribution_imaginary: imaginary.to_vec(),
                shares: shares.to_vec(),
            }
        };
        AcMismatchEvidence {
            output: "V(OUT)".to_owned(),
            output_unit: "V".to_owned(),
            frequencies: vec![1.0e3, 1.0e4],
            nominal_real: vec![1.0, 0.0],
            nominal_imaginary: vec![0.0, 0.0],
            sigma_deviation: vec![5.0e-3, libm::sqrt(2.0) * 1.0e-3],
            sigma_magnitude: vec![Some(3.0e-3), None],
            sigma_phase_degrees: vec![Some(4.0e-3_f64.to_degrees()), None],
            sigma_multiplier: 3.0,
            include_mismatch: true,
            include_process: false,
            contributor_limit: 0,
            threshold: 0.0,
            applied_correlations_mismatch: 0,
            applied_correlations_process: 0,
            evaluated_contributors: 2,
            contributors: vec![
                row("M1", [3.0e-3, 1.0e-3], [4.0e-3, 0.0], [1.0, 0.5]),
                row("M2", [0.0, 0.0], [0.0, 1.0e-3], [0.0, 0.5]),
            ],
        }
    }

    #[test]
    fn ac_mismatch_evidence_reads_back_what_it_writes() {
        let evidence = evidence();
        evidence.validate().unwrap();
        let text = serde_json::to_string(&evidence).unwrap();
        let read: AcMismatchEvidence = serde_json::from_str(&text).unwrap();
        assert_eq!(read, evidence);
        // A spread the analysis did not state is absent, not zero.
        assert!(text.contains("\"sigma_magnitude\":[0.003,null]"), "{text}");
    }

    /// One way to break a report, applied to an otherwise valid one.
    type Corruption = fn(&mut AcMismatchEvidence);

    #[test]
    fn ac_mismatch_evidence_refuses_a_report_the_engine_could_not_produce() {
        let cases: [(&str, Corruption); 12] = [
            ("unit", |e| e.output_unit = "A".to_owned()),
            ("empty sweep", |e| {
                e.frequencies.clear();
                e.nominal_real.clear();
                e.nominal_imaginary.clear();
                e.sigma_deviation.clear();
                e.sigma_magnitude.clear();
                e.sigma_phase_degrees.clear();
                e.contributors.clear();
            }),
            ("short series", |e| {
                e.sigma_deviation.pop();
            }),
            ("half stated", |e| e.sigma_phase_degrees[0] = None),
            ("negative spread", |e| e.sigma_deviation[0] = -1.0),
            ("multiplier", |e| e.sigma_multiplier = 0.0),
            ("threshold", |e| e.threshold = 2.0),
            ("no scope", |e| e.include_mismatch = false),
            ("over the limit", |e| e.contributor_limit = 1),
            ("rank", |e| e.contributors.swap(0, 1)),
            ("short contributor", |e| {
                e.contributors[1].shares.pop();
            }),
            ("shares", |e| e.contributors[1].shares[1] = 0.25),
        ];
        for (name, break_it) in cases {
            let mut evidence = evidence();
            break_it(&mut evidence);
            assert!(evidence.validate().is_err(), "{name}");
        }

        // A trimmed list is not held to the whole spread.
        let mut trimmed = evidence();
        trimmed.contributors.pop();
        trimmed.validate().unwrap();
        // Nor is one under a threshold its rows pass.
        let mut above = evidence();
        above.threshold = 0.5;
        above.validate().unwrap();
        above.threshold = 0.75;
        assert!(above.validate().is_err());
    }
}
