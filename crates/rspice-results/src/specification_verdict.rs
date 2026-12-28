//! Immutable evaluation of the specifications sealed into a prepared run.

use std::borrow::Borrow;
use std::collections::HashSet;

use rspice_vocabulary::product::{AnalysisInstanceId, SpecificationId};

use crate::analysis_result::AnalysisResult;
use crate::analysis_type::AnalysisType;
use crate::family_measurements::FamilyMemberId;
use crate::provenance::AnalysisResultPvtPoint;
use crate::run::UnrunSolve;
use crate::specification::PreparedSpecification;
use crate::specification::{
    MissingMeasurementPolicy, MonteCarloSpecificationGate, NominalFailurePolicy, SpecPointScope,
    SpecificationPolicy, SpecificationRole,
};
use crate::waveform::RetainedWaveform;

/// Terminal outcome for one frozen specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecificationVerdictStatus {
    Pass,
    BoundFailure,
    MeasurementFailure,
    MissingEvidence,
}

/// Exact terminal judgment retained with a run.
///
/// Floating-point values are compared bitwise. The evaluator admits only
/// finite values, making this a true equivalence relation suitable for
/// validating a persisted verdict against a fresh deterministic evaluation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecificationVerdict {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    specification_id: Option<SpecificationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requirement_key: Option<String>,
    measurement: String,
    status: SpecificationVerdictStatus,
    worst_value: Option<f64>,
    signed_margin: Option<f64>,
    evidence_count: u64,
    /// Number of accepted in-bound samples across the governed evidence set.
    /// Statistical gating classifies the retained analyses by type at the
    /// acceptance boundary; legacy rows preserve zero because their
    /// historical verdict schema never claimed a passing population.
    #[serde(default)]
    passing_evidence_count: u64,
    /// Solves the requirement was to be read from that the run never made, or
    /// that ran and gave it nothing. A requirement with one is not met,
    /// whatever the others hold.
    #[serde(default, skip_serializing_if = "is_zero")]
    missing_count: u64,
    source_instance_id: Option<AnalysisInstanceId>,
    /// Which member of a result family supplied the worst value, when the worst
    /// value came from one.
    ///
    /// `None` covers every verdict answered by an analysis-level measurement,
    /// and every verdict from history written before families attributed their
    /// members. It never means "the first member": a worst case that cannot be
    /// named is reported as unnamed rather than guessed at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worst_member: Option<FamilyMemberId>,
}

/// Whether a count is left out of the saved verdict.
#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl PartialEq for SpecificationVerdict {
    fn eq(&self, other: &Self) -> bool {
        self.specification_id == other.specification_id
            && self.requirement_key == other.requirement_key
            && self.measurement == other.measurement
            && self.status == other.status
            && self.worst_value.map(f64::to_bits) == other.worst_value.map(f64::to_bits)
            && self.signed_margin.map(f64::to_bits) == other.signed_margin.map(f64::to_bits)
            && self.evidence_count == other.evidence_count
            && self.passing_evidence_count == other.passing_evidence_count
            && self.missing_count == other.missing_count
            && self.source_instance_id == other.source_instance_id
            && self.worst_member == other.worst_member
    }
}

impl Eq for SpecificationVerdict {}

impl SpecificationVerdict {
    #[must_use]
    pub const fn specification_id(&self) -> Option<SpecificationId> {
        self.specification_id
    }

    #[must_use]
    pub fn requirement_key(&self) -> Option<&str> {
        self.requirement_key.as_deref()
    }

    #[must_use]
    pub fn measurement(&self) -> &str {
        &self.measurement
    }

    #[must_use]
    pub const fn status(&self) -> SpecificationVerdictStatus {
        self.status
    }

    #[must_use]
    pub const fn worst_value(&self) -> Option<f64> {
        self.worst_value
    }

    #[must_use]
    pub const fn signed_margin(&self) -> Option<f64> {
        self.signed_margin
    }

    #[must_use]
    pub const fn evidence_count(&self) -> u64 {
        self.evidence_count
    }

    #[must_use]
    pub const fn passing_evidence_count(&self) -> u64 {
        self.passing_evidence_count
    }

    /// Solves that were to answer the requirement and did not: never made,
    /// or ran and gave it nothing.
    #[must_use]
    pub const fn missing_count(&self) -> u64 {
        self.missing_count
    }

