//! What a run does not meet, in the sentences its end is told with: the
//! notice of the run, the summary of several tests, the Console and the
//! tests list.

use crate::analysis_result::AnalysisResult;
use crate::number_format::{fmt_si_significant, grouped_count};
use crate::run::SimulationRun;
use crate::specification::{MonteCarloSpecificationGate, SpecificationComparison};
use crate::waveform::RetainedWaveform;

use super::sheet::{CellStatus, Row, RowStatus, Sheet, Worst};
use super::spelling::{VALUE_DIGITS, format_bound, printed};

/// How many specifications are told of before the rest are counted.
const TOLD: usize = 3;
/// The most digits a value is given to tell it from the limit it breaks.
const MOST_DIGITS: usize = 12;

/// A specification that keeps its run from being accepted, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortfall {
    /// The measurement it judges, which names its row in Verify.
    pub measurement: String,
    /// `vlow is 2.5 V at heavy. It must be at most 2.4 V.`
    pub sentence: String,
}

/// The specifications `run` does not meet, in its test's order, judged by the
/// limits sealed with it.
#[must_use]
pub fn shortfalls<A, W>(run: &SimulationRun<A>) -> Vec<Shortfall>
where
    A: AsRef<AnalysisResult<W>>,
    W: AsRef<RetainedWaveform>,
{
    let Some(receipt) = run
        .prepared_receipt()
        .filter(|_| run.unmet_specifications().is_some())
    else {
        return Vec::new();
    };
    let policy = receipt.specification_policy();
    let sheet = Sheet::build(
        receipt.specifications(),
        policy,
        Some(run),
        receipt.simulation_plan_id(),
    );
    let blocking = sheet
        .summary
        .acceptance
        .iter()
        .flat_map(|acceptance| &acceptance.blocking);
    blocking
        .filter_map(|row| sheet.rows.get(*row))
        .map(|row| Shortfall {
            measurement: row.measurement.clone(),
            sentence: sentence(&sheet, row, &policy.policy().monte_carlo),
        })
        .collect()
}

/// The first of `sentences`, a line for each, and how many more there are:
/// `and 4 more`.
#[must_use]
pub fn told_lines(mut sentences: Vec<String>) -> Vec<String> {
    let more = sentences.len().saturating_sub(TOLD);
    sentences.truncate(TOLD);
    if more > 0 {
        sentences.push(format!("and {} more", grouped_count(more)));
    }
    sentences
}

fn sentence(sheet: &Sheet, row: &Row, gate: &MonteCarloSpecificationGate) -> String {
    let name = &row.name;
    let worst = row.worst.as_ref();
    let read = worst.and_then(|worst| Some((worst, worst.value?)));
    match (row.status, read) {
        (Some(RowStatus::Error), read) => {
            let place = worst
                .map(|worst| own_place(sheet, worst))
                .unwrap_or_default();
            let why = row.failure.as_deref().map(|why| why.trim_end_matches('.'));
            match read {
                Some((_, value)) => format!(
                    "{name} is {}{place}, but its measurement failed{}.",
                    fmt_si_significant(value, printed(&row.unit), VALUE_DIGITS),
                    why.map(|why| format!(": {why}")).unwrap_or_default()
                ),
                None => format!(
                    "{name} has no value{place}: {}.",
                    why.unwrap_or("the simulation or the measurement failed")
                ),
            }
        }
        (Some(RowStatus::NotMeasured), _) | (_, None) => unmeasured(row),
        (_, Some((worst, value))) => {
            let (reach, place) = failing_place(sheet, row, worst, value);
            format!(
                "{name} is {reach}{}{place}. {}",
                told_apart(row, value),
                requirement(row, gate, worst)
            )
        }
    }
}

/// Why nothing, or not all of the run, answered `row`.
fn unmeasured(row: &Row) -> String {
    let name = &row.name;
    if let Some(why) = &row.failure {
        return format!("{name} is not decided: {why}.");
    }
    let (read, missing) = row.verdict.as_ref().map_or((0, 0), |verdict| {
        (verdict.evidence_count(), verdict.missing_count())
    });
    if read > 0 && missing > 0 {
        let count = |count: u64| grouped_count(usize::try_from(count).unwrap_or(usize::MAX));
        let (of, places) = if row.statistics.is_some() {
            ("in", "trials")
        } else {
            ("at", "points")
        };
        return format!(
            "{name} was not measured {of} {} of {} {places}.",
            count(missing),
            count(read.saturating_add(missing))
        );
    }
    match row.points_ran {
        Some(points) if points.ran > 0 && points.ran < points.planned => {
            format!("{name} was not measured: the run {}.", points.words())
        }
        _ => format!("{name} was not measured: nothing in the run answered it."),
    }
}

