//! What the Monte Carlo views state, read from the verification sheet: the
//! campaigns its specifications were judged over, the points their trials ran
//! at, each band of the Yield view and each column of the Trials view.
//!
//! A campaign is the specifications judged over the same trials, so one trial
//! passes or fails each of them; a run judged over different trials has
//! several, and no trial is said to pass across two. Trials at different
//! points are not one population either: the views state each point apart.

use std::collections::HashMap;
use std::sync::Arc;

use rspice_results::number_format::grouped_count;
use rspice_results::specification::MonteCarloSpecificationGate;
use rspice_results::verification::{JointYield, Row, Sheet, YieldCount};

use super::spark::Distribution;
use super::yield_view::row_distribution;
use super::*;
use crate::ui::widgets::table::{TextRun, Tone};

/// A trial as its campaign's first row lists it: the analysis that measured
/// it there and its number. A trial solves each analysis apart, so another
/// row of the campaign can read the same trial from another analysis.
pub(crate) type TrialKey = (usize, Option<usize>);

/// The specifications judged over one set of trials.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Campaign {
    /// Its specifications, by their place in the sheet.
    pub(crate) rows: Vec<usize>,
    /// Its trials, in the order each of its rows lists them.
    pub(crate) trials: Vec<TrialKey>,
    /// The point each trial ran at.
    pub(crate) at: Vec<Option<usize>>,
    /// Whether any of its specifications has a limit.
    judged: bool,
    /// Whether each trial passes every specification that judges it.
    passing: Vec<bool>,
    /// Whether each trial left any of its specifications without a value.
    unfinished: Vec<bool>,
    /// Whether its trials gave every one of its specifications one value at
    /// each point.
    identical: bool,
    /// The points its trials ran at, when more than one; one `None`
    /// otherwise.
    shown_points: Vec<Option<usize>>,
}

impl Campaign {
    /// The points its trials ran at, when they ran at more than one; one
    /// `None` otherwise.
    pub(crate) fn points(&self) -> Vec<Option<usize>> {
        self.shown_points.clone()
    }

    /// Its trials at `point`, by their place in its rows' lists; every one
    /// for `None`.
    pub(crate) fn trials_at(&self, point: Option<usize>) -> Vec<usize> {
        (0..self.trials.len())
            .filter(|trial| point.is_none() || self.at[*trial] == point)
            .collect()
    }

    /// Whether trial `trial` passes every specification that judges it.
    pub(crate) fn passes(&self, trial: usize) -> bool {
        self.passing.get(trial).copied().unwrap_or(true)
    }

    /// The trials at `point` that pass every judged specification, of how
    /// many; `None` when no specification of the campaign has a limit.
    pub(crate) fn joint(&self, point: Option<usize>) -> Option<YieldCount> {
        if !self.judged {
            return None;
        }
        let trials = self.trials_at(point);
        let passing = trials.iter().filter(|trial| self.passes(**trial)).count();
        Some(YieldCount {
            passing,
            total: trials.len(),
            interval: rspice_results::population::wilson_interval(passing, trials.len())
                .filter(|_| !self.identical),
        })
    }
}

/// The sheet's campaigns, in the order their first specification stands.
pub(crate) fn campaigns(sheet: &Sheet) -> Vec<Campaign> {
    let mut campaigns: Vec<Campaign> = Vec::new();
    for (index, row) in sheet.rows.iter().enumerate() {
        let Some(statistics) = &row.statistics else {
            continue;
        };
        let trials = statistics
            .trials
            .iter()
            .map(|trial| (trial.analysis, trial.index()))
            .collect::<Vec<_>>();
        // The same draws in the same order, whichever analyses read them.
        let same = |campaign: &&mut Campaign| {
            sheet.rows[campaign.rows[0]]
                .statistics
                .as_ref()
                .is_some_and(|first| {
                    first.trials.len() == statistics.trials.len()
                        && first
                            .trials
                            .iter()
                            .zip(&statistics.trials)
                            .all(|(left, right)| left.same_draw(right))
                })
        };
        match campaigns.iter_mut().find(same) {
            Some(campaign) => campaign.rows.push(index),
            None => campaigns.push(Campaign {
                rows: vec![index],
                at: statistics.trials.iter().map(|trial| trial.point).collect(),
                judged: false,
                passing: vec![true; trials.len()],
                unfinished: vec![false; trials.len()],
                identical: true,
                shown_points: Vec::new(),
                trials,
            }),
        }
    }
    // Each trial's verdict over every row, and the points, read once.
    for campaign in &mut campaigns {
        let mut points = campaign.at.clone();
        points.sort_unstable();
        points.dedup();
        campaign.shown_points = if points.len() > 1 { points } else { vec![None] };
        for row in &campaign.rows {
            let Some(statistics) = &sheet.rows[*row].statistics else {
                continue;
            };
            let judged = statistics.yield_count.is_some();
            campaign.judged |= judged;
            campaign.identical &= statistics.identical;
            for (at, trial) in statistics.trials.iter().enumerate() {
                if judged && !trial.passing {
                    campaign.passing[at] = false;
                }
                if trial.value.is_none() {
                    campaign.unfinished[at] = true;
                }
            }
        }
    }
    campaigns
}