    #[must_use]
    pub const fn source_instance_id(&self) -> Option<AnalysisInstanceId> {
        self.source_instance_id
    }

    /// The family member that supplied the worst value, when one did.
    #[must_use]
    pub const fn worst_member(&self) -> Option<&FamilyMemberId> {
        self.worst_member.as_ref()
    }

    /// Judge one frozen requirement set against retained evidence.
    ///
    /// The judge, for every surface that has to state a verdict. A guard
    /// band, a point scope and a producing-analysis binding are requirement
    /// semantics: they belong to the requirement, not to the moment a run
    /// reaches its terminal state. A reader watching a run stream is
    /// therefore shown the answer this function gives over the evidence
    /// retained so far, and sealing the run re-asks the same question of the
    /// same function — so nothing about a row may change at the terminality
    /// boundary unless the evidence itself changed.
    ///
    /// It is exposed because the Results specification sheet used to keep a
    /// projection of its own for the streaming case, which knew about none of
    /// the three and additionally refused any measurement published by more
    /// than one prepared task. Verdicts visibly flipped the instant a run
    /// completed, and an ordinary corner sweep read as an ambiguous lineage
    /// until it did.
    ///
    /// Every solve is among `analyses`: what a run has not solved is judged
    /// with the run.
    #[must_use]
    pub fn evaluate<'a, W: AsRef<RetainedWaveform> + 'a>(
        specifications: &[PreparedSpecification],
        analyses: impl IntoIterator<Item = &'a AnalysisResult<W>> + Clone,
    ) -> Vec<Self> {
        evaluate_specifications(specifications, analyses, &[])
    }
}

/// What a solve gave a requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    /// A value.
    Value,
    /// Nothing: the simulation or the measurement failed.
    Failed,
    /// Nothing, though it ran and the analysis gives a value elsewhere.
    Unmeasured,
    /// Nothing: it never ran.
    NotRun,
}

/// Where in a run a value is: the analysis that gave it, and the member of its
/// family that did when the analysis solved one in itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evidence {
    /// The analysis, by its place in the run.
    pub analysis: usize,
    /// The member, by its place in the analysis's family.
    pub sample: Option<usize>,
}

/// Where a candidate comes from: the evidence set the judge was handed, by
/// position, or its list of solves that never ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CandidateSource {
    Analysis(usize),
    Unrun(usize),
}

/// One solve that answers a requirement, or was to, as the judge reads it.
pub(crate) struct Candidate {
    pub(crate) value: Option<f64>,
    pub(crate) reading: Reading,
    /// Why a candidate that was not measured holds no value, when its
    /// producer said.
    pub(crate) failure: Option<String>,
    pub(crate) signed_margin: Option<f64>,
    source_instance_id: AnalysisInstanceId,
    pub(crate) is_monte_carlo: bool,
    /// Which family member produced this candidate, for evidence that came
    /// from one. Analysis-level measurements carry `None`.
    pub(crate) member: Option<FamilyMemberId>,
    /// That member's place in its analysis's family.
    sample: Option<usize>,
    pub(crate) source: CandidateSource,
}

impl Candidate {
    /// Where in the run its value is; `None` for a solve that never ran.
    pub(crate) fn evidence(&self) -> Option<Evidence> {
        match self.source {
            CandidateSource::Analysis(analysis) => Some(Evidence {
                analysis,
                sample: self.sample,
            }),
            CandidateSource::Unrun(_) => None,
        }
    }

    /// Whether the solve was made, whatever it gave.
    pub(crate) fn ran(&self) -> bool {
        self.reading != Reading::NotRun
    }

    /// Whether the requirement has no reading of it, for or against.
    fn is_missing(&self) -> bool {
        matches!(self.reading, Reading::Unmeasured | Reading::NotRun)
    }

    /// The place of the candidate among the others, the worst first: what
    /// failed, what broke the limit, what is missing, and what holds.
    fn severity(&self) -> u8 {
        match self.reading {
            Reading::Failed => 0,
            Reading::Value if self.signed_margin.is_some_and(|margin| margin < 0.0) => 1,
            Reading::Unmeasured | Reading::NotRun => 2,
            Reading::Value => 3,
        }
    }
}

