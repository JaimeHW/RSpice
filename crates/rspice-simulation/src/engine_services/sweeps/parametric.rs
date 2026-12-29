//! Parametric sweep.
//!
//! Steps one design parameter and returns a result set per point.

use super::types::ParametricData;
use crate::error::{ServiceRunError, ServiceRunResult, ensure_not_aborted};
use crate::sweeps::CornerBaseMode;
use crate::sweeps::expand_step_sweep_values_with_abort;
use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::Engine;
use rspice_core::netlist::{AnalysisCommand, StepCommand, StepSweep, StepTarget};
use rspice_simulation_contract::config::FrequencySweep;
use rspice_simulation_contract::options::format_si_value;
use std::path::Path;

/// Run parametric analysis by executing the first design-parameter `.STEP`
/// command in the netlist, with source-path resolution and cooperative
/// cancellation through parsing, point expansion, solves, and mapping.
///
/// A `.STEP TEMP` is passed over rather than executed. Temperature is a PVT
/// axis: it is planned as its own declaration and expanded into one solve per
/// temperature before the run is authorized, so executing it here would solve
/// the same space a second time. It also used to shadow the parameter step a
/// deck declaring both had asked for, because the first `.STEP` in the deck
/// won and the temperature card is normally written first.
pub fn run_parametric_analysis_with_source_path_and_abort(
    netlist_text: &str,
    source_path: Option<&Path>,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<ParametricData> {
    run_parametric_analysis_with_base_and_source_path_and_abort(
        netlist_text,
        source_path,
        &CornerBaseMode::Op,
        abort,
    )
}

/// Execute a design-parameter `.STEP` using the authored paired base
/// analysis. Each stepped netlist is solved independently and contributes the
/// terminal value of that analysis to the parametric family.
pub fn run_parametric_analysis_with_base_and_source_path_and_abort(
    netlist_text: &str,
    source_path: Option<&Path>,
    base_mode: &CornerBaseMode,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<ParametricData> {
    crate::sweeps::validate_base_mode("Parametric", base_mode).map_err(ServiceRunError::Failure)?;
    let netlist = super::super::parse_runner_netlist_with_abort(netlist_text, source_path, abort)?;
    ensure_not_aborted(abort)?;

    let step_cmd = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Step(step) if step.target != StepTarget::Temp => Some(step),
            _ => None,
        })
        .ok_or_else(|| {
            ServiceRunError::Failure(
                "Parametric analysis requires a design-parameter .STEP command in the netlist"
                    .to_string(),
            )
        })?;

    let is_data_sweep = matches!(step_cmd.sweep, StepSweep::Data { .. });
    let engine_config = super::super::build_engine_config(&netlist);
    let values = if is_data_sweep {
        Vec::new()
    } else {
        expand_step_sweep_values_with_abort(
            &step_cmd.sweep,
            engine_config.resource_limits.max_batch_runs,
            abort,
        )?
    };
    if values.is_empty() && !is_data_sweep {
        return Err(ServiceRunError::Failure(
            "Parametric analysis has no sweep points to execute".to_string(),
        ));
    }

    let engine = Engine::new(engine_config);
    let stepped =
        engine.step_netlists_for_command_with_abort(&netlist, step_cmd, &values, abort)?;
    let mut results = Vec::with_capacity(stepped.len());
    for (index, (value, mut stepped_netlist)) in stepped.into_iter().enumerate() {
        ensure_not_aborted(abort)?;
        let (names, values) = run_base_analysis(&engine, &mut stepped_netlist, base_mode, abort)
            .map_err(|error| {
                let point = point_name(step_cmd, index, value);
                ServiceRunError::from_core(
                    &format!("it could not solve the circuit at {point}"),
                    error,
                )
            })?;
        results.push((value, names, values));
    }

    if results.is_empty() {
        return Err(ServiceRunError::Failure(
            "Parametric analysis produced no converged sweep points".to_string(),
        ));
    }

    let num_failures = if is_data_sweep {
        0
    } else {
        values.len().saturating_sub(results.len())
    };
    let sweep_values = results
        .iter()
        .map(|(value, _, _)| *value)
        .collect::<Vec<_>>();
    if sweep_values.iter().any(|value| !value.is_finite()) {
        return Err(ServiceRunError::Failure(
            "Parametric analysis returned a non-finite sweep coordinate".to_owned(),
        ));
    }
    let names = results[0].1.clone();
    validate_terminal_quantities(&names, &results[0].2, "reference parametric point")?;
    for (point_index, (_, point_names, point_values)) in results.iter().enumerate().skip(1) {
        validate_terminal_quantities(
            point_names,
            point_values,
            &format!("parametric point {}", point_index + 1),
        )?;
        if point_names.len() != names.len()
            || point_names
                .iter()
                .zip(&names)
                .any(|(actual, expected)| !actual.eq_ignore_ascii_case(expected))
        {
            return Err(ServiceRunError::Failure(format!(
                "Parametric point {} changed the solved quantity basis",
                point_index + 1
            )));
        }
    }
    let mut voltages = Vec::with_capacity(names.len());
    for (quantity_index, name) in names.into_iter().enumerate() {
        let mut values = Vec::with_capacity(results.len());
        for (_, _, point_values) in &results {
            values.push(point_values[quantity_index]);
        }
        voltages.push((base_mode.metric_label().format_trace_name(&name), values));
    }

    Ok(ParametricData {
        target: describe_step_target(step_cmd),
        sweep_values,
        voltages,
        num_failures,
    })
}

