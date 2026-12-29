//! Helpers shared by the `run` analysis modules: authored node lookup,
//! `.STEP`/frequency sweep point generation, HDF5 error mapping, and
//! the non-finite result guard behind `--allow-nonfinite`.

use crate::cli::CliError;
use crate::report::MeasurementReport;
use rspice_core::{Engine, Netlist};
use std::path::Path;

/// Authored node names of the deck under analysis.
///
/// The namespace, the deck's ground policy, and what a bare integer means are
/// all decided by `rspice_core::engine::NodeResolver`; this is the CLI's error
/// mapping around it and nothing else.
#[derive(Debug, Clone)]
pub(super) struct NodeResolver(rspice_core::engine::NodeResolver);

impl NodeResolver {
    /// Build the circuit purely to learn its node map.
    ///
    /// Elaboration of a large hierarchical deck is real work, so it runs under
    /// the process abort source: `--timeout` and Ctrl-C must stop a run that
    /// is still resolving `--node`-style flags, not only one already inside a
    /// solver.
    pub(super) fn from_netlist(
        engine: &Engine,
        netlist: &Netlist,
        timeout_seconds: Option<f64>,
    ) -> Result<Self, CliError> {
        rspice_core::engine::NodeResolver::build_with_abort(
            engine,
            netlist,
            &crate::abort::ProcessAbort,
        )
        .map(Self)
        .map_err(|source| {
            // A flag resolved before an analysis runs is resolved by
            // elaborating the deck, which is where a capability this build
            // refuses is raised. Stringifying it re-decided that refusal as
            // the simulation category, so the same refusal exited 80 when a
            // node flag reached it and 69 when an analysis card did. This
            // failure never reaches the run report - the requested-mode
            // dispatch propagates it straight out - so the stop the report
            // would have re-labelled has to be re-labelled here as well.
            if matches!(source, rspice_core::SimulationError::Aborted) {
                super::cancellation_cli_error(timeout_seconds)
            } else {
                CliError::CoreSimulationError {
                    source,
                    analysis: Some("Node Resolution".to_string()),
                }
            }
        })
    }

    pub(super) fn resolve_node(&self, node: &str) -> Option<usize> {
        self.0.resolve(node, "node").ok()
    }
}

