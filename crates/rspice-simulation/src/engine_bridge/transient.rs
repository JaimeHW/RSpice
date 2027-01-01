//! Transient analysis over the engine bridge.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rspice_core::abort_signal::AbortSignal;
use rspice_core::solver::InstanceUnknown;

use super::{EngineBridge, ensure_not_aborted};
use crate::error::SimulationError;
use crate::results::{SampledWaveform, SimulationResult};
use rspice_core::netlist::AnalysisCommand;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::config::TransientAnalysisConfig;

#[cfg(not(target_arch = "wasm32"))]
mod cut_short;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod live;
mod soa_checks;
#[cfg(not(target_arch = "wasm32"))]
mod stored;
#[cfg(not(target_arch = "wasm32"))]
use stored::StoredTransient;

/// A stored run's digital and real event signals, each by its node.
type EventSignals = (HashMap<String, usize>, HashMap<String, usize>);

/// A stored transient, which a build without a results store never makes.
#[cfg(target_arch = "wasm32")]
enum StoredTransient {}

#[cfg(target_arch = "wasm32")]
impl StoredTransient {
    fn event_signals(&self) -> Result<EventSignals, SimulationError> {
        match *self {}
    }

    fn event_points<P: rspice_results::events::points::EventPoint>(
        &self,
        _signal: usize,
        _node: &str,
        _from: f64,
    ) -> Result<rspice_results::events::points::EventPoints<P>, SimulationError> {
        match *self {}
    }
}

// A typed noise task gets its noise settings from the card in the executable
// deck. Verify that projection before accepting or publishing a checkpoint.
// An ordinary transient may instead get its noise entirely from a manual deck.
fn check_checkpoint_noise(
    spec: &AnalysisSpec,
    deck: &rspice_core::Netlist,
) -> Result<(), SimulationError> {
    if let AnalysisSpec::TransientNoise {
        noise_fmax,
        noise_fmin,
        scale,
        seed,
        ..
    } = spec
        && !deck.options.transient_noise.as_ref().is_some_and(|noise| {
            noise.fmax == *noise_fmax
                && noise.fmin == *noise_fmin
                && noise.scale == *scale
                && match seed {
                    Some(seed) => {
                        *seed
                            == crate::manual_deck::resolved_transient_noise_seed(
                                noise,
                                deck.options.seed,
                            )
                    }
                    None => noise.seed.is_none(),
                }
        })
    {
        return Err(SimulationError::InvalidConfig(
            "Transient noise checkpoint settings disagree with the deck's NOISEFMAX, NOISEFMIN, NOISESCALE or NOISESEED".into(),
        ));
    }
    Ok(())
}

impl EngineBridge {
    /// Validate source/environment identity using the same materialization as execution.
    pub(crate) fn validate_transient_checkpoint(
        &self,
        spec: &AnalysisSpec,
        source: &str,
        environment: Option<crate::runner::AnalysisExecutionEnvironment>,
        checkpoint: Option<&rspice_core::engine::TransientCheckpoint>,
        times: &[f64],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let config = crate::runner::analysis_config_from_spec(spec).ok_or_else(|| {
            SimulationError::InvalidConfig("Checkpoint requires a transient task".into())
        })?;
        let input = super::SimulationInput {
            config: &config,
            netlist_str: source,
            source_path: None,
            environment,
            supply_corner: None,
        };
        let materialized = self.materialize_input(&input, abort)?;
        check_checkpoint_noise(spec, &materialized)?;
        let rspice_simulation_contract::config::AnalysisConfig::Transient(config) = &config else {
            return Err(SimulationError::InvalidConfig(
                "Checkpoint requires a transient task".into(),
            ));
        };
        let netlist = netlist_for_transient_config(&materialized, config, abort)?;
        let start = checkpoint.map_or(
            rspice_core::engine::TransientCheckpointStart::Fresh(
                rspice_core::engine::TransientStartupMode::from_uic(config.uic),
            ),
            rspice_core::engine::TransientCheckpointStart::Restart,
        );
        self.engine
            .validate_transient_checkpoint_request(
                &netlist,
                config.stop_time,
                config
                    .maximum_step_for_policy(
                        self.engine_for_netlist(&netlist)
                            .config()
                            .resolved_transient_numerical_policy()
                            .timestep,
                    )
                    .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?,
                start,
                times,
                abort,
            )
            .map_err(|error| self.translate_error(error))
    }

    /// Run transient analysis.
    pub(super) fn run_transient(
        &self,
        netlist: &rspice_core::Netlist,
        config: &TransientAnalysisConfig,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        self.run_transient_with_checkpoint(netlist, config, None, abort)
    }

    pub(super) fn run_transient_with_checkpoint(
        &self,
        netlist: &rspice_core::Netlist,
        config: &TransientAnalysisConfig,
        checkpoint: Option<crate::transient_checkpoint::CheckpointExecution<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        let engine = self.engine_for_netlist(netlist);
        let max_step = config
            .maximum_step_for_policy(
                engine
                    .config()
                    .resolved_transient_numerical_policy()
                    .timestep,
            )
            .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?;
        let prepared_netlist = netlist_for_transient_config(netlist, config, abort)?;
        let limits = self.resource_limits();
        // The plan's SOA limits are judged on this solve: the check adds
        // what it reads to the deck before it solves.
        let mut observed = None;
        let soa = match self.soa_checks.as_deref() {
            Some(checks) => {
                let mut deck = prepared_netlist.as_ref().clone();
                let engine = self.engine_for_netlist(&deck);
                let check =
                    soa_checks::SoaCheck::observe(checks, &mut deck, &engine, limits, abort)?;
                if check.reads_samples() {
                    observed = Some(deck);
                }
                Some(check)
            }
            None => None,
        };
        let netlist = observed.as_ref().unwrap_or(prepared_netlist.as_ref());
        // Thinned as the command line's `--compress` thins a run: a point at
        // least every static step ceiling.
        let compression = self.compression.map(|compression| {
            compression.config(
                [
                    Some(max_step),
                    Some(self.engine.config().max_timestep),
                    self.engine.config().transient_timeint_max_timestep,
                ]
                .into_iter()
                .flatten()
                .filter(|step| step.is_finite() && *step > 0.0)
                .fold(f64::INFINITY, f64::min),
            )
        });
        // Collect what the deck's HDL designs print for the result.
        let (engine, hdl_output) = self.capturing_hdl_output(&engine)?;
        // A design's `$finish`, `$stop` or `$fatal` ends the run at its
        // accepted point; the result's checks name it.
        let model_scope = super::checks::ModelFinishScope::new(abort);
        // What the run writes, until it comes to its result: a run stopped or failed at any
        // point below leaves it to its host.
        #[cfg(not(target_arch = "wasm32"))]
        let rows = stored::UnfinishedRows::of(&engine, netlist, config.start_time);
        let tran_result = if let Some(execution) = checkpoint {
            use rspice_core::engine::{
                TransientCheckpointEncoding, TransientCheckpointStart, TransientCheckpointStream,
            };
            check_checkpoint_noise(execution.spec, netlist)?;
            execution.request.validate_schedule(config.stop_time)?;
            let resume = execution
                .request
                .resume
                .as_ref()
                .map(|input| input.decode(self.resource_limits(), abort))
                .transpose()?;
            let start = resume.as_ref().map_or(
                TransientCheckpointStart::Fresh(
                    rspice_core::engine::TransientStartupMode::from_uic(config.uic),
                ),
                TransientCheckpointStart::Restart,
            );
            let failure = std::sync::Mutex::new(None);
            let publish = |point: &rspice_core::engine::ScheduledTransientCheckpoint| {
                let bytes = point
                    .checkpoint
                    .to_persistable_bytes_with_abort(TransientCheckpointEncoding::Packed, abort)?;
                // The receiving parser separately bounds canonical bytes and
                // parsed backing storage; never publish an image it must refuse.
                let result = crate::transient_checkpoint::decode_bytes(
                    &bytes,
                    self.resource_limits(),
                    abort,
                )
                .and_then(|_| (execution.observer)(&bytes));
                if let Err(error) = result {
                    *failure.lock().unwrap_or_else(|p| p.into_inner()) = Some(error);
                    return Err(rspice_core::SimulationError::Circuit(
                        "Transient checkpoint destination failed".into(),
                    ));
                }
                Ok(())
            };
            let result = engine.run_tran_checkpoint_stream_with_abort(
                netlist,
                config.stop_time,
                max_step,
                TransientCheckpointStream {
                    start,
                    times: &execution.request.times,
                    observer: &publish,
                },
                model_scope.signal(),
            );
            if let Some(error) = failure.into_inner().unwrap_or_else(|p| p.into_inner()) {
                return Err(error);
            }
            result.map_err(|error| self.translate_error(error))?
        } else {
            // The state cards bound to this transient ride in its deck: the
            // run lands on each card's time and captures the state there for
            // the card's task, so the transient runs once for both.
            let capture_times =
                crate::engine_services::state_capture_times(netlist, config.stop_time);
            #[cfg(not(target_arch = "wasm32"))]
            {
                // The desktop writes the run's rows to a results store as it accepts them.
                let (outcome, states) = self.run_transient_into_store(
                    &engine,
                    netlist,
                    stored::RunSettings {
                        tstop: config.stop_time,
                        tstep: config.step_time,
                        max_step,
                        startup_mode: rspice_core::engine::TransientStartupMode::from_uic(
                            config.uic,
                        ),
                    },
                    &capture_times,
                    &rows,
                    model_scope.signal(),
                )?;
                if !capture_times.is_empty() {
                    crate::engine_services::publish_transient_states(&capture_times, states);
                }
                match outcome {
                    stored::StoredOutcome::ReadBack(result) => result,
                    stored::StoredOutcome::Stored(mut run) => {
                        crate::engine_services::log_transient_findings(
                            &run.shell,
                            config.stop_time,
                        );
                        let wave_files = std::mem::take(&mut run.shell.wave_files);
                        let (mut converted, convergence, assertions, verdicts) =
                            convert_stored_transient(
                                &engine,
                                netlist,
                                run,
                                config.start_time,
                                (soa, compression.as_ref()),
                                abort,
                                &|error| self.translate_error(error),
                            )?;
                        finish_transient(
                            &mut converted,
                            convergence,
                            &hdl_output,
                            assertions,
                            model_scope.finish(),
                        );
                        if let Some(verdicts) = verdicts {
                            verdicts.record(&mut converted);
                        }
                        cut_short::mark_undecided(&mut converted, netlist, config.stop_time);
                        self.publish_wave_files(&wave_files, abort)?;
                        rows.finished();
                        return Ok(converted);
                    }
                }
            }
            #[cfg(target_arch = "wasm32")]
            if capture_times.is_empty() {
                engine
                    .run_tran_with_abort(netlist, config.stop_time, max_step, model_scope.signal())
                    .map_err(|error| self.translate_error(error))?
            } else {
                let (result, states) = engine
                    .run_tran_capturing_states_to_stop(
                        netlist,
                        config.stop_time,
                        max_step,
                        rspice_core::engine::TransientStartupMode::from_uic(config.uic),
                        &capture_times,
                        model_scope.signal(),
                    )
                    .map_err(|error| self.translate_error(error))?;
                crate::engine_services::publish_transient_states(&capture_times, states);
                result
            }
        };
        let convergence =
            rspice_results::convergence_quality::TransientConvergenceEvidence::capture(
                engine.convergence_quality(),
                &tran_result.time,
                abort,
            )
            .map_err(|error| self.translate_error(error))?;
        // Assertions observe the whole accepted trajectory, as the core's
        // own post-processing evaluates them, not the authored output window.
        let assertions =
            rspice_core::analysis::evaluate_tran_assertions(netlist, &tran_result, abort)
                .map_err(|error| self.translate_error(error))?;
        // The SOA check reads the same whole trajectory.
        let verdicts = soa
            .map(|check| check.judge(&tran_result, netlist, abort))
            .transpose()?;

        crate::engine_services::log_transient_findings(&tran_result, config.stop_time);
        let mut tran_result = tran_result;
        let wave_files = std::mem::take(&mut tran_result.wave_files);
        if let Some(compression) = &compression {
            tran_result = engine
                .compress_transient_result_with_abort(netlist, &tran_result, compression, abort)
                .map_err(|error| self.translate_error(error))?
                .try_into_transient()
                .map_err(SimulationError::SolverError)?;
        }
        let mut converted = convert_transient_result(
            netlist,
            &engine.module_variable_units(),
            tran_result,
            config.start_time,
            abort,
        )?;
        finish_transient(
            &mut converted,
            convergence,
            &hdl_output,
            assertions,
            model_scope.finish(),
        );
        if let Some(verdicts) = verdicts {
            verdicts.record(&mut converted);
        }
        self.publish_wave_files(&wave_files, abort)?;
        #[cfg(not(target_arch = "wasm32"))]
        rows.finished();
        Ok(converted)
    }

