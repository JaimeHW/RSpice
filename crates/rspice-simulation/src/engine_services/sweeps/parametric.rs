//! Parametric sweep.
//!
//! Steps one design parameter and returns a result set per point.

use super::types::ParametricData;
use crate::engine_services::ServiceContext;
use crate::error::{ServiceRunError, SimulationError, ensure_not_aborted};
use crate::sweeps::{CornerBaseMode, node_quantities, series_over_points};
use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::Engine;
use rspice_core::netlist::{AnalysisCommand, StepCommand, StepSweep, StepTarget};
use rspice_results::operating_point::OperatingPointValue;
use rspice_simulation_contract::config::FrequencySweep;
use rspice_simulation_contract::options::format_si_value;

/// Solve the base analysis at each point of the first design-parameter `.STEP`
/// card of the deck, each point's circuit by itself, and lay what each gives
/// against the stepped values.
///
/// The points are the ones the engine's own plan of the deck solves for that
/// card, so one card means one list of values whichever analysis it steps. A
/// point that does not solve is named with its reason and the others go on;
/// the analysis fails when none solves.
///
/// A `.STEP TEMP` is passed over rather than executed. Temperature is a PVT
/// axis: it is planned as its own declaration and expanded into one solve per
/// temperature before the run is authorized, so executing it here would solve
/// the same space a second time. It also used to shadow the parameter step a
/// deck declaring both had asked for, because the first `.STEP` in the deck
/// won and the temperature card is normally written first.
pub(crate) fn run_parametric_analysis(
    netlist_text: &str,
    base_mode: &CornerBaseMode,
    context: ServiceContext<'_>,
) -> Result<ParametricData, SimulationError> {
    let abort = context.abort;
    crate::sweeps::validate_base_mode("Parametric", base_mode).map_err(ServiceRunError::Failure)?;
    let netlist = context.parse(netlist_text)?;
    ensure_not_aborted(abort)?;

    let step_cmd = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Step(step) if step.target != StepTarget::Temp => Some(step),
            _ => None,
        })
        .ok_or_else(|| {
            SimulationError::InvalidConfig(
                "Parametric analysis requires a design-parameter .STEP command in the netlist"
                    .to_string(),
            )
        })?;
    let values = step_cmd
        .sweep
        .values_bounded_with_abort(context.limits.max_batch_runs, abort)
        .map_err(|error| {
            let words = format!("The .step of {} cannot be run: {error}.", step_cmd.name);
            error.fold(
                || ServiceRunError::Aborted,
                |requested, limit| {
                    ServiceRunError::resource_limit(
                        rspice_core::ResourceKind::BatchRuns,
                        requested,
                        limit,
                    )
                },
                || ServiceRunError::Failure(words),
            )
        })?;
    if values.is_empty() && !matches!(step_cmd.sweep, StepSweep::Data { .. }) {
        return Err(no_points());
    }

    let engine = Engine::new(context.engine_config(&netlist));
    let stepped = engine
        .step_netlists_for_command_with_abort(&netlist, step_cmd, &values, abort)
        .map_err(ServiceRunError::from)?;
    let mut solved = Vec::with_capacity(stepped.len());
    let mut failed_points = Vec::new();
    let mut first_failure = None;
    for (index, (value, mut stepped_netlist)) in stepped.into_iter().enumerate() {
        ensure_not_aborted(abort)?;
        match run_base_analysis(&engine, &mut stepped_netlist, base_mode, abort) {
            Ok(quantities) => solved.push((value, quantities)),
            Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
            Err(error) => {
                let point = point_name(step_cmd, index, value);
                failed_points.push(format!("{point}: {}", error.sentence()));
                first_failure.get_or_insert_with(|| at_point(&point, error));
            }
        }
    }
    if solved.is_empty() {
        return Err(first_failure.unwrap_or_else(no_points));
    }

    let (sweep_values, series) = series_over_points(&solved, "parametric", abort)?;
    Ok(ParametricData {
        target: describe_step_target(step_cmd),
        sweep_values,
        series,
        failed_points,
    })
}

fn no_points() -> SimulationError {
    SimulationError::InvalidConfig("Parametric analysis has no sweep points to execute".to_owned())
}

