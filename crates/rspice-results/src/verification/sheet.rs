//! One row per specification, one cell per point, judged by the sealed judge.

use std::cell::OnceCell;
use std::collections::HashMap;

use rspice_vocabulary::product::{AnalysisInstanceId, SimulationPlanId, SpecificationId};

use super::points::{Point, PointAxis, RunPoints};
use super::statistics::{JointYield, Statistics};
use crate::analysis_result::AnalysisResult;
use crate::family_measurements::FamilyMemberId;
use crate::run::{EvidenceDomain, PointsRan, SimulationRun, UnrunSolve};
use crate::specification::{
    PreparedSpecification, PreparedSpecificationPolicy, SpecPointScope, SpecificationComparison,
    SpecificationRole, SpecificationWaiver,
};
use crate::specification_verdict::{
    Candidate, Evidence, SpecificationVerdict, SpecificationVerdictStatus, answers, candidates_for,
    less_guard_band, shortcoming, signed_margin, status_of, verdict_over, why_undecided,
    worst_read,
};
use crate::waveform::RetainedWaveform;

/// A passing value within this fraction of its limit is near it: of the
/// limit's own magnitude for a one-sided limit, of the span for a range.
pub const NEAR_LIMIT_FRACTION: f64 = 0.05;

/// What one point says about one specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellStatus {
    /// Measured, and inside the guarded limit when there is one.
    Pass,
    /// A pass within [`NEAR_LIMIT_FRACTION`] of the limit.
    Near,
    /// Outside the guarded limit.
    Fail,
    /// The measurement itself failed.
    Error,
    /// The specification's scope does not admit this point.
    Excluded,
    /// The point gave no value for the specification.
    Absent,
    /// The run was to solve the point and has not, or not all of its trials.
    NotRun,
}

/// One point's answer to one specification.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub status: CellStatus,
    /// The worst value the point gave, in the specification's unit.
    pub value: Option<f64>,
    /// That value's margin to the guarded limit; negative once broken.
    pub signed_margin: Option<f64>,
    /// How many answers the point gave, failed ones among them: its own,
    /// however many analyses gave the value, and one for each Monte Carlo
    /// trial solved there.
    pub evidence_count: usize,
    /// Why the worst of them holds no value, when it holds none and its
    /// producer said: `phaseMargin finds no frequency … crosses 0 dB`.
    pub failure: Option<String>,
    /// Where in the run that value is; where the point gave none, the
    /// analysis solved there that was to give it. `None` where none was.
    pub evidence: Option<Evidence>,
}

/// What a specification's row says of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    Pass,
    /// A pass whose worst value is within [`NEAR_LIMIT_FRACTION`] of its limit.
    Near,
    Fail,
    /// The worst evidence is a simulation or a measurement that failed.
    Error,
    /// No evidence answered it, or a point it was to be read at gave none:
    /// it did not run, or ran and gave nothing.
    NotMeasured,
    /// The run was cut short of deciding it: nothing of it failed, and it
    /// reads on past where the run ended.
    NotDecided,
    /// It has a waiver and would otherwise fail.
    Waived,
    /// It has no limit, so its values are recorded and not judged.
    Tracked,
}

/// The value that decided a row, and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Worst {
    pub value: Option<f64>,
    pub signed_margin: Option<f64>,
    /// The point it was solved at.
    pub point: Option<usize>,
    /// The family member that gave it, when one did: a corner, a sweep point
    /// or a Monte Carlo trial.
    pub member: Option<FamilyMemberId>,
    /// Where in the run it is.
    pub evidence: Option<Evidence>,
}

