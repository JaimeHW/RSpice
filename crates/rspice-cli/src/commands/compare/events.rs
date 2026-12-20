//! Four-state comparison on each native event timeline. Integer femtoseconds
//! preserve every VCD tick, even beyond the precision of binary64 seconds.
use super::*;
use crate::commands::vcd_io;
use rspice_core::execution::split_bus_notation;
use rspice_core::io::{VcdChange, VcdDocument, VcdSignal, VcdSignalKind, VcdValue, VcdVariable};
use std::collections::HashMap;

#[derive(Debug, serde::Serialize)]
pub(super) struct Timeline {
    pub(super) result_timescale: String,
    pub(super) golden_timescale: String,
    result_ticks: Option<[u64; 2]>,
    golden_ticks: Option<[u64; 2]>,
}

fn ticks(document: &VcdDocument) -> Option<[u64; 2]> {
    let mut ranges = document
        .signals
        .iter()
        .filter_map(|signal| Some([signal.changes.first()?.tick, signal.changes.last()?.tick]));
    let first = ranges.next()?;
    Some(ranges.fold(first, |[min, max], [start, stop]| {
        [min.min(start), max.max(stop)]
    }))
}

/// Keep individual scopes distinct from an escaped leaf containing dots.
#[derive(PartialEq, Eq, Hash)]
struct Name<'a> {
    scope: &'a [String],
    leaf: &'a str,
    range: Option<(i64, i64)>,
}

fn identity<'a>(signal: &VcdSignal, variable: &'a VcdVariable) -> Name<'a> {
    let (leaf, range) = split_bus_notation(&variable.name);
    let range = range.or_else(|| {
        (signal.kind == VcdSignalKind::Logic && signal.width > 1)
            .then_some((i64::from(signal.width) - 1, 0))
    });
    Name {
        scope: &variable.scope,
        leaf,
        range,
    }
}

fn index(document: &VcdDocument) -> Result<HashMap<Name<'_>, usize>, CliError> {
    let mut names = HashMap::new();
    for (i, signal) in document.signals.iter().enumerate() {
        for variable in &signal.variables {
            let key = identity(signal, variable);
            if let Some((msb, lsb)) = key.range
                && msb.abs_diff(lsb).saturating_add(1) != u64::from(signal.width)
            {
                return Err(CliError::VerificationFailed {
                    message: format!(
                        "signal '{}' range does not match its declared width {}",
                        variable.scoped_name(),
                        signal.width
                    ),
                });
            }
            if names.insert(key, i).is_some_and(|other| other != i) {
                return Err(CliError::VerificationFailed {
                    message: format!(
                        "signal '{}' is ambiguous in the VCD",
                        variable.scoped_name()
                    ),
                });
            }
        }
    }
    Ok(names)
}

pub(super) fn compare(
    result: &VcdDocument,
    golden: &VcdDocument,
    args: &CompareArgs,
) -> Result<CompareResult, CliError> {
    if args.interpolate || args.allow_truncated {
        return Err(CliError::InvalidArgument {
            message: "native event comparison requires all transitions and exact ticks".into(),
            suggestion: Some("omit --interpolate and --allow-truncated for VCD timelines".into()),
        });
    }
    let result_ticks = ticks(result);
    let golden_ticks = ticks(golden);
    if args.bless
        && let (Some(actual), Some(expected)) = (result_ticks, golden_ticks)
    {
        let scale = |tick: u64, document: &VcdDocument| {
            u128::from(tick) * u128::from(document.timescale.femtoseconds())
        };
        if scale(actual[0], result) > scale(expected[0], golden)
            || scale(actual[1], result) < scale(expected[1], golden)
        {
            return Err(CliError::VerificationFailed {
                message: "cannot bless a VCD with a truncated recorded time range".into(),
            });
        }
    }
    let mut report = CompareResult {
        passed: true,
        timeline: Some(Timeline {
            result_timescale: result.timescale.to_string(),
            golden_timescale: golden.timescale.to_string(),
            result_ticks,
            golden_ticks,
        }),
        ..Default::default()
    };
    if !result.dump_off.is_empty() || !golden.dump_off.is_empty() {
        report.problems.push(
            "event comparison requires continuous recording; a VCD contains $dumpoff gaps".into(),
        );
    }
    let result_names = index(result)?;
    index(golden)?;
    let mut selected = vec![args.variables.is_empty(); golden.signals.len()];
    let mut selected_result = vec![args.variables.is_empty(); result.signals.len()];
    let names = vcd_io::column_names(golden);
    if !args.variables.is_empty() {
        let result_columns = vcd_io::column_names(result);
        for (document, columns, mask, from_result) in [
            (result, &result_columns, &mut selected_result, true),
            (golden, &names, &mut selected, false),
        ] {
            let selectors = vcd_io::EventIndex::new(document, columns);
            for request in &args.variables {
                match selectors.selected(request)? {
                    Some(i) => mask[i] = true,
                    None => report.missing(request, from_result, args, ""),
                }
            }
        }
    }
    let mut used = vec![false; result.signals.len()];
    let mut assigned = HashSet::new();
    for (i, expected) in golden.signals.iter().enumerate() {
        if !selected[i] && !args.bless {
            continue;
        }
        let scoped = expected.variables[0].scoped_name();
        let mut found = None;
        for variable in &expected.variables {
            let Some(&candidate) = result_names.get(&identity(expected, variable)) else {
                if args.bless {
                    return Err(CliError::VerificationFailed {
                        message: format!(
                            "cannot bless a VCD missing reference signal '{}'",
                            variable.scoped_name()
                        ),
                    });
                }
                if selected[i] {
                    report.missing(&variable.scoped_name(), true, args, "");
                }
                continue;
            };
            if found
                .replace(candidate)
                .is_some_and(|other| other != candidate)
            {
                let message = format!("signal '{scoped}' aliases resolve to different timelines");
                if args.bless {
                    return Err(CliError::VerificationFailed { message });
                }
                report.record_problem(message);
            }
        }
        let Some(candidate) = found else { continue };
        let actual = &result.signals[candidate];
        if actual.width != expected.width
            || actual.kind != expected.kind
            || !assigned.insert(candidate)
        {
            let message = format!("signal '{scoped}' has different width, kind or alias identity");
            if args.bless {
                return Err(CliError::VerificationFailed { message });
            }
            if selected[i] {
                report.record_problem(message);
            }
            continue;
        }
        if !selected[i] || !selected_result[candidate] {
            continue;
        }
        used[candidate] = true;
        if args.fail_fast && (!report.problems.is_empty() || !report.passed) {
            report.coverage.untested.add(&scoped);
            if args.report_file.is_some() {
                report.checks.push(Check::issue(
                    &scoped,
                    Status::Skipped,
                    "not tested after --fail-fast".into(),
                ));
            }
            continue;
        }
        if actual.changes.is_empty() || expected.changes.is_empty() {
            report.record_problem(format!("signal '{scoped}' has no recorded assignments"));
            report.coverage.untested.add(&scoped);
            continue;
        }
        report.coverage.matched.add(&scoped);
        report.num_signals += 1;
        report.num_variables += 1;
        let before = (report.num_points, report.num_differences);
        compare_timeline(
            Trace::new(actual, result),
            Trace::new(expected, golden),
            &names[i],
            args,
            &mut report,
        )?;
        if args.report_file.is_some() {
            report.checks.push(Check::series(
                &scoped,
                report.num_points - before.0,
                report.num_differences - before.1,
                None,
            ));
        }
    }
    for (used, signal) in used.into_iter().zip(&result.signals) {
        if !used {
            report
                .coverage
                .excluded
                .add(&signal.variables[0].scoped_name());
        }
    }
    if report.num_signals == 0 {
        report.record_problem("no dependent signals matched the requested comparison".into());
    }
    report.passed &= report.problems.is_empty();
    Ok(report)
}

