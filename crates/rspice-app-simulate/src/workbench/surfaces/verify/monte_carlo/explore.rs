//! What the inspector works out to explore one specification's trials: how
//! its yield, mean and spread settle as the trials add up, which other
//! specifications move with it, the trials a histogram bar holds, and where
//! a chosen trial stands among them.

use rspice_results::population::wilson_interval_at;
use rspice_results::population_statistics::{chi_square_quantile, correlation, student_t_quantile};
use rspice_results::verification::Sheet;
use rspice_simulation::monte_carlo::auto_stop::{YieldKnown, yield_known};

use super::Population;
use super::model::{Campaign, Digest, TrialKey};
use super::spark::Distribution;

/// How many specifications the Moves with list names.
pub(crate) const PARTNERS_SHOWN: usize = 5;

/// One step of a running statistic: after `trials` trials, its value and the
/// interval it is known to at the run's confidence.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrendPoint {
    pub(crate) trials: usize,
    pub(crate) value: f64,
    pub(crate) band: Option<(f64, f64)>,
}

/// The trials of `shown`, by their place in the row's statistics, in the
/// order they were drawn: the order auto-stop reads them in.
pub(crate) fn drawn_order(shown: &Population<'_>) -> Vec<usize> {
    let mut order = shown.trials.clone();
    order.sort_by_key(|position| {
        let trial = &shown.statistics.trials[*position];
        (trial.index().unwrap_or(usize::MAX), *position)
    });
    order
}

/// The most trial counts a trend is worked out at. Past it the counts are
/// spread evenly from the first trial to the last: a plot a few hundred
/// points wide draws them as it would every one, and each interval inverts
/// a distribution.
const TREND_SAMPLES: usize = 256;

/// Whether a trend over `total` trials is worked out after each count of
/// trials, by the count: every one up to [`TREND_SAMPLES`], then that many
/// spread evenly, the first and the last among them.
fn trend_counts(total: usize) -> Vec<bool> {
    let mut drawn = vec![total <= TREND_SAMPLES; total + 1];
    if total > TREND_SAMPLES {
        for step in 0..TREND_SAMPLES {
            drawn[1 + step * (total - 1) / (TREND_SAMPLES - 1)] = true;
        }
    }
    drawn[0] = false;
    drawn
}

/// How many of the first `k` trials in drawn order pass, by `k`. A trial
/// that gave no value fails, as every count of the page has it.
fn passing_counts(shown: &Population<'_>) -> Vec<u64> {
    let mut counts = vec![0_u64];
    let mut passing = 0_u64;
    for position in drawn_order(shown) {
        passing += u64::from(shown.statistics.trials[position].passing);
        counts.push(passing);
    }
    counts
}

/// The yield, in percent, after `trials` trials of which `passing` pass,
/// with its interval at `confidence_pct`: the one every yield of the page
/// carries, so the trend ends on the figures beside it.
fn yield_point(trials: usize, passing: u64, confidence_pct: f64) -> TrendPoint {
    TrendPoint {
        trials,
        value: 100.0 * passing as f64 / trials as f64,
        band: wilson_interval_at(passing as usize, trials, confidence_pct),
    }
}

/// The yield, in percent, as the trials add up in the order they were
/// drawn, with its interval at `confidence_pct`.
pub(crate) fn yield_trend(shown: &Population<'_>, confidence_pct: f64) -> Vec<TrendPoint> {
    let passing = passing_counts(shown);
    let drawn = trend_counts(passing.len() - 1);
    (1..passing.len())
        .filter(|trials| drawn[*trials])
        .map(|trials| yield_point(trials, passing[trials], confidence_pct))
        .collect()
}

/// Whether the yield of `shown` is known against `target` (a percentage) at
/// its last trial, by the rule a run stops on, and after how many trials it
/// has stayed known on that side: [`known_since`] over the counts `trend`
/// draws, then trial by trial back to the count drawn before that one.
pub(crate) fn yield_known_since(
    shown: &Population<'_>,
    trend: &[TrendPoint],
    target: f64,
    confidence_pct: f64,
) -> Option<(YieldKnown, usize)> {
    let passing = passing_counts(shown);
    let side_after = |trials: usize| {
        yield_known(
            passing[trials],
            trials as u64,
            target / 100.0,
            confidence_pct,
        )
    };
    let (side, from) = known_since(
        trend
            .iter()
            .map(|point| (point.trials, side_after(point.trials))),
    )?;
    let before = trend
        .iter()
        .rev()
        .map(|point| point.trials)
        .find(|trials| *trials < from)
        .unwrap_or(0);
    let since = (before + 1..from)
        .rev()
        .take_while(|&trials| side_after(trials) == Some(side))
        .last()
        .unwrap_or(from);
    Some((side, since))
}