    /// Write the files the deck's `.WAVE` cards wrote into the deck's folder, once the run
    /// has converted: each through a temporary file renamed into place, so a run that fails or
    /// is stopped leaves no file half written. A file every member of a sweep or study names
    /// keeps the last member's.
    fn publish_wave_files(
        &self,
        files: &[rspice_core::engine::TransientWaveFile],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if files.is_empty() {
            return Ok(());
        }
        ensure_not_aborted(abort)?;
        let hdl = self.hdl_config();
        for file in files {
            // Preparation refuses a card no folder can take before the run solves.
            let Some(directory) = hdl.deck_directory.as_deref() else {
                return Err(SimulationError::InvalidConfig(
                    crate::netlist_preparation::wave_files::no_folder(&file.file),
                ));
            };
            let destination = rspice_core::engine::deck_file_destination(directory, &file.file);
            let publish = || file.publish_into(directory).map(drop);
            let published = match &hdl.run_files {
                Some(run) => run.publish_deck_file(&destination, self.member, publish),
                None => publish().map(|()| true),
            }
            .map_err(|error| {
                SimulationError::InvalidConfig(format!(
                    ".WAVE could not write {}: {error}",
                    rspice_core::display_source_path(&destination)
                ))
            })?;
            if published {
                crate::engine_services::log_wave_file_written(&destination);
            }
        }
        Ok(())
    }
}

/// Give a converted transient what the run left besides its rows: its convergence evidence,
/// the HDL output it captured and its checks.
fn finish_transient(
    converted: &mut SimulationResult,
    convergence: rspice_results::convergence_quality::TransientConvergenceEvidence,
    hdl_output: &super::checks::HdlOutputCapture,
    assertions: Vec<rspice_core::analysis::AssertionReport>,
    finish: Option<rspice_core::ModelFinish>,
) {
    if let SimulationResult::Transient {
        convergence: slot,
        hdl_output: records,
        checks,
        ..
    } = converted
    {
        *slot = Some(std::sync::Arc::new(convergence));
        *records = hdl_output.collector.take();
        *checks = crate::results::SimulationChecks::new(records, assertions).finished_by(finish);
    }
}

fn netlist_for_transient_config<'a>(
    netlist: &'a rspice_core::Netlist,
    config: &TransientAnalysisConfig,
    abort: &dyn AbortSignal,
) -> Result<Cow<'a, rspice_core::Netlist>, SimulationError> {
    ensure_not_aborted(abort)?;
    let mut transient_count = 0usize;
    let mut matching_count = 0usize;
    for analysis in &netlist.analyses {
        ensure_not_aborted(abort)?;
        if matches!(analysis, AnalysisCommand::Tran { .. }) {
            transient_count += 1;
            if transient_command_matches_config(analysis, config) {
                matching_count += 1;
            }
        }
    }
    if transient_count == 1 && matching_count == 1 {
        return Ok(Cow::Borrowed(netlist));
    }

    ensure_not_aborted(abort)?;
    let mut prepared = netlist.clone();
    let mut analyses = Vec::with_capacity(prepared.analyses.len() + 1);
    for analysis in prepared.analyses.drain(..) {
        ensure_not_aborted(abort)?;
        if !matches!(analysis, AnalysisCommand::Tran { .. }) {
            analyses.push(analysis);
        }
    }
    prepared.analyses = analyses;
    prepared
        .analyses
        .push(transient_command_from_config(config));
    ensure_not_aborted(abort)?;
    Ok(Cow::Owned(prepared))
}

fn transient_command_from_config(config: &TransientAnalysisConfig) -> AnalysisCommand {
    AnalysisCommand::Tran {
        step: config.step_time,
        stop: config.stop_time,
        start: (config.start_time > 0.0).then_some(config.start_time),
        max_step: config.max_timestep,
        uic: config.uic,
    }
}

fn transient_command_matches_config(
    analysis: &AnalysisCommand,
    config: &TransientAnalysisConfig,
) -> bool {
    let AnalysisCommand::Tran {
        step,
        stop,
        start,
        max_step,
        uic,
    } = analysis
    else {
        return false;
    };

    *step == config.step_time
        && *stop == config.stop_time
        && start.unwrap_or(0.0) == config.start_time
        && *max_step == config.max_timestep
        && *uic == config.uic
}

fn transient_start_index(time: &[f64], start_time: f64) -> usize {
    if !start_time.is_finite() || start_time <= 0.0 {
        return 0;
    }
    time.partition_point(|t| *t < start_time)
}

fn filtered_transient_values(
    time: &[f64],
    values: &[f64],
    start_idx: usize,
    sample_count: usize,
    start_time: f64,
    interpolate_start: bool,
) -> Result<Vec<f64>, SimulationError> {
    let mut filtered = Vec::with_capacity(sample_count + usize::from(interpolate_start));
    if interpolate_start {
        let lower = start_idx - 1;
        let span = time[start_idx] - time[lower];
        if !span.is_finite() || span <= 0.0 {
            return Err(SimulationError::SolverError(
                "transient engine returned a non-increasing time axis at the requested output start"
                    .to_owned(),
            ));
        }
        let fraction = (start_time - time[lower]) / span;
        filtered.push(values[lower] + fraction * (values[start_idx] - values[lower]));
    }
    filtered.extend_from_slice(&values[start_idx..start_idx + sample_count]);
    Ok(filtered)
}

