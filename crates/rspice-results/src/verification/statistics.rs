//! Monte Carlo trials as a sheet states them: the yield the acceptance gate
//! counts, the distribution behind it, and the trials that failed.

use super::sheet::Row;
use crate::family_measurements::FamilyMemberId;
use crate::population::wilson_interval;
use crate::specification_verdict::{Answer, Candidate, CandidateSource, joined_draws, trial_count};
use crate::yield_analysis::{
    DistributionStats, SpecLimitType, YieldSpec, calculate_distribution_stats,
};

/// One Monte Carlo trial, as one specification judged it.
#[derive(Debug, Clone, PartialEq)]
pub struct Trial {
    /// The position in the run of the analysis that gave its value: the
    /// worst of them, where several analyses of the trial gave one.
    pub analysis: usize,
    /// The point the trial ran at.
    pub point: Option<usize>,
    /// The trial, with the seed that reproduces it; `None` for a value the
    /// analysis measured as a whole.
    pub member: Option<FamilyMemberId>,
    /// Its finite value in the specification's unit; `None` when it gave none.
    pub value: Option<f64>,
    pub passing: bool,
}

impl Trial {
    /// The trial's number, as the analysis requested it.
    #[must_use]
    pub fn index(&self) -> Option<usize> {
        self.member.as_ref().map(FamilyMemberId::index)
    }

    /// The seed that reproduces the trial.
    #[must_use]
    pub fn seed(&self) -> Option<u64> {
        match self.member.as_ref()? {
            FamilyMemberId::MonteCarloTrial { seed, .. }
            | FamilyMemberId::MonteCarloSequenceTrial { seed, .. } => Some(*seed),
            FamilyMemberId::SweepPoint { .. } | FamilyMemberId::Corner { .. } => None,
        }
    }

    /// Whether `other` is this same draw of the statistical parameters: one
    /// trial, by number and seed, at one point, whichever of the trial's
    /// analyses measured each. A run's trial solves each analysis apart, so
    /// a gain read from its AC sweep and an offset from its operating point
    /// are the same trial. A value an analysis measured as a whole is that
    /// analysis's own.
    #[must_use]
    pub fn same_draw(&self, other: &Self) -> bool {
        match (&self.member, &other.member) {
            (Some(left), Some(right)) => left == right && self.point == other.point,
            _ => self.analysis == other.analysis && self.member == other.member,
        }
    }
}

/// How many trials held, out of how many.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YieldCount {
    pub passing: usize,
    pub total: usize,
    /// The Wilson 95 % interval on the yield, in percent.
    pub interval: Option<(f64, f64)>,
}

impl YieldCount {
    fn new(passing: usize, total: usize) -> Self {
        Self {
            passing,
            total,
            interval: wilson_interval(passing, total),
        }
    }

    /// The count over trials that are one trial run again when `identical`,
    /// whose number then says nothing of how well the yield is known.
    fn over(identical: bool, passing: usize, total: usize) -> Self {
        let mut count = Self::new(passing, total);
        if identical {
            count.interval = None;
        }
        count
    }

    /// The yield in percent.
    #[must_use]
    pub fn percent(&self) -> f64 {
        self.passing as f64 / self.total as f64 * 100.0
    }
}

/// The trials at one point, when trials ran at more than one.
#[derive(Debug, Clone)]
pub struct PointStatistics {
    pub point: Option<usize>,
    pub trials: usize,
    pub yield_count: Option<YieldCount>,
    pub distribution: DistributionStats,
    /// Whether every trial here gave one value.
    pub identical: bool,
}