impl PreparedSpecification {
    /// Whether this analysis is evidence for the retained requirement.
    pub fn admits_analysis<W: AsRef<RetainedWaveform>>(
        &self,
        analysis: &AnalysisResult<W>,
    ) -> bool {
        analysis.provenance().is_some_and(|provenance| {
            self.admits(
                provenance.authored_source_instance_id(),
                provenance.pvt_point(),
            )
        })
    }

    /// Whether a solve of the test's `analysis` at `point` is evidence for
    /// the requirement.
    fn admits(&self, analysis: AnalysisInstanceId, point: Option<&AnalysisResultPvtPoint>) -> bool {
        self.entry().scope.admits(point)
            && self
                .definition()
                .and_then(|definition| definition.producing_analysis)
                .is_none_or(|expected| expected == analysis)
    }

    pub fn guard_band(&self) -> f64 {
        self.definition()
            .and_then(|definition| definition.guard_band)
            .unwrap_or(0.0)
    }

    /// Subtract the guard band from the margin, preserving the evaluator's
    /// operation order even when adding it to a bound would round it away.
    pub fn signed_margin(&self, value: f64) -> Option<f64> {
        signed_margin(self.entry().min, self.entry().max, value)
            .map(|margin| margin - self.guard_band())
    }

    /// Every trial of one Monte Carlo analysis that answers this requirement,
    /// in retained order, judged as the yield gate counts it.
    ///
    /// The same candidates and the same passing rule as
    /// [`blocking_specifications`], so a yield stated from these cannot differ
    /// from the population the sign-off divides: a trial that did not converge
    /// is a failing trial with no value, a guard band narrows what passes, the
    /// value is in the requirement's unit, and a trial outside the
    /// requirement's scope or producing analysis is not one of its trials.
    #[must_use]
    pub fn judge_trials<'a, W: AsRef<RetainedWaveform> + 'a>(
        &self,
        analysis: &'a AnalysisResult<W>,
    ) -> Vec<TrialJudgment> {
        if analysis.analysis_type != AnalysisType::MonteCarlo {
            return Vec::new();
        }
        self.judge_trials_of(std::iter::once(analysis))
    }

    /// Every Monte Carlo trial among `analyses` that answers this
    /// requirement, in retained order, judged as [`Self::judge_trials`]
    /// judges a family's: a family's members and Corners & sweeps' trials,
    /// each an analysis at a point of its own, alike. An analysis that is no
    /// trial, such as the nominal point's, is none of them.
    #[must_use]
    pub fn judge_trials_of<'a, W: AsRef<RetainedWaveform> + 'a>(
        &self,
        analyses: impl IntoIterator<Item = &'a AnalysisResult<W>>,
    ) -> Vec<TrialJudgment> {
        candidates_for(self, analyses, &[])
            .iter()
            .filter(|candidate| candidate.is_monte_carlo)
            .map(|candidate| TrialJudgment {
                value: candidate.value,
                passing: candidate_is_passing(candidate),
            })
            .collect()
    }
}

/// One Monte Carlo trial, as one requirement judged it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrialJudgment {
    /// The trial's finite value in the requirement's unit; `None` when the
    /// trial produced none.
    pub value: Option<f64>,
    pub passing: bool,
}