fn convert_transient_result(
    netlist: &rspice_core::Netlist,
    modules: &rspice_core::execution::ModuleVariableUnits,
    tran_result: rspice_core::engine::TransientResult,
    start_time: f64,
    abort: &dyn AbortSignal,
) -> Result<SimulationResult, SimulationError> {
    ensure_not_aborted(abort)?;
    validate_transient_result_shape(&tran_result)?;
    let start_idx = transient_start_index(&tran_result.time, start_time);
    let sample_count = tran_result.time.len().saturating_sub(start_idx);
    if sample_count == 0 {
        return Err(SimulationError::SolverError(format!(
            "transient result has no accepted sample at or after requested start time {start_time:.16e} s"
        )));
    }
    // The adaptive engine emits accepted timesteps rather than an interpolated
    // output grid. If it steps across an authored nonzero `.tran` start, retain
    // the authored boundary itself (with interpolated traces), not the sample
    // before it and not the first later timestep. This preserves visible
    // output semantics and gives dependent Fourier windows exact coverage.
    let interpolate_start = start_time.is_finite()
        && start_time > 0.0
        && start_idx > 0
        && sample_count > 0
        && tran_result.time[start_idx] > start_time;
    let mut filtered_time = Vec::with_capacity(sample_count + usize::from(interpolate_start));
    if interpolate_start {
        filtered_time.push(start_time);
    }
    filtered_time.extend_from_slice(&tran_result.time[start_idx..start_idx + sample_count]);
    // One axis for every waveform: each holds the same allocation, never a copy.
    let filtered_time = rspice_results::waveform::WaveformValues::from(filtered_time);
    let mut waveforms = HashMap::new();

    for (node_idx, voltages) in tran_result.voltages.iter().enumerate() {
        ensure_not_aborted(abort)?;
        // The core preserves node/name index alignment when output projection
        // prunes a trace by returning an empty vector for that signal.  Do not
        // manufacture an empty waveform in the retained UI result.
        if voltages.is_empty() {
            continue;
        }
        let Some((name, unit)) = node_waveform(&tran_result, node_idx) else {
            continue;
        };

        waveforms.insert(
            name.clone(),
            SampledWaveform::new_time_domain_in_unit(
                &name,
                filtered_time.clone(),
                filtered_transient_values(
                    &tran_result.time,
                    voltages,
                    start_idx,
                    sample_count,
                    start_time,
                    interpolate_start,
                )?,
                unit,
            ),
        );
    }

    for (branch_idx, currents) in tran_result.branch_currents.iter().enumerate() {
        ensure_not_aborted(abort)?;
        // As with voltage traces, an empty current vector is the core's
        // deliberate representation of a signal excluded by `.save`/output
        // projection.  A non-empty trace is still required to align exactly
        // with the shared time axis by the validation below.
        if currents.is_empty() {
            continue;
        }
        let name = branch_waveform_name(&tran_result.branch_names[branch_idx]);
        waveforms.insert(
            name.clone(),
            SampledWaveform::new_time_domain_in_unit(
                &name,
                filtered_time.clone(),
                filtered_transient_values(
                    &tran_result.time,
                    currents,
                    start_idx,
                    sample_count,
                    start_time,
                    interpolate_start,
                )?,
                "A",
            ),
        );
    }

    for trace in &tran_result.device_op_traces {
        ensure_not_aborted(abort)?;
        if trace.values.is_empty() {
            continue;
        }
        let Some((name, unit)) = saved_device_waveform(
            &netlist.saves,
            modules,
            &trace.device_name,
            &trace.parameter,
        ) else {
            continue;
        };
        waveforms.insert(
            name.clone(),
            SampledWaveform::new_time_domain_in_unit(
                &name,
                filtered_time.clone(),
                filtered_transient_values(
                    &tran_result.time,
                    &trace.values,
                    start_idx,
                    sample_count,
                    start_time,
                    interpolate_start,
                )?,
                &unit,
            ),
        );
    }

    let measurements = evaluate_transient_measurements(
        netlist,
        &tran_result,
        // Made from the engine's samples above, so held in memory.
        filtered_time.in_memory().unwrap_or_default(),
        start_idx,
        start_time,
        interpolate_start,
        abort,
    )?;
    let events = collect_event_history(&tran_result, start_time, None, abort)?;
    // The engine already evaluated every `.fft` card this deck carried, inside
    // this solve. Carrying the spectra out is all that is left to do with them.
    let spectra = super::recorded_fft::recorded_spectra(netlist, &tran_result.fft_results, abort)?;
    let module_variables = module_variable_waveforms(&waveforms, modules);
    Ok(SimulationResult::Transient {
        time: filtered_time,
        waveforms,
        measurements,
        periodic_state: None,
        // The engine is not in scope here; `run_transient` fills these in.
        convergence: Default::default(),
        events,
        spectra,
        hdl_output: Vec::new(),
        module_variables,
        checks: Default::default(),
        store: None,
    })
}