/// One specification across every point of the run.
#[derive(Debug, Clone)]
pub struct Row {
    pub specification_id: Option<SpecificationId>,
    /// The requirement's name, or its measurement when it has none.
    pub name: String,
    pub requirement_key: Option<String>,
    pub measurement: String,
    pub comparison: SpecificationComparison,
    pub unit: String,
    pub role: SpecificationRole,
    pub scope: SpecPointScope,
    pub waiver: Option<SpecificationWaiver>,
    pub guard_band: f64,
    pub producing_analysis: Option<AnalysisInstanceId>,
    /// What the run's nominal point read itself, whatever the Monte Carlo
    /// trials drawn at its conditions did.
    pub nominal: Option<Cell>,
    pub worst: Option<Worst>,
    /// One cell per point of the sheet, in the sheet's point order.
    pub cells: Vec<Cell>,
    /// `None` when the run does not answer this plan's limits.
    pub status: Option<RowStatus>,
    /// The sealed judge's verdict, which `status` restates.
    pub verdict: Option<SpecificationVerdict>,
    /// The Monte Carlo trials that answered it, when any did.
    pub statistics: Option<Statistics>,
    /// Why its worst point holds no value, when it holds none and its
    /// producer said.
    pub failure: Option<String>,
    /// Where `failure` says that the run was cut short of deciding the row:
    /// the same reason, to stand inside a sentence.
    pub undecided: Option<String>,
    /// How many of the points it was to be read at the run has solved, where
    /// that is not all of them: each Monte Carlo trial is a point of its own.
    pub points_ran: Option<PointsRan>,
}

impl Row {
    /// The lowest and highest value that passes: the limit less the guard
    /// band. What a picture draws, and what a statistic is stated against.
    #[must_use]
    pub fn bounds_in_force(&self) -> (Option<f64>, Option<f64>) {
        less_guard_band(self.comparison.bounds(), self.guard_band)
    }

    /// The signed margin of `value` to the limit in force, as the verdict
    /// reads it: positive inside it, negative past it, to the nearer bound
    /// of a range; `None` without a limit.
    #[must_use]
    pub fn signed_margin(&self, value: f64) -> Option<f64> {
        let (minimum, maximum) = self.comparison.bounds();
        signed_margin(minimum, maximum, value).map(|margin| margin - self.guard_band)
    }

    /// Whether the run read the row at some of its points and ended, or has
    /// yet to come to, the rest: it is not judged, but it holds values.
    #[must_use]
    pub fn is_part_measured(&self) -> bool {
        self.status == Some(RowStatus::NotMeasured)
            && self.points_ran.is_some()
            && self
                .worst
                .as_ref()
                .is_some_and(|worst| worst.value.is_some())
    }

    /// The least and greatest values the run gave the specification: across
    /// its Monte Carlo trials when trials answered it, else across the
    /// values its points gave. `None` when nothing gave a value.
    #[must_use]
    pub fn extremes(&self) -> Option<(f64, f64)> {
        if let Some(statistics) = &self.statistics
            && statistics.distribution.count > 0
        {
            return Some((statistics.distribution.min, statistics.distribution.max));
        }
        self.cells
            .iter()
            .filter(|cell| cell.status != CellStatus::Excluded)
            .filter_map(|cell| cell.value)
            .filter(|value| value.is_finite())
            .fold(None, |extremes, value| match extremes {
                None => Some((value, value)),
                Some((least, most)) => Some((f64::min(least, value), f64::max(most, value))),
            })
    }
}

/// How many rows say each thing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub pass: usize,
    pub near: usize,
    pub fail: usize,
    pub error: usize,
    pub not_measured: usize,
    pub not_decided: usize,
    pub waived: usize,
    pub tracked: usize,
}

impl StatusCounts {
    fn add(&mut self, status: RowStatus) {
        let count = match status {
            RowStatus::Pass => &mut self.pass,
            RowStatus::Near => &mut self.near,
            RowStatus::Fail => &mut self.fail,
            RowStatus::Error => &mut self.error,
            RowStatus::NotMeasured => &mut self.not_measured,
            RowStatus::NotDecided => &mut self.not_decided,
            RowStatus::Waived => &mut self.waived,
            RowStatus::Tracked => &mut self.tracked,
        };
        *count += 1;
    }

    /// The rows that carry a verdict: every row but the tracked ones.
    #[must_use]
    pub const fn judged(&self) -> usize {
        self.pass
            + self.near
            + self.fail
            + self.error
            + self.not_measured
            + self.not_decided
            + self.waived
    }
}

