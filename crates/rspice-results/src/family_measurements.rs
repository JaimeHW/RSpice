//! Measurements a result family's individual members produced.
//!
//! A run that solves one circuit retains one measurement per name, and a
//! specification bound to that name has one answer. A run that solves a family
//! — a parametric sweep, a corner sweep, a Monte Carlo trial set — has as many
//! answers as it has members, and reducing them to one before a limit sees them
//! is how a specification comes to pass while a retained member failed it.
//!
//! The point-family route already avoids that: it dispatches one authorized
//! task per declared point, so each point arrives as its own
//! analysis result carrying its own `.MEAS` evaluation and PVT attribution,
//! and the ordinary worst-of join answers a limit
//! correctly without knowing a sweep happened. An in-analysis family cannot do
//! that — it is one task, and its members never become separate results — so it
//! states its members' measurements here instead, and the same join reads them.
//!
//! Two things travel with every member's measurements and neither is optional.
//! The member's own identity, because "the worst trial" is not a verdict unless
//! it can be named and re-run. And the member's own pass flag, because a member
//! whose measurement failed is not a member that passed — it is evidence the
//! family could not measure, which is a different thing from a value out of
//! bounds and must never be collapsed into one.

use serde::{Deserialize, Serialize};

#[cfg(feature = "engine-evidence")]
mod evaluation;
mod monte_carlo;

#[cfg(feature = "engine-evidence")]
pub use evaluation::{
    FamilyMeasurement, FamilyMember, FamilyStatistics, FamilyYield, MemberSource, MemberValue,
    evaluate_member, evaluate_members, family_members,
};

/// Which member of a result family produced one measurement.
///
/// The variants are not interchangeable spellings of "index". A Monte Carlo
/// trial may have its own independent seed or belong to a shared random stream.
/// A stream trial must replay the original seed and sampling policy through its
/// authored index. Those identities cannot be interchanged. A swept point is named by the
/// value it was solved at, and a corner by the label its section carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "member", rename_all = "snake_case", deny_unknown_fields)]
pub enum FamilyMemberId {
    /// One Monte Carlo trial, with the exact seed that reproduces it.
    ///
    /// `index` counts trials as the analysis requested them, not as it retained
    /// them: a trial that failed to converge is dropped from the distribution,
    /// so the retained members of a 500-trial analysis are not 0..500 and must
    /// never be renumbered into that range. A reader knows the trial by its
    /// [`Self::trial_number`], which counts from 1.
    MonteCarloTrial { index: usize, seed: u64 },
    /// A trial drawn from the recorded run's parameter-sampling sequence.
    /// Reproduce it using this base seed, policy, deck and original index.
    MonteCarloSequenceTrial {
        index: usize,
        seed: u64,
        policy: String,
    },
    /// One point of a parametric sweep, named by the value it was solved at.
    SweepPoint { index: usize, value: f64 },
    /// One corner of a corner sweep, named by its section label.
    Corner { index: usize, label: String },
}

/// The number of the Monte Carlo trial at `index`, which counts from 0: every
/// page, print, file and message calls the first trial 1.
#[must_use]
pub const fn trial_number(index: usize) -> usize {
    index.saturating_add(1)
}

impl FamilyMemberId {
    /// The number a reader knows a Monte Carlo trial by; `None` for any other
    /// member.
    #[must_use]
    pub const fn trial_number(&self) -> Option<usize> {
        match self {
            Self::MonteCarloTrial { index, .. } | Self::MonteCarloSequenceTrial { index, .. } => {
                Some(trial_number(*index))
            }
            Self::SweepPoint { .. } | Self::Corner { .. } => None,
        }
    }

    /// Position in the family's own execution order.
    #[must_use]
    pub const fn index(&self) -> usize {
        match self {
            Self::MonteCarloTrial { index, .. }
            | Self::MonteCarloSequenceTrial { index, .. }
            | Self::SweepPoint { index, .. }
            | Self::Corner { index, .. } => *index,
        }
    }

    /// How the member is named where a verdict reports it.
    ///
    /// A swept value is rendered in engineering notation, to twelve significant
    /// digits. This string is the operator's route back to the point, so it
    /// carries far more precision than a column would: twelve digits separate
    /// any two values a sweep declares, while a rounded three would name a
    /// point the sweep never solved.
    ///
    /// It is not the exact double, and that is the trade. `Display` for `f64`
    /// never uses an exponent, so the exact spelling put
    /// "Point 0.000000000001" on a picofarad sweep and
    /// "Point 0.30000000000000004" on a step the driver accumulated. Neither
    /// is a name a reader can hold, and the digits they add past the twelfth
    /// are the accumulation's, not the declaration's.
    ///
    /// A trial carries its seed for the same reason. "Trial 47" is not a route
    /// back to anything — the index counts trials as the driver requested them
    /// and the seed is the only thing that re-derives one — so a verdict that
    /// named the worst trial without it named a run nobody could reproduce.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::MonteCarloTrial { index, seed } => {
                format!("Trial {} \u{00b7} seed {seed}", trial_number(*index))
            }
            Self::MonteCarloSequenceTrial { index, seed, .. } => {
                format!("Trial {} \u{00b7} stream seed {seed}", trial_number(*index))
            }
            Self::SweepPoint { value, .. } => format!(
                "Point {}",
                rspice_vocabulary::quantity::format_engineering_display_with(
                    *value,
                    rspice_vocabulary::quantity::EngineeringPrecision::UpTo(9),
                )
            ),
            Self::Corner { label, .. } => label.clone(),
        }
    }
}