struct Trace<'a> {
    remaining: &'a [VcdChange],
    held: Option<&'a VcdValue>,
    period: u64,
}

impl<'a> Trace<'a> {
    fn new(signal: &'a VcdSignal, document: &VcdDocument) -> Self {
        Self {
            remaining: &signal.changes,
            held: None,
            period: document.timescale.femtoseconds(),
        }
    }

    fn next_time(&mut self) -> Option<u128> {
        while let Some((first, rest)) = self.remaining.split_first() {
            if self.held != Some(&first.value) {
                // The product of two u64 values always fits in u128.
                return Some(u128::from(first.tick) * u128::from(self.period));
            }
            self.remaining = rest;
        }
        None
    }

    fn advance(&mut self) -> u64 {
        let (first, rest) = self.remaining.split_first().expect("pending event");
        self.held = Some(&first.value);
        self.remaining = rest;
        first.tick
    }
}

fn describe(value: Option<&VcdValue>) -> serde_json::Value {
    match value {
        Some(VcdValue::Logic(word)) => word
            .iter()
            .map(|bit| bit.as_char())
            .collect::<String>()
            .into(),
        Some(VcdValue::Real(value)) => (*value).into(),
        None => serde_json::Value::Null,
    }
}

/// Advance one transition per side at the earliest tick. Remaining
/// transitions at that tick are compared in declaration-local order.
fn compare_timeline(
    mut result: Trace<'_>,
    mut golden: Trace<'_>,
    name: &str,
    args: &CompareArgs,
    report: &mut CompareResult,
) -> Result<(), CliError> {
    let mut index = 0usize;
    loop {
        if index.is_multiple_of(1024) && crate::abort::reason().is_some() {
            return Err(CliError::Interrupted);
        }
        let left = result.next_time();
        let right = golden.next_time();
        let Some(time) = left.into_iter().chain(right).min() else {
            break;
        };
        let result_tick = (left == Some(time)).then(|| result.advance());
        let golden_tick = (right == Some(time)).then(|| golden.advance());
        let tick = golden_tick.or(result_tick).expect("a side advanced");
        let before = report.differences.len();
        let differs = match (result.held, golden.held) {
            (Some(VcdValue::Real(a)), Some(VcdValue::Real(b))) if left == right => {
                report.compare_number(*a, *b, name, index, args).0
            }
            (Some(VcdValue::Logic(a)), Some(VcdValue::Logic(b))) if a == b => false,
            _ => {
                report.passed = false;
                report.num_differences += 1;
                if before < 10 {
                    report.differences.push(Difference {
                        variable: name.to_owned(),
                        section: None,
                        index,
                        result_value: describe(result.held),
                        golden_value: describe(golden.held),
                        event: None,
                        abs_diff: None,
                        rel_diff: None,
                    });
                }
                true
            }
        };
        if let Some(difference) = report.differences.get_mut(before) {
            difference.event = Some(EventLocation {
                tick,
                result_tick,
                golden_tick,
                femtoseconds: time.to_string(),
            });
        }
        report.num_points += 1;
        if differs && args.fail_fast {
            break;
        }
        index += 1;
    }
    Ok(())
}
