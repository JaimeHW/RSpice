//! Measured values, their limits and whether they are met.

use rspice_app_state::state::{AnalysisResult, RetainedTrace, SimulationRun};
use rspice_publication::format::{Measured, Verdict};
use rspice_results::number_format::fmt_measured;
use rspice_results::specification::SpecificationComparison;
use rspice_results::specification_verdict::SpecificationVerdictStatus;
use rspice_results::verification::{Row, RowStatus, Sheet, format_bound, format_value};

/// The values of the analysis at `index` of `run`, those with a limit first.
/// They are judged against the limits the run was started with.
pub(crate) fn measured(run: &SimulationRun, index: usize, digits: usize) -> Vec<Measured> {
    let Some(analysis) = run.analyses.get(index) else {
        return Vec::new();
    };
    let judged = judged(run);
    let mine = analysis.provenance.as_ref();
    let mine = mine.map(|from| {
        [
            from.source_instance_id(),
            from.authored_source_instance_id(),
        ]
    });
    // A value that names no analysis belongs to the first one of the run.
    let rows = judged
        .rows
        .iter()
        .filter(|row| match row.producing_analysis {
            Some(producer) => mine.is_some_and(|mine| mine.contains(&producer)),
            None => index == 0,
        });
    let mut values: Vec<Measured> = rows.map(|row| limited(row)).collect();
    let bounded: Vec<&str> = judged
        .rows
        .iter()
        .map(|row| row.measurement.as_str())
        .collect();
    values.extend(unlimited(analysis, digits).filter(|value| {
        !bounded
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&value.name))
    }));
    values
}

fn judged(run: &SimulationRun) -> Sheet {
    let receipt = run.prepared_receipt();
    Sheet::build::<AnalysisResult, RetainedTrace>(
        receipt.map_or(&[], |receipt| receipt.specifications()),
        &receipt
            .map(|receipt| receipt.specification_policy().clone())
            .unwrap_or_default(),
        Some(&run.data),
        receipt.and_then(|receipt| receipt.simulation_plan_id()),
    )
}

fn unlimited(analysis: &AnalysisResult, digits: usize) -> impl Iterator<Item = Measured> + '_ {
    analysis.measurements.iter().map(move |measurement| {
        let unit = measurement
            .units
            .as_ref()
            .and_then(|units| units.value.symbol());
        Measured {
            name: measurement.name.clone(),
            value: measurement
                .value
                .map(|value| fmt_measured(value, unit, digits))
                .unwrap_or_default(),
            limit: String::new(),
            verdict: Verdict::NoLimit,
            why: match (&measurement.value, &measurement.error) {
                (None, Some(error)) => error.clone(),
                (None, None) => "The run gave no value.".to_owned(),
                _ => String::new(),
            },
            figure: 0,
        }
    })
}

fn limited(row: &Row) -> Measured {
    let said = |value: f64| format_value(value, &row.unit);
    let mut limit = in_words(&row.comparison, &row.unit);
    let count = row
        .statistics
        .as_ref()
        .and_then(|statistics| statistics.yield_count.as_ref());
    let value = match (count, row.extremes()) {
        (Some(count), _) => {
            limit = format!("{} of {} {limit}", count.passing, count.total);
            row.nominal_value.map(said)
        }
        // Over corners or steps the value is a range.
        (None, Some((least, most))) if least < most => {
            Some(format!("{} to {}", said(least), said(most)))
        }
        (None, extremes) => row
            .nominal_value
            .or(extremes.map(|(value, _)| value))
            .map(said),
    };
    let verdict = match row.status {
        Some(RowStatus::Pass | RowStatus::Near) => Verdict::Pass,
        Some(RowStatus::Fail) => Verdict::Fail,
        Some(RowStatus::Tracked) => Verdict::NoLimit,
        Some(RowStatus::Waived) => match row.verdict.as_ref().map(|verdict| verdict.status()) {
            Some(SpecificationVerdictStatus::Pass) => Verdict::Pass,
            Some(SpecificationVerdictStatus::BoundFailure) => Verdict::Fail,
            _ => Verdict::Unknown,
        },
        Some(RowStatus::Error | RowStatus::NotMeasured) | None => Verdict::Unknown,
    };
    let why = match (&value, &row.failure) {
        (_, Some(failure)) if verdict == Verdict::Unknown => failure.clone(),
        (None, _) => "The run gave no value.".to_owned(),
        _ => String::new(),
    };
    Measured {
        name: row.name.clone(),
        value: value.unwrap_or_default(),
        limit,
        verdict,
        why,
        figure: 0,
    }
}

fn in_words(comparison: &SpecificationComparison, unit: &str) -> String {
    let said = |value: f64| format_bound(value, unit);
    match comparison.bounds() {
        (None, None) => String::new(),
        (Some(least), None) => format!("at least {}", said(least)),
        (None, Some(most)) => format!("at most {}", said(most)),
        (Some(least), Some(most)) => format!("{} to {}", said(least), said(most)),
    }
}