/// One measurement one family member produced.
///
/// A retained projection of the engine's `MeasureResult` rather than the type
/// itself, because this is immutable persisted evidence and the engine's result
/// type is not serializable. Only the fields a verdict actually consults are
/// kept: the value, whether the member's own measurement succeeded, and why it
/// did not when it failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FamilyMeasurementEvidence {
    /// Physical unit of the recorded value; absent on historical evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<rspice_units::MeasurementUnit>,
    pub name: String,
    /// The measured value, when the member produced a finite one.
    ///
    /// `None` is the honest record of a measurement that ran and could not
    /// produce a number. It is never a zero and never a skipped member.
    pub value: Option<f64>,
    /// Whether this member's own measurement succeeded.
    pub passed: bool,
    /// Why the measurement failed, when it did.
    pub error: Option<String>,
}

impl FamilyMeasurementEvidence {
    pub fn value_in_unit(&self, requested: &str) -> Result<Option<f64>, String> {
        match (&self.unit, self.value) {
            (Some(unit), Some(value)) if !requested.trim().is_empty() => {
                unit.convert_value(value, requested).map(Some)
            }
            _ => Ok(self.value),
        }
    }

    /// Whether this evidence can answer a limit at all.
    #[must_use]
    pub const fn is_measured(&self) -> bool {
        self.passed && self.value.is_some()
    }
}

/// Everything one member of a result family measured, with its identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FamilyMemberMeasurements {
    pub member: FamilyMemberId,
    pub measurements: Vec<FamilyMeasurementEvidence>,
}

impl FamilyMemberMeasurements {
    #[must_use]
    pub fn new(member: FamilyMemberId, measurements: Vec<FamilyMeasurementEvidence>) -> Self {
        Self {
            member,
            measurements,
        }
    }

    /// This member's evidence for one measurement name, matched the way every
    /// other specification join matches: case-insensitively.
    #[must_use]
    pub fn evidence_for(&self, name: &str) -> Option<&FamilyMeasurementEvidence> {
        self.measurements
            .iter()
            .find(|evidence| evidence.name.eq_ignore_ascii_case(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(name: &str, value: Option<f64>, passed: bool) -> FamilyMeasurementEvidence {
        FamilyMeasurementEvidence {
            unit: None,
            name: name.to_owned(),
            value,
            passed,
            error: (!passed).then(|| "measurement failed".to_owned()),
        }
    }

    #[test]
    fn a_members_evidence_is_found_the_way_every_other_specification_join_matches() {
        let member = FamilyMemberMeasurements::new(
            FamilyMemberId::MonteCarloTrial { index: 3, seed: 91 },
            vec![evidence("V(out)", Some(1.8), true)],
        );

        assert!(member.evidence_for("v(OUT)").is_some());
        assert!(member.evidence_for("V(in)").is_none());
    }

    #[test]
    fn a_dropped_trial_keeps_the_number_the_driver_called_it() {
        // Two of the first four trials failed to converge and were never
        // retained. The fifth must keep its number, or a verdict naming
        // "trial 3" sends an operator to re-run a different circuit.
        let member = FamilyMemberMeasurements::new(
            FamilyMemberId::MonteCarloTrial { index: 4, seed: 77 },
            vec![evidence("V(out)", Some(1.8), true)],
        );

        assert_eq!(member.member.index(), 4);
        assert_eq!(
            member.member.label(),
            "Trial 5 \u{00b7} seed 77",
            "a trial is only reproducible from its seed, so the label carries it"
        );
    }

    /// A swept point is named in engineering notation.
    ///
    /// `Display` for `f64` never uses an exponent, so a picofarad sweep was
    /// named "Point 0.000000000001" and a step the driver accumulated
    /// "Point 0.30000000000000004". Both are the exact double and neither is
    /// a name. Twelve significant digits keep every value a sweep declares
    /// distinguishable and stop naming the accumulation's last bits.
    #[test]
    fn a_swept_point_is_named_in_engineering_notation() {
        let named = |value: f64| FamilyMemberId::SweepPoint { index: 0, value }.label();

        assert_eq!(named(1e-12), "Point 1p");
        assert_eq!(named(4.7e-9), "Point 4.7n");
        assert_eq!(named(2.5e-6), "Point 2.5µ");
        assert_eq!(named(1.8), "Point 1.8");
        assert_eq!(named(2.5e6), "Point 2.5M");
        assert_eq!(named(0.1 + 0.2), "Point 300m");
        assert_eq!(named(1.000_000_1), "Point 1.0000001");
        assert_eq!(named(0.0), "Point 0");
        assert_eq!(named(-40.0), "Point -40");
    }

    #[test]
    fn evidence_with_no_value_cannot_answer_a_limit() {
        assert!(!evidence("gain", None, true).is_measured());
    }

    /// A failed measurement that kept its raw payload is still not an answer.
    ///
    /// A GOAL/TOL check can miss and retain the number it measured. That number
    /// is worth showing and must never be counted as a limit that held, so the
    /// value and the verdict are two fields rather than one nullable one.
    #[test]
    fn a_failed_measurement_is_not_measured_even_when_it_kept_its_payload() {
        let failed = evidence("gain", Some(12.0), false);

        assert_eq!(failed.value, Some(12.0));
        assert!(!failed.is_measured());
        assert_eq!(failed.error.as_deref(), Some("measurement failed"));
    }
}