/// One specification's trials at one point, as the views count and draw
/// them.
#[derive(Debug)]
pub(crate) struct Facts {
    /// How many trials ran there.
    pub(crate) trials: usize,
    pub(crate) yield_count: Option<YieldCount>,
    pub(crate) stats: rspice_results::yield_analysis::DistributionStats,
    /// Its trials binned for a picture.
    pub(crate) distribution: Option<Arc<Distribution>>,
    /// The trials that fail it, by their place in the row's statistics.
    pub(crate) failing: Vec<usize>,
    /// How many trials gave no value.
    pub(crate) no_value: usize,
    /// Whether the trials gave one value.
    pub(crate) identical: bool,
}

/// What the views read of a sheet that takes a pass over every trial: its
/// campaigns, how many trials did not finish, and each specification's
/// trials counted and binned at each point. Worked out once for each
/// revision of the sheet, so a frame over ten thousand trials only draws.
#[derive(Debug)]
pub(crate) struct Digest {
    /// What the sheet stated when this digest was worked out; answers kept
    /// beside the digest are kept under it.
    pub(crate) stamp: u64,
    pub(crate) campaigns: Vec<Campaign>,
    /// How many trials left a specification without a value.
    pub(crate) unfinished: usize,
    /// Whether each row's values span decades, by its place in the sheet.
    log: Vec<bool>,
    facts: HashMap<(usize, Option<usize>), Facts>,
    /// Whether the trials gave every specification one value at each point.
    pub(crate) identical: bool,
    /// Whether the run recorded a value its trials drew.
    drew: bool,
}

impl Digest {
    pub(crate) fn of(sheet: &Sheet) -> Self {
        let campaigns = campaigns(sheet);
        let unfinished = campaigns
            .iter()
            .map(|campaign| {
                campaign
                    .unfinished
                    .iter()
                    .filter(|unfinished| **unfinished)
                    .count()
            })
            .sum();
        let log = sheet.rows.iter().map(log_axis).collect::<Vec<_>>();
        let mut facts = HashMap::new();
        for (index, row) in sheet.rows.iter().enumerate() {
            let Some(statistics) = &row.statistics else {
                continue;
            };
            let points = std::iter::once(None).chain(
                statistics
                    .per_point
                    .iter()
                    .map(|here| here.point)
                    .filter(Option::is_some),
            );
            for point in points {
                let Some(shown) = population(statistics, point) else {
                    continue;
                };
                facts.insert(
                    (index, point),
                    Facts {
                        trials: shown.trials.len(),
                        yield_count: shown.yield_count,
                        stats: shown.distribution.clone(),
                        distribution: row_distribution(row, &shown, log[index]).map(Arc::new),
                        failing: shown.failing(),
                        no_value: no_value(&shown),
                        identical: statistics
                            .per_point
                            .iter()
                            .find(|here| here.point == point)
                            .map_or(statistics.identical, |here| here.identical),
                    },
                );
            }
        }
        Self {
            stamp: 0,
            identical: !campaigns.is_empty() && campaigns.iter().all(|campaign| campaign.identical),
            drew: false,
            campaigns,
            unfinished,
            log,
            facts,
        }
    }