/// Every Monte Carlo trial that answered one specification.
#[derive(Debug, Clone)]
pub struct Statistics {
    /// In retained order, the order the yield gate counts them in: a trial
    /// solved at several points once at each.
    pub trials: Vec<Trial>,
    /// How many trials ran, each once however many points it ran at.
    pub draws: usize,
    /// How many trials the run was to draw: more than ran, where it was
    /// stopped before the last of them.
    pub planned: usize,
    /// `None` for a specification with no limit, or a run that does not
    /// answer this plan's limits. It counts each trial once, holding where
    /// it held at every point it ran at; a trial that failed to simulate is
    /// one that did not hold, and one that never started is not counted.
    pub yield_count: Option<YieldCount>,
    /// Mean, sigma, extremes and capability of the trials' finite values.
    pub distribution: DistributionStats,
    /// Statistics at each point, in point order, when trials ran at more
    /// than one; empty otherwise.
    pub per_point: Vec<PointStatistics>,
    /// Whether the trials gave one value at each point they ran at: nothing
    /// that reaches this specification varied, and the yield states no
    /// interval.
    pub identical: bool,
}

impl Statistics {
    /// The trials that did not hold, with their numbers, seeds and values.
    pub fn failing_trials(&self) -> impl Iterator<Item = &Trial> {
        self.trials.iter().filter(|trial| !trial.passing)
    }

    /// The trials' finite values, for a histogram.
    #[must_use]
    pub fn samples(&self) -> Vec<f64> {
        self.trials.iter().filter_map(|trial| trial.value).collect()
    }
}

/// Trials that passed every specification with a yield.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JointYield {
    /// Over the trials every such specification was judged on, each trial
    /// once, passing only where it passed at every point it ran at.
    Counted {
        passing: usize,
        total: usize,
        specifications: usize,
        /// The points each trial ran at, all of them; `1` where every trial
        /// ran at one point, so trials at different points are different
        /// draws.
        points: usize,
    },
    /// The specifications were judged over different trials, or one trial
    /// ran at points another did not, so no trial can be said to pass them
    /// all.
    DifferentTrials,
}

