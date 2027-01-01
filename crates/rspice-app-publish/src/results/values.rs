//! Measured values, their limits and whether they are met.

use std::collections::{HashMap, HashSet};

use rspice_app_state::state::{AnalysisResult, RetainedTrace, SimulationRun};
use rspice_publication::format::{Measured, Verdict};
use rspice_results::cut_short::undecided;
use rspice_results::number_format::fmt_measured;
use rspice_results::specification::SpecificationComparison;
use rspice_results::specification_verdict::SpecificationVerdictStatus;
use rspice_results::verification::{Row, RowStatus, Sheet, format_bound, format_value};
use rspice_vocabulary::product::SavedOutputId;

/// The values of the analyses `members` of `run`, which are one result: those
/// with a limit first. They are judged against the limits the run was started
/// with.
pub(crate) fn measured(run: &SimulationRun, members: &[usize], digits: usize) -> Vec<Measured> {
    let judged = judged(run);
    let mine: HashSet<_> = (members.iter())
        .filter_map(|member| run.analyses.get(*member)?.provenance.as_ref())
        .flat_map(|from| {
            [
                from.source_instance_id(),
                from.authored_source_instance_id(),
            ]
        })
        .collect();
    // A value that names no analysis belongs to the first one of the run.
    let rows = judged
        .rows
        .iter()
        .filter(|row| match row.producing_analysis {
            Some(producer) => mine.contains(&producer),
            None => members.contains(&0),
        });
    let mut values: Vec<Measured> = rows.map(limited).collect();
    let bounded: HashSet<String> = (judged.rows.iter())
        .map(|row| row.measurement.to_ascii_lowercase())
        .collect();
    let analyses = members
        .iter()
        .filter_map(|member| run.analyses.get(*member));
    values.extend(unlimited(analyses, &bounded, digits));
    values
}

/// What the values of a result are measured by.
pub(crate) struct MeasuredBy {
    /// The names of measurements, in small letters.
    pub names: HashSet<String>,
    /// The outputs of the test that a limit is on.
    pub outputs: HashSet<SavedOutputId>,
}

/// What [`measured`] reads the values of `members` from.
pub(crate) fn measured_by(run: &SimulationRun, members: &[usize]) -> MeasuredBy {
    let receipt = run.prepared_receipt();
    let limits = receipt.map_or(&[][..], |receipt| receipt.specifications());
    let outputs = limits
        .iter()
        .filter_map(|limit| limit.definition()?.output)
        .collect();
    let analyses = members
        .iter()
        .filter_map(|member| run.analyses.get(*member));
    let own = analyses
        .flat_map(|analysis| &analysis.measurements)
        .filter(|measurement| called(&measurement.name).is_some())
        .map(|measurement| measurement.name.to_ascii_lowercase());
    let limited = limits
        .iter()
        .map(|limit| limit.entry().measurement.to_ascii_lowercase());
    MeasuredBy {
        names: own.chain(limited).collect(),
        outputs,
    }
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

/// The margins of a loop, which its graphs list by their usual names.
const MARGINS: [&str; 8] = [
    "stb_gain_margin_db",
    "stb_gain_margin_freq",
    "stb_phase_margin_deg",
    "stb_phase_margin_freq",
    "stb_dc_loop_gain_db",
    "stb_unity_gain_bandwidth",
    "stb_crossovers",
    "stb_multiple_unity_gain_crossovers",
];

/// What a page calls the measured value `name`. Nothing for one that the
/// simulator adds of its own accord and that the result says elsewhere: a
/// margin, a source's share of the noise, or how the noise run was set up.
fn called(name: &str) -> Option<&str> {
    match name {
        "phase_error_rms_rad" => Some("RMS phase error"),
        "timing_jitter_rms_s" => Some("RMS timing jitter"),
        _ if MARGINS.contains(&name)
            || name.starts_with("noise_share_percent(")
            || name.starts_with("periodic_noise_") =>
        {
            None
        }
        _ => Some(name),
    }
}

/// What the analyses measured of themselves, but for the values in `bounded`.
/// Over steps or corners a value is a range.
fn unlimited<'a>(
    analyses: impl Iterator<Item = &'a AnalysisResult>,
    bounded: &HashSet<String>,
    digits: usize,
) -> Vec<Measured> {
    struct Held<'a> {
        name: &'a str,
        unit: Option<&'a str>,
        error: Option<&'a str>,
        range: Option<(f64, f64)>,
        /// Why one of the values is not decided, where a run was cut short.
        open: Option<String>,
    }
    let mut held: Vec<Held<'_>> = Vec::new();
    let mut places = HashMap::new();
    let measured = analyses.flat_map(|analysis| {
        (analysis.measurements.iter()).map(move |measurement| (analysis, measurement))
    });
    for (analysis, measurement) in measured {
        let name = measurement.name.to_ascii_lowercase();
        let Some(called) = called(&measurement.name).filter(|_| !bounded.contains(&name)) else {
            continue;
        };
        let place = *places.entry(name).or_insert_with(|| {
            held.push(Held {
                name: called,
                unit: (measurement.units.as_ref()).and_then(|units| units.value.symbol()),
                error: measurement.error.as_deref(),
                range: None,
                open: None,
            });
            held.len() - 1
        });
        if let Some(value) = measurement.value.filter(|value| value.is_finite()) {
            let (least, most) = held[place].range.unwrap_or((value, value));
            held[place].range = Some((least.min(value), most.max(value)));
            if held[place].open.is_none() {
                held[place].open = analysis.open_measurement(measurement);
            }
        }
    }
    held.into_iter()
        .map(|held| {
            let said = |value: f64| fmt_measured(value, held.unit, digits);
            let value = match held.range {
                Some((least, most)) if least < most => {
                    format!("{} to {}", said(least), said(most))
                }
                Some((value, _)) => said(value),
                None => String::new(),
            };
            Measured {
                name: held.name.to_owned(),
                value: match held.open {
                    Some(_) => undecided(&value),
                    None => value,
                },
                limit: String::new(),
                verdict: Verdict::NoLimit,
                why: match (held.range, held.error) {
                    (Some(_), _) => held
                        .open
                        .as_deref()
                        .map_or_else(String::new, rspice_results::cut_short::note),
                    (None, Some(error)) => error.to_owned(),
                    (None, None) => "The run gave no value.".to_owned(),
                },
                figure: 0,
            }
        })
        .collect()
}