    /// Whether row `row`'s values span decades, drawn on a log axis.
    pub(crate) fn log(&self, row: usize) -> bool {
        self.log.get(row).copied().unwrap_or(false)
    }

    /// What stands in place of a confidence, a capability and a normality
    /// for trials that gave one value: trials that are all alike are one
    /// trial, however many ran.
    pub(crate) fn identical_words(&self) -> &'static str {
        if self.identical && !self.drew {
            "All trials are identical: nothing was varied"
        } else {
            "Every trial gave the same value"
        }
    }

    /// Row `row`'s trials at `point`, or every one of its trials for
    /// `None`; `None` where none ran.
    pub(crate) fn facts(&self, row: usize, point: Option<usize>) -> Option<&Facts> {
        self.facts.get(&(row, point))
    }
}

/// The digest of the sheet at `revision`, judged of `run`, kept in `ctx`'s
/// memory while the sheet stays the same. The revision is its model's own count, which
/// another project's sheet can share, so the key also reads what each row
/// states: a digest is never another sheet's.
pub(crate) fn digest(
    ctx: &egui::Context,
    (sheet, revision): (&Sheet, u64),
    run: Option<&crate::state::SimulationRun>,
) -> Arc<Digest> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (revision, sheet.rows.len(), sheet.points.len()).hash(&mut hasher);
    for row in &sheet.rows {
        row.measurement.hash(&mut hasher);
        if let Some(statistics) = &row.statistics {
            statistics.trials.len().hash(&mut hasher);
            statistics
                .yield_count
                .map(|count| (count.passing, count.total))
                .hash(&mut hasher);
            let shape = &statistics.distribution;
            [shape.mean, shape.std_dev, shape.min, shape.max]
                .map(f64::to_bits)
                .hash(&mut hasher);
        }
    }
    let key = hasher.finish();
    let id = egui::Id::new("verify.monte_carlo.digest");
    if let Some((kept, digest)) = ctx.data(|data| data.get_temp::<(u64, Arc<Digest>)>(id))
        && kept == key
    {
        return digest;
    }
    let mut digest = Digest {
        stamp: key,
        ..Digest::of(sheet)
    };
    digest.drew = digest.identical
        && run.is_some_and(|run| {
            run.analyses
                .iter()
                .any(|analysis| analysis.monte_carlo_draws.is_some())
        });
    let digest = Arc::new(digest);
    ctx.data_mut(|data| data.insert_temp(id, (key, Arc::clone(&digest))));
    digest
}

/// A campaign as a band or a picker names it: the analyses that ran its
/// trials, by their labels.
pub(crate) fn campaign_name(
    run: Option<&crate::state::SimulationRun>,
    campaign: &Campaign,
    index: usize,
) -> String {
    let mut labels: Vec<&str> = Vec::new();
    for (analysis, _) in &campaign.trials {
        if let Some(label) = run
            .and_then(|run| run.analyses.get(*analysis))
            .map(|analysis| analysis.label.as_str())
            && !labels.contains(&label)
        {
            labels.push(label);
        }
    }
    if labels.is_empty() {
        format!("Campaign {}", index + 1)
    } else {
        labels.join(", ")
    }
}

/// Whether a yield holds under the plan's gate, as a row's does.
pub(crate) fn joint_holds(count: &YieldCount, gate: &MonteCarloSpecificationGate) -> bool {
    count.total == 0 || yield_holds(count, gate)
}

/// A yield to the places a reader needs: `92.5`.
pub(crate) fn yield_figure(count: &YieldCount) -> String {
    format!(
        "{:.1}",
        rspice_results::number_format::yield_to_digits(count.percent(), 3)
    )
}