/// The statistics of one row's Monte Carlo candidates, when it has any.
///
/// `limits` are the bounds the yield and capability are stated against;
/// `None` states neither.
pub(super) fn row_statistics(
    measurement: &str,
    limits: Option<(Option<f64>, Option<f64>)>,
    candidates: &[Candidate],
    answers: &[Answer<'_>],
) -> Option<Statistics> {
    let trials = answers
        .iter()
        .filter(|answer| answer.is_a_trials_sample())
        .filter_map(|answer| {
            let read = answer.read()?;
            let CandidateSource::Analysis(analysis) = read.source else {
                return None;
            };
            Some(Trial {
                analysis,
                point: answer.point,
                member: read.member.clone(),
                value: read.value,
                passing: answer.holds(),
            })
        })
        .collect::<Vec<_>>();
    if trials.is_empty() {
        return None;
    }
    let spec = yield_spec(measurement, limits);
    let count = trial_count(candidates);
    let mut at_points: Vec<Option<usize>> = Vec::new();
    for trial in &trials {
        if !at_points.contains(&trial.point) {
            at_points.push(trial.point);
        }
    }
    at_points.sort();
    let per_point = if at_points.len() > 1 {
        at_points
            .into_iter()
            .map(|point| {
                let here = trials
                    .iter()
                    .filter(|trial| trial.point == point)
                    .collect::<Vec<_>>();
                let passing = here.iter().filter(|trial| trial.passing).count();
                let identical = gave_one_value(here.iter().copied());
                PointStatistics {
                    point,
                    trials: here.len(),
                    yield_count: limits.map(|_| YieldCount::over(identical, passing, here.len())),
                    distribution: distribution(here.iter().copied(), &spec),
                    identical,
                }
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let identical = if per_point.is_empty() {
        gave_one_value(trials.iter())
    } else {
        per_point.iter().all(|here| here.identical)
    };
    Some(Statistics {
        yield_count: limits
            .filter(|_| count.total > 0)
            .map(|_| YieldCount::over(identical, count.passing, count.total)),
        identical,
        planned: count.planned,
        distribution: distribution(trials.iter(), &spec),
        draws: joined(&trials).len(),
        trials,
        per_point,
    })
}

/// Whether `trials` are two or more and each gave the same value.
fn gave_one_value<'a>(trials: impl Iterator<Item = &'a Trial>) -> bool {
    let Some(values) = trials.map(|trial| trial.value).collect::<Option<Vec<_>>>() else {
        return false;
    };
    values.len() > 1 && !crate::population_statistics::has_spread(&values)
}

/// One trial of a row, once: its places in the row's trials, and the points
/// it ran at, in point order.
struct Joined {
    at: Vec<usize>,
    points: Vec<Option<usize>>,
}

/// A row's trials, each once over the points it ran at.
fn joined(trials: &[Trial]) -> Vec<Joined> {
    let members = trials
        .iter()
        .map(|trial| trial.member.as_ref())
        .collect::<Vec<_>>();
    joined_draws(&members)
        .into_iter()
        .map(|at| {
            let mut points = at
                .iter()
                .map(|place| trials[*place].point)
                .collect::<Vec<_>>();
            points.sort_unstable();
            points.dedup();
            Joined { at, points }
        })
        .collect()
}

/// The limit the capability is computed against, as the yield judge states
/// it; with no limits, a specification that has no capability.
fn yield_spec(measurement: &str, limits: Option<(Option<f64>, Option<f64>)>) -> YieldSpec {
    let (min, max) = limits.unwrap_or((None, None));
    YieldSpec {
        target: measurement.to_owned(),
        limit_type: match (min, max) {
            (Some(_), None) => SpecLimitType::Lower,
            (None, Some(_)) => SpecLimitType::Upper,
            (Some(_), Some(_)) | (None, None) => SpecLimitType::Range,
        },
        min,
        max,
        target_val: None,
        unit: String::new(),
        weight: 1.0,
    }
}

fn distribution<'a>(
    trials: impl Iterator<Item = &'a Trial>,
    spec: &YieldSpec,
) -> DistributionStats {
    let samples = trials.filter_map(|trial| trial.value).collect::<Vec<_>>();
    calculate_distribution_stats(&samples, spec)
}

/// Trials that passed every row with a yield at every point they ran at,
/// each trial once, counted only when every such row was judged over the
/// same trials at the same points: the same draws, in one order.
///
/// A trial solved at several points is one die at several conditions, as
/// the run drew it: it passes only where it passes at each. Where the
/// trials ran at different points, as a run stopped between points leaves
/// them, no trial can be said to pass across them all.
pub(super) fn joint_yield(rows: &[Row]) -> Option<JointYield> {
    let judged = rows
        .iter()
        .filter_map(|row| {
            let statistics = row.statistics.as_ref()?;
            statistics
                .yield_count
                .map(|_| (&statistics.trials, joined(&statistics.trials)))
        })
        .collect::<Vec<_>>();
    let (first_trials, first) = judged.first()?;
    // The same trial: the same draw, or for a value measured as a whole the
    // same analysis's, at the same points.
    let same = |(trials, left): (&Vec<Trial>, &Joined), right: &Joined| {
        let (one, other) = (&trials[left.at[0]], &first_trials[right.at[0]]);
        let draw = match (&one.member, &other.member) {
            (Some(one), Some(other)) => one == other,
            _ => one.analysis == other.analysis && one.member == other.member,
        };
        draw && left.points == right.points
    };
    let same_trials = judged.iter().all(|(trials, draws)| {
        draws.len() == first.len()
            && draws
                .iter()
                .zip(first)
                .all(|(left, right)| same((*trials, left), right))
    });
    let joins = first.iter().any(|draw| draw.points.len() > 1);
    let one_set = first.iter().all(|draw| draw.points == first[0].points);
    if !same_trials || (joins && !one_set) {
        return Some(JointYield::DifferentTrials);
    }
    let passing = (0..first.len())
        .filter(|index| {
            judged
                .iter()
                .all(|(trials, draws)| draws[*index].at.iter().all(|place| trials[*place].passing))
        })
        .count();
    Some(JointYield::Counted {
        passing,
        total: first.len(),
        specifications: judged.len(),
        points: if joins { first[0].points.len() } else { 1 },
    })
}