/// Where `row` breaks its limit, and whether the value told is the furthest
/// of several that do: ` at heavy`, or `up to ` with ` in 3 of 25 trials`.
/// Nothing is said of a run with one point.
fn failing_place(sheet: &Sheet, row: &Row, worst: &Worst, value: f64) -> (&'static str, String) {
    let reach = |failing: usize| {
        let (least, _) = row.comparison.bounds();
        match least {
            _ if failing < 2 => "",
            Some(least) if value < least + row.guard_band => "down to ",
            _ => "up to ",
        }
    };
    let count =
        |failing: usize, of: usize| format!("{} of {}", grouped_count(failing), grouped_count(of));
    let drawn = worst
        .member
        .as_ref()
        .is_some_and(|member| member.trial_number().is_some());
    let trials = row
        .statistics
        .as_ref()
        .and_then(|statistics| statistics.yield_count)
        .filter(|trials| drawn && trials.total > 1);
    if let Some(trials) = trials {
        let failing = trials.total - trials.passing;
        return (
            reach(failing),
            format!(" in {} trials", count(failing, trials.total)),
        );
    }
    let judged = || {
        row.cells
            .iter()
            .filter(|cell| cell.status != CellStatus::Excluded)
    };
    let failing = judged()
        .filter(|cell| cell.status == CellStatus::Fail)
        .count();
    if failing > 1 {
        return (
            reach(failing),
            format!(" at {} points", count(failing, judged().count())),
        );
    }
    ("", own_place(sheet, worst))
}

/// Where in the run `worst` is: ` at heavy`, ` in trial 7`, or nothing for a
/// run with one point.
fn own_place(sheet: &Sheet, worst: &Worst) -> String {
    let trial = worst
        .member
        .as_ref()
        .and_then(|member| member.trial_number());
    let point = worst
        .point
        .filter(|_| sheet.points.len() > 1)
        .and_then(|point| sheet.points.get(point));
    let mut place = trial
        .map(|trial| format!(" in trial {}", grouped_count(trial)))
        .unwrap_or_default();
    if let Some(point) = point {
        place.push_str(" at ");
        place.push_str(&point.label);
    }
    place
}

/// `value` as Verify prints it, with as many more digits as it takes to read
/// apart from the limit it breaks: 2.40004 V against at most 2.4 V.
fn told_apart(row: &Row, value: f64) -> String {
    let (least, most) = row.comparison.bounds();
    let limits = [
        least.map(|least| least + row.guard_band),
        most.map(|most| most - row.guard_band),
    ];
    let reads_as_limit = |digits: usize| {
        let rounded = |value: f64| format!("{value:.*e}", digits.saturating_sub(1));
        limits
            .iter()
            .flatten()
            .any(|limit| rounded(*limit) == rounded(value))
    };
    let digits = (VALUE_DIGITS..MOST_DIGITS)
        .find(|digits| !reads_as_limit(*digits))
        .unwrap_or(MOST_DIGITS);
    fmt_si_significant(value, printed(&row.unit), digits)
}

/// What `row` asks: `It must be at most 2.4 V.`, with the guard band its
/// values are held clear of the limit by, and the share of the trials that
/// must hold where the test asks for a yield.
fn requirement(row: &Row, gate: &MonteCarloSpecificationGate, worst: &Worst) -> String {
    let bound = |value: f64| format_bound(value, &row.unit);
    let asked = match row.comparison {
        SpecificationComparison::Tracked => return String::new(),
        SpecificationComparison::Minimum { limit } => format!("at least {}", bound(limit)),
        SpecificationComparison::Maximum { limit } => format!("at most {}", bound(limit)),
        SpecificationComparison::Range { minimum, maximum } => {
            format!("between {} and {}", bound(minimum), bound(maximum))
        }
        SpecificationComparison::EqualWithin { target, tolerance } => {
            format!("{} \u{b1} {}", bound(target), bound(tolerance))
        }
    };
    let guard = if row.guard_band > 0.0 {
        format!(", with a guard band of {}", bound(row.guard_band))
    } else {
        String::new()
    };
    let drawn = worst
        .member
        .as_ref()
        .is_some_and(|member| member.trial_number().is_some());
    let share = match gate {
        MonteCarloSpecificationGate::YieldAtLeast { percent } if drawn => {
            format!(" in at least {percent} % of the trials")
        }
        _ => String::new(),
    };
    format!("It must be {asked}{share}{guard}.")
}