fn limited(row: &Row) -> Measured {
    let said = |value: f64| format_value(value, &row.unit);
    let mut limit = in_words(&row.comparison, &row.unit);
    let count = row
        .statistics
        .as_ref()
        .and_then(|statistics| statistics.yield_count.as_ref());
    let nominal = row.nominal.as_ref().and_then(|cell| cell.value);
    let value = match (count, row.extremes()) {
        (Some(count), _) => {
            limit = format!("{} of {} {limit}", count.passing, count.total);
            nominal.map(said)
        }
        // Over corners or steps the value is a range.
        (None, Some((least, most))) if least < most => {
            Some(format!("{} to {}", said(least), said(most)))
        }
        (None, extremes) => nominal.or(extremes.map(|(value, _)| value)).map(said),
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
        Some(RowStatus::Error | RowStatus::NotMeasured | RowStatus::NotDecided) | None => {
            Verdict::Unknown
        }
    };
    let why = match (&value, &row.failure) {
        (_, Some(failure)) if verdict == Verdict::Unknown || value.is_none() => failure.clone(),
        (None, _) => "The run gave no value.".to_owned(),
        _ => String::new(),
    };
    Measured {
        name: row.name.clone(),
        value: match (value, &row.undecided) {
            (Some(value), Some(_)) => undecided(&value),
            (None, Some(_)) => "not decided".to_owned(),
            (value, None) => value.unwrap_or_default(),
        },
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

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_state::state::AnalysisType;

    /// A value the run was cut short of has the word on the page that Results
    /// and Verify say of it, and the reason; one that was settled before has
    /// neither.
    #[test]
    fn a_published_value_of_a_cut_short_run_is_undecided() {
        let mut analysis = AnalysisResult::new(1, AnalysisType::Transient, "TRAN");
        for (name, value) in [("vmax", 2.0), ("t_rise", 3.0)] {
            analysis
                .measurements
                .push(rspice_results::engine_evidence::MeasureResult::success(
                    name, value,
                ));
        }
        analysis.checks.cut_short = Some(rspice_results::cut_short::CutShort {
            last_time: 1.2e-3,
            stop_time: 5e-3,
            measurements: vec!["VMAX".to_owned()],
            assertions: Vec::new(),
        });

        let values = unlimited(std::iter::once(&analysis), &HashSet::new(), 4);
        let said: Vec<_> = values
            .iter()
            .map(|value| {
                (
                    value.name.as_str(),
                    value.value.as_str(),
                    value.why.as_str(),
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                (
                    "vmax",
                    "not decided \u{b7} 2.000",
                    "Not decided: the transient stopped at 1.2 ms of 5 ms, because its results had \
                     no more room.",
                ),
                ("t_rise", "3.000", ""),
            ]
        );
    }
}