/// `error` with the point it stopped at, keeping what the engine named.
fn at_point(point: &str, error: SimulationError) -> SimulationError {
    let placed = |message: String| format!("At {point}: {message}");
    match error {
        SimulationError::Attributed {
            message,
            attribution,
        } => SimulationError::Attributed {
            message: placed(message),
            attribution,
        },
        SimulationError::ConvergenceFailed {
            iterations,
            message,
        } => SimulationError::ConvergenceFailed {
            iterations,
            message: placed(message),
        },
        SimulationError::CircuitError(message) => SimulationError::CircuitError(placed(message)),
        SimulationError::SolverError(message) => SimulationError::SolverError(placed(message)),
        other => other,
    }
}

/// The point `index` of `step_cmd`, at `value`, as a person names it:
/// `RLOAD = 1k`, `M1.W = 2u`, or a row of a `.DATA` table.
fn point_name(step_cmd: &StepCommand, index: usize, value: rspice_core::Value) -> String {
    if let StepSweep::Data { table_name } = &step_cmd.sweep {
        return format!("row {} of .DATA {table_name}", index + 1);
    }
    let value = format_si_value(value);
    match (step_cmd.target, step_cmd.param_name.as_deref()) {
        (StepTarget::Device | StepTarget::Model, Some(param)) => {
            format!("{}.{param} = {value}", step_cmd.name)
        }
        _ => format!("{} = {value}", step_cmd.name),
    }
}

fn describe_step_target(step_cmd: &StepCommand) -> String {
    if let StepSweep::Data { table_name } = &step_cmd.sweep {
        return format!("DATA {table_name}");
    }

    match step_cmd.target {
        StepTarget::Param => format!("PARAM {}", step_cmd.name),
        StepTarget::Device => match step_cmd.param_name.as_deref() {
            Some(param) => format!("DEVICE {}.{}", step_cmd.name, param),
            None => format!("DEVICE {}", step_cmd.name),
        },
        StepTarget::Model => {
            let param = step_cmd.param_name.as_deref().unwrap_or("PARAM");
            format!("MODEL {}.{}", step_cmd.name, param)
        }
        StepTarget::Temp => "TEMP".to_string(),
    }
}

/// The named analog voltages of one solved DC point, ground excluded.
///
/// Ground is index 0 and is never a corner quantity. A net only the event
/// domain resolves is dropped with its name: its slot holds the placeholder
/// row the assembly closed with `v = 0`, so carrying it would put a
/// distribution under a net that has no voltage.
fn analog_node_voltages(result: &rspice_core::SimulationResult) -> Vec<(String, f64)> {
    result
        .node_names
        .iter()
        .zip(&result.node_voltages)
        .enumerate()
        .skip(1)
        .filter(|(node, _)| result.event_only_node_kind(*node).is_none())
        .map(|(_, (name, value))| (name.clone(), *value))
        .collect()
}

/// What the base analysis gives at one point, each quantity in its own unit.
fn run_base_analysis(
    engine: &Engine,
    netlist: &mut rspice_core::Netlist,
    mode: &CornerBaseMode,
    abort: &dyn AbortSignal,
) -> Result<Vec<OperatingPointValue>, SimulationError> {
    let config = match mode {
        CornerBaseMode::Op => rspice_simulation_contract::config::OpConfig::default(),
        CornerBaseMode::ConfiguredOp(config) => *config.clone(),
        _ => {
            return run_terminal_analysis(engine, netlist, mode, abort)
                .map(|nodes| node_quantities(nodes, mode))
                .map_err(|error| ServiceRunError::from(error).into());
        }
    };
    let result = crate::engine_bridge::EngineBridge::run_materialized_with_abort(
        engine,
        &rspice_simulation_contract::config::AnalysisConfig::DcOp(config),
        netlist,
        abort,
    )?;
    let crate::results::SimulationResult::DcOp(result) = result else {
        unreachable!("an operating-point request returns operating-point data")
    };
    let (mut quantities, currents) = result.values();
    quantities.extend(currents);
    Ok(quantities)
}