/// The named analog voltages of one solved DC point, ground excluded.
///
/// Ground is index 0 and is never a corner quantity. A net only the event
/// domain resolves is dropped with its name, keeping the two vectors aligned:
/// its slot holds the placeholder row the assembly closed with `v = 0`, so
/// carrying it would put a corner distribution under a net that has no
/// voltage.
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

fn analog_node_voltages(result: &rspice_core::SimulationResult) -> (Vec<String>, Vec<f64>) {
    result
        .node_names
        .iter()
        .zip(&result.node_voltages)
        .enumerate()
        .skip(1)
        .filter(|(node, _)| result.event_only_node_kind(*node).is_none())
        .map(|(_, (name, value))| (name.clone(), *value))
        .unzip()
}

fn run_base_analysis(
    engine: &Engine,
    netlist: &mut rspice_core::Netlist,
    mode: &CornerBaseMode,
    abort: &dyn AbortSignal,
) -> Result<(Vec<String>, Vec<f64>), rspice_core::SimulationError> {
    match mode {
        CornerBaseMode::Op => {
            let result = engine.run_dc_op_with_abort(netlist, abort)?;
            Ok(analog_node_voltages(&result))
        }
        CornerBaseMode::ConfiguredOp(config) => {
            let result = crate::engine_bridge::EngineBridge::run_materialized_with_abort(
                engine,
                &rspice_simulation_contract::config::AnalysisConfig::DcOp(*config.clone()),
                netlist,
                abort,
            )
            .map_err(|error| match error {
                crate::error::SimulationError::Aborted => rspice_core::SimulationError::Aborted,
                error => rspice_core::SimulationError::Circuit(error.to_string()),
            })?;
            let crate::results::SimulationResult::DcOp(result) = result else {
                unreachable!("an operating-point request returns operating-point data")
            };
            let mut values = result.node_voltages.into_iter().collect::<Vec<_>>();
            values.sort_by(|left, right| left.0.cmp(&right.0));
            Ok(values.into_iter().unzip())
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
            Ok((
                result.node_names.to_vec(),
                result
                    .voltages
                    .into_iter()
                    .map(|value| value.norm())
                    .collect(),
            ))
        }
    }
}

fn terminal_transient(
    engine: &Engine,
    netlist: &mut rspice_core::Netlist,
    command: AnalysisCommand,
    abort: &dyn AbortSignal,
) -> Result<(Vec<String>, Vec<f64>), rspice_core::SimulationError> {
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
    let mut names = Vec::with_capacity(result.node_names.len());
    let mut values = Vec::with_capacity(result.voltages.len());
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
        names.push(name);
        values.push(value);
    }
    Ok((names, values))
}