/// The waveforms that read a module instance's variable: each named `X1:vdiff` where the
/// instance's module declares that variable, as [`saved_device_waveform`] names it.
fn module_variable_waveforms(
    waveforms: &HashMap<String, SampledWaveform>,
    modules: &rspice_core::execution::ModuleVariableUnits,
) -> Vec<String> {
    let mut names = waveforms
        .keys()
        .filter(|name| {
            name.rsplit_once(':')
                .is_some_and(|(instance, variable)| modules.units_of(instance, variable).is_some())
        })
        .cloned()
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// The waveform a node's column becomes: its name and unit, or `None` for a Verilog-A
/// instance's unknown that is no signal.
fn node_waveform(
    result: &rspice_core::engine::TransientResult,
    node_idx: usize,
) -> Option<(String, &str)> {
    let node = &result.node_names[node_idx];
    // A Verilog-A instance's own unknowns: a branch the module names is a
    // current, and an unknown it never named is no signal. A net whose
    // discipline's potential is not a voltage keeps its own units.
    match result.instance_unknowns.get(node_idx).copied().flatten() {
        None => Some((
            node.clone(),
            result
                .potential_units
                .get(node_idx)
                .and_then(Option::as_deref)
                .unwrap_or("V"),
        )),
        Some(InstanceUnknown::BranchCurrent) => Some((format!("I({node})"), "A")),
        Some(InstanceUnknown::Private) => None,
    }
}

/// The waveform a value a device recorded over the run becomes, or `None` when the deck does
/// not save it: a lead power, `P(m1)`; a variable of a module instance under the name a deck
/// reads it by, `X1:vdiff`, in the units its module states, whether the deck names it so, as
/// `@X1[vdiff]`, or keeps everything; any other value as `@m1[gm]`.
fn saved_device_waveform(
    saves: &rspice_core::netlist::SaveSet,
    modules: &rspice_core::execution::ModuleVariableUnits,
    device: &str,
    parameter: &str,
) -> Option<(String, String)> {
    // A module may declare a variable `p` beside the power `P` its instance absorbs.
    if parameter.eq_ignore_ascii_case("P")
        && (parameter == "P" || !modules.declares(device, parameter))
        && saves.selects_power(device)
    {
        return Some((format!("P({device})"), "W".to_owned()));
    }
    if let Some(units) = modules.units_of(device, parameter) {
        let name = format!("{device}:{parameter}");
        return (saves.selects_raw_name(&name) || saves.selects_device_param(device, parameter))
            .then(|| (name, units.to_owned()));
    }
    saves.selects_device_param(device, parameter).then(|| {
        let (name, unit) = device_value_waveform(device, parameter);
        (name, unit.to_owned())
    })
}

/// The waveform a device's operating-point value becomes when the deck saves it: `@m1[gm]`, in
/// the unit an operating point reports it in.
fn device_value_waveform(device: &str, parameter: &str) -> (String, &'static str) {
    // A subcircuit or Verilog-A instance reports the currents at its terminals under names its
    // ports decide; every other device reports in the fixed vocabulary.
    let leaf = device.rsplit(['.', ':']).next().unwrap_or(device);
    let family = match leaf
        .chars()
        .next()
        .map(|initial| initial.to_ascii_lowercase())
    {
        Some('x' | 'n' | 'y' | 'u') => "",
        _ => "MOSFET",
    };
    (
        format!("@{device}[{parameter}]"),
        rspice_results::operating_point::report::device_param_unit(family, parameter),
    )
}

/// The waveform name of a branch's current: `I(branch)`, unless the branch already says so.
fn branch_waveform_name(branch: &str) -> String {
    if branch.len() >= 3
        && (branch.starts_with("I(") || branch.starts_with("i("))
        && branch.ends_with(')')
    {
        branch.to_owned()
    } else {
        format!("I({branch})")
    }
}

/// Convert a transient whose rows stay in its results store: the result's waveforms are
/// windows of its columns over the output window, the same samples
/// [`convert_transient_result`] copies out of an in-memory run. Its convergence evidence and
/// `.ASSERT` reports come back beside it, as the in-memory route computes them over the whole
/// accepted trajectory.
#[cfg(not(target_arch = "wasm32"))]
fn convert_stored_transient(
    engine: &rspice_core::Engine,
    netlist: &rspice_core::Netlist,
    mut stored: stored::StoredTransient,
    start_time: f64,
    (soa, compression): (
        Option<soa_checks::SoaCheck<'_>>,
        Option<&rspice_core::engine::CompressionConfig>,
    ),
    abort: &dyn AbortSignal,
    translate: &dyn Fn(rspice_core::SimulationError) -> SimulationError,
) -> Result<
    (
        SimulationResult,
        rspice_results::convergence_quality::TransientConvergenceEvidence,
        Vec<rspice_core::analysis::AssertionReport>,
        Option<soa_checks::SoaVerdicts>,
    ),
    SimulationError,
> {
    ensure_not_aborted(abort)?;
    let device_traces = stored.shell.device_op_traces.len();
    // The names, counts and identities the in-memory check reads, over the first and last rows;
    // the pass below checks every sample.
    stored.read_span(abort)?;
    ensure_not_aborted(abort)?;
    validate_transient_result_shape(&stored.shell)?;
    ensure_not_aborted(abort)?;
    let quality = engine.convergence_quality();
    let scan = stored.scan(start_time, &quality.force_accepted_indices, abort)?;
    let mut forced_times = Some(scan.forced_times);
    let mut times_at = |_: &[usize]| -> Result<Vec<f64>, rspice_core::SimulationError> {
        Ok(forced_times.take().unwrap_or_default())
    };
    let convergence =
        rspice_results::convergence_quality::TransientConvergenceEvidence::capture_on_axis(
            quality,
            rspice_results::convergence_quality::SourceAxis {
                sample_count: scan.rows,
                start_s: scan.first,
                stop_s: scan.last,
                times_at: &mut times_at,
            },
            abort,
        )
        .map_err(translate)?;
    let rows = usize::try_from(scan.rows).unwrap_or(usize::MAX);
    let start_idx = scan.start_idx;
    let sample_count = rows.saturating_sub(start_idx);
    if sample_count == 0 {
        return Err(SimulationError::SolverError(format!(
            "transient result has no accepted sample at or after requested start time {start_time:.16e} s"
        )));
    }
    let lead = match scan.lead {
        Some((lower, upper)) => {
            let span = upper - lower;
            if !span.is_finite() || span <= 0.0 {
                return Err(SimulationError::SolverError(
                    "transient engine returned a non-increasing time axis at the requested output start"
                        .to_owned(),
                ));
            }
            Some((start_idx - 1, (start_time - lower) / span))
        }
        None => None,
    };
    let window = stored::OutputWindow {
        start_time,
        start_idx,
        sample_count,
        lead,
    };
    let measured = netlist
        .measurements
        .iter()
        .any(|measurement| measurement.analysis.eq_ignore_ascii_case("TRAN"));
    let asserted = !netlist.assertions.is_empty() || !netlist.vector_files.is_empty();
    // `.ASSERT` is checked over the whole run, and `.MEAS TRAN` over the output window, from the
    // store a chunk at a time when every card streams.
    let streamed_assertions = if asserted {
        let streamed = stored.assert(netlist, abort, translate)?;
        stored.drop_rows(device_traces);
        stored.read_span(abort)?;
        streamed
    } else {
        Some(Vec::new())
    };
    let streamed_measurements = if measured {
        let streamed = stored.measure(netlist, &window, abort, translate)?;
        stored.drop_rows(device_traces);
        stored.read_span(abort)?;
        streamed
    } else {
        Some(Vec::new())
    };
    // A card that does not stream reads the whole run: it is read back for it, a chunk of the
    // store at a time, then dropped.
    let (measurements, assertions) = match (streamed_measurements, streamed_assertions) {
        (Some(measurements), Some(assertions)) => {
            (super::named_as_written(netlist, measurements), assertions)
        }
        (streamed_measurements, streamed_assertions) => {
            stored.drop_rows(device_traces);
            stored.read_rows(abort)?;
            let assertions = match streamed_assertions {
                Some(assertions) => assertions,
                None => {
                    rspice_core::analysis::evaluate_tran_assertions(netlist, &stored.shell, abort)
                        .map_err(translate)?
                }
            };
            let measurements = match streamed_measurements {
                Some(measurements) => super::named_as_written(netlist, measurements),
                None => {
                    let time = &stored.shell.time;
                    let mut filtered_time =
                        Vec::with_capacity(sample_count + usize::from(lead.is_some()));
                    if lead.is_some() {
                        filtered_time.push(start_time);
                    }
                    filtered_time.extend_from_slice(&time[start_idx..start_idx + sample_count]);
                    evaluate_transient_measurements(
                        netlist,
                        &stored.shell,
                        &filtered_time,
                        start_idx,
                        start_time,
                        lead.is_some(),
                        abort,
                    )?
                }
            };
            stored.drop_rows(device_traces);
            stored.read_span(abort)?;
            (measurements, assertions)
        }
    };
    // The SOA check reads the whole run: it is read back for it, a chunk of
    // the store at a time, then dropped.
    let verdicts = match soa {
        Some(check) if !check.reads_samples() => {
            Some(check.judge(&stored.shell, netlist, abort)?)
        }
        Some(check) => {
            stored.drop_rows(device_traces);
            stored.read_rows(abort)?;
            let verdicts = check.judge(&stored.shell, netlist, abort)?;
            stored.drop_rows(device_traces);
            stored.read_span(abort)?;
            Some(verdicts)
        }
        None => None,
    };
    let events = collect_event_history(&stored.shell, start_time, Some(&stored), abort)?;
    let spectra = super::recorded_fft::recorded_spectra(netlist, &stored.shell.fft_results, abort)?;
    let (time, waveforms) = match compression {
        // The points kept are chosen from the whole accepted trajectory,
        // read back for it, as the command line chooses them; what was
        // measured and judged above read every point.
        Some(compression) => {
            stored.drop_rows(device_traces);
            stored.read_rows(abort)?;
            let thinned = engine
                .compress_transient_result_with_abort(netlist, &stored.shell, compression, abort)
                .map_err(translate)?
                .try_into_transient()
                .map_err(SimulationError::SolverError)?;
            match convert_transient_result(
                netlist,
                &engine.module_variable_units(),
                thinned,
                start_time,
                abort,
            )? {
                SimulationResult::Transient {
                    time, waveforms, ..
                } => (time, waveforms),
                _ => unreachable!("a transient converts to a transient result"),
            }
        }
        None => stored.waveforms(
            &window,
            &netlist.saves,
            &engine.module_variable_units(),
            abort,
        )?,
    };
    let module_variables = module_variable_waveforms(&waveforms, &engine.module_variable_units());
    let result = SimulationResult::Transient {
        time,
        waveforms,
        measurements,
        periodic_state: None,
        convergence: Default::default(),
        events,
        spectra,
        hdl_output: Vec::new(),
        module_variables,
        checks: Default::default(),
        store: Some(stored.receipt),
    };
    Ok((result, convergence, assertions, verdicts))
}

fn validate_transient_result_shape(
    result: &rspice_core::engine::TransientResult,
) -> Result<(), SimulationError> {
    if result.time.is_empty() {
        return Err(SimulationError::SolverError(
            "transient engine returned an empty time axis".to_owned(),
        ));
    }
    if result.step_sizes.len() != result.time.len()
        || result
            .step_sizes
            .iter()
            .any(|step| !step.is_finite() || *step < 0.0)
    {
        return Err(SimulationError::SolverError(
            "transient engine returned an invalid accepted-step history".to_owned(),
        ));
    }
    if result.num_nodes != result.node_names.len()
        || result.node_names.len() != result.voltages.len()
    {
        return Err(SimulationError::SolverError(format!(
            "transient engine returned num_nodes={}, {} node names, and {} voltage waveforms",
            result.num_nodes,
            result.node_names.len(),
            result.voltages.len()
        )));
    }
    if result.branch_names.len() != result.branch_currents.len() {
        return Err(SimulationError::SolverError(format!(
            "transient engine returned {} branch names but {} current waveforms",
            result.branch_names.len(),
            result.branch_currents.len()
        )));
    }
    if result
        .node_names
        .iter()
        .chain(&result.branch_names)
        .any(|name| name.trim().is_empty())
    {
        return Err(SimulationError::SolverError(
            "transient engine returned an unnamed waveform".to_owned(),
        ));
    }
    let mut signal_names =
        HashSet::with_capacity(result.node_names.len() + result.branch_names.len());
    if result
        .node_names
        .iter()
        .map(|name| format!("v({})", name.trim().to_ascii_lowercase()))
        .chain(
            result
                .branch_names
                .iter()
                .map(|name| format!("i({})", name.trim().to_ascii_lowercase())),
        )
        .any(|name| !signal_names.insert(name))
    {
        return Err(SimulationError::SolverError(
            "transient engine returned duplicate waveform identities".to_owned(),
        ));
    }
    if result.time.iter().any(|time| !time.is_finite())
        || result.time.windows(2).any(|pair| pair[1] <= pair[0])
    {
        return Err(SimulationError::SolverError(
            "transient engine returned a non-finite or non-increasing time axis".to_owned(),
        ));
    }
    for (trace_index, trace) in result
        .voltages
        .iter()
        .chain(&result.branch_currents)
        .enumerate()
    {
        if !trace.is_empty() && trace.len() != result.time.len() {
            return Err(SimulationError::SolverError(format!(
                "transient waveform {} has {} samples, expected {}",
                trace_index + 1,
                trace.len(),
                result.time.len()
            )));
        }
        if trace.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::SolverError(format!(
                "transient waveform {} contains a non-finite sample",
                trace_index + 1
            )));
        }
    }
    let mut auxiliary_names =
        HashSet::with_capacity(result.device_op_traces.len() + result.store_traces.len());
    for trace in &result.device_op_traces {
        // A Verilog-A module tells `gm` from `GM`, and may declare both.
        let identity = format!(
            "{}:{}",
            trace.device_name.trim().to_ascii_lowercase(),
            trace.parameter.trim()
        );
        if trace.device_name.trim().is_empty()
            || trace.parameter.trim().is_empty()
            || !auxiliary_names.insert(identity)
            || trace.values.len() != result.time.len()
            || trace.values.iter().any(|value| value.is_infinite())
        {
            return Err(SimulationError::SolverError(
                "transient engine returned an invalid device operating-point trace".to_owned(),
            ));
        }
    }
    for trace in &result.store_traces {
        let identity = format!("store:{}", trace.name.trim().to_ascii_lowercase());
        if trace.name.trim().is_empty()
            || !auxiliary_names.insert(identity)
            || trace.values.len() != result.time.len()
            || trace.values.iter().any(|value| !value.is_finite())
        {
            return Err(SimulationError::SolverError(
                "transient engine returned an invalid device store trace".to_owned(),
            ));
        }
    }
    Ok(())
}