/// Whether the run can be accepted against the plan's policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acceptance {
    pub blocked: bool,
    /// The rows that block it, in row order.
    pub blocking: Vec<usize>,
}

/// Whether the plan's limits are still the ones the run sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitsSinceRun {
    Unchanged,
    /// The plan's specifications or policy differ from the ones sealed with
    /// the run; the sheet judges the run against the plan's.
    Edited,
    /// The run sealed no limits of this plan to compare with.
    NotSealed,
}

/// The sheet's roll-up.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// Whose evidence the run is; only this plan's (or history from before
    /// runs recorded an owner) is judged.
    pub evidence: EvidenceDomain,
    pub counts: StatusCounts,
    /// `None` when the run does not answer this plan's limits.
    pub acceptance: Option<Acceptance>,
    pub limits: LimitsSinceRun,
    /// How many of its points the run has solved, where that is not all of
    /// them.
    pub points_ran: Option<PointsRan>,
}

/// One run judged against one plan's specifications.
#[derive(Debug, Clone)]
pub struct Sheet {
    /// The points the run solved and then those it was to solve and did not,
    /// in run order with the nominal point first.
    pub points: Vec<Point>,
    /// The coordinates that vary across the points, in heading order.
    pub axes: Vec<PointAxis>,
    /// One row per specification, in plan order.
    pub rows: Vec<Row>,
    pub summary: Summary,
    /// Trials that passed every specification with a yield; `None` when no
    /// specification has one.
    pub joint_yield: Option<JointYield>,
    /// The point each analysis's own evidence sits at, by its position in the
    /// run.
    analysis_points: Vec<Option<usize>>,
}

impl Sheet {
    /// How many of [`Self::points`] the run has solved for every row.
    #[must_use]
    pub fn points_run(&self) -> usize {
        (0..self.points.len())
            .filter(|point| {
                self.rows.iter().all(|row| {
                    row.cells
                        .get(*point)
                        .is_none_or(|cell| cell.status != CellStatus::NotRun)
                })
            })
            .count()
    }

    /// Judge one run's retained evidence against a plan's specifications and
    /// policy, as they stand now.
    ///
    /// Every verdict is the sealed judge's: the cells are its own candidates,
    /// placed at the point each came from, and a row's status restates the
    /// verdict it gives on the same evidence. A run another plan owns, or a
    /// manual deck, is shown with its values and no verdict.
    #[must_use]
    pub fn build<A, W>(
        specifications: &[PreparedSpecification],
        policy: &PreparedSpecificationPolicy,
        run: Option<&SimulationRun<A>>,
        plan_id: Option<SimulationPlanId>,
    ) -> Self
    where
        A: AsRef<AnalysisResult<W>>,
        W: AsRef<RetainedWaveform>,
    {
        let evidence = run.map_or(EvidenceDomain::NoDataset, |run| {
            run.evidence_domain(plan_id)
        });
        let judged = evidence.answers_a_plan_limit();
        let analyses = run.map_or_else(Vec::new, |run| {
            run.analyses.iter().map(AsRef::as_ref).collect::<Vec<_>>()
        });
        let unrun = run.map_or_else(Vec::new, SimulationRun::unrun_solves);
        let ended = run.is_some_and(|run| run.lifecycle.is_terminal());
        let points = RunPoints::collect(
            analyses.iter().copied(),
            |analysis| analysis.provenance().is_some(),
            &unrun,
        );
        let rows = specifications
            .iter()
            .map(|specification| row(specification, &analyses, (&unrun, ended), &points, judged))
            .collect::<Vec<_>>();

        let mut counts = StatusCounts::default();
        for status in rows.iter().filter_map(|row| row.status) {
            counts.add(status);
        }
        let acceptance = judged.then(|| {
            let blocking = specifications
                .iter()
                .zip(&rows)
                .enumerate()
                .filter_map(|(index, (specification, row))| {
                    let verdict = row.verdict.as_ref()?;
                    shortcoming(
                        specification,
                        policy.policy(),
                        verdict,
                        analyses.iter().copied(),
                        &unrun,
                    )
                    .map(|_| index)
                })
                .collect::<Vec<_>>();
            Acceptance {
                blocked: !blocking.is_empty(),
                blocking,
            }
        });
        let limits = match (evidence, run.and_then(SimulationRun::prepared_receipt)) {
            (EvidenceDomain::ThisPlan, Some(receipt)) => {
                if receipt.specifications() == specifications
                    && receipt.specification_policy() == policy
                {
                    LimitsSinceRun::Unchanged
                } else {
                    LimitsSinceRun::Edited
                }
            }
            _ => LimitsSinceRun::NotSealed,
        };
        let joint_yield = super::statistics::joint_yield(&rows);
        let analysis_points = (0..analyses.len())
            .map(|analysis| points.of_analysis(analysis))
            .collect();
        Self {
            analysis_points,
            axes: points.varying_axes(),
            points: points.points,
            rows,
            summary: Summary {
                evidence,
                counts,
                acceptance,
                limits,
                points_ran: run.and_then(SimulationRun::points_ran),
            },
            joint_yield,
        }
    }