fn validate_terminal_quantities(
    names: &[String],
    values: &[f64],
    context: &str,
) -> Result<(), rspice_core::SimulationError> {
    if names.is_empty() || names.len() != values.len() {
        return Err(rspice_core::SimulationError::Circuit(format!(
            "{context} returned {} quantity names for {} values",
            names.len(),
            values.len()
        )));
    }
    let mut normalized = std::collections::HashSet::with_capacity(names.len());
    if names.iter().any(|name| {
        let name = name.trim().to_ascii_lowercase();
        name.is_empty() || !normalized.insert(name)
    }) || values.iter().any(|value| !value.is_finite())
    {
        return Err(rspice_core::SimulationError::Circuit(format!(
            "{context} returned an empty/duplicate identity or non-finite value"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use rspice_core::abort_signal::NoAbort;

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
        let data = run_parametric_analysis_with_source_path_and_abort(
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
            None,
            &NoAbort,
        )
        .expect(".STEP DATA should execute through the parametric runner");

        assert_eq!(data.target, "DATA SWEEP");
        assert_eq!(data.sweep_values, vec![0.0, 1.0]);
        assert_eq!(data.num_failures, 0);

        let (_, out_values) = data
            .voltages
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("V(out)"))
            .expect("V(out) trace");
        assert!((out_values[0] - 0.5).abs() < 1e-12);
        assert!((out_values[1] - (1.0 / 3.0)).abs() < 1e-12);
    }

    /// A deck that declares both steps asked for both, and the temperature one
    /// is already solved point by point by its own declaration. Taking it here
    /// as well ran the same sweep twice and never ran the parameter step.
    #[test]
    fn a_temperature_step_never_shadows_the_parameter_step_beside_it() {
        let data = run_parametric_analysis_with_source_path_and_abort(
            "both steps\n\
             .param rload=1k\n\
             V1 in 0 1\n\
             R1 in out {rload}\n\
             R2 out 0 1k\n\
             .step temp list -40 27 85\n\
             .step param rload list 1k 3k\n\
             .end\n",
            None,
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
        let result = run_parametric_analysis_with_source_path_and_abort("invalid", None, &abort);

        assert!(matches!(result, Err(ServiceRunError::Aborted)));
    }

    #[test]
    fn parametric_honors_abort_during_point_execution() {
        let abort = AbortOnPoll::new(8);
        let result =
            run_parametric_analysis_with_source_path_and_abort(PARAMETRIC_DECK, None, &abort);

        assert!(matches!(result, Err(ServiceRunError::Aborted)));
        assert!(abort.polls.load(Ordering::Relaxed) >= 8);
    }

    #[test]
    fn parametric_transient_base_solves_every_stepped_netlist() {
        let data = run_parametric_analysis_with_base_and_source_path_and_abort(
            "transient step\n\
             .param rload=1k\n\
             V1 in 0 pulse(0 1 0 1n 1n 20n 40n)\n\
             R1 in out {rload}\n\
             C1 out 0 1p\n\
             .tran 0.5n 10n\n\
             .step param rload list 1k 2k\n\
             .end\n",
            None,
            &CornerBaseMode::Transient {
                stop_time: 10e-9,
                step_time: 0.5e-9,
            },
            &NoAbort,
        )
        .expect("transient parameter base");

        assert_eq!(data.sweep_values, vec![1000.0, 2000.0]);
        let (_, output) = data
            .voltages
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("V(out)"))
            .expect("terminal output trace");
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
        let data = run_parametric_analysis_with_base_and_source_path_and_abort(
            &format!(
                "parametric startup\n.param rload=1k\nV1 in 0 1\nR1 in out {{rload}}\n\
                 C1 out 0 1u ic=0\n{deck_cards}\n.step param rload list 1k 2k\n.end\n"
            ),
            None,
            mode,
            &NoAbort,
        )
        .expect("execute the selected base at both parameter points");
        assert_eq!(data.sweep_values, vec![1000.0, 2000.0]);
        assert_eq!(data.num_failures, 0);
        let (_, actual) = data
            .voltages
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("V(out)"))
            .expect("terminal output trace");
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
            let error = run_parametric_analysis_with_base_and_source_path_and_abort(
                "invalid deck",
                None,
                &mode,
                &NoAbort,
            )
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
            let data = run_parametric_analysis_with_base_and_source_path_and_abort(
                &format!(
                    "parametric outputs\n.param rload=1k\nV1 in 0 1\n\
                     R1 in out {{rload}}\nR2 out 0 1k\n.tran 1u 100u\n\
                     .save v({selected})\n.step param rload list 1k 2k\n.end\n"
                ),
                None,
                &CornerBaseMode::Transient {
                    stop_time: 100e-6,
                    step_time: 1e-6,
                },
                &NoAbort,
            )
            .expect("an intentionally omitted node is not a failed waveform");
            assert_eq!(data.sweep_values, vec![1000.0, 2000.0]);
            assert_eq!(data.num_failures, 0);
            assert_eq!(data.voltages.len(), 1);
            let (name, values) = &data.voltages[0];
            assert!(name.eq_ignore_ascii_case(&format!("V({selected})")));
            assert_eq!(values.len(), expected.len());
            for (actual, expected) in values.iter().zip(expected) {
                assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
            }
        }
    }
}