fn evaluate_transient_measurements(
    netlist: &rspice_core::Netlist,
    result: &rspice_core::engine::TransientResult,
    filtered_time: &[f64],
    start_idx: usize,
    start_time: f64,
    interpolate_start: bool,
    abort: &dyn AbortSignal,
) -> Result<Vec<rspice_core::MeasureResult>, SimulationError> {
    let sample_count = result.time.len().saturating_sub(start_idx);
    if !netlist
        .measurements
        .iter()
        .any(|measurement| measurement.analysis.eq_ignore_ascii_case("TRAN"))
    {
        return Ok(Vec::new());
    }
    ensure_not_aborted(abort)?;
    let filter = |values: &[f64]| {
        if values.is_empty() {
            return Err(SimulationError::SolverError(
                "a transient measurement operand waveform was not retained".to_owned(),
            ));
        }
        filtered_transient_values(
            &result.time,
            values,
            start_idx,
            sample_count,
            start_time,
            interpolate_start,
        )
    };
    // An empty column is a column the run deliberately did not retain — an
    // unsaved node, or a net only the event domain resolves, which has no
    // voltage to retain at all. It travels through this window as an empty
    // column so the measurement table stays aligned with `node_names`; the
    // core resolver then reports a measurement that names it as a missing
    // spelling, which is the one operand's problem. Failing the whole
    // conversion here failed every measurement of every mixed deck instead.
    let mut voltages = Vec::with_capacity(result.voltages.len());
    for values in &result.voltages {
        ensure_not_aborted(abort)?;
        if values.is_empty() {
            voltages.push(Vec::new());
            continue;
        }
        voltages.push(filter(values)?);
    }
    let mut branch_currents = Vec::with_capacity(result.branch_currents.len());
    for values in &result.branch_currents {
        ensure_not_aborted(abort)?;
        if values.is_empty() {
            branch_currents.push(Vec::new());
            continue;
        }
        branch_currents.push(filter(values)?);
    }
    let mut device_op_traces = Vec::with_capacity(result.device_op_traces.len());
    for trace in &result.device_op_traces {
        ensure_not_aborted(abort)?;
        device_op_traces.push(rspice_core::engine::TransientDeviceOpTrace {
            device_name: trace.device_name.clone(),
            parameter: trace.parameter.clone(),
            values: filter(&trace.values)?,
        });
    }
    let mut store_traces = Vec::with_capacity(result.store_traces.len());
    for trace in &result.store_traces {
        ensure_not_aborted(abort)?;
        store_traces.push(rspice_core::engine::TransientStoreTrace {
            name: trace.name.clone(),
            values: filter(&trace.values)?,
        });
    }
    let step_sizes = std::iter::once(0.0)
        .chain(filtered_time.windows(2).map(|pair| pair[1] - pair[0]))
        .collect();
    let visible_result = rspice_core::engine::TransientResult {
        instance_unknowns: result.instance_unknowns.clone(),
        potential_units: result.potential_units.clone(),
        current_impulses: result.current_impulses.as_ref().map(|traces| {
            let start = filtered_time.first().copied().unwrap_or(start_time);
            traces
                .iter()
                .map(|trace| rspice_core::CurrentImpulseTrace {
                    derivatives: trace
                        .derivatives
                        .iter()
                        .copied()
                        .filter(|point| point.time >= start)
                        .collect(),
                    owner: trace.owner.clone(),
                    complete: trace.complete,
                    // An impulse is an action at its original time, not held
                    // current state to be copied to the output boundary.
                    points: trace
                        .points
                        .iter()
                        .copied()
                        .filter(|point| point.time >= start)
                        .collect(),
                })
                .filter(|trace| {
                    trace.complete || !trace.points.is_empty() || !trace.derivatives.is_empty()
                })
                .collect()
        }),
        voltage_impulses: result.voltage_impulses.as_ref().map(|traces| {
            let start = filtered_time.first().copied().unwrap_or(start_time);
            traces
                .iter()
                .map(|trace| rspice_core::VoltageImpulseTrace {
                    derivatives: trace
                        .derivatives
                        .iter()
                        .copied()
                        .filter(|point| point.time >= start)
                        .collect(),
                    node_name: trace.node_name.clone(),
                    complete: trace.complete,
                    // An impulse is an action at its original time, not held
                    // voltage state to be copied to the output boundary.
                    points: trace
                        .points
                        .iter()
                        .copied()
                        .filter(|point| point.time >= start)
                        .collect(),
                })
                .filter(|trace| {
                    trace.complete || !trace.points.is_empty() || !trace.derivatives.is_empty()
                })
                .collect()
        }),
        time: filtered_time.to_vec(),
        step_sizes,
        voltages,
        branch_currents,
        num_nodes: result.num_nodes,
        node_names: result.node_names.clone(),
        branch_names: result.branch_names.clone(),
        // The event histories travel with the window for one reason: they are
        // how the measurement resolver tells an event-only net — whose empty
        // column is permanent, and which contributes no voltage spelling at
        // all — from a column this window truncated. Dropping them made the
        // resolver insert `d` as a zero-sample signal and fail every
        // measurement of the deck with "signal 'D' has 0 samples". They are
        // carried unwindowed because the resolver reads them for that
        // decision and nothing else; the histories a viewer sees are the
        // windowed ones `collect_event_history` builds.
        digital_traces: result.digital_traces.clone(),
        digital_buses: result.digital_buses.clone(),
        real_traces: result.real_traces.clone(),
        hdl_sources: result.hdl_sources.clone(),
        event_only_nodes: result.event_only_nodes.clone(),
        device_op_traces,
        unsaved_device_ops: result.unsaved_device_ops.clone(),
        store_traces,
        steady_state: None,
        energy: None,
        wave_files: Vec::new(),
        fft_results: result.fft_results.clone(),
    };
    let measurements = rspice_core::analysis::evaluate_tran_measurements(netlist, &visible_result);
    ensure_not_aborted(abort)?;
    Ok(super::named_as_written(netlist, measurements))
}