/// A band's facts about its trials: its point's coordinates, then its joint
/// yield, `Joint yield 85.0 % · 34 of 40`, in the failing tone when it does
/// not hold.
fn band_facts(
    detail: Option<String>,
    joint: Option<YieldCount>,
    gate: &MonteCarloSpecificationGate,
) -> (Vec<TextRun>, Tone) {
    let mut facts = Vec::new();
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        facts.push(TextRun::Muted(detail));
    }
    let Some(joint) = joint.filter(|joint| joint.total > 0) else {
        return (facts, Tone::Neutral);
    };
    let gap = if facts.is_empty() { "" } else { "    " };
    facts.push(TextRun::Muted(format!("{gap}Joint yield ")));
    facts.push(TextRun::Value(format!("{} %", yield_figure(&joint))));
    facts.push(TextRun::Muted(format!(
        " \u{00b7} {} of {}",
        joint.passing, joint.total
    )));
    let tone = if joint_holds(&joint, gate) {
        Tone::Neutral
    } else {
        Tone::Error
    };
    (facts, tone)
}

/// One row of the Yield view: a specification, at the point its band
/// stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct YieldRow {
    pub(crate) row: usize,
    pub(crate) point: Option<usize>,
}

impl YieldRow {
    /// The table's key for the row, its specification and its point.
    pub(crate) fn key(self) -> u64 {
        ((self.row as u64) << 20) | self.point.map_or(0, |point| point as u64 + 1)
    }
}

/// One band of the Yield view and its rows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct YieldBand {
    pub(crate) label: String,
    pub(crate) facts: Vec<TextRun>,
    pub(crate) tone: Tone,
    pub(crate) rows: Vec<YieldRow>,
}

/// The Yield view's rows under their bands. Over several campaigns, or
/// trials at several points, a band per campaign and point, each stating its
/// joint yield; else a band per analysis the specifications measure, with
/// none when they measure one.
pub(crate) fn yield_bands(
    model: &Model,
    (sheet, digest): (&Sheet, &Digest),
    gate: &MonteCarloSpecificationGate,
) -> Vec<YieldBand> {
    let run = model.simulation.active_run();
    let campaigns = &digest.campaigns;
    let split = campaigns.len() > 1 || campaigns.iter().any(|campaign| campaign.points().len() > 1);
    if !split {
        let Some(campaign) = campaigns.first() else {
            return Vec::new();
        };
        let analyses = sheet
            .rows
            .iter()
            .map(|row| measured_by(run, row))
            .collect::<Vec<_>>();
        let (order, groups) = super::super::specifications::grouped_by_analysis(model, &analyses);
        let rows = order
            .iter()
            .copied()
            .filter(|row| campaign.rows.contains(row))
            .collect::<Vec<_>>();
        if groups.is_empty() {
            return vec![YieldBand {
                label: String::new(),
                facts: Vec::new(),
                tone: Tone::Neutral,
                rows: rows
                    .into_iter()
                    .map(|row| YieldRow { row, point: None })
                    .collect(),
            }];
        }
        let lead = order[..groups[0].first_row]
            .iter()
            .copied()
            .filter(|row| campaign.rows.contains(row))
            .map(|row| YieldRow { row, point: None })
            .collect::<Vec<_>>();
        let unbanded = (!lead.is_empty()).then(|| YieldBand {
            label: String::new(),
            facts: Vec::new(),
            tone: Tone::Neutral,
            rows: lead,
        });
        return unbanded
            .into_iter()
            .chain(groups.iter().enumerate().filter_map(|(index, group)| {
                let end = groups
                    .get(index + 1)
                    .map_or(order.len(), |next| next.first_row);
                let rows = order[group.first_row..end]
                    .iter()
                    .copied()
                    .filter(|row| campaign.rows.contains(row))
                    .map(|row| YieldRow { row, point: None })
                    .collect::<Vec<_>>();
                (!rows.is_empty()).then(|| {
                    let (facts, tone) = analysis_band_facts(sheet, campaign, &rows);
                    YieldBand {
                        label: group.label.clone(),
                        facts,
                        tone,
                        rows,
                    }
                })
            }))
            .collect();
    }
    let several = campaigns.len() > 1;
    let mut bands = Vec::new();
    for (index, campaign) in campaigns.iter().enumerate() {
        for point in campaign.points() {
            let named = point.and_then(|point| sheet.points.get(point));
            let label = match (several, named) {
                (true, Some(named)) => format!(
                    "{} \u{00b7} {}",
                    campaign_name(run, campaign, index),
                    point_name(named)
                ),
                (true, None) => campaign_name(run, campaign, index),
                (false, Some(named)) => point_name(named),
                (false, None) => String::new(),
            };
            let (facts, tone) = band_facts(
                named.map(|named| named.detail.clone()),
                campaign.joint(point),
                gate,
            );
            let rows = campaign
                .rows
                .iter()
                .copied()
                .filter(|row| digest.facts(*row, point).is_some())
                .map(|row| YieldRow { row, point })
                .collect::<Vec<_>>();
            if !rows.is_empty() {
                bands.push(YieldBand {
                    label,
                    facts,
                    tone,
                    rows,
                });
            }
        }
    }
    bands
}