pub(super) fn validate_step_sweep(sweep: &rspice_core::netlist::StepSweep) -> Result<(), CliError> {
    use rspice_core::netlist::StepSweep;

    match sweep {
        StepSweep::Linear { start, stop, step } => {
            if !start.is_finite() || !stop.is_finite() || !step.is_finite() {
                return Err(CliError::SimulationError {
                    message: ".STEP linear sweep requires finite start/stop/step values"
                        .to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
            if *step == 0.0 {
                return Err(CliError::SimulationError {
                    message: ".STEP linear sweep step cannot be zero".to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
            if (*stop > *start && *step < 0.0) || (*stop < *start && *step > 0.0) {
                return Err(CliError::SimulationError {
                    message: ".STEP linear sweep step sign is inconsistent with start/stop range"
                        .to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
        }
        StepSweep::Decade {
            points_per_decade,
            start,
            stop,
        } => {
            if *points_per_decade == 0 {
                return Err(CliError::SimulationError {
                    message: ".STEP DEC sweep requires points_per_decade > 0".to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
            if !start.is_finite() || !stop.is_finite() || *start <= 0.0 || *stop <= 0.0 {
                return Err(CliError::SimulationError {
                    message: ".STEP DEC sweep requires finite positive start/stop values"
                        .to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
        }
        StepSweep::Octave {
            points_per_octave,
            start,
            stop,
        } => {
            if *points_per_octave == 0 {
                return Err(CliError::SimulationError {
                    message: ".STEP OCT sweep requires points_per_octave > 0".to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
            if !start.is_finite() || !stop.is_finite() || *start <= 0.0 || *stop <= 0.0 {
                return Err(CliError::SimulationError {
                    message: ".STEP OCT sweep requires finite positive start/stop values"
                        .to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
        }
        StepSweep::List(values) => {
            if values.is_empty() {
                return Err(CliError::SimulationError {
                    message: ".STEP LIST requires at least one value".to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
            if values.iter().any(|v| !v.is_finite()) {
                return Err(CliError::SimulationError {
                    message: ".STEP LIST values must be finite".to_string(),
                    analysis: Some("Step".to_string()),
                });
            }
        }
        StepSweep::Data { .. } => {}
    }

    Ok(())
}

pub(super) fn generate_frequency_sweep(
    variation: rspice_core::netlist::FreqVariation,
    points: usize,
    start_freq: f64,
    stop_freq: f64,
) -> Result<Vec<f64>, CliError> {
    rspice_core::analysis::ac::try_ac_sweep_frequencies_with_abort(
        variation,
        points,
        start_freq,
        stop_freq,
        &crate::abort::ProcessAbort,
    )
    .map_err(frequency_sweep_error)
}

pub(super) fn frequency_sweep_error(error: rspice_core::analysis::FrequencyGridError) -> CliError {
    match error {
        rspice_core::analysis::FrequencyGridError::Aborted => CliError::Interrupted,
        error @ (rspice_core::analysis::FrequencyGridError::Allocation { .. }
            | rspice_core::analysis::FrequencyGridError::LimitExceeded { .. }) => {
            rspice_core::SimulationError::from(error).into()
        }
        _ => CliError::InvalidArgument {
            message: format!("invalid frequency sweep: {error}"),
            suggestion: Some(
                "Use a finite ascending range, a positive point count, and positive log-sweep frequencies"
                    .to_string(),
            ),
        },
    }
}

pub(super) fn map_hdf5_output_error(path: &Path, err: crate::hdf5::Hdf5Error) -> CliError {
    crate::hdf5::map_output_error(path, err)
}

/// Reject results containing NaN/Inf: the solver produced a non-physical
/// solution (singular system, voltage-source loop, blow-up) and exporting
/// it — or judging measurements against it — would hand automation garbage
/// with a passing exit status.
///
/// `signals` yields `(display name, series)` pairs; scalars pass a
/// one-element slice. Count a waiver only if the check would have failed.
pub(super) fn ensure_finite_series<'a>(
    waive: impl FnOnce() -> bool,
    analysis: &str,
    signals: impl IntoIterator<Item = (&'a str, &'a [f64])>,
) -> Result<(), CliError> {
    for (name, values) in signals {
        if let Some(index) = values.iter().position(|v| !v.is_finite()) {
            if waive() {
                return Ok(());
            }
            return Err(non_finite_error(
                analysis,
                name,
                values[index],
                index as u64,
                values.len() as u64,
            ));
        }
    }
    Ok(())
}

/// The refusal of a non-finite `value` of `name` at `point` of a series of `points` values.
pub(super) fn non_finite_error(
    analysis: &str,
    name: &str,
    value: f64,
    point: u64,
    points: u64,
) -> CliError {
    let location = if points > 1 {
        format!(" at point {point}")
    } else {
        String::new()
    };
    CliError::SimulationError {
        message: format!(
            "{name} is non-finite ({value}){location}; the solution is not \
             physical — check the circuit topology (e.g. conflicting \
             voltage sources). Use --allow-nonfinite to export anyway."
        ),
        analysis: Some(analysis.to_string()),
    }
}

/// Attach a unit only when the measured quantity or axis establishes one.
/// Explicit expressions may change dimension and remain unlabelled.
pub(crate) fn measurement_unit(
    card: &rspice_core::netlist::measure::MeasureStatement,
) -> Option<&'static str> {
    use rspice_core::netlist::measure::{ExtremaOutput, MeasureType as M};
    let axis = card
        .analysis
        .strip_suffix("_CONT")
        .unwrap_or(&card.analysis);
    let signal = match &card.measure_type {
        M::Delay { .. }
        | M::When { .. }
        | M::Min {
            output: ExtremaOutput::IndependentAxis,
            ..
        }
        | M::Max {
            output: ExtremaOutput::IndependentAxis,
            ..
        } => {
            return match axis {
                "TRAN" => Some("s"),
                "AC" | "NOISE" => Some("Hz"),
                _ => None,
            };
        }
        M::Min { signal, .. }
        | M::Max { signal, .. }
        | M::Rms { signal, .. }
        | M::Avg { signal, .. }
        | M::Find { signal, .. }
        | M::PeakToPeak { signal, .. } => signal,
        _ => return None,
    };
    direct_probe_unit(signal)
}

fn direct_probe_unit(signal: &str) -> Option<&'static str> {
    let (probe, args) = signal.trim().strip_suffix(')')?.split_once('(')?;
    // A compound expression such as V(out)*I(V1) also starts and ends
    // like a probe. Only accept a single, flat argument list.
    if args.contains(['(', ')']) || args.split(',').any(|arg| arg.trim().is_empty()) {
        return None;
    }
    match probe {
        "V" | "v" if args.matches(',').count() <= 1 => Some("V"),
        "I" | "i" if !args.contains(',') => Some("A"),
        _ => None,
    }
}

/// One report row for a continuous-measurement stream.
///
/// Every row of a stream shares its name, its aggregate policy, and the
/// absence of the scalar comparison fields; only the per-record verdict and
/// coordinate differ. Building them from one place keeps a new
/// `MeasurementReport` field from being set on some rows and forgotten on
/// others.
fn continuous_measurement_row(
    name: String,
    policy: rspice_core::analysis::ContinuousMeasureAggregatePolicy,
    failure_limit: Option<f64>,
) -> MeasurementReport {
    MeasurementReport {
        source: None,
        unit: None,
        name,
        value: None,
        raw_value: None,
        expected: None,
        tolerance: None,
        failure_limit,
        failure_limit_exceeded: false,
        passed: false,
        error: None,
        record_index: None,
        event_axis: None,
        trigger_axis: None,
        target_axis: None,
        aggregate_policy: Some(policy.to_string()),
    }
}

/// Retain every row from a vector-valued continuous measurement and project
/// its per-record verification contract into the common report model.
///
/// A stream passes only when evaluation succeeds and every retained row
/// passes.  Individual failed rows are never collapsed into one scalar result.
pub(super) fn record_continuous_measurements(
    ctx: &super::RunContext<'_>,
    analysis: &str,
    results: Vec<rspice_core::analysis::ContinuousMeasureResult>,
) -> Result<(), CliError> {
    if results.is_empty() {
        return Ok(());
    }
    ctx.evaluated_meas
        .borrow_mut()
        .insert(analysis.to_ascii_uppercase());

    if !ctx.quiet {
        let row_count = results
            .iter()
            .map(|result| result.records.len())
            .sum::<usize>();
        crate::console::line(format_args!(
            "  Continuous Measurement Results ({analysis}, {} streams, {row_count} records):",
            results.len()
        ))?;
        for result in &results {
            if let Some(failure) = result.failure.as_deref() {
                crate::console::line(format_args!("    {} = FAILED ({failure})", result.name))?;
                continue;
            }
            for (index, record) in result.records.iter().enumerate() {
                let verdict = if record.passed { "PASS" } else { "FAILED" };
                let coordinate = if let Some(axis) = record.event_axis {
                    format!("axis={}", crate::report::format_spice_exponent(axis))
                } else {
                    format!(
                        "trigger={}, target={}",
                        record
                            .trigger_axis
                            .map(crate::report::format_spice_exponent)
                            .unwrap_or_else(|| "missing".to_string()),
                        record
                            .target_axis
                            .map(crate::report::format_spice_exponent)
                            .unwrap_or_else(|| "missing".to_string())
                    )
                };
                crate::console::line(format_args!(
                    "    {}[record {index}] = {} {verdict} ({coordinate})",
                    result.name,
                    crate::report::format_spice_exponent(record.value)
                ))?;
            }
            crate::console::line(format_args!(
                "    {} aggregate = {} ({})",
                result.name,
                if result.passed() { "PASS" } else { "FAILED" },
                result.aggregate_policy()
            ))?;
        }
    }

    let statements = ctx
        .netlist
        .measurements
        .iter()
        .filter(|card| card.analysis.eq_ignore_ascii_case(analysis))
        .map(|card| (card.name.to_ascii_uppercase(), card))
        .collect::<std::collections::HashMap<_, _>>();
    for result in results {
        let policy = result.aggregate_policy();
        let statement = statements.get(&result.name.to_ascii_uppercase()).copied();
        let authored_failure_limit = statement.and_then(|s| s.fail_value);
        let unit = statement.and_then(measurement_unit);

        if let Some(failure) = result.failure {
            let mut row = continuous_measurement_row(result.name, policy, authored_failure_limit);
            row.error = Some(failure);
            row.trigger_axis = result
                .failure_metadata
                .and_then(|metadata| metadata.trigger_axis);
            row.target_axis = result
                .failure_metadata
                .and_then(|metadata| metadata.target_axis);
            row.unit = unit;
            ctx.record_measurement(row)?;
            continue;
        }

        if result.records.is_empty() {
            let mut row = continuous_measurement_row(result.name, policy, authored_failure_limit);
            row.error = Some(
                "continuous measurement returned no records and no failure reason".to_string(),
            );
            row.unit = unit;
            ctx.record_measurement(row)?;
            continue;
        }

        for (index, record) in result.records.into_iter().enumerate() {
            let mut row =
                continuous_measurement_row(result.name.clone(), policy, record.failure_limit);
            row.value = Some(record.value);
            row.raw_value = Some(record.raw_value);
            row.failure_limit_exceeded = record.failure_limit_exceeded;
            row.passed = record.passed;
            row.error = record.verification_failure_message();
            row.record_index = Some(index);
            row.event_axis = record.event_axis;
            row.trigger_axis = record.trigger_axis;
            row.target_axis = record.target_axis;
            row.unit = unit;
            ctx.record_measurement(row)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_core::netlist::StepSweep;

    #[test]
    fn units_require_one_direct_voltage_or_current_probe() {
        assert_eq!(direct_probe_unit("v(x.y)"), Some("V"));
        assert_eq!(direct_probe_unit("V(plus, minus)"), Some("V"));
        assert_eq!(direct_probe_unit("i(V1)"), Some("A"));
        for expression in ["V(out)*I(V1)", "I(v1)/V(out)", "V(V(x))", "V()", "I(a,b)"] {
            assert_eq!(direct_probe_unit(expression), None, "{expression}");
        }
    }

    #[test]
    fn frequency_grid_allocation_failure_uses_core_metadata_and_resource_exit_status() {
        let error = generate_frequency_sweep(
            rspice_core::netlist::FreqVariation::Lin,
            usize::MAX / 2,
            0.0,
            1.0,
        )
        .unwrap_err();
        assert_eq!(
            error.exit_code(),
            crate::cli::error::ExitCode::ResourceLimit
        );
        let details = error.details();
        assert_eq!(
            details.code,
            rspice_core::SimulationErrorCode::AllocationFailed.as_str()
        );
        assert_eq!(
            details.category,
            rspice_core::SimulationErrorCategory::ResourceLimit.as_str()
        );
        // The grid's values past the address space: the size saturates, and
        // the message and the details both name it.
        assert_eq!(details.bytes, Some(u64::try_from(usize::MAX).unwrap()));
        assert!(
            error
                .to_string()
                .contains(&format!("{} bytes were needed", usize::MAX)),
            "{error}"
        );
        assert!(matches!(
            error,
            CliError::CoreSimulationError {
                source: rspice_core::SimulationError::Allocation { .. },
                ..
            }
        ));
        assert!(matches!(
            generate_frequency_sweep(rspice_core::netlist::FreqVariation::Dec, 10, 0.0, 1.0),
            Err(CliError::InvalidArgument { .. })
        ));
    }

    /// The CLI resolves `--node`-style flags through the core resolver, so a
    /// deck's own ground policy and node namespace reach the flag unchanged.
    #[test]
    fn node_flags_resolve_through_the_core_resolver() {
        let netlist = Netlist::parse(
            "flag node resolution\n\
             V1 in 0 DC 1\n\
             R1 in out 1k\n\
             R2 out 0 1k\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(rspice_core::SimulationConfig::default());
        let resolver =
            NodeResolver::from_netlist(&engine, &netlist, None).expect("resolver builds");
        assert_eq!(resolver.resolve_node("0"), Some(0));
        assert_eq!(resolver.resolve_node("out"), resolver.resolve_node("OUT"));
        assert!(resolver.resolve_node("out").is_some_and(|index| index != 0));
        assert_eq!(resolver.resolve_node("nowhere"), None);
    }

    fn assert_step_error_contains(sweep: StepSweep, expected: &str) {
        let err = validate_step_sweep(&sweep).expect_err("invalid step sweep must fail");
        let CliError::SimulationError { message, analysis } = err else {
            panic!("expected a step simulation error");
        };
        assert_eq!(analysis.as_deref(), Some("Step"));
        assert!(
            message.contains(expected),
            "error '{message}' does not contain '{expected}'"
        );
    }

    /// The grid cases core does not pin: an exact log-grid stop is included,
    /// an off-grid octave stop is not appended, and linear grids keep their
    /// points at femto scale and descending below the atto range.
    #[test]
    fn validated_step_sweeps_generate_the_core_grid() {
        for (sweep, expected) in [
            (
                StepSweep::Decade {
                    points_per_decade: 1,
                    start: 1.0,
                    stop: 10_000.0,
                },
                vec![1.0, 10.0, 100.0, 1_000.0, 10_000.0],
            ),
            (
                StepSweep::Octave {
                    points_per_octave: 1,
                    start: 1.0,
                    stop: 8.0,
                },
                vec![1.0, 2.0, 4.0, 8.0],
            ),
            (
                StepSweep::Octave {
                    points_per_octave: 1,
                    start: 1.0,
                    stop: 9.0,
                },
                vec![1.0, 2.0, 4.0, 8.0],
            ),
        ] {
            validate_step_sweep(&sweep).expect("valid sweep");
            assert_eq!(sweep.values(), expected, "{sweep:?}");
        }

        for (sweep, expected) in [
            (
                StepSweep::Linear {
                    start: 100.0e-15,
                    stop: 150.0e-15,
                    step: 10.0e-15,
                },
                vec![
                    100.0e-15, 110.0e-15, 120.0e-15, 130.0e-15, 140.0e-15, 150.0e-15,
                ],
            ),
            (
                StepSweep::Linear {
                    start: 3.0e-20,
                    stop: 1.0e-20,
                    step: -1.0e-20,
                },
                vec![3.0e-20, 2.0e-20, 1.0e-20],
            ),
        ] {
            validate_step_sweep(&sweep).expect("valid sweep");
            let actual = sweep.values();
            assert_eq!(actual.len(), expected.len(), "{sweep:?}");
            for (index, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
                assert!(
                    (actual - expected).abs() <= expected.abs() * 1.0e-14,
                    "linear grid point {index}: actual={actual:.17e}, expected={expected:.17e}"
                );
            }
        }
    }

    #[test]
    fn logarithmic_step_values_preserve_strong_cli_validation() {
        assert_step_error_contains(
            StepSweep::Decade {
                points_per_decade: 0,
                start: 1.0,
                stop: 10.0,
            },
            "points_per_decade > 0",
        );
        assert_step_error_contains(
            StepSweep::Decade {
                points_per_decade: 5,
                start: 0.0,
                stop: 10.0,
            },
            "finite positive start/stop",
        );
        assert_step_error_contains(
            StepSweep::Octave {
                points_per_octave: 0,
                start: 1.0,
                stop: 8.0,
            },
            "points_per_octave > 0",
        );
        assert_step_error_contains(
            StepSweep::Octave {
                points_per_octave: 1,
                start: 1.0,
                stop: f64::INFINITY,
            },
            "finite positive start/stop",
        );
    }

    #[test]
    fn finite_series_gate_rejects_nonfinite_values_unless_allowed() {
        let values = [f64::INFINITY];
        let err = ensure_finite_series(|| false, "DC OP", [("V(out)", values.as_slice())])
            .expect_err("non-finite values should fail by default");

        let CliError::SimulationError { message, analysis } = err else {
            panic!("expected simulation error for non-finite value");
        };
        assert_eq!(analysis.as_deref(), Some("DC OP"));
        assert!(message.contains("V(out) is non-finite"));
        assert!(message.contains("--allow-nonfinite"));

        ensure_finite_series(|| true, "DC OP", [("V(out)", values.as_slice())])
            .expect("allow flag should bypass non-finite export gate");
    }
}