/// The side a yield is known on at the last of `sides`, each a count of
/// trials and the side known after it, and the count from which it has
/// stayed known on that side.
pub(crate) fn known_since(
    sides: impl IntoIterator<Item = (usize, Option<YieldKnown>)>,
) -> Option<(YieldKnown, usize)> {
    let mut since = None;
    for (trials, side) in sides {
        since = match (side, since) {
            (Some(side), Some((held, from))) if held == side => Some((held, from)),
            (Some(side), _) => Some((side, trials)),
            (None, _) => None,
        };
    }
    since
}

/// The running mean after each trial in drawn order, over the trials that
/// gave a value, with its Student's t interval at `confidence_pct` once two
/// have.
pub(crate) fn mean_trend(shown: &Population<'_>, confidence_pct: f64) -> Vec<TrendPoint> {
    running(
        shown,
        |mean, _| Some(mean),
        |count, mean, std_dev| {
            let t = student_t_quantile(0.5 + confidence_pct / 200.0, count - 1.0)?;
            let half = t * std_dev / count.sqrt();
            Some((mean - half, mean + half))
        },
    )
}

/// The running standard deviation after each trial in drawn order, over
/// the trials that gave a value, with its chi-square interval at
/// `confidence_pct`, from the second value.
pub(crate) fn spread_trend(shown: &Population<'_>, confidence_pct: f64) -> Vec<TrendPoint> {
    let tail = (1.0 - confidence_pct / 100.0) / 2.0;
    running(
        shown,
        |_, std_dev| std_dev,
        |count, _, std_dev| {
            let degrees = count - 1.0;
            let upper = chi_square_quantile(1.0 - tail, degrees)?;
            let lower = chi_square_quantile(tail, degrees)?;
            Some((
                std_dev * (degrees / upper).sqrt(),
                std_dev * (degrees / lower).sqrt(),
            ))
        },
    )
}

/// After each count of trials a trend is worked out at, in drawn order,
/// with a value among them: `value` of the mean of their values and their
/// sample standard deviation (from two values), where it has one, with
/// `band` of the count, mean and deviation from two values. Welford's
/// update keeps it one pass.
fn running(
    shown: &Population<'_>,
    value: impl Fn(f64, Option<f64>) -> Option<f64>,
    band: impl Fn(f64, f64, f64) -> Option<(f64, f64)>,
) -> Vec<TrendPoint> {
    let (mut count, mut mean, mut squares) = (0.0_f64, 0.0_f64, 0.0_f64);
    let mut steps = Vec::new();
    let order = drawn_order(shown);
    let drawn = trend_counts(order.len());
    for (read, position) in order.into_iter().enumerate() {
        if let Some(value) = shown.statistics.trials[position]
            .value
            .filter(|value| value.is_finite())
        {
            count += 1.0;
            let delta = value - mean;
            mean += delta / count;
            squares += delta * (value - mean);
        }
        if count == 0.0 || !drawn[read + 1] {
            continue;
        }
        let std_dev = (count > 1.0).then(|| (squares / (count - 1.0)).sqrt());
        if let Some(value) = value(mean, std_dev) {
            steps.push(TrendPoint {
                trials: read + 1,
                value,
                band: std_dev.and_then(|std_dev| band(count, mean, std_dev)),
            });
        }
    }
    steps
}

/// Another specification of the campaign, and how it moves with the chosen
/// one over the trials where both gave a value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Partner {
    /// Its place in the sheet.
    pub(crate) row: usize,
    /// Pearson's r.
    pub(crate) r: f64,
    /// The trials it was worked out over.
    pub(crate) trials: usize,
}

/// A value on the axis it is drawn on: its logarithm where the row's values
/// span decades.
fn placed(value: Option<f64>, log: bool) -> Option<f64> {
    let value = value.filter(|value| value.is_finite())?;
    if log {
        (value > 0.0).then(|| value.log10())
    } else {
        Some(value)
    }
}