/// The plan's analysis a row measures: the one it names, else the one its
/// trials were read from, when every trial was read from the same one.
fn measured_by(
    run: Option<&crate::state::SimulationRun>,
    row: &Row,
) -> Option<crate::product::AnalysisInstanceId> {
    if row.producing_analysis.is_some() {
        return row.producing_analysis;
    }
    let run = run?;
    let mut read = row.statistics.as_ref()?.trials.iter().map(|trial| {
        run.analyses
            .get(trial.analysis)?
            .provenance()
            .map(|provenance| provenance.authored_source_instance_id())
    });
    let first = read.next()??;
    read.all(|id| id == Some(first)).then_some(first)
}

/// How many trials gave some specification no value, in words.
pub(crate) fn unfinished_words(count: usize) -> String {
    if count == 1 {
        "1 trial did not finish".to_owned()
    } else {
        format!("{} trials did not finish", grouped_count(count))
    }
}

/// An analysis band's facts: how many of its trials gave one of its rows
/// no value, in the failing tone; nothing when every trial gave a value.
fn analysis_band_facts(
    sheet: &Sheet,
    campaign: &Campaign,
    rows: &[YieldRow],
) -> (Vec<TextRun>, Tone) {
    let unfinished = (0..campaign.trials.len())
        .filter(|at| {
            rows.iter().any(|row| {
                sheet.rows[row.row]
                    .statistics
                    .as_ref()
                    .and_then(|statistics| statistics.trials.get(*at))
                    .is_some_and(|trial| trial.value.is_none())
            })
        })
        .count();
    if unfinished == 0 {
        (Vec::new(), Tone::Neutral)
    } else {
        (
            vec![TextRun::Value(unfinished_words(unfinished))],
            Tone::Error,
        )
    }
}

/// The signed margin of `value` to a row's limit: positive inside it,
/// negative past it, to the nearer bound of a range; `None` without a limit.
pub(crate) fn margin(row: &Row, value: f64) -> Option<f64> {
    match row.comparison.bounds() {
        (Some(min), Some(max)) => Some((value - min).min(max - value)),
        (Some(min), None) => Some(value - min),
        (None, Some(max)) => Some(max - value),
        (None, None) => None,
    }
}

/// How many standard deviations the mean stands inside the nearer limit;
/// negative past it.
pub(crate) fn mean_to_limit(row: &Row, mean: f64, std_dev: f64) -> Option<f64> {
    (std_dev > 0.0)
        .then(|| margin(row, mean))
        .flatten()
        .map(|margin| margin / std_dev)
}

/// Whether values all positive and spanning more than two decades: such a
/// quantity's distribution is drawn on a log axis, and its normal capability
/// does not apply.
pub(crate) fn spans_decades(values: impl IntoIterator<Item = f64>) -> bool {
    let (mut least, mut most) = (f64::INFINITY, f64::NEG_INFINITY);
    for value in values.into_iter().filter(|value| value.is_finite()) {
        if value <= 0.0 {
            return false;
        }
        least = least.min(value);
        most = most.max(value);
    }
    least.is_finite() && most / least > 100.0
}

/// Whether a specification's trials are drawn on a log axis.
pub(crate) fn log_axis(row: &Row) -> bool {
    row.statistics.as_ref().is_some_and(|statistics| {
        spans_decades(statistics.trials.iter().filter_map(|trial| trial.value))
    })
}

/// A quantity that spans decades, as its logarithms state it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LogStatistics {
    pub(crate) geometric_mean: f64,
    /// The factor one standard deviation of the logarithm stands for.
    pub(crate) geometric_std_dev: f64,
    /// How many standard deviations of the logarithm the geometric mean
    /// stands inside the nearer limit.
    pub(crate) to_limit: Option<f64>,
}