/// The value of each node at the end of a base analysis that sweeps.
fn run_terminal_analysis(
    engine: &Engine,
    netlist: &mut rspice_core::Netlist,
    mode: &CornerBaseMode,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, f64)>, rspice_core::SimulationError> {
    match mode {
        CornerBaseMode::Op | CornerBaseMode::ConfiguredOp(_) => {
            unreachable!("an operating point sweeps nothing")
        }
        CornerBaseMode::DcSweep {
            modes,
            source_name,
            start,
            stop,
            step,
        } => {
            let result = engine
                .run_dc_sweep2_spec_with_report_and_abort(
                    netlist,
                    source_name,
                    &modes.primary.spec(*start, *stop, *step),
                    None,
                    abort,
                )?
                .into_iter()
                .last()
                .ok_or_else(|| {
                    rspice_core::SimulationError::Circuit(
                        "DC base sweep produced no points".to_owned(),
                    )
                })?
                .result;
            Ok(analog_node_voltages(&result))
        }
        CornerBaseMode::DcSweepNested {
            modes,
            source_name,
            start,
            stop,
            step,
            outer,
        } => {
            let outer = outer
                .iter()
                .map(rspice_simulation_contract::config::DcOuterSweep::second_sweep)
                .collect::<Vec<_>>();
            let result = engine
                .run_nested_dc_sweep_spec_with_report_and_abort(
                    netlist,
                    source_name,
                    &modes.primary.spec(*start, *stop, *step),
                    &outer,
                    abort,
                )?
                .into_iter()
                .last()
                .ok_or_else(|| {
                    rspice_core::SimulationError::Circuit(
                        "Nested DC base sweep produced no points".to_owned(),
                    )
                })?
                .result;
            Ok(analog_node_voltages(&result))
        }
        CornerBaseMode::Transient {
            stop_time,
            step_time,
        } => terminal_transient(
            engine,
            netlist,
            AnalysisCommand::Tran {
                step: *step_time,
                stop: *stop_time,
                start: None,
                max_step: None,
                uic: false,
            },
            abort,
        ),
        CornerBaseMode::TransientWindow {
            stop_time,
            step_time,
            start_time,
            max_timestep,
            uic,
        } => terminal_transient(
            engine,
            netlist,
            AnalysisCommand::Tran {
                step: *step_time,
                stop: *stop_time,
                start: Some(*start_time),
                max_step: *max_timestep,
                uic: *uic,
            },
            abort,
        ),
        CornerBaseMode::Ac {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
        } => {
            let variation = match sweep {
                FrequencySweep::Decade => rspice_core::netlist::FreqVariation::Dec,
                FrequencySweep::Octave => rspice_core::netlist::FreqVariation::Oct,
                FrequencySweep::Linear => rspice_core::netlist::FreqVariation::Lin,
            };
            let frequencies = rspice_core::analysis::ac::AcSweepProfile::for_netlist(netlist)
                .frequencies(
                    variation,
                    *points_per_unit,
                    *start_freq,
                    *stop_freq,
                    engine.config().resource_limits.max_result_values,
                    abort,
                )?;
            let result = engine
                .run_ac_with_abort(netlist, &frequencies, abort)?
                .into_iter()
                .last()
                .ok_or_else(|| {
                    rspice_core::SimulationError::Circuit(
                        "AC base sweep produced no points".to_owned(),
                    )
                })?;
            Ok(result
                .node_names
                .iter()
                .cloned()
                .zip(result.voltages.iter().map(|value| value.norm()))
                .collect())
        }
    }
}