/// Retain the committed event schedule, windowed to the same authored start
/// the analog traces are windowed to.
///
/// Events keep their own times: an event node changes when the event solver
/// accepted the change, which is not generally an analog timestep. A node
/// whose whole history precedes the output window is dropped entirely rather
/// than retained empty, so the payload never claims a node it cannot show.
///
/// A stored run's histories stay in its store: each is the store's signal of its node from the
/// window's start on, which a view reads a window of and a whole-history reader reads back.
fn collect_event_history(
    tran_result: &rspice_core::engine::TransientResult,
    start_time: f64,
    stored: Option<&StoredTransient>,
    abort: &dyn AbortSignal,
) -> Result<crate::results::TransientEventHistory, SimulationError> {
    use crate::results::{
        DigitalEventPoint, EventNodeHistory, RealEventPoint, TransientEventHistory,
    };

    let window_start = if start_time.is_finite() && start_time > 0.0 {
        start_time
    } else {
        0.0
    };
    let retained = |time: f64| time >= window_start;
    let mut event_nodes =
        HashSet::with_capacity(tran_result.digital_traces.len() + tran_result.real_traces.len());
    let signals = stored.map(StoredTransient::event_signals).transpose()?;

    let mut digital = Vec::new();
    for trace in &tran_result.digital_traces {
        ensure_not_aborted(abort)?;
        let normalized_name = trace.node_name.trim().to_ascii_lowercase();
        if normalized_name.is_empty() || !event_nodes.insert(normalized_name) {
            return Err(SimulationError::SolverError(
                "transient event history contains an empty or duplicate node identity".to_owned(),
            ));
        }
        let signal = signals
            .as_ref()
            .and_then(|(digital, _)| digital.get(&trace.node_name));
        let points = if let (Some(stored), Some(&signal)) = (stored, signal) {
            stored.event_points(signal, &trace.node_name, window_start)?
        } else {
            if trace.points.iter().any(|point| !point.time.is_finite())
                || trace
                    .points
                    .windows(2)
                    .any(|pair| pair[1].time < pair[0].time)
            {
                return Err(SimulationError::SolverError(format!(
                    "transient digital event node '{}' has an invalid time history",
                    trace.node_name
                )));
            }
            trace
                .points
                .iter()
                .filter(|point| retained(point.time))
                .map(|point| DigitalEventPoint {
                    time_s: point.time,
                    value_code: point.value.event_code(),
                })
                .collect()
        };
        if !points.is_empty() {
            digital.push(EventNodeHistory {
                node_name: trace.node_name.clone(),
                points,
            });
        }
    }

    let mut real = Vec::new();
    for trace in &tran_result.real_traces {
        ensure_not_aborted(abort)?;
        let normalized_name = trace.node_name.trim().to_ascii_lowercase();
        if normalized_name.is_empty() || !event_nodes.insert(normalized_name) {
            return Err(SimulationError::SolverError(
                "transient event history contains an empty or duplicate node identity".to_owned(),
            ));
        }
        let signal = signals
            .as_ref()
            .and_then(|(_, real)| real.get(&trace.node_name));
        let points = if let (Some(stored), Some(&signal)) = (stored, signal) {
            stored.event_points(signal, &trace.node_name, window_start)?
        } else {
            if trace
                .points
                .iter()
                .any(|point| !point.time.is_finite() || !point.value.is_finite())
                || trace
                    .points
                    .windows(2)
                    .any(|pair| pair[1].time < pair[0].time)
            {
                return Err(SimulationError::SolverError(format!(
                    "transient real event node '{}' has an invalid time/value history",
                    trace.node_name
                )));
            }
            trace
                .points
                .iter()
                .filter(|point| retained(point.time))
                .map(|point| RealEventPoint {
                    time_s: point.time,
                    value: point.value,
                })
                .collect()
        };
        if !points.is_empty() {
            real.push(EventNodeHistory {
                node_name: trace.node_name.clone(),
                points,
            });
        }
    }

    // The declarations are copied whole, before the window filter above can
    // have dropped a member trace: a bus whose members did not all survive
    // the window would be a declaration over traces that are not there, and
    // `validate_digital_bus_table` refuses exactly that. Retaining the table
    // only when every member it names survived keeps the payload judgeable.
    let digital_buses = tran_result
        .digital_buses
        .iter()
        .filter(|bus| {
            bus.members.iter().all(|member| {
                digital
                    .iter()
                    .any(|trace: &EventNodeHistory<DigitalEventPoint>| &trace.node_name == member)
            })
        })
        .map(rspice_results::events::DigitalBusEvidence::from)
        .collect();

    Ok(TransientEventHistory {
        current_impulses: tran_result
            .current_impulses
            .as_ref()
            .map(|source| {
                let full_start = tran_result.time.first().copied().ok_or_else(|| {
                    SimulationError::SolverError("current impulses require a time extent".into())
                })?;
                let stop = tran_result.time.last().copied().unwrap_or(full_start);
                let mut traces = Vec::with_capacity(source.len());
                for trace in source {
                    ensure_not_aborted(abort)?;
                    trace
                        .validate(full_start, stop)
                        .map_err(SimulationError::SolverError)?;
                    let mut points = Vec::new();
                    for (index, point) in trace.points.iter().enumerate() {
                        if index.is_multiple_of(64) {
                            ensure_not_aborted(abort)?;
                        }
                        if retained(point.time) {
                            points.push(*point);
                        }
                    }
                    let mut derivatives = Vec::new();
                    for (index, point) in trace.derivatives.iter().enumerate() {
                        if index.is_multiple_of(64) {
                            ensure_not_aborted(abort)?;
                        }
                        if retained(point.time) {
                            derivatives.push(*point);
                        }
                    }
                    traces.push(rspice_core::CurrentImpulseTrace {
                        derivatives,
                        owner: trace.owner.clone(),
                        complete: trace.complete,
                        points,
                    });
                }
                // An incomplete trace with no retained points supplies neither
                // observations nor a coverage claim for this window.
                traces.retain(|trace| {
                    trace.complete || !trace.points.is_empty() || !trace.derivatives.is_empty()
                });
                traces.sort_by(|left, right| left.owner.cmp(&right.owner));
                let history = rspice_results::current_impulses::CurrentImpulseHistoryEvidence {
                    start_time_s: window_start.max(full_start),
                    stop_time_s: stop,
                    delivery_complete: true,
                    traces,
                };
                history.validate().map_err(SimulationError::SolverError)?;
                Ok::<_, SimulationError>(history)
            })
            .transpose()?,
        voltage_impulses: tran_result
            .voltage_impulses
            .as_ref()
            .map(|source| {
                let full_start = tran_result.time.first().copied().ok_or_else(|| {
                    SimulationError::SolverError("voltage impulses require a time extent".into())
                })?;
                let stop = tran_result.time.last().copied().unwrap_or(full_start);
                let mut traces = Vec::with_capacity(source.len());
                for trace in source {
                    ensure_not_aborted(abort)?;
                    trace
                        .validate(full_start, stop)
                        .map_err(SimulationError::SolverError)?;
                    let mut points = Vec::new();
                    for (index, point) in trace.points.iter().enumerate() {
                        if index.is_multiple_of(64) {
                            ensure_not_aborted(abort)?;
                        }
                        if retained(point.time) {
                            points.push(*point);
                        }
                    }
                    let mut derivatives = Vec::new();
                    for (index, point) in trace.derivatives.iter().enumerate() {
                        if index.is_multiple_of(64) {
                            ensure_not_aborted(abort)?;
                        }
                        if retained(point.time) {
                            derivatives.push(*point);
                        }
                    }
                    traces.push(rspice_core::VoltageImpulseTrace {
                        derivatives,
                        node_name: trace.node_name.clone(),
                        complete: trace.complete,
                        points,
                    });
                }
                // An incomplete trace with no retained points supplies neither
                // observations nor a coverage claim for this window.
                traces.retain(|trace| {
                    trace.complete || !trace.points.is_empty() || !trace.derivatives.is_empty()
                });
                traces.sort_by(|left, right| left.node_name.cmp(&right.node_name));
                let history = rspice_results::voltage_impulses::VoltageImpulseHistoryEvidence {
                    start_time_s: window_start.max(full_start),
                    stop_time_s: stop,
                    delivery_complete: true,
                    traces,
                };
                history.validate().map_err(SimulationError::SolverError)?;
                Ok::<_, SimulationError>(history)
            })
            .transpose()?,
        digital,
        real,
        digital_buses,
        // Declarations are not samples: the window keeps every one, as it
        // keeps every trace they name.
        hdl_sources: tran_result
            .hdl_sources
            .iter()
            .map(rspice_results::events::HdlSourceEvidence::from)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_core::netlist::AnalysisCommand;

    fn parse_netlist(source: &str) -> rspice_core::Netlist {
        rspice_core::Netlist::parse(source).expect("test netlist parses")
    }

    /// A headless transient carries what the deck's HDL design printed, in
    /// emission order, and still hands every record to the sink the caller
    /// installed.
    #[test]
    fn a_transient_result_carries_its_hdl_output() {
        use rspice_core::config::{HdlOutputCollector, HdlStream};
        let directory = std::env::temp_dir().join(format!(
            "rspice_simulation_hdl_output_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create the model directory");
        let model = directory.join("ticker.va");
        std::fs::write(
            &model,
            "`timescale 1ns/1ns\n\
             module ticker(p, n);\n\
             \x20 inout p, n;\n\
             \x20 electrical p, n;\n\
             \x20 reg clk;\n\
             \x20 integer count;\n\
             \x20 initial begin clk = 0; count = 0; end\n\
             \x20 always #5 clk = ~clk;\n\
             \x20 always @(posedge clk) begin count = count + 1; $display(\"edge %0d\", count); end\n\
             \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
             endmodule\n",
        )
        .expect("write the model");
        let netlist = parse_netlist(&format!(
            "* headless hdl output\nV1 a 0 1\nR1 a p 1k\nx1 p 0 ticker\n.va \"{}\" ticker\n.end\n",
            model.display().to_string().replace('\\', "/")
        ));
        let installed = std::sync::Arc::new(HdlOutputCollector::new());
        let mut config = rspice_core::SimulationConfig::default();
        config.hdl.output = Some(installed.clone());
        let result = EngineBridge::try_with_config(config)
            .expect("a valid configuration")
            .run_transient(
                &netlist,
                &TransientAnalysisConfig {
                    stop_time: 32e-9,
                    step_time: 1e-9,
                    ..TransientAnalysisConfig::default()
                },
                &rspice_core::NoAbort,
            )
            .expect("the transient runs");
        let _ = std::fs::remove_dir_all(&directory);
        let SimulationResult::Transient { hdl_output, .. } = result else {
            panic!("a transient result");
        };
        // `clk` rises at 5, 15 and 25 ns.
        let printed: Vec<&str> = hdl_output
            .iter()
            .filter(|record| record.stream == HdlStream::Stdout)
            .map(|record| record.text.as_str())
            .collect();
        assert_eq!(printed, ["edge 1\n", "edge 2\n", "edge 3\n"]);
        assert_eq!(
            installed.take(),
            hdl_output,
            "the installed sink saw the same"
        );
    }

    /// A run keeps a module's variable under the name a deck reads it by,
    /// `X1:vdiff`, in the units its module states: when the deck names it
    /// so, when it names it `@X1[vdiff]`, and when it keeps everything, as
    /// a deck with no save list does. A deck that names other signals alone
    /// keeps none.
    #[test]
    fn a_transient_keeps_a_module_variable_by_the_name_a_deck_reads_it_by() {
        let directory = std::env::temp_dir().join(format!(
            "rspice_simulation_module_variable_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create the model directory");
        let model = directory.join("follower.va");
        std::fs::write(
            &model,
            "`include \"disciplines.vams\"\n\
             module follower(inp, out);\n\
             \x20 inout inp, out;\n\
             \x20 electrical inp, out;\n\
             \x20 (* units=\"V\", desc=\"Input voltage.\" *) real vin;\n\
             \x20 analog begin\n\
             \x20   vin = V(inp);\n\
             \x20   I(out) <+ (V(out) - 2.0 * vin) / 1000.0;\n\
             \x20 end\n\
             endmodule\n",
        )
        .expect("write the model");
        let path = model.display().to_string().replace('\\', "/");
        let kept = |save: &str| {
            let netlist = parse_netlist(&format!(
                "* module variable\nV1 in 0 SIN(0 1 100meg)\nX1 in out follower\n\
                 R1 out 0 1k\n.va \"{path}\" follower\n{save}\n.end\n"
            ));
            let result = EngineBridge::new()
                .run_transient(
                    &netlist,
                    &TransientAnalysisConfig {
                        stop_time: 10e-9,
                        step_time: 0.1e-9,
                        ..TransientAnalysisConfig::default()
                    },
                    &rspice_core::NoAbort,
                )
                .expect("the transient runs");
            let SimulationResult::Transient { waveforms, .. } = result else {
                panic!("a transient result");
            };
            let mut variables = waveforms
                .values()
                .filter(|waveform| waveform.name.to_ascii_lowercase().contains("vin"))
                .map(|waveform| (waveform.name.clone(), waveform.y_unit.clone()))
                .collect::<Vec<_>>();
            variables.sort();
            variables
        };
        let variable = vec![("X1:vin".to_owned(), "V".to_owned())];
        let named = kept(".SAVE V(out) X1:vin");
        let at = kept(".SAVE V(out) @x1[vin]");
        let all = kept(".SAVE ALL");
        let default = kept("");
        let other = kept(".SAVE V(out)");
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(named, variable, "named");
        assert_eq!(at, variable, "named with @");
        assert_eq!(all, variable, "save all");
        assert_eq!(default, variable, "no save list");
        assert_eq!(other, [], "another signal alone");
    }

    #[test]
    fn current_impulse_history_conversion_preserves_exact_charge_and_window_coverage() {
        use rspice_core::{CurrentImpulseOwner, CurrentImpulsePoint, CurrentImpulseTrace};
        let mut result = rspice_core::engine::TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            time: vec![0.0, 0.5, 1.0],
            step_sizes: vec![0.0, 0.5, 0.5],
            voltages: vec![],
            branch_currents: vec![],
            num_nodes: 0,
            node_names: vec![],
            branch_names: vec![],
            digital_traces: vec![],
            digital_buses: vec![],
            real_traces: vec![],
            hdl_sources: vec![],
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: vec![],
            store_traces: vec![],
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: vec![],
            voltage_impulses: None,
            current_impulses: Some(vec![CurrentImpulseTrace {
                derivatives: Vec::new(),
                owner: CurrentImpulseOwner::Branch {
                    branch_name: "V1".into(),
                },
                complete: true,
                points: vec![CurrentImpulsePoint {
                    time: 0.3,
                    charge_coulombs: -0.002,
                }],
            }]),
        };
        let source = result.current_impulses.as_mut().unwrap();
        source[0].derivatives = [0.3, 0.7]
            .into_iter()
            .map(|time| rspice_core::CurrentImpulseDerivative {
                time,
                order: 1,
                coefficient: -1e-21,
            })
            .collect();
        source[0].points.push(CurrentImpulsePoint {
            time: 0.7,
            charge_coulombs: 0.004,
        });
        let mut zero = source[0].clone();
        zero.owner = CurrentImpulseOwner::Branch {
            branch_name: "V2".into(),
        };
        zero.points.clear();
        zero.derivatives.clear();
        source.push(zero);
        result.voltage_impulses = Some(
            source
                .iter()
                .enumerate()
                .map(|(index, trace)| rspice_core::VoltageImpulseTrace {
                    node_name: format!("out{index}"),
                    complete: trace.complete,
                    points: trace
                        .points
                        .iter()
                        .map(|point| rspice_core::VoltageImpulsePoint {
                            time: point.time,
                            volt_seconds: point.charge_coulombs,
                        })
                        .collect(),
                    derivatives: trace.derivatives.clone(),
                })
                .collect(),
        );
        let cropped =
            collect_event_history(&result, 0.5, None, &rspice_core::abort_signal::NoAbort).unwrap();
        assert!(!cropped.is_empty());
        let voltage = cropped.voltage_impulses.unwrap();
        assert_eq!((voltage.start_time_s, voltage.stop_time_s), (0.5, 1.0));
        assert_eq!(
            voltage.traces[0].points,
            [rspice_core::VoltageImpulsePoint {
                time: 0.7,
                volt_seconds: 0.004
            }]
        );
        assert_eq!(voltage.traces[0].derivatives.len(), 1);
        assert_eq!(voltage.traces[0].derivatives[0].time, 0.7);
        assert!(voltage.traces[1].complete && voltage.traces[1].points.is_empty());
        let retained = cropped.current_impulses.unwrap();
        assert_eq!((retained.start_time_s, retained.stop_time_s), (0.5, 1.0));
        assert_eq!(
            retained.traces[0].points,
            [CurrentImpulsePoint {
                time: 0.7,
                charge_coulombs: 0.004
            }]
        );
        assert!(retained.traces[1].complete && retained.traces[1].points.is_empty());
        assert_eq!(
            retained.traces[0].derivatives,
            [rspice_core::CurrentImpulseDerivative {
                time: 0.7,
                order: 1,
                coefficient: -1e-21,
            }]
        );
        let full =
            collect_event_history(&result, 0.0, None, &rspice_core::abort_signal::NoAbort).unwrap();
        assert_eq!(
            full.current_impulses.unwrap().traces[0].points[0].charge_coulombs,
            -0.002
        );
        result.current_impulses.as_mut().unwrap()[0].points[0].charge_coulombs = f64::NAN;
        assert!(
            collect_event_history(&result, 0.5, None, &rspice_core::abort_signal::NoAbort).is_err()
        );
        result.current_impulses = None;
        result.voltage_impulses.as_mut().unwrap()[0].points[0].volt_seconds = f64::NAN;
        assert!(collect_event_history(&result, 0.5, None, &rspice_core::NoAbort).is_err());
        result.voltage_impulses = None;
        assert!(
            collect_event_history(&result, 0.0, None, &rspice_core::abort_signal::NoAbort)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn transient_config_injects_uic_command_for_generated_decks() {
        let netlist = parse_netlist(
            "generated transient\n\
             V1 in 0 1\n\
             R1 in 0 1k\n\
             .end\n",
        );
        assert!(
            netlist
                .analyses
                .iter()
                .all(|analysis| !matches!(analysis, AnalysisCommand::Tran { .. }))
        );
        let config = TransientAnalysisConfig {
            stop_time: 1e-6,
            step_time: 1e-9,
            start_time: 2e-9,
            max_timestep: Some(5e-10),
            uic: true,
        };

        let prepared =
            netlist_for_transient_config(&netlist, &config, &rspice_core::abort_signal::NoAbort)
                .expect("transient netlist preparation");
        let tran = prepared
            .analyses
            .iter()
            .find(|analysis| matches!(analysis, AnalysisCommand::Tran { .. }))
            .expect("transient command is synthesized");

        match tran {
            AnalysisCommand::Tran {
                step,
                stop,
                start,
                max_step,
                uic,
            } => {
                assert_eq!(*step, config.step_time);
                assert_eq!(*stop, config.stop_time);
                assert_eq!(*start, Some(config.start_time));
                assert_eq!(*max_step, config.max_timestep);
                assert!(*uic);
            }
            _ => unreachable!("filtered for transient command"),
        }
    }

    #[test]
    fn transient_config_replaces_stale_parsed_tran_command() {
        let netlist = parse_netlist(
            "manual transient\n\
             V1 in 0 1\n\
             R1 in 0 1k\n\
             .tran 1e-9 1e-6\n\
             .end\n",
        );
        let config = TransientAnalysisConfig {
            stop_time: 2e-6,
            step_time: 2e-9,
            start_time: 0.0,
            max_timestep: Some(1e-9),
            uic: true,
        };

        let prepared =
            netlist_for_transient_config(&netlist, &config, &rspice_core::abort_signal::NoAbort)
                .expect("transient netlist preparation");
        let transients: Vec<_> = prepared
            .analyses
            .iter()
            .filter(|analysis| matches!(analysis, AnalysisCommand::Tran { .. }))
            .collect();

        assert_eq!(transients.len(), 1);
        match transients[0] {
            AnalysisCommand::Tran {
                step,
                stop,
                start,
                max_step,
                uic,
            } => {
                assert_eq!(*step, config.step_time);
                assert_eq!(*stop, config.stop_time);
                assert_eq!(*start, None);
                assert_eq!(*max_step, config.max_timestep);
                assert!(*uic);
            }
            _ => unreachable!("filtered for transient command"),
        }
    }

    #[test]
    fn transient_config_reuses_matching_parsed_tran_command() {
        let netlist = parse_netlist(
            "manual transient\n\
             V1 in 0 1\n\
             R1 in 0 1k\n\
             .tran 2e-9 2e-6 1e-9 1e-9 uic\n\
             .end\n",
        );
        let config = TransientAnalysisConfig {
            stop_time: 2e-6,
            step_time: 2e-9,
            start_time: 1e-9,
            max_timestep: Some(1e-9),
            uic: true,
        };

        let prepared =
            netlist_for_transient_config(&netlist, &config, &rspice_core::abort_signal::NoAbort)
                .expect("transient netlist preparation");

        assert!(
            matches!(prepared, std::borrow::Cow::Borrowed(_)),
            "matching manual .tran decks should avoid cloning the parsed netlist"
        );
    }

    #[test]
    fn transient_config_reuses_an_explicit_zero_start() {
        let netlist = parse_netlist(
            "explicit zero start\nV1 in 0 1\nR1 in 0 1k\n.tran 1n 1u 0 0.25n\n.end\n",
        );
        let config = TransientAnalysisConfig {
            stop_time: 1e-6,
            step_time: 1e-9,
            start_time: 0.0,
            max_timestep: Some(2.5e-10),
            uic: false,
        };
        let prepared =
            netlist_for_transient_config(&netlist, &config, &rspice_core::abort_signal::NoAbort)
                .unwrap();
        assert!(
            matches!(prepared, Cow::Borrowed(_)),
            "an explicit zero start has the same meaning as an omitted start"
        );
    }

    /// The studio steps a card by the ceiling the CLI gives it in the deck's
    /// dialect when it has no TMAX: a tenth of TSTOP in Xyce, whatever TSTART
    /// is (Xyce 7.10 reads TSTART into `initialOutputTime`, and
    /// `N_TIA_StepErrorControl.C` takes `0.1 * (finalTime - initialTime)`
    /// with `initialTime` zero), QSPICE's and LTspice's TSTOP/1024 in the
    /// default dialect, and min(TSTEP, window/50) in ngspice. An explicit TMAX
    /// wins in each.
    #[test]
    fn transient_execution_uses_core_default_and_explicit_step_limits() {
        use rspice_simulation_contract::config::AnalysisConfig;

        let bridge = EngineBridge::new();
        let default_deck = "transient step limits\nV1 out 0 1\nR1 out 0 1k\n.end\n";
        let ngspice_deck = "transient step limits\n.options rspice_dialect=ngspice\nV1 out 0 1\nR1 out 0 1k\n.end\n";
        let xyce_deck =
            "transient step limits\n.options rspice_dialect=xyce\nV1 out 0 1\nR1 out 0 1k\n.end\n";
        for (deck, step_time, start_time, max_timestep, ceiling) in [
            // With no explicit TMAX the native ceiling follows the full run duration.
            (xyce_deck, 0.01, 0.5, None, 1.0 / 1024.0),
            (xyce_deck, 0.001, 0.9, Some(0.007), 0.007),
            (xyce_deck, 2.0, 0.0, None, 1.0 / 1024.0),
            (xyce_deck, 0.001, 0.0, None, 1.0 / 1024.0),
            (default_deck, 0.01, 0.9, None, 1.0 / 1024.0),
            (default_deck, 0.001, 0.9, Some(0.007), 0.007),
            (default_deck, 2.0, 0.0, None, 1.0 / 1024.0),
            (default_deck, 0.001, 0.0, None, 1.0 / 1024.0),
            (ngspice_deck, 0.01, 0.9, None, 1.0 / 1024.0),
            (ngspice_deck, 0.001, 0.9, Some(0.007), 0.007),
            (ngspice_deck, 2.0, 0.0, None, 1.0 / 1024.0),
            (ngspice_deck, 0.001, 0.0, None, 1.0 / 1024.0),
        ] {
            let config = TransientAnalysisConfig {
                stop_time: 1.0,
                step_time,
                start_time,
                max_timestep,
                uic: false,
            };
            let result = bridge
                .run(&AnalysisConfig::Transient(config), deck)
                .unwrap();
            let SimulationResult::Transient {
                time,
                waveforms,
                convergence,
                ..
            } = result
            else {
                panic!("expected a transient result");
            };
            let quality = convergence.expect("engine quality must survive output cropping");
            quality.validate().unwrap();
            let basis = quality.transient.time_basis.as_ref().unwrap();
            assert_eq!(basis.start_s, 0.0);
            assert_eq!(basis.stop_s, 1.0);
            if start_time > 0.0 {
                assert!(basis.sample_count > time.len() as u64);
            }
            assert_eq!(
                time.read_whole().unwrap().first().copied(),
                Some(start_time)
            );
            assert_eq!(time.read_whole().unwrap().last().copied(), Some(1.0));
            let largest_step = time
                .read_whole()
                .unwrap()
                .windows(2)
                .map(|pair| pair[1] - pair[0])
                .fold(0.0, f64::max);
            // Subtracting timestamps can lose precision relative to a small step.
            let roundoff = 64.0 * f64::EPSILON;
            assert!(
                largest_step <= ceiling + roundoff,
                "{deck:?} step={step_time}, start={start_time}, TMAX={max_timestep:?}: observed {largest_step}, ceiling {ceiling}"
            );
            assert!(
                largest_step > 0.9 * ceiling,
                "a steady linear circuit should reach the selected limit, including an explicit TMAX larger than TSTEP"
            );
            let (_, output) = waveforms
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("out"))
                .unwrap_or_else(|| panic!("missing output node: {:?}", waveforms.keys()));
            assert!(
                output
                    .y_values
                    .read_whole()
                    .unwrap()
                    .iter()
                    .all(|value| (*value - 1.0).abs() < 1.0e-12)
            );
        }
    }

    #[test]
    fn transient_default_step_underflow_is_rejected_before_parsing() {
        let config = TransientAnalysisConfig {
            stop_time: f64::from_bits(1),
            step_time: f64::from_bits(1),
            ..Default::default()
        };
        let error = EngineBridge::new()
            .run(
                &rspice_simulation_contract::config::AnalysisConfig::Transient(config),
                "invalid deck\n.this_is_not_a_command\n",
            )
            .unwrap_err();
        assert!(matches!(error, SimulationError::InvalidConfig(message)
            if message.contains("default TMAX underflowed")));
    }

    #[test]
    fn transient_conversion_preserves_branch_current_waveforms() {
        let netlist = parse_netlist("branch current\nV1 out 0 1\nR1 out 0 1k\n.tran 1n 2n\n.end\n");
        let result = rspice_core::engine::TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0e-9, 2.0e-9],
            step_sizes: vec![0.0, 1.0e-9, 1.0e-9],
            voltages: vec![vec![0.0, 1.0, 1.0]],
            branch_currents: vec![vec![0.0, -1.0e-3, -1.0e-3]],
            num_nodes: 1,
            node_names: vec!["out".to_owned()],
            branch_names: vec!["V1".to_owned()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let converted = convert_transient_result(
            &netlist,
            &Default::default(),
            result,
            0.0,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("transient conversion");
        let SimulationResult::Transient { waveforms, .. } = converted else {
            panic!("expected transient result");
        };
        assert_eq!(waveforms["I(V1)"].y_values, vec![0.0, -1.0e-3, -1.0e-3]);
        assert_eq!(waveforms["I(V1)"].y_unit, "A");
        assert_eq!(waveforms["out"].y_unit, "V");
    }

    #[test]
    fn transient_conversion_omits_output_pruned_waveforms() {
        let netlist = parse_netlist(
            "projected transient\n\
             V1 in 0 1\n\
             R1 in out 1k\n\
             C1 out 0 1n\n\
             .tran 1n 2n\n\
             .save v(out)\n\
             .end\n",
        );
        let result = rspice_core::engine::TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0e-9, 2.0e-9],
            step_sizes: vec![0.0, 1.0e-9, 1.0e-9],
            // `in` and I(V1) retain their index slots but are deliberately
            // empty because the authored output contract selected only out.
            voltages: vec![Vec::new(), vec![0.0, 0.5, 1.0]],
            branch_currents: vec![Vec::new()],
            num_nodes: 2,
            node_names: vec!["in".to_owned(), "out".to_owned()],
            branch_names: vec!["V1".to_owned()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let converted = convert_transient_result(
            &netlist,
            &Default::default(),
            result,
            0.0,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("output-pruned transient conversion");
        let SimulationResult::Transient { waveforms, .. } = converted else {
            panic!("expected transient result");
        };

        assert_eq!(waveforms.len(), 1);
        assert_eq!(waveforms["out"].y_values, vec![0.0, 0.5, 1.0]);
        assert!(!waveforms.contains_key("in"));
        assert!(!waveforms.contains_key("I(V1)"));
    }

    #[test]
    fn transient_shape_mismatch_is_a_terminal_error() {
        let result = rspice_core::engine::TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0e-9],
            step_sizes: vec![0.0, 1.0e-9],
            voltages: vec![vec![0.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_owned()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let error = validate_transient_result_shape(&result)
            .expect_err("a short trace must not truncate the shared time axis");

        assert!(matches!(error, SimulationError::SolverError(_)));
        assert!(error.to_string().contains("1 samples, expected 2"));
    }

    #[test]
    fn adaptive_step_crossing_output_start_is_interpolated_exactly_for_fourier() {
        let netlist = parse_netlist(
            "adaptive start boundary\nV1 out 0 1\nR1 out 0 1k\n.tran 50m 1.15 125m\n.end\n",
        );
        let time = (0..=23)
            .map(|index| f64::from(index) * 0.05)
            .collect::<Vec<_>>();
        let values = time
            .iter()
            .map(|time| (2.0 * std::f64::consts::PI * time).sin())
            .collect::<Vec<_>>();
        let branch_values = values.iter().map(|value| -*value).collect::<Vec<_>>();
        // The initial sample has a zero interval; every later step is the
        // uniform 50 ms this fixture advances by.
        let step_sizes = std::iter::once(0.0)
            .chain(time.windows(2).map(|pair| pair[1] - pair[0]))
            .collect::<Vec<_>>();
        let result = rspice_core::engine::TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: time.clone(),
            step_sizes,
            voltages: vec![values],
            branch_currents: vec![branch_values],
            num_nodes: 1,
            node_names: vec!["out".to_owned()],
            branch_names: vec!["V1".to_owned()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let converted = convert_transient_result(
            &netlist,
            &Default::default(),
            result,
            0.125,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("adaptive transient conversion");
        let SimulationResult::Transient {
            time, waveforms, ..
        } = converted
        else {
            panic!("expected transient result");
        };
        assert_eq!(
            time.read_whole()
                .unwrap()
                .first()
                .copied()
                .map(f64::to_bits),
            Some(0.125_f64.to_bits())
        );
        assert_eq!(waveforms["out"].x_values, time);
        assert_eq!(waveforms["I(V1)"].x_values, time);
        assert_eq!(
            waveforms["I(V1)"].y_values.read_whole().unwrap()[0].to_bits(),
            (-waveforms["out"].y_values.read_whole().unwrap()[0]).to_bits()
        );

        let config = crate::engine_services::FourierRunConfig {
            fundamental_freq: 1.0,
            num_harmonics: 1,
            num_periods: 1,
            output_node: "out".to_owned(),
            output_ref: None,
            start_time: 0.125,
            stop_time: 1.125,
            compute_thd: true,
            normalize: false,
            method: rspice_core::analysis::FourierMethod::Interpolant,
        };
        crate::engine_services::run_fourier_from_signal_with_abort(
            &time.read_whole().unwrap(),
            &waveforms["out"].y_values.read_whole().unwrap(),
            &config,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("Fourier consumes the exact interpolated start boundary");
    }

    /// A measurement deck whose result carries an unretained column converts,
    /// and the measurement over a retained node evaluates.
    ///
    /// The measurement window used to refuse EVERY column that was empty, so a
    /// single event-only net — which has no voltage to retain at all — failed
    /// the whole `SimulationResult::Transient` conversion with "a transient
    /// measurement operand waveform was not retained". That is every mixed
    /// deck with a `.MEAS TRAN` in the workbench.
    #[test]
    fn a_measurement_deck_converts_when_a_column_was_not_retained() {
        use rspice_core::engine::{DigitalTrace, DigitalTracePoint};
        use rspice_core::xspice::{DigitalState, DigitalStrength, DigitalValue};

        let netlist = parse_netlist(
            "mixed measurement deck\n\
             V1 out 0 pulse(0 1 0 1n 1n 5n 10n)\n\
             R1 out 0 1k\n\
             .meas tran vmax max v(out)\n\
             .end\n",
        );
        let time: Vec<f64> = (0..6).map(|index| index as f64 * 1.0e-9).collect();
        let step_sizes: Vec<f64> = std::iter::once(0.0)
            .chain(std::iter::repeat_n(1.0e-9, time.len() - 1))
            .collect();
        let tran_result = rspice_core::engine::TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: time.clone(),
            step_sizes,
            // `out` is retained; `d` is an event-only net, whose column the
            // engine leaves empty while keeping its name for MNA alignment.
            // A measurement deck retains every analog vector, so the branch
            // is present: the empty column this pins is the one the deck
            // cannot select, not one it declined to save.
            voltages: vec![vec![0.0, 0.25, 0.5, 0.75, 1.0, 0.5], Vec::new()],
            branch_currents: vec![vec![0.0, -0.25e-3, -0.5e-3, -0.75e-3, -1.0e-3, -0.5e-3]],
            num_nodes: 2,
            node_names: vec!["out".to_string(), "d".to_string()],
            branch_names: vec!["V1".to_string()],
            digital_traces: vec![DigitalTrace {
                node_name: "d".to_string(),
                points: vec![DigitalTracePoint {
                    time: 1.0e-9,
                    value: DigitalValue {
                        state: DigitalState::One,
                        strength: DigitalStrength::Strong,
                    },
                }],
                hdl_time_precision: None,
            }],
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let converted = convert_transient_result(
            &netlist,
            &Default::default(),
            tran_result,
            0.0,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("an unretained column must not fail the whole conversion");

        let SimulationResult::Transient {
            waveforms,
            measurements,
            ..
        } = converted
        else {
            panic!("expected a transient result");
        };
        assert!(
            !waveforms.contains_key("d"),
            "an unretained column publishes no waveform, got {:?}",
            waveforms.keys().collect::<Vec<_>>()
        );
        let vmax = measurements
            .iter()
            .find(|measurement| measurement.name.eq_ignore_ascii_case("vmax"))
            .expect("the deck's measurement is reported");
        assert_eq!(vmax.error, None, "the measurement must evaluate");
        assert_eq!(vmax.value, Some(1.0));
    }

    /// The application writes a `.WAVE` file into the deck's folder once the run has finished;
    /// of two members of a sweep that name one file, the later member's stays, whichever of
    /// them finishes last, as LTspice keeps the last step's.
    #[test]
    fn a_wave_file_lands_in_the_decks_folder_and_the_last_member_keeps_it() {
        let directory = std::env::temp_dir().join(format!(
            "rspice_simulation_wave_files_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create the deck's folder");
        let run = rspice_core::config::HdlRunFiles::default();
        let solve = |member: u64, level: f64| {
            let mut bridge =
                EngineBridge::new().with_hdl_run(Some(run.clone()), Some(directory.clone()));
            bridge.member = member;
            let netlist = parse_netlist(&format!(
                "* wave\nV1 a 0 {level}\nR1 a 0 1k\n.wave out.wav 16 1000 V(a)\n.end\n"
            ));
            bridge
                .run_transient(
                    &netlist,
                    &TransientAnalysisConfig {
                        stop_time: 10e-3,
                        step_time: 1e-4,
                        ..TransientAnalysisConfig::default()
                    },
                    &rspice_core::NoAbort,
                )
                .expect("the transient runs");
            let bytes = std::fs::read(directory.join("out.wav")).expect("the file is written");
            rspice_core::io::wav::read_wav(
                &mut std::io::Cursor::new(bytes),
                rspice_core::ResourceLimits::default(),
            )
            .expect("a WAV file")
            .sample(0, 0)
        };
        let later = solve(1, 0.5);
        let earlier = solve(0, 0.25);
        let left: Vec<_> = std::fs::read_dir(&directory)
            .expect("list the folder")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        let _ = std::fs::remove_dir_all(&directory);
        assert!((later - 0.5).abs() < 1e-4, "{later}");
        assert_eq!(
            earlier, later,
            "the earlier member does not replace the later one's file"
        );
        assert_eq!(left, ["out.wav"], "no staging file is left behind");
    }
}