/// The log statistics of positive `values` against a row's limit.
pub(crate) fn log_statistics(row: &Row, values: &[f64]) -> Option<LogStatistics> {
    let logs = values
        .iter()
        .filter(|value| value.is_finite() && **value > 0.0)
        .map(|value| value.ln())
        .collect::<Vec<_>>();
    if logs.len() < 2 {
        return None;
    }
    let count = logs.len() as f64;
    let mean = logs.iter().sum::<f64>() / count;
    let std_dev = (logs.iter().map(|log| (log - mean).powi(2)).sum::<f64>() / (count - 1.0)).sqrt();
    let to_limit = match row.comparison.bounds() {
        (min, max) if std_dev > 0.0 => {
            let floor = min
                .filter(|min| *min > 0.0)
                .map(|min| (mean - min.ln()) / std_dev);
            let ceiling = max
                .filter(|max| *max > 0.0)
                .map(|max| (max.ln() - mean) / std_dev);
            match (floor, ceiling) {
                (Some(floor), Some(ceiling)) => Some(floor.min(ceiling)),
                (floor, ceiling) => floor.or(ceiling),
            }
        }
        _ => None,
    };
    Some(LogStatistics {
        geometric_mean: mean.exp(),
        geometric_std_dev: std_dev.exp(),
        to_limit,
    })
}

/// How many trials gave no value.
pub(super) fn no_value(shown: &Population<'_>) -> usize {
    shown
        .trials
        .iter()
        .filter(|trial| shown.statistics.trials[**trial].value.is_none())
        .count()
}

/// The specifications the Trials view shows as columns, by their place in
/// the sheet: those of `campaign` the reader has not hidden, the one the
/// most trials at `point` fail first, and those as many fail in the sheet's
/// order. The order follows the results alone, so it holds while the reader
/// points, chooses and sorts.
pub(crate) fn sheet_columns(
    (sheet, digest): (&Sheet, &Digest),
    campaign: &Campaign,
    point: Option<usize>,
    hidden: &[String],
) -> Vec<usize> {
    let failing = |row: usize| {
        digest
            .facts(row, point)
            .map_or(0, |facts| facts.failing.len())
    };
    let mut shown = campaign
        .rows
        .iter()
        .copied()
        .filter(|row| !hidden.contains(&sheet.rows[*row].measurement))
        .collect::<Vec<_>>();
    // A stable sort: those as many trials fail keep the sheet's order.
    shown.sort_by_key(|row| std::cmp::Reverse(failing(*row)));
    shown
}

/// The trials the Trials view lists, by their place in the campaign: every
/// trial at `point`, or those that fail a specification.
pub(crate) fn sheet_trials(
    campaign: &Campaign,
    point: Option<usize>,
    failing_only: bool,
) -> Vec<usize> {
    campaign
        .trials_at(point)
        .into_iter()
        .filter(|trial| !failing_only || !campaign.passes(*trial))
        .collect()
}

/// What a sort by a specification's column orders a trial by: its margin,
/// failing trials first, one with no value first of all.
pub(crate) fn margin_key(row: &Row, trial: &rspice_results::verification::Trial) -> f64 {
    match trial.value {
        None => f64::NEG_INFINITY,
        Some(value) => {
            let margin = margin(row, value).unwrap_or(value);
            if trial.passing {
                margin
            } else {
                margin.min(-f64::MIN_POSITIVE)
            }
        }
    }
}

/// The joint yield the toolbar states, over every trial of the run's one
/// campaign; `None` over different trials or with no limit.
pub(crate) fn run_joint(sheet: &Sheet) -> Option<YieldCount> {
    match sheet.joint_yield {
        Some(JointYield::Counted { passing, total, .. }) if total > 0 => Some(YieldCount {
            passing,
            total,
            interval: rspice_results::population::wilson_interval(passing, total).filter(|_| {
                !sheet
                    .rows
                    .iter()
                    .filter_map(|row| row.statistics.as_ref())
                    .filter(|statistics| statistics.yield_count.is_some())
                    .all(|statistics| statistics.identical)
            }),
        }),
        _ => None,
    }
}