fn terminal_transient(
    engine: &Engine,
    netlist: &mut rspice_core::Netlist,
    command: AnalysisCommand,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, f64)>, rspice_core::SimulationError> {
    let AnalysisCommand::Tran {
        step,
        stop,
        start,
        max_step,
        uic,
    } = command
    else {
        return Err(rspice_core::SimulationError::Circuit(
            "transient base sweep requires a transient command".to_owned(),
        ));
    };
    let maximum_step = rspice_core::execution::resolve_policy_transient_maximum_step(
        engine
            .resolved_for_netlist(netlist)
            .config()
            .resolved_transient_numerical_policy()
            .timestep,
        step,
        stop,
        start,
        max_step,
    )
    .map_err(|error| rspice_core::SimulationError::Circuit(error.to_string()))?;

    // The step expansion already owns this netlist. Bind its transient card
    // in place so startup, initial-step hints and source defaults all belong
    // to the selected base, even when the authored deck has other cards.
    let mut analyses = Vec::with_capacity(netlist.analyses.len() + 1);
    for analysis in netlist.analyses.drain(..) {
        if abort.is_aborted() {
            return Err(rspice_core::SimulationError::Aborted);
        }
        if !matches!(analysis, AnalysisCommand::Tran { .. }) {
            analyses.push(analysis);
        }
    }
    analyses.push(command);
    netlist.analyses = analyses;
    let result = engine.run_tran_with_startup_mode_and_abort(
        netlist,
        stop,
        maximum_step,
        rspice_core::engine::TransientStartupMode::from_uic(uic),
        abort,
    )?;
    if result.node_names.len() != result.voltages.len() {
        return Err(rspice_core::SimulationError::Circuit(format!(
            "transient base sweep returned {} node names but {} waveforms",
            result.node_names.len(),
            result.voltages.len()
        )));
    }
    let mut nodes = Vec::with_capacity(result.node_names.len());
    for (name, waveform) in result.node_names.into_iter().zip(result.voltages) {
        if abort.is_aborted() {
            return Err(rspice_core::SimulationError::Aborted);
        }
        // Output projection retains node/index alignment with empty vectors
        // for unselected signals. Only retained waveforms form this family.
        let Some(value) = waveform.last().copied() else {
            continue;
        };
        if !value.is_finite() {
            return Err(rspice_core::SimulationError::Circuit(format!(
                "transient base sweep returned a non-finite terminal value for node '{name}'"
            )));
        }
        nodes.push((name, value));
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use rspice_core::abort_signal::NoAbort;

    fn stepped(
        deck: &str,
        base_mode: &CornerBaseMode,
        abort: &dyn AbortSignal,
    ) -> Result<ParametricData, SimulationError> {
        run_parametric_analysis(deck, base_mode, ServiceContext::with_defaults(None, abort))
    }

    fn values<'a>(data: &'a ParametricData, trace: &str) -> &'a [f64] {
        &data
            .series
            .iter()
            .find(|series| series.name.eq_ignore_ascii_case(trace))
            .unwrap_or_else(|| panic!("no {trace} in {:?}", data.series))
            .values
    }

    struct AbortOnPoll {
        abort_on: usize,
        polls: AtomicUsize,
    }

    impl AbortOnPoll {
        fn new(abort_on: usize) -> Self {
            Self {
                abort_on,
                polls: AtomicUsize::new(0),
            }
        }
    }

    impl AbortSignal for AbortOnPoll {
        fn is_aborted(&self) -> bool {
            self.polls.fetch_add(1, Ordering::Relaxed) + 1 >= self.abort_on
        }
    }

    const PARAMETRIC_DECK: &str = "\
Parametric cancellation
.param rload=1k
V1 in 0 1
R1 in out {rload}
R2 out 0 1k
.step param rload list 1k 2k 3k 4k 5k 6k
.end
";

    #[test]
    fn parametric_analysis_runs_step_data_table_rows() {
        let data = stepped(
            "data step\n\
             .param rload=1k\n\
             V1 in 0 1\n\
             R1 in out {rload}\n\
             R2 out 0 1k\n\
             .data sweep\n\
             + rload\n\
             + 1k\n\
             + 2k\n\
             .enddata\n\
             .step data=sweep\n\
             .end\n",
            &CornerBaseMode::Op,
            &NoAbort,
        )
        .expect(".STEP DATA should execute through the parametric runner");

        assert_eq!(data.target, "DATA SWEEP");
        assert_eq!(data.sweep_values, vec![0.0, 1.0]);
        assert!(data.failed_points.is_empty(), "{:?}", data.failed_points);

        let out_values = values(&data, "V(out)");
        assert!((out_values[0] - 0.5).abs() < 1e-12);
        assert!((out_values[1] - (1.0 / 3.0)).abs() < 1e-12);
    }

    /// A deck that declares both steps asked for both, and the temperature one
    /// is already solved point by point by its own declaration. Taking it here
    /// as well ran the same sweep twice and never ran the parameter step.
    #[test]
    fn a_temperature_step_never_shadows_the_parameter_step_beside_it() {
        let data = stepped(
            "both steps\n\
             .param rload=1k\n\
             V1 in 0 1\n\
             R1 in out {rload}\n\
             R2 out 0 1k\n\
             .step temp list -40 27 85\n\
             .step param rload list 1k 3k\n\
             .end\n",
            &CornerBaseMode::Op,
            &NoAbort,
        )
        .expect("the parameter step is the one this runner executes");

        assert!(
            data.target.eq_ignore_ascii_case("PARAM rload"),
            "{}",
            data.target
        );
        assert_eq!(data.sweep_values, vec![1000.0, 3000.0]);
    }

    #[test]
    fn parametric_honors_early_abort_before_invalid_input() {
        let abort = AbortOnPoll::new(1);
        let result = stepped("invalid", &CornerBaseMode::Op, &abort);

        assert!(matches!(result, Err(SimulationError::Aborted)));
    }

    #[test]
    fn parametric_honors_abort_during_point_execution() {
        let abort = AbortOnPoll::new(8);
        let result = stepped(PARAMETRIC_DECK, &CornerBaseMode::Op, &abort);

        assert!(matches!(result, Err(SimulationError::Aborted)));
        assert!(abort.polls.load(Ordering::Relaxed) >= 8);
    }

    #[test]
    fn parametric_transient_base_solves_every_stepped_netlist() {
        let data = stepped(
            "transient step\n\
             .param rload=1k\n\
             V1 in 0 pulse(0 1 0 1n 1n 20n 40n)\n\
             R1 in out {rload}\n\
             C1 out 0 1p\n\
             .tran 0.5n 10n\n\
             .step param rload list 1k 2k\n\
             .end\n",
            &CornerBaseMode::Transient {
                stop_time: 10e-9,
                step_time: 0.5e-9,
            },
            &NoAbort,
        )
        .expect("transient parameter base");

        assert_eq!(data.sweep_values, vec![1000.0, 2000.0]);
        let output = values(&data, "V(out)");
        assert_eq!(output.len(), 2);
        assert!(output.iter().all(|value| value.is_finite()));
    }

    fn assert_selected_transient(
        mode: &CornerBaseMode,
        deck_cards: &str,
        selected_card: &str,
        maximum_step: f64,
        uic: bool,
    ) {
        let data = stepped(
            &format!(
                "parametric startup\n.param rload=1k\nV1 in 0 1\nR1 in out {{rload}}\n\
                 C1 out 0 1u ic=0\n{deck_cards}\n.step param rload list 1k 2k\n.end\n"
            ),
            mode,
            &NoAbort,
        )
        .expect("execute the selected base at both parameter points");
        assert_eq!(data.sweep_values, vec![1000.0, 2000.0]);
        assert!(data.failed_points.is_empty(), "{:?}", data.failed_points);
        let actual = values(&data, "V(out)");
        assert_eq!(actual.len(), 2);
        for (&resistance, &actual) in data.sweep_values.iter().zip(actual) {
            // Independently author the selected card and component value;
            // this path does not use the sweep's configuration conversion.
            let reference = rspice_core::Netlist::parse(&format!(
                "selected reference\nV1 in 0 1\nR1 in out {resistance}\n\
                 C1 out 0 1u ic=0\n{selected_card}\n.end\n"
            ))
            .unwrap();
            let result = Engine::default()
                .run_tran_with_startup_mode_and_abort(
                    &reference,
                    100e-6,
                    maximum_step,
                    rspice_core::engine::TransientStartupMode::from_uic(uic),
                    &NoAbort,
                )
                .unwrap();
            let index = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            let expected = *result.voltages[index].last().unwrap();
            let analytic = if uic {
                1.0 - (-100e-6 / (resistance * 1e-6)).exp()
            } else {
                1.0
            };
            assert!(
                (expected - analytic).abs() < 1e-4,
                "reference {expected} differs from analytic RC value {analytic}"
            );
            assert!(
                (actual - expected).abs() < 1e-12,
                "{mode:?}, deck {deck_cards:?}, R={resistance}: sweep {actual}, selected reference {expected}"
            );
        }
    }

    #[test]
    fn parametric_transient_uses_selected_startup_and_card() {
        for uic in [false, true] {
            let mode = CornerBaseMode::TransientWindow {
                stop_time: 100e-6,
                step_time: 10e-6,
                start_time: 0.0,
                max_timestep: Some(1e-6),
                uic,
            };
            let selected = if uic {
                ".tran 10u 100u 0 1u uic"
            } else {
                ".tran 10u 100u 0 1u"
            };
            for cards in [
                "",
                ".tran 70u 700u",
                ".tran 70u 700u uic",
                ".tran 70u 700u\n.tran 80u 800u uic",
            ] {
                assert_selected_transient(&mode, cards, selected, 1e-6, uic);
            }
        }
        assert_selected_transient(
            &CornerBaseMode::Transient {
                stop_time: 100e-6,
                step_time: 10e-6,
            },
            ".tran 70u 700u uic",
            ".tran 10u 100u",
            100e-6 / 1024.0,
            false,
        );
    }

    /// With no TMAX the default dialect steps up to TSTOP/1024, whatever
    /// TSTEP and TSTART are; an explicit TMAX wins.
    #[test]
    fn parametric_transient_uses_selected_window_and_maximum_step() {
        for (step_time, start_time, max_timestep, ceiling, selected) in [
            (
                10e-6,
                90e-6,
                None,
                100e-6 / 1024.0,
                ".tran 10u 100u 90u uic",
            ),
            (
                0.1e-6,
                90e-6,
                Some(0.7e-6),
                0.7e-6,
                ".tran 0.1u 100u 90u 0.7u uic",
            ),
            (1e-3, 0.0, None, 100e-6 / 1024.0, ".tran 1m 100u uic"),
            (0.1e-6, 0.0, None, 100e-6 / 1024.0, ".tran 0.1u 100u uic"),
        ] {
            assert_selected_transient(
                &CornerBaseMode::TransientWindow {
                    stop_time: 100e-6,
                    step_time,
                    start_time,
                    max_timestep,
                    uic: true,
                },
                ".tran 70u 700u uic",
                selected,
                ceiling,
                true,
            );
        }
    }

    #[test]
    fn parametric_transient_rejects_default_step_underflow_before_parsing() {
        let smallest = f64::from_bits(1);
        for mode in [
            CornerBaseMode::Transient {
                stop_time: smallest,
                step_time: smallest,
            },
            CornerBaseMode::TransientWindow {
                stop_time: smallest,
                step_time: smallest,
                start_time: 0.0,
                max_timestep: None,
                uic: true,
            },
        ] {
            let error = stepped("invalid deck", &mode, &NoAbort)
                .expect_err("reject the unrepresentable default before deck parsing");
            assert!(
                error.to_string().contains("default TMAX underflowed"),
                "{error}"
            );
        }
    }

    #[test]
    fn parametric_transient_preserves_selected_voltage_outputs() {
        for (selected, expected) in [("out", vec![0.5, 1.0 / 3.0]), ("in", vec![1.0, 1.0])] {
            let data = stepped(
                &format!(
                    "parametric outputs\n.param rload=1k\nV1 in 0 1\n\
                     R1 in out {{rload}}\nR2 out 0 1k\n.tran 1u 100u\n\
                     .save v({selected})\n.step param rload list 1k 2k\n.end\n"
                ),
                &CornerBaseMode::Transient {
                    stop_time: 100e-6,
                    step_time: 1e-6,
                },
                &NoAbort,
            )
            .expect("an intentionally omitted node is not a failed waveform");
            assert_eq!(data.sweep_values, vec![1000.0, 2000.0]);
            assert!(data.failed_points.is_empty(), "{:?}", data.failed_points);
            assert_eq!(data.series.len(), 1);
            let values = values(&data, &format!("V({selected})"));
            assert_eq!(values.len(), expected.len());
            for (actual, expected) in values.iter().zip(expected) {
                assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
            }
        }
    }

    /// One card means one list of values, whichever analysis it steps.
    #[test]
    fn a_stepped_operating_point_solves_the_values_the_deck_plan_states() {
        for card in [
            ".step dec param r 1k 47k 5",
            ".step oct param r 1k 9k 2",
            ".step param r 1k 3k 0.4k",
            ".step param r list 2k 1k",
        ] {
            let deck =
                format!("values\n.param r=1k\nV1 in 0 1\nR1 in 0 {{r}}\n{card}\n.op\n.end\n");
            let data = stepped(&deck, &CornerBaseMode::Op, &NoAbort)
                .unwrap_or_else(|error| panic!("{card}: {error}"));
            let planned = crate::deck_family::step_members(
                &rspice_core::Netlist::parse(&deck).expect("the deck parses"),
                &Default::default(),
            )
            .expect("the deck plans its points")
            .into_iter()
            .map(|member| member.coordinate[0].1)
            .collect::<Vec<_>>();
            assert_eq!(data.sweep_values, planned, "{card}");
        }
    }

    #[test]
    fn a_stepped_operating_point_keeps_currents_in_amperes() {
        let data = stepped(
            "currents\n.param r=1k\nV1 in 0 1\nR1 in a {r}\nL1 a 0 1u\n.step param r list 1k 2k\n.op\n.end\n",
            &CornerBaseMode::Op,
            &NoAbort,
        )
        .expect("both points solve");
        for (trace, sign) in [("I(V1)", -1.0), ("I(L1)", 1.0)] {
            let currents = values(&data, trace);
            assert!(
                (currents[0] - sign * 1e-3).abs() < 1e-9,
                "{trace}: {currents:?}"
            );
            assert!(
                (currents[1] - sign * 0.5e-3).abs() < 1e-9,
                "{trace}: {currents:?}"
            );
        }
        for series in &data.series {
            let unit = if series.name.starts_with("I(") {
                "A"
            } else {
                "V"
            };
            assert_eq!(series.unit, unit, "{}", series.name);
        }
    }

    /// `v = k * exp(v)` has a solution up to `k = 1/e` and none beyond it.
    const NO_SOLUTION_ABOVE: &str =
        "one bad point\n.param k=0.1\nB1 0 out I={k}*exp(V(out))\nR1 out 0 1\n";

    #[test]
    fn a_point_that_does_not_solve_is_named_and_the_others_are_kept() {
        let data = stepped(
            &format!("{NO_SOLUTION_ABOVE}.step param k list 0.1 5 0.2\n.op\n.end\n"),
            &CornerBaseMode::Op,
            &NoAbort,
        )
        .expect("the points that solve are kept");
        assert_eq!(data.sweep_values, [0.1, 0.2]);
        assert_eq!(values(&data, "V(out)").len(), 2);
        assert_eq!(data.failed_points.len(), 1, "{:?}", data.failed_points);
        assert!(
            data.failed_points[0]
                .to_ascii_uppercase()
                .starts_with("K = 5: "),
            "{:?}",
            data.failed_points
        );
    }

    #[test]
    fn a_step_of_which_no_point_solves_fails_with_the_first_points_reason() {
        let error = stepped(
            &format!("{NO_SOLUTION_ABOVE}.step param k list 5 6\n.op\n.end\n"),
            &CornerBaseMode::Op,
            &NoAbort,
        )
        .expect_err("no point solves");
        assert!(
            error
                .to_string()
                .to_ascii_uppercase()
                .contains("AT K = 5: "),
            "{error}"
        );
    }

    /// The run's ceiling on points holds here as for every other analysis.
    #[test]
    fn a_stepped_operating_point_keeps_the_runs_limits() {
        let mut context = ServiceContext::with_defaults(None, &NoAbort);
        context.limits.max_batch_runs = 5;
        let error = run_parametric_analysis(PARAMETRIC_DECK, &CornerBaseMode::Op, context)
            .expect_err("six points exceed the run's five");
        assert!(
            matches!(
                error,
                SimulationError::ResourceLimit {
                    requested: 6,
                    limit: 5,
                    ..
                }
            ),
            "{error:?}"
        );
    }
}