/// Judge each requirement over `analyses`, and over the solves in `unrun`
/// that were to answer it.
pub(crate) fn evaluate_specifications<'a, W: AsRef<RetainedWaveform> + 'a>(
    specifications: &[PreparedSpecification],
    analyses: impl IntoIterator<Item = &'a AnalysisResult<W>> + Clone,
    unrun: &[UnrunSolve<'_>],
) -> Vec<SpecificationVerdict> {
    specifications
        .iter()
        .map(|specification| evaluate_specification(specification, analyses.clone(), unrun))
        .collect()
}

fn evaluate_specification<'a, W: AsRef<RetainedWaveform> + 'a>(
    specification: &PreparedSpecification,
    analyses: impl IntoIterator<Item = &'a AnalysisResult<W>>,
    unrun: &[UnrunSolve<'_>],
) -> SpecificationVerdict {
    let mut candidates = candidates_for(specification, analyses, unrun);
    verdict_over(specification, &mut candidates)
}

/// The verdict one requirement's candidates answer to.
///
/// Sorts the candidates worst first, as [`status_of`] does, so a caller that
/// placed them itself reads the worst one where the verdict found it.
pub(crate) fn verdict_over<C: Borrow<Candidate>>(
    specification: &PreparedSpecification,
    candidates: &mut [C],
) -> SpecificationVerdict {
    let spec = specification.entry();
    let definition = specification.definition();
    let specification_id = definition.map(|definition| definition.id);
    let requirement_key = definition.map(|definition| definition.requirement_key.clone());
    let missing = candidates
        .iter()
        .filter(|candidate| (*candidate).borrow().is_missing())
        .count();
    let missing_count = u64::try_from(missing).unwrap_or(u64::MAX);
    let evidence_count = u64::try_from(candidates.len() - missing).unwrap_or(u64::MAX);
    let passing_evidence_count = definition.map_or(0, |_| {
        u64::try_from(
            candidates
                .iter()
                .filter(|candidate| candidate_is_passing((*candidate).borrow()))
                .count(),
        )
        .unwrap_or(u64::MAX)
    });
    let status = status_of(candidates);
    // The worst of what the run did read: a solve it never made has no value.
    let worst: Option<&Candidate> = worst_read(candidates);
    SpecificationVerdict {
        specification_id,
        requirement_key,
        measurement: spec.measurement.clone(),
        status,
        worst_value: worst.and_then(|worst| worst.value),
        signed_margin: worst.and_then(|worst| worst.signed_margin),
        evidence_count,
        passing_evidence_count,
        missing_count,
        source_instance_id: worst.map(|worst| worst.source_instance_id),
        worst_member: worst.and_then(|worst| worst.member.clone()),
    }
}

/// The worst candidate that was read, of candidates [`status_of`] has sorted.
pub(crate) fn worst_read<C: Borrow<Candidate>>(candidates: &[C]) -> Option<&Candidate> {
    candidates
        .iter()
        .map(|candidate| -> &Candidate { candidate.borrow() })
        .find(|candidate| !candidate.is_missing())
}

/// Every solve that answers one requirement, or was to, in retained order:
/// each admitted analysis's own measurement, then its family members' values,
/// then the solves in `unrun`.
///
/// A solve that left no value is a candidate where its analysis is one the
/// requirement is read from: an analysis that gives the measurement at another
/// point, or, where nothing gives it, one that never succeeded, so that what
/// it would have given is not known.
pub(crate) fn candidates_for<'a, W: AsRef<RetainedWaveform> + 'a>(
    specification: &PreparedSpecification,
    analyses: impl IntoIterator<Item = &'a AnalysisResult<W>>,
    unrun: &[UnrunSolve<'_>],
) -> Vec<Candidate> {
    let admitted = analyses
        .into_iter()
        .enumerate()
        .filter(|(_, analysis)| specification.admits_analysis(analysis))
        .collect::<Vec<_>>();
    let evidence = admitted
        .iter()
        .map(|(position, analysis)| evidence_of(specification, *position, analysis))
        .collect::<Vec<_>>();
    let unrun = unrun
        .iter()
        .enumerate()
        .filter(|(_, solve)| specification.admits(solve.analysis, solve.pvt_point))
        .collect::<Vec<_>>();
    if unrun.is_empty() && evidence.iter().all(|given| !given.is_empty()) {
        return evidence.into_iter().flatten().collect();
    }

    let authored = |analysis: &AnalysisResult<W>| {
        analysis.provenance().map(|provenance| {
            (
                provenance.authored_source_instance_id(),
                analysis.analysis_type,
            )
        })
    };
    let mut read_from = admitted
        .iter()
        .zip(&evidence)
        .filter(|(_, given)| !given.is_empty())
        .filter_map(|((_, analysis), _)| authored(analysis))
        .collect::<HashSet<_>>();
    if read_from.is_empty() {
        read_from.extend(
            admitted
                .iter()
                .filter_map(|(_, analysis)| authored(analysis)),
        );
        read_from.extend(
            unrun
                .iter()
                .map(|(_, solve)| (solve.analysis, solve.analysis_type)),
        );
        for (_, analysis) in &admitted {
            if analysis.success
                && let Some(analysis) = authored(analysis)
            {
                read_from.remove(&analysis);
            }
        }
    }

    let mut candidates = Vec::new();
    for ((position, analysis), given) in admitted.iter().zip(evidence) {
        if !given.is_empty() {
            candidates.extend(given);
        } else if let Some(source) = authored(analysis).filter(|source| read_from.contains(source))
        {
            let trial = trial_of(
                analysis
                    .provenance()
                    .and_then(|provenance| provenance.pvt_point()),
            );
            candidates.push(Candidate {
                value: None,
                reading: if analysis.success {
                    Reading::Unmeasured
                } else {
                    Reading::Failed
                },
                failure: (!analysis.success).then(|| {
                    analysis
                        .error_message
                        .clone()
                        .unwrap_or_else(|| "the simulation failed".to_owned())
                }),
                signed_margin: None,
                source_instance_id: source.0,
                is_monte_carlo: analysis.analysis_type == AnalysisType::MonteCarlo
                    || trial.is_some(),
                member: trial,
                sample: None,
                source: CandidateSource::Analysis(*position),
            });
        }
    }
    candidates.extend(
        unrun
            .into_iter()
            .filter(|(_, solve)| read_from.contains(&(solve.analysis, solve.analysis_type)))
            .map(|(position, solve)| {
                let trial = trial_of(solve.pvt_point);
                Candidate {
                    value: None,
                    reading: Reading::NotRun,
                    failure: None,
                    signed_margin: None,
                    source_instance_id: solve.analysis,
                    is_monte_carlo: solve.analysis_type == AnalysisType::MonteCarlo
                        || trial.is_some(),
                    member: trial,
                    sample: None,
                    source: CandidateSource::Unrun(position),
                }
            }),
    );
    candidates
}

/// The trial a point drew, as a family member names it.
fn trial_of(point: Option<&AnalysisResultPvtPoint>) -> Option<FamilyMemberId> {
    point
        .and_then(AnalysisResultPvtPoint::trial)
        .map(crate::provenance::AnalysisResultTrial::member)
}

/// Every value one admitted analysis gives a requirement: its own
/// measurement, then its family members' values.
fn evidence_of<W: AsRef<RetainedWaveform>>(
    specification: &PreparedSpecification,
    position: usize,
    analysis: &AnalysisResult<W>,
) -> Vec<Candidate> {
    let spec = specification.entry();
    let Some(provenance) = analysis.provenance() else {
        return Vec::new();
    };
    let source_instance_id = provenance.authored_source_instance_id();
    // A Monte Carlo run's trial is an analysis at a point of its own,
    // and its evidence is that trial's, as a family member's is.
    let trial = trial_of(provenance.pvt_point());
    let is_monte_carlo = analysis.analysis_type == AnalysisType::MonteCarlo || trial.is_some();
    let make = |value: Option<f64>,
                unit: Option<&rspice_core::analysis::MeasurementUnit>,
                measured: bool,
                failure: Option<String>,
                member: Option<FamilyMemberId>| {
        let value = if !spec.unit.trim().is_empty() {
            value.and_then(|value| {
                unit.map_or(Ok(value), |unit| unit.convert_value(value, &spec.unit))
                    .ok()
            })
        } else {
            value
        };
        let value = value.filter(|value| value.is_finite());
        let measurement_passed = analysis.success && value.is_some() && measured;
        Candidate {
            value,
            reading: if measurement_passed {
                Reading::Value
            } else {
                Reading::Failed
            },
            failure: failure.filter(|_| !measurement_passed),
            signed_margin: value.and_then(|value| specification.signed_margin(value)),
            source_instance_id,
            is_monte_carlo,
            member,
            sample: None,
            source: CandidateSource::Analysis(position),
        }
    };

    let analysis_level = specification
        .definition()
        .and_then(|definition| definition.output)
        .map_or_else(
            || analysis.scalar_evidence(&spec.measurement),
            |output| analysis.saved_output_evidence(output),
        )
        .into_iter()
        .map(|evidence| {
            make(
                evidence.value,
                evidence.unit.as_ref(),
                evidence.passed,
                evidence.failure,
                trial.clone(),
            )
        });

    // A family that measured its own members answers the limit over all
    // of them. This is what makes a Monte Carlo trial set or an
    // in-analysis sweep a spread a specification can judge rather than
    // one reduced number: without it the worst retained member is
    // invisible, and a yield gate divides by nothing.
    let member_level = analysis
        .family_metadata
        .iter()
        .flat_map(|metadata| metadata.member_measurements())
        .enumerate()
        .filter_map(|(sample, member)| {
            let evidence = member.evidence_for(&spec.measurement)?;
            Some(Candidate {
                sample: Some(sample),
                ..make(
                    evidence.value,
                    evidence.unit.as_ref(),
                    evidence.passed,
                    None,
                    Some(member.member.clone()),
                )
            })
        });

    analysis_level.chain(member_level).collect()
}

/// Whether one candidate holds: it was measured, and inside the guarded
/// limit when it has one.
pub(crate) fn candidate_is_passing(candidate: &Candidate) -> bool {
    candidate.reading == Reading::Value
        && candidate.signed_margin.is_none_or(|margin| margin >= 0.0)
}

/// The terminal status one evidence set answers to, worst candidate first.
///
/// Sorts in place, so the caller that also needs the worst candidate reads it
/// at index zero rather than searching again. Extracted because the acceptance
/// gate has to ask the same question of a *subset* of the same evidence — the
/// non-Monte-Carlo candidates, once the yield gate has answered for the trials
/// — and a second copy of this ordering is how the gate would come to disagree
/// with the verdict it was handed.
pub(crate) fn status_of<C: Borrow<Candidate>>(candidates: &mut [C]) -> SpecificationVerdictStatus {
    candidates.sort_by(|left, right| {
        let (left, right) = (left.borrow(), right.borrow());
        left.severity()
            .cmp(&right.severity())
            .then_with(|| compare_margin(left.signed_margin, right.signed_margin))
    });
    match candidates
        .first()
        .map(|worst| -> &Candidate { worst.borrow() })
        .map(Candidate::severity)
    {
        Some(0) => SpecificationVerdictStatus::MeasurementFailure,
        Some(1) => SpecificationVerdictStatus::BoundFailure,
        None | Some(2) => SpecificationVerdictStatus::MissingEvidence,
        Some(_) => SpecificationVerdictStatus::Pass,
    }
}

/// The Monte Carlo trials among one requirement's candidates, as the yield
/// gate counts them: every trial once, and the ones that hold.
///
/// One trial is one draw of the statistical parameters, solved at every
/// point the run took it to: one die at several conditions. It holds only
/// where it held at each of them, and a point where it gave no value is one
/// where it did not.
///
/// A trial that failed to simulate is one that did not hold. A trial that
/// never started says nothing of the yield, and one that was stopped part way
/// says something only where it had already failed: neither is in the total.
///
/// One count for the gate and for every surface that states a yield, so a
/// yield shown beside a limit is the population the sign-off divides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrialCount {
    pub(crate) passing: usize,
    /// The trials the yield is over.
    pub(crate) total: usize,
    /// The trials the run was to solve.
    pub(crate) planned: usize,
}

pub(crate) fn trial_count<C: Borrow<Candidate>>(candidates: &[C]) -> TrialCount {
    let trials = candidates
        .iter()
        .map(|candidate| -> &Candidate { candidate.borrow() })
        .filter(|candidate| candidate.is_monte_carlo)
        .collect::<Vec<_>>();
    let draws = joined_draws(
        &trials
            .iter()
            .map(|candidate| candidate.member.as_ref())
            .collect::<Vec<_>>(),
    );
    let (mut passing, mut failing) = (0, 0);
    for draw in &draws {
        let at = || draw.iter().map(|at| trials[*at]);
        if at().any(|solve| solve.ran() && !candidate_is_passing(solve)) {
            failing += 1;
        } else if at().all(Candidate::ran) {
            passing += 1;
        }
    }
    TrialCount {
        passing,
        total: passing + failing,
        planned: draws.len(),
    }
}

/// Each Monte Carlo trial once, in the order it first stands in `members`:
/// the positions that are its draw, at whichever points and from whichever
/// analyses it was read. A draw is the trial's number and seed, and a
/// sequence trial's policy; an entry that is no trial's draw, a value an
/// analysis measured as a whole, stands alone.
pub(crate) fn joined_draws(members: &[Option<&FamilyMemberId>]) -> Vec<Vec<usize>> {
    let mut draws: Vec<Vec<usize>> = Vec::new();
    let mut found: std::collections::HashMap<(usize, u64, Option<&str>), usize> =
        std::collections::HashMap::new();
    for (at, member) in members.iter().enumerate() {
        let draw = match member {
            Some(FamilyMemberId::MonteCarloTrial { index, seed }) => Some((*index, *seed, None)),
            Some(FamilyMemberId::MonteCarloSequenceTrial {
                index,
                seed,
                policy,
            }) => Some((*index, *seed, Some(policy.as_str()))),
            Some(FamilyMemberId::SweepPoint { .. } | FamilyMemberId::Corner { .. }) | None => None,
        };
        match draw.and_then(|draw| found.get(&draw).copied()) {
            Some(known) => draws[known].push(at),
            None => {
                if let Some(draw) = draw {
                    found.insert(draw, draws.len());
                }
                draws.push(vec![at]);
            }
        }
    }
    draws
}

/// How many of `specifications` keep their run from being accepted.
pub(crate) fn blocking_specifications<'a, W: AsRef<RetainedWaveform> + 'a>(
    specifications: &[PreparedSpecification],
    policy: &SpecificationPolicy,
    verdicts: &[SpecificationVerdict],
    analyses: impl IntoIterator<Item = &'a AnalysisResult<W>> + Clone,
    unrun: &[UnrunSolve<'_>],
) -> usize {
    specifications
        .iter()
        .zip(verdicts)
        .filter(|(specification, verdict)| {
            blocks_acceptance(specification, policy, verdict, analyses.clone(), unrun)
        })
        .count()
}

/// Whether one requirement's verdict keeps the run from being accepted.
pub(crate) fn blocks_acceptance<'a, W: AsRef<RetainedWaveform> + 'a>(
    specification: &PreparedSpecification,
    policy: &SpecificationPolicy,
    verdict: &SpecificationVerdict,
    analyses: impl IntoIterator<Item = &'a AnalysisResult<W>>,
    unrun: &[UnrunSolve<'_>],
) -> bool {
    let definition = specification.definition();
    if definition.is_some_and(|definition| {
        definition.waiver.is_some() || definition.role != SpecificationRole::Blocking
    }) {
        return false;
    }

    let status_blocks = |status| match status {
        SpecificationVerdictStatus::Pass => false,
        SpecificationVerdictStatus::MissingEvidence => {
            policy.missing_measurement == MissingMeasurementPolicy::FailClosed
        }
        SpecificationVerdictStatus::BoundFailure
        | SpecificationVerdictStatus::MeasurementFailure => {
            !(policy.nominal_failure == NominalFailurePolicy::RecordDisposition
                && matches!(specification.entry().scope, SpecPointScope::Nominal))
        }
    };

    if matches!(
        policy.monte_carlo,
        MonteCarloSpecificationGate::YieldAtLeast { .. }
    ) && definition.is_some()
    {
        let mut candidates = candidates_for(specification, analyses, unrun);
        let count = trial_count(&candidates);
        if count.total > 0 {
            // Through the gate's own predicate, so the row the registry
            // draws and the sign-off this decides cannot disagree about
            // the same population.
            let yield_blocks = !policy.monte_carlo.clears(
                u64::try_from(count.passing).unwrap_or(u64::MAX),
                u64::try_from(count.total).unwrap_or(u64::MAX),
            );
            // The yield gate answers for the trials, and only for
            // them. A specification is routinely governed by corner
            // and parametric evidence as well, and a passing yield
            // says nothing about that — so this is the OR of the two,
            // never the first one that had an answer. Returning here
            // read a failed corner as "not blocked". A trial that never ran
            // is not one the yield answers for either.
            candidates.retain(|candidate| !candidate.is_monte_carlo || !candidate.ran());
            let other_blocks = !candidates.is_empty() && status_blocks(status_of(&mut candidates));
            return yield_blocks || other_blocks;
        }
    }

    status_blocks(verdict.status)
}

fn signed_margin(minimum: Option<f64>, maximum: Option<f64>, value: f64) -> Option<f64> {
    match (minimum, maximum) {
        (Some(minimum), Some(maximum)) => Some((value - minimum).min(maximum - value)),
        (Some(minimum), None) => Some(value - minimum),
        (None, Some(maximum)) => Some(maximum - value),
        (None, None) => None,
    }
}

fn compare_margin(left: Option<f64>, right: Option<f64>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
    }
}

#[cfg(test)]
mod tests;