/// The pairs of row `y` and row `x`'s values over the campaign's trials at
/// `point`, each on its own axis, with whether the trial fails either.
pub(crate) fn pairs(
    (sheet, digest): (&Sheet, &Digest),
    campaign: &Campaign,
    point: Option<usize>,
    (y, x): (usize, usize),
) -> Vec<(f64, f64, bool)> {
    let (Some(of), Some(with)) = (
        sheet.rows[y].statistics.as_ref(),
        sheet.rows[x].statistics.as_ref(),
    ) else {
        return Vec::new();
    };
    campaign
        .trials_at(point)
        .into_iter()
        .filter_map(|position| {
            let (mine, theirs) = (of.trials.get(position)?, with.trials.get(position)?);
            Some((
                placed(mine.value, digest.log(y))?,
                placed(theirs.value, digest.log(x))?,
                !(mine.passing && theirs.passing),
            ))
        })
        .collect()
}

/// The other specifications of `campaign` that move with row `row` at
/// `point`, the strongest |r| first, the sheet's order between equals: at
/// most [`PARTNERS_SHOWN`]. A quantity that spans decades is read on its
/// logarithm, as it is drawn.
pub(crate) fn moves_with(
    (sheet, digest): (&Sheet, &Digest),
    campaign: &Campaign,
    point: Option<usize>,
    row: usize,
) -> Vec<Partner> {
    let mut partners = campaign
        .rows
        .iter()
        .copied()
        .filter(|other| *other != row)
        .filter_map(|other| {
            let pairs = pairs((sheet, digest), campaign, point, (row, other));
            let ys = pairs.iter().map(|(y, _, _)| *y).collect::<Vec<_>>();
            let xs = pairs.iter().map(|(_, x, _)| *x).collect::<Vec<_>>();
            Some(Partner {
                row: other,
                r: correlation(&xs, &ys).filter(|r| r.is_finite())?,
                trials: pairs.len(),
            })
        })
        .collect::<Vec<_>>();
    partners.sort_by(|a, b| b.r.abs().total_cmp(&a.r.abs()).then(a.row.cmp(&b.row)));
    partners.truncate(PARTNERS_SHOWN);
    partners
}

/// The least-squares line of `y` on `x` through `pairs`: its slope and its
/// value at x = 0; `None` without spread in x.
pub(crate) fn fitted_line(pairs: &[(f64, f64, bool)]) -> Option<(f64, f64)> {
    let count = pairs.len() as f64;
    if pairs.len() < 2 {
        return None;
    }
    let mean_x = pairs.iter().map(|(_, x, _)| x).sum::<f64>() / count;
    let mean_y = pairs.iter().map(|(y, _, _)| y).sum::<f64>() / count;
    let (mut covariance, mut variance) = (0.0, 0.0);
    for (y, x, _) in pairs {
        covariance += (x - mean_x) * (y - mean_y);
        variance += (x - mean_x) * (x - mean_x);
    }
    (variance > 0.0).then(|| {
        let slope = covariance / variance;
        (slope, mean_y - slope * mean_x)
    })
}

/// The trials of `shown` counted in bar `bin` of `model`, by their place in
/// the row's statistics.
pub(crate) fn bar_trials(shown: &Population<'_>, model: &Distribution, bin: usize) -> Vec<usize> {
    shown
        .trials
        .iter()
        .copied()
        .filter(|position| {
            shown.statistics.trials[*position]
                .value
                .and_then(|value| model.at(value))
                .and_then(|at| model.bins.counted_in(at))
                == Some(bin)
        })
        .collect()
}

/// Where the trial `marked` stands in `campaign`, by its place in each of
/// the campaign's rows; `None` when it is not one of the campaign's.
pub(crate) fn marked_place(campaign: &Campaign, marked: TrialKey) -> Option<usize> {
    campaign.trials.iter().position(|key| *key == marked)
}

/// The value the trial `marked` gave row `row` at `point`; `None` when the
/// trial is not among that row's trials there, or gave no value.
pub(crate) fn marked_value(
    (sheet, digest): (&Sheet, &Digest),
    row: usize,
    point: Option<usize>,
    marked: Option<TrialKey>,
) -> Option<f64> {
    let marked = marked?;
    let campaign = digest
        .campaigns
        .iter()
        .find(|campaign| campaign.rows.contains(&row))?;
    let place = marked_place(campaign, marked)?;
    if point.is_some() && campaign.at.get(place).copied().flatten() != point {
        return None;
    }
    sheet.rows[row]
        .statistics
        .as_ref()?
        .trials
        .get(place)?
        .value
        .filter(|value| value.is_finite())
}
