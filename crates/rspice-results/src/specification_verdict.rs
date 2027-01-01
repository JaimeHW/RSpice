//! Immutable evaluation of the specifications sealed into a prepared run.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};

use rspice_vocabulary::product::{AnalysisInstanceId, SpecificationId};

use crate::analysis_result::AnalysisResult;
use crate::analysis_type::AnalysisType;
use crate::family_measurements::FamilyMemberId;
use crate::provenance::AnalysisResultPvtPoint;
use crate::run::UnrunSolve;
use crate::specification::PreparedSpecification;
use crate::specification::{
    MissingMeasurementPolicy, MonteCarloSpecificationGate, NominalFailurePolicy, SpecEntry,
    SpecPointScope, SpecificationPolicy, SpecificationRole,
};
use crate::verification::points::RunPoints;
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
    /// The points and Monte Carlo trials that answered it, each once however
    /// many analyses gave its value.
    evidence_count: u64,
    /// How many of those are in bound.
    /// Statistical gating classifies the retained analyses by type at the
    /// acceptance boundary; legacy rows preserve zero because their
    /// historical verdict schema never claimed a passing population.
    #[serde(default)]
    passing_evidence_count: u64,
    /// The points and trials it was to be read at that the run never solved
    /// whole, or that ran and gave it nothing. A requirement with one is not
    /// met, whatever the others hold.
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

    /// Points and trials that were to answer the requirement and did not:
    /// never solved whole, or ran and gave it nothing.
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
    /// Nothing yet: what it gave holds as far as the run went, and it reads
    /// on past where the run was cut short.
    Undecided,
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

    /// Whether the solve was made to its end, so that it says something of
    /// the requirement whatever it gave.
    fn answered(&self) -> bool {
        !matches!(self.reading, Reading::NotRun | Reading::Undecided)
    }

    /// Whether the requirement has no reading of it, for or against.
    fn is_missing(&self) -> bool {
        matches!(
            self.reading,
            Reading::Unmeasured | Reading::Undecided | Reading::NotRun
        )
    }

    /// Why the solve decides nothing, for one that was cut short.
    pub(crate) fn why_undecided(&self) -> Option<&str> {
        (self.reading == Reading::Undecided)
            .then_some(self.failure.as_deref())
            .flatten()
    }

    /// The place of the candidate among the others, the worst first: what
    /// failed, what broke the limit, what is missing, and what holds.
    fn severity(&self) -> u8 {
        match self.reading {
            Reading::Failed => 0,
            Reading::Value if self.signed_margin.is_some_and(|margin| margin < 0.0) => 1,
            Reading::Unmeasured | Reading::Undecided | Reading::NotRun => 2,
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
            self.entry().scope.admits_analysis(analysis)
                && self.is_read_from(provenance.authored_source_instance_id())
        })
    }

    /// Whether the requirement reads the test's `analysis`.
    fn is_read_from(&self, analysis: AnalysisInstanceId) -> bool {
        self.definition()
            .and_then(|definition| definition.producing_analysis)
            .is_none_or(|expected| expected == analysis)
    }

    pub fn guard_band(&self) -> f64 {
        self.definition()
            .and_then(|definition| definition.guard_band)
            .unwrap_or(0.0)
    }

    /// The lowest and highest value the requirement admits: its limit less
    /// its guard band. A picture draws these and a statistic is stated
    /// against them; whether one value holds is [`Self::signed_margin`]'s.
    #[must_use]
    pub fn bounds_in_force(&self) -> (Option<f64>, Option<f64>) {
        less_guard_band((self.entry().min, self.entry().max), self.guard_band())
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
        let points = RunPoints::collect([analysis], |_| true, &[]);
        self.judge_trials_of(&[analysis], &points)
    }

    /// Every Monte Carlo trial among `analyses` that answers this
    /// requirement, in retained order, judged as [`Self::judge_trials`]
    /// judges a family's: a family's members and Corners & sweeps' trials,
    /// each an analysis at a point of its own, alike. An analysis that is no
    /// trial, such as the nominal point's, is none of them. A trial whose
    /// value several analyses give is one trial. `points` are those of
    /// `analyses`.
    #[must_use]
    pub(crate) fn judge_trials_of<W: AsRef<RetainedWaveform>>(
        &self,
        analyses: &[&AnalysisResult<W>],
        points: &RunPoints,
    ) -> Vec<TrialJudgment> {
        let candidates = candidates_for(self, analyses.iter().copied(), &[]);
        answers(&candidates, points)
            .iter()
            .filter(|answer| answer.is_a_trials_sample())
            .map(|answer| TrialJudgment {
                value: answer.read().and_then(|read| read.value),
                passing: answer.holds(),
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
    if specifications.is_empty() {
        return Vec::new();
    }
    let points = RunPoints::collect(
        analyses.clone(),
        |analysis| analysis.provenance().is_some(),
        unrun,
    );
    specifications
        .iter()
        .map(|specification| {
            let candidates = candidates_for(specification, analyses.clone(), unrun);
            let answers = answers(&candidates, &points);
            verdict_over(
                specification,
                &mut candidates.iter().collect::<Vec<_>>(),
                &answers,
            )
        })
        .collect()
}

/// The verdict one requirement's candidates answer to, counted over the
/// `answers` they give.
///
/// Sorts the candidates worst first, as [`status_of`] does, so a caller that
/// placed them itself reads the worst one where the verdict found it.
pub(crate) fn verdict_over(
    specification: &PreparedSpecification,
    candidates: &mut [&Candidate],
    answers: &[Answer<'_>],
) -> SpecificationVerdict {
    let spec = specification.entry();
    let definition = specification.definition();
    let specification_id = definition.map(|definition| definition.id);
    let requirement_key = definition.map(|definition| definition.requirement_key.clone());
    let count = |of: &dyn Fn(&Answer<'_>) -> bool| {
        u64::try_from(answers.iter().filter(|answer| of(answer)).count()).unwrap_or(u64::MAX)
    };
    let missing = SpecificationVerdictStatus::MissingEvidence;
    let missing_count = count(&|answer| answer.status == missing);
    let evidence_count = count(&|answer| answer.status != missing);
    let passing_evidence_count = definition.map_or(0, |_| count(&|answer| answer.holds()));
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

/// What a run says of a requirement at one place: a point of the run, or one
/// Monte Carlo trial at a point.
///
/// Several analyses of a test can give the same value there, as an operating
/// point and a transient both give `max(V(out))`. They answer together, the
/// worst of them for all: a point or a trial is one sample however many
/// analyses solved it.
pub(crate) struct Answer<'c> {
    /// The solves that answer it there, the worst first.
    solves: Vec<&'c Candidate>,
    /// What they say together.
    pub(crate) status: SpecificationVerdictStatus,
    /// The point, by its place among the run's.
    pub(crate) point: Option<usize>,
}

impl Answer<'_> {
    /// The solve its value is read from: the worst, or where none gave a
    /// reading, one that ran.
    pub(crate) fn read(&self) -> Option<&Candidate> {
        worst_read(&self.solves).or_else(|| self.solves.iter().copied().find(|solve| solve.ran()))
    }

    /// Whether every solve there holds.
    pub(crate) fn holds(&self) -> bool {
        self.status == SpecificationVerdictStatus::Pass
    }

    /// Whether it is a Monte Carlo trial that says something: one solved
    /// whole, or one that has failed already. This is the trial as
    /// [`trial_count`] counts it.
    pub(crate) fn is_a_trials_sample(&self) -> bool {
        self.solves.iter().any(|solve| solve.is_monte_carlo)
            && (self.solves.iter().all(|solve| solve.answered())
                || self
                    .solves
                    .iter()
                    .any(|solve| solve.answered() && !candidate_is_passing(solve)))
    }

    /// Whether every solve there was made.
    pub(crate) fn ran(&self) -> bool {
        self.solves.iter().all(|solve| solve.ran())
    }
}

/// One requirement's candidates by the place they answer it at, in the order
/// each place first stands among them. A value a Monte Carlo analysis
/// measured as a whole is no trial's and stands alone.
pub(crate) fn answers<'c>(candidates: &'c [Candidate], points: &RunPoints) -> Vec<Answer<'c>> {
    let mut places: Vec<(Option<usize>, Vec<&'c Candidate>)> = Vec::new();
    let mut found: HashMap<(Option<usize>, Option<Draw<'c>>), usize> = HashMap::new();
    for candidate in candidates {
        let point = points.of_candidate(candidate);
        let draw = candidate.member.as_ref().and_then(draw_of);
        let alone = candidate.is_monte_carlo && draw.is_none();
        match found.get(&(point, draw)).filter(|_| !alone) {
            Some(known) => places[*known].1.push(candidate),
            None => {
                if !alone {
                    found.insert((point, draw), places.len());
                }
                places.push((point, vec![candidate]));
            }
        }
    }
    places
        .into_iter()
        .map(|(point, mut solves)| Answer {
            status: status_of(&mut solves),
            solves,
            point,
        })
        .collect()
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
        .filter(|(_, analysis)| {
            !analysis.is_unfinished() && specification.admits_analysis(analysis)
        })
        .collect::<Vec<_>>();
    let evidence = admitted
        .iter()
        .map(|(position, analysis)| evidence_of(specification, *position, analysis))
        .collect::<Vec<_>>();
    let unrun = unrun
        .iter()
        .enumerate()
        .filter(|(_, solve)| {
            specification.entry().scope.admits_solve(solve.pvt_point)
                && specification.is_read_from(solve.analysis)
        })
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

/// Why a value measured in `measured` cannot be held against what `asked`
/// states in its own unit: `The measurement is in A; the limit is in V.`
/// `None` where the one converts to the other, or `asked` states no unit.
#[must_use]
pub fn unit_mismatch(
    measured: &rspice_core::analysis::MeasurementUnit,
    asked: &SpecEntry,
) -> Option<String> {
    let unit = asked.unit.trim();
    if unit.is_empty() || measured.convert_value(1.0, unit).is_ok() {
        return None;
    }
    let of_measurement = match measured.symbol() {
        Some("1") => "The measurement has no unit".to_owned(),
        Some(symbol) => format!("The measurement is in {symbol}"),
        None => "The unit of the measurement is not known".to_owned(),
    };
    let asks = if asked.min.is_some() || asked.max.is_some() {
        "limit"
    } else {
        "specification"
    };
    Some(format!("{of_measurement}; the {asks} is in {unit}."))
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
                open: Option<String>,
                member: Option<FamilyMemberId>| {
        let mismatch = value
            .and(unit)
            .and_then(|measured| unit_mismatch(measured, spec));
        let value = match unit {
            Some(unit) if !spec.unit.trim().is_empty() => {
                value.and_then(|value| unit.convert_value(value, &spec.unit).ok())
            }
            _ => value,
        };
        let value = value.filter(|value| value.is_finite());
        let measurement_passed = analysis.success && value.is_some() && measured;
        let signed_margin = value.and_then(|value| specification.signed_margin(value));
        // A limit broken in the part of the run that was solved is broken.
        let broken = measurement_passed && signed_margin.is_some_and(|margin| margin < 0.0);
        if let Some(open) = open.filter(|_| analysis.success && !broken && mismatch.is_none()) {
            return Candidate {
                value: None,
                reading: Reading::Undecided,
                failure: Some(open),
                signed_margin: None,
                source_instance_id,
                is_monte_carlo,
                member,
                sample: None,
                source: CandidateSource::Analysis(position),
            };
        }
        Candidate {
            value,
            reading: if measurement_passed {
                Reading::Value
            } else {
                Reading::Failed
            },
            failure: failure.or(mismatch).filter(|_| !measurement_passed),
            signed_margin,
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
                evidence.open,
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
        if at().any(|solve| solve.answered() && !candidate_is_passing(solve)) {
            failing += 1;
        } else if at().all(Candidate::answered) {
            passing += 1;
        }
    }
    TrialCount {
        passing,
        total: passing + failing,
        planned: draws.len(),
    }
}

/// A Monte Carlo trial's draw: its number and seed, and a sequence trial's
/// policy.
type Draw<'m> = (usize, u64, Option<&'m str>);

/// The draw a family member is; `None` for one that is no trial.
fn draw_of(member: &FamilyMemberId) -> Option<Draw<'_>> {
    match member {
        FamilyMemberId::MonteCarloTrial { index, seed } => Some((*index, *seed, None)),
        FamilyMemberId::MonteCarloSequenceTrial {
            index,
            seed,
            policy,
        } => Some((*index, *seed, Some(policy.as_str()))),
        FamilyMemberId::SweepPoint { .. } | FamilyMemberId::Corner { .. } => None,
    }
}

/// Each Monte Carlo trial once, in the order it first stands in `members`:
/// the positions that are its draw, at whichever points and from whichever
/// analyses it was read. An entry that is no trial's draw, a value an
/// analysis measured as a whole, stands alone.
pub(crate) fn joined_draws(members: &[Option<&FamilyMemberId>]) -> Vec<Vec<usize>> {
    let mut draws: Vec<Vec<usize>> = Vec::new();
    let mut found: HashMap<Draw<'_>, usize> = HashMap::new();
    for (at, member) in members.iter().enumerate() {
        let draw = member.and_then(draw_of);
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

/// How a requirement keeps its run from being accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shortcoming {
    /// It fails, or the run gave nothing to judge it by.
    Fails,
    /// The run was cut short of deciding it.
    Undecided,
}

/// How many of a run's specifications keep it from being accepted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BlockingSpecifications {
    pub(crate) failing: usize,
    /// Those the run was cut short of deciding.
    pub(crate) undecided: usize,
}

impl BlockingSpecifications {
    pub(crate) fn any(self) -> bool {
        self.failing + self.undecided > 0
    }
}

/// How many of `specifications` keep their run from being accepted.
pub(crate) fn blocking_specifications<'a, W: AsRef<RetainedWaveform> + 'a>(
    specifications: &[PreparedSpecification],
    policy: &SpecificationPolicy,
    verdicts: &[SpecificationVerdict],
    analyses: impl IntoIterator<Item = &'a AnalysisResult<W>> + Clone,
    unrun: &[UnrunSolve<'_>],
) -> BlockingSpecifications {
    let mut blocking = BlockingSpecifications::default();
    for (specification, verdict) in specifications.iter().zip(verdicts) {
        match shortcoming(specification, policy, verdict, analyses.clone(), unrun) {
            Some(Shortcoming::Fails) => blocking.failing += 1,
            Some(Shortcoming::Undecided) => blocking.undecided += 1,
            None => {}
        }
    }
    blocking
}

/// Why nothing decides a requirement the run was cut short of answering, from
/// its candidates and the `status` they answer to.
pub(crate) fn why_undecided<C: Borrow<Candidate>>(
    status: SpecificationVerdictStatus,
    candidates: &[C],
) -> Option<&str> {
    (status == SpecificationVerdictStatus::MissingEvidence)
        .then(|| {
            candidates
                .iter()
                .find_map(|candidate| candidate.borrow().why_undecided())
        })
        .flatten()
}

/// How one requirement's verdict keeps the run from being accepted, when it
/// does.
pub(crate) fn shortcoming<'a, W: AsRef<RetainedWaveform> + 'a>(
    specification: &PreparedSpecification,
    policy: &SpecificationPolicy,
    verdict: &SpecificationVerdict,
    analyses: impl IntoIterator<Item = &'a AnalysisResult<W>>,
    unrun: &[UnrunSolve<'_>],
) -> Option<Shortcoming> {
    let definition = specification.definition();
    if definition.is_some_and(|definition| {
        definition.waiver.is_some() || definition.role != SpecificationRole::Blocking
    }) {
        return None;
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

    let of_status = |status, candidates: &[Candidate]| {
        status_blocks(status).then(|| match why_undecided(status, candidates) {
            Some(_) => Shortcoming::Undecided,
            None => Shortcoming::Fails,
        })
    };
    let by_yield = matches!(
        policy.monte_carlo,
        MonteCarloSpecificationGate::YieldAtLeast { .. }
    ) && definition.is_some();
    // Only these two ask the evidence again.
    let mut candidates =
        if by_yield || verdict.status == SpecificationVerdictStatus::MissingEvidence {
            candidates_for(specification, analyses, unrun)
        } else {
            Vec::new()
        };
    if by_yield {
        let count = trial_count(&candidates);
        if count.total > 0 {
            // Through the gate's own predicate, so the row the registry
            // draws and the sign-off this decides cannot disagree about
            // the same population.
            if !policy.monte_carlo.clears(
                u64::try_from(count.passing).unwrap_or(u64::MAX),
                u64::try_from(count.total).unwrap_or(u64::MAX),
            ) {
                return Some(Shortcoming::Fails);
            }
            // The yield gate answers for the trials, and only for
            // them. A specification is routinely governed by corner
            // and parametric evidence as well, and a passing yield
            // says nothing about that — so this is the OR of the two,
            // never the first one that had an answer. Returning here
            // read a failed corner as "not blocked". A trial that never ran,
            // or was cut short, is not one the yield answers for either.
            candidates.retain(|candidate| !candidate.is_monte_carlo || !candidate.answered());
            if candidates.is_empty() {
                return None;
            }
            let status = status_of(&mut candidates);
            return of_status(status, &candidates);
        }
    }

    of_status(verdict.status, &candidates)
}

/// `bounds` moved inwards by a guard band.
pub(crate) fn less_guard_band(
    (minimum, maximum): (Option<f64>, Option<f64>),
    guard_band: f64,
) -> (Option<f64>, Option<f64>) {
    (
        minimum.map(|minimum| minimum + guard_band),
        maximum.map(|maximum| maximum - guard_band),
    )
}

pub(crate) fn signed_margin(minimum: Option<f64>, maximum: Option<f64>, value: f64) -> Option<f64> {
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