    /// Whether the rows carry verdicts: the run answers this plan's limits.
    #[must_use]
    pub const fn is_judged(&self) -> bool {
        self.summary.evidence.answers_a_plan_limit()
    }

    /// Why the rows carry no verdict, when they do not.
    #[must_use]
    pub const fn refusal(&self) -> Option<&'static str> {
        self.summary.evidence.refusal()
    }

    /// The point the run's analysis at position `analysis` gave its own
    /// measurements at, which is the cell a row holds for them; `None` for an
    /// analysis that is not one of the points, or whose family members are
    /// its points and which measured nothing as a whole.
    #[must_use]
    pub fn point_of_analysis(&self, analysis: usize) -> Option<usize> {
        self.analysis_points.get(analysis).copied().flatten()
    }

    /// Where a row's worst value was: the trial, or the point; `None` in a
    /// run of one point, which every value is at.
    #[must_use]
    pub fn worst_at(&self, worst: &Worst) -> Option<String> {
        let point = worst
            .point
            .filter(|_| self.points.len() > 1)
            .and_then(|point| self.points.get(point))
            .map(|point| point.label.clone());
        match &worst.member {
            Some(member) if let Some(number) = member.trial_number() => Some(match point {
                Some(point) => format!("trial {number} \u{b7} {point}"),
                None => format!("trial {number}"),
            }),
            _ => point,
        }
    }
}

/// The place in its analysis's family of the member solved at each point, by
/// the analysis and the point.
fn samples_at<W>(
    analyses: &[&AnalysisResult<W>],
    points: &RunPoints,
) -> HashMap<(usize, usize), usize> {
    let mut samples = HashMap::new();
    for (position, analysis) in analyses.iter().enumerate() {
        let members = analysis
            .family_metadata
            .iter()
            .flat_map(|family| family.member_measurements());
        for (sample, member) in members.enumerate() {
            if let Some(point) = points.of_member(position, &member.member) {
                samples.entry((position, point)).or_insert(sample);
            }
        }
    }
    samples
}

fn row<W: AsRef<RetainedWaveform>>(
    specification: &PreparedSpecification,
    analyses: &[&AnalysisResult<W>],
    (unrun, ended): (&[UnrunSolve<'_>], bool),
    points: &RunPoints,
    judged: bool,
) -> Row {
    let entry = specification.entry();
    let definition = specification.definition();
    let limited = entry.min.is_some() || entry.max.is_some();
    let in_force = specification.bounds_in_force();
    let candidates = candidates_for(specification, analyses.iter().copied(), unrun);

    let answers = answers(&candidates, points);
    let mut answered = vec![0; points.points.len()];
    for answer in answers.iter().filter(|answer| answer.read().is_some()) {
        if let Some(point) = answer.point {
            answered[point] += 1;
        }
    }

    let mut at_point: Vec<Vec<&Candidate>> = vec![Vec::new(); points.points.len()];
    for candidate in &candidates {
        if let Some(point) = points.of_candidate(candidate) {
            at_point[point].push(candidate);
        }
    }
    let producer = definition.and_then(|definition| definition.producing_analysis);
    let samples = OnceCell::new();
    let without_value = |point: usize| {
        let solved = points.analyses_at(point);
        let produces = |position: &&usize| {
            producer.is_some()
                && analyses[**position]
                    .provenance()
                    .map(|provenance| provenance.authored_source_instance_id())
                    == producer
        };
        let analysis = *solved.iter().find(produces).or(solved.first())?;
        Some(Evidence {
            analysis,
            sample: samples
                .get_or_init(|| samples_at(analyses, points))
                .get(&(analysis, point))
                .copied(),
        })
    };
    let cell_of = |point: usize, mut evidence: Vec<&Candidate>, evidence_count: usize| {
        if evidence.is_empty() {
            let solved = points.analyses_at(point);
            let admitted = solved
                .iter()
                .any(|position| entry.scope.admits_analysis(analyses[*position]))
                || points
                    .unrun_at(point)
                    .any(|solve| entry.scope.admits_solve(unrun[solve].pvt_point));
            return Cell {
                status: match (admitted, solved.is_empty()) {
                    (false, _) => CellStatus::Excluded,
                    (true, true) => CellStatus::NotRun,
                    (true, false) => CellStatus::Absent,
                },
                value: None,
                signed_margin: None,
                evidence_count: 0,
                failure: None,
                evidence: without_value(point),
            };
        }
        let status = status_of(&mut evidence);
        let all_ran = evidence.iter().all(|solve| solve.ran());
        let worst = worst_read(&evidence);
        let value = worst.and_then(|worst| worst.value);
        Cell {
            status: match status {
                SpecificationVerdictStatus::MissingEvidence if !all_ran => CellStatus::NotRun,
                status => cell_status(status, value, in_force, judged),
            },
            value,
            signed_margin: worst.and_then(|worst| worst.signed_margin),
            evidence_count,
            failure: worst
                .and_then(|worst| worst.failure.clone())
                .or_else(|| why_undecided(status, &evidence).map(crate::cut_short::sentence)),
            evidence: worst
                .and_then(|worst| worst.evidence())
                .or_else(|| without_value(point)),
        }
    };
    let nominal = points
        .points
        .iter()
        .position(|point| point.nominal)
        .map(|point| {
            let own = at_point[point]
                .iter()
                .copied()
                .filter(|solve| !solve.is_monte_carlo)
                .collect::<Vec<_>>();
            if own.is_empty() {
                cell_of(point, at_point[point].clone(), answered[point])
            } else {
                let ran = own.iter().any(|solve| solve.ran());
                cell_of(point, own, usize::from(ran))
            }
        });
    let cells = at_point
        .into_iter()
        .enumerate()
        .map(|(point, evidence)| cell_of(point, evidence, answered[point]))
        .collect::<Vec<_>>();

    let mut ordered = candidates.iter().collect::<Vec<_>>();
    let verdict = verdict_over(specification, &mut ordered, &answers);
    let read = worst_read(&ordered);
    let said = read.and_then(|worst| worst.failure.clone());
    let undecided = why_undecided(verdict.status(), &ordered).filter(|_| said.is_none());
    let failure = said.or_else(|| undecided.map(crate::cut_short::sentence));
    let undecided = undecided.map(str::to_owned);
    let worst = read.map(|worst| Worst {
        value: worst.value,
        signed_margin: worst.signed_margin,
        point: points.of_candidate(worst),
        member: worst.member.clone(),
        evidence: worst.evidence(),
    });
    let ran = answers.iter().filter(|answer| answer.ran()).count();
    let status = judged.then(|| {
        let base = match verdict.status() {
            SpecificationVerdictStatus::Pass => {
                if read.is_some_and(|worst| is_near(worst.value, in_force)) {
                    RowStatus::Near
                } else {
                    RowStatus::Pass
                }
            }
            SpecificationVerdictStatus::BoundFailure => RowStatus::Fail,
            SpecificationVerdictStatus::MeasurementFailure => RowStatus::Error,
            SpecificationVerdictStatus::MissingEvidence if undecided.is_some() => {
                RowStatus::NotDecided
            }
            SpecificationVerdictStatus::MissingEvidence => RowStatus::NotMeasured,
        };
        let waived = definition.is_some_and(|definition| definition.waiver.is_some());
        // A failed measurement is never hidden: having no limit leaves a row
        // unjudged, not unchecked.
        match base {
            RowStatus::Fail | RowStatus::Error if waived => RowStatus::Waived,
            RowStatus::Error => RowStatus::Error,
            _ if !limited => RowStatus::Tracked,
            base => base,
        }
    });
    let statistics = super::statistics::row_statistics(
        &entry.measurement,
        (judged && limited).then_some(in_force),
        &candidates,
        &answers,
    );

    Row {
        specification_id: definition.map(|definition| definition.id),
        name: definition
            .map(|definition| definition.requirement_name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(entry.measurement.as_str())
            .to_owned(),
        requirement_key: definition.map(|definition| definition.requirement_key.clone()),
        measurement: entry.measurement.clone(),
        comparison: definition.map_or_else(
            || match (entry.min, entry.max) {
                (None, None) => SpecificationComparison::Tracked,
                (Some(limit), None) => SpecificationComparison::Minimum { limit },
                (None, Some(limit)) => SpecificationComparison::Maximum { limit },
                (Some(minimum), Some(maximum)) => {
                    SpecificationComparison::Range { minimum, maximum }
                }
            },
            |definition| definition.comparison.clone(),
        ),
        unit: entry.unit.clone(),
        role: definition.map_or(SpecificationRole::Blocking, |definition| definition.role),
        scope: entry.scope.clone(),
        waiver: definition.and_then(|definition| definition.waiver.clone()),
        guard_band: specification.guard_band(),
        producing_analysis: producer,
        nominal,
        worst,
        cells,
        status,
        verdict: judged.then_some(verdict),
        statistics,
        failure,
        undecided,
        points_ran: (ran < answers.len()).then_some(PointsRan {
            ran,
            planned: answers.len(),
            ended,
        }),
    }
}

/// One point's status from the judge's status over its evidence. A run that
/// does not answer this plan's limits is read as if the row had none.
fn cell_status(
    status: SpecificationVerdictStatus,
    worst: Option<f64>,
    in_force: (Option<f64>, Option<f64>),
    judged: bool,
) -> CellStatus {
    match status {
        SpecificationVerdictStatus::MeasurementFailure => CellStatus::Error,
        SpecificationVerdictStatus::BoundFailure if judged => CellStatus::Fail,
        SpecificationVerdictStatus::Pass if judged && is_near(worst, in_force) => CellStatus::Near,
        SpecificationVerdictStatus::Pass | SpecificationVerdictStatus::BoundFailure => {
            CellStatus::Pass
        }
        SpecificationVerdictStatus::MissingEvidence => CellStatus::Absent,
    }
}

/// Whether a passing value sits within [`NEAR_LIMIT_FRACTION`] of the limit
/// in force, which a guard band moves towards it.
fn is_near(value: Option<f64>, (minimum, maximum): (Option<f64>, Option<f64>)) -> bool {
    value
        .and_then(|value| normalized_margin(minimum, maximum, value))
        .is_some_and(|margin| margin < NEAR_LIMIT_FRACTION)
}

/// Room before the limit, as a fraction of it: of the limit's magnitude for a
/// one-sided limit, of the span for a range. A limit with no width, or none,
/// has no fraction to state.
fn normalized_margin(minimum: Option<f64>, maximum: Option<f64>, value: f64) -> Option<f64> {
    const SCALE_FLOOR: f64 = 1.0e-30;
    match (minimum, maximum) {
        (Some(minimum), Some(maximum)) if maximum > minimum => {
            Some((value - minimum).min(maximum - value) / (maximum - minimum).max(SCALE_FLOOR))
        }
        (Some(minimum), None) => Some((value - minimum) / minimum.abs().max(SCALE_FLOOR)),
        (None, Some(maximum)) => Some((maximum - value) / maximum.abs().max(SCALE_FLOOR)),
        (Some(_), Some(_)) | (None, None) => None,
    }
}
