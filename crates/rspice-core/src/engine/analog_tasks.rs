//! Host delivery and model completion at public analysis boundaries.

use super::{Engine, SimulationError};
use crate::{
    AbortSignal, CircuitData, ModelFinish, ModelFinishPoint, ModelFinishSource, ModelFinishTask,
};
use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskEvent, AnalogTaskKind};

pub(super) struct TransientModelCandidate {
    pub finish: Option<ModelFinish>,
    pub refinement_time: Option<f64>,
    /// `refinement_time` is a Verilog-A analog event's own root (`cross`,
    /// `above`), whose body runs in the solve that lands on it, rather than a
    /// mixed module's A/D threshold crossing.
    pub analog_event_root: bool,
    pub discontinuity: bool,
}

pub(super) struct FrequencyModelPoint {
    pub analysis: u8,
    pub frequency: f64,
    pub final_step: bool,
}

/// One analysis state participating in a complete frequency point. SP keeps
/// AC and noise identities separate while accepting their common endpoint.
pub(super) struct FrequencyModelState<'a> {
    pub circuit: &'a mut CircuitData,
    pub matrix: &'a mut crate::solver::StaticMatrix,
    pub bias: &'a [f64],
    pub analysis: u8,
}

fn finish_level(event: &AnalogTaskEvent<'_>) -> Result<u8, &'static str> {
    let level = match (event.call.kind, event.call.arguments.as_ref()) {
        (AnalogTaskKind::Finish | AnalogTaskKind::Stop, [AnalogTaskArgument::Integer(level)])
        | (AnalogTaskKind::Fatal, [AnalogTaskArgument::Integer(level), ..]) => *level,
        (AnalogTaskKind::Finish | AnalogTaskKind::Stop | AnalogTaskKind::Fatal, _) => {
            return Err("analog finish call has an invalid argument snapshot");
        }
        _ => return Err("analog task has no implemented host control handler"),
    };
    if !(0..=2).contains(&level) {
        return Err("analog task has no implemented host control handler");
    }
    Ok(level as u8)
}

/// The run-ending request one accepted `$finish`, `$stop` or `$fatal` event
/// makes. A digital `$fatal` carries its formatted message after the level;
/// an analog one carries the message's arguments, formatted here as
/// `$display` formats them.
fn model_finish(
    event: &AnalogTaskEvent<'_>,
    point: ModelFinishPoint,
) -> Result<ModelFinish, &'static str> {
    let diagnostic_level = finish_level(event)?;
    let task = match event.call.kind {
        AnalogTaskKind::Stop => ModelFinishTask::Stop,
        AnalogTaskKind::Fatal => ModelFinishTask::Fatal,
        _ => ModelFinishTask::Finish,
    };
    let message = match event.call.arguments.as_ref() {
        [_, AnalogTaskArgument::String(message)] => Some(message.clone()),
        [_, arguments @ ..] if event.call.kind == AnalogTaskKind::Fatal => Some(
            format_analog_arguments(arguments, event.instance, event.model),
        ),
        [_] if event.call.kind == AnalogTaskKind::Fatal => Some(String::new()),
        _ => None,
    };
    Ok(ModelFinish {
        instance: event.instance.into(),
        model: event.model.into(),
        site: event.call.site,
        point,
        diagnostic_level,
        task,
        source: event.source.map(|source| ModelFinishSource {
            file: source.file.into(),
            line: source.line,
        }),
        message,
    })
}

/// One accepted analog output call as the run's HDL output record (a call
/// whose model has no source text names the model as its file), or `None`
/// for a call that prints nothing: a `$monitor` whose arguments have not
/// changed since it last printed, or any call at a small-signal frequency
/// point, which linearizes the accepted bias rather than evaluating the model
/// at a new solution.
fn analog_output_record(
    event: &AnalogTaskEvent<'_>,
    point: ModelFinishPoint,
    monitors: &mut std::collections::HashMap<(String, u32), Box<[AnalogTaskArgument]>>,
) -> Option<crate::config::HdlOutputRecord> {
    use crate::config::{HdlOrigin, HdlOutputRecord, HdlSeverity, HdlStream};
    let point = output_point(point)?;
    if event.call.kind == AnalogTaskKind::Monitor && !monitor_has_news(event, monitors) {
        return None;
    }
    let mut text = format_analog_output(event);
    let stream = match event.call.kind {
        AnalogTaskKind::Info => HdlStream::Diagnostic {
            severity: HdlSeverity::Info,
        },
        AnalogTaskKind::Warning => HdlStream::Diagnostic {
            severity: HdlSeverity::Warning,
        },
        AnalogTaskKind::Error => HdlStream::Diagnostic {
            severity: HdlSeverity::Error,
        },
        kind => {
            if kind != AnalogTaskKind::Write {
                text.push('\n');
            }
            HdlStream::Stdout
        }
    };
    Some(HdlOutputRecord {
        point,
        tick: 0,
        seconds: event.call.time,
        stream,
        text,
        origin: HdlOrigin {
            scope: event.instance.into(),
            file: event
                .source
                .map_or_else(|| event.model.into(), |source| source.file.into()),
            line: event.source.map_or(0, |source| source.line),
        },
    })
}

/// Where a record of an accepted call at `point` is reported, or `None` at a
/// small-signal frequency point, which writes nothing.
fn output_point(point: ModelFinishPoint) -> Option<crate::config::HdlPoint> {
    use crate::config::HdlPoint;
    Some(match point {
        ModelFinishPoint::Initialization => HdlPoint::Initialization,
        ModelFinishPoint::OperatingPoint => HdlPoint::OperatingPoint,
        ModelFinishPoint::Transient { time } => HdlPoint::Transient { time },
        ModelFinishPoint::DcSweep { value } => HdlPoint::DcSweep { value },
        ModelFinishPoint::Frequency { .. } => return None,
    })
}

/// Whether a `$monitor` or `$fmonitor` call's arguments changed since it
/// last printed (LRM 2.4 section 9.4.1), remembering them when they did.
fn monitor_has_news(
    event: &AnalogTaskEvent<'_>,
    monitors: &mut std::collections::HashMap<(String, u32), Box<[AnalogTaskArgument]>>,
) -> bool {
    let key = (event.instance.to_owned(), event.call.site);
    if monitors.get(&key) == Some(&event.call.arguments) {
        return false;
    }
    monitors.insert(key, event.call.arguments.clone());
    true
}

/// The descriptor a file task's first operand names: an integer holds the
/// descriptor's 32 bits.
fn task_descriptor(event: &AnalogTaskEvent<'_>) -> Option<u32> {
    match event.call.arguments.first()? {
        AnalogTaskArgument::Integer(value) => Some(*value as u32),
        _ => None,
    }
}

/// One accepted analog file task as the records it writes: the text a
/// `$fdisplay`, `$fwrite`, `$fstrobe`, `$fmonitor` or `$fdebug` sends to each of its
/// descriptor's targets, or the warning a bad descriptor raises (IEEE
/// 1364-2005 section 17.2). `files` is the calling instance's open files;
/// without them only the standard streams can be written.
fn analog_file_records(
    event: &AnalogTaskEvent<'_>,
    point: ModelFinishPoint,
    monitors: &mut std::collections::HashMap<(String, u32), Box<[AnalogTaskArgument]>>,
    files: Option<&mut dyn rspice_veriloga_runtime::AnalogFileTable>,
) -> Vec<crate::config::HdlOutputRecord> {
    use crate::config::{HdlOrigin, HdlOutputRecord, HdlSeverity, HdlStream};
    let Some(point) = output_point(point) else {
        return Vec::new();
    };
    let origin = HdlOrigin {
        scope: event.instance.into(),
        file: event
            .source
            .map_or_else(|| event.model.into(), |source| source.file.into()),
        line: event.source.map_or(0, |source| source.line),
    };
    let record = |stream: HdlStream, text: String| HdlOutputRecord {
        point,
        tick: 0,
        seconds: event.call.time,
        stream,
        text,
        origin: origin.clone(),
    };
    let warning = |text: String| {
        record(
            HdlStream::Diagnostic {
                severity: HdlSeverity::Warning,
            },
            format!("{}: {text}", analog_file_task_name(event.call.kind)),
        )
    };
    let Some(descriptor) = task_descriptor(event) else {
        return vec![warning("the descriptor is not an integer".into())];
    };
    if event.call.kind == AnalogTaskKind::FileMonitor && !monitor_has_news(event, monitors) {
        return Vec::new();
    }
    let text = (event.call.kind != AnalogTaskKind::FileClose).then(|| {
        let mut text =
            format_analog_arguments(&event.call.arguments[1..], event.instance, event.model);
        if event.call.kind != AnalogTaskKind::FileWrite {
            text.push('\n');
        }
        text
    });
    match files {
        Some(files) => files
            .deliver(descriptor, text.as_deref())
            .into_iter()
            .map(|written| match written {
                rspice_veriloga_runtime::AnalogFileWrite::Stdout(text) => {
                    record(HdlStream::Stdout, text)
                }
                rspice_veriloga_runtime::AnalogFileWrite::Stderr(text) => {
                    record(HdlStream::Stderr, text)
                }
                rspice_veriloga_runtime::AnalogFileWrite::File { handle, name, text } => {
                    record(HdlStream::File { handle, path: name }, text)
                }
                rspice_veriloga_runtime::AnalogFileWrite::Warning(text) => warning(text),
            })
            .collect(),
        None => {
            let Some(text) = text else {
                return vec![warning(format!(
                    "invalid file descriptor (0x{descriptor:08x})"
                ))];
            };
            match descriptor {
                0x8000_0001 | 1 => vec![record(HdlStream::Stdout, text)],
                0x8000_0002 => vec![record(HdlStream::Stderr, text)],
                _ => vec![warning(format!(
                    "invalid file descriptor (0x{descriptor:08x})"
                ))],
            }
        }
    }
}

fn analog_file_task_name(kind: AnalogTaskKind) -> &'static str {
    match kind {
        AnalogTaskKind::FileDisplay => "$fdisplay",
        AnalogTaskKind::FileWrite => "$fwrite",
        AnalogTaskKind::FileStrobe => "$fstrobe",
        AnalogTaskKind::FileMonitor => "$fmonitor",
        AnalogTaskKind::FileDebug => "$fdebug",
        _ => "$fclose",
    }
}

/// The accepted `$finish` or `$stop` as the record a digital one writes
/// (IEEE 1364-2005 section 17.4.1): empty text, the level, and the call's
/// instance, file, line and time. An accepted `$fatal` is the record a
/// digital `$fatal` writes: a fatal report carrying its message, which fails
/// the run.
fn analog_finish_record(
    event: &AnalogTaskEvent<'_>,
    point: ModelFinishPoint,
    level: u8,
    fatal_message: Option<String>,
) -> crate::config::HdlOutputRecord {
    use crate::config::{HdlOrigin, HdlOutputRecord, HdlPoint, HdlSeverity, HdlStream};
    let (point, seconds) = match point {
        ModelFinishPoint::Initialization => (HdlPoint::Initialization, 0.0),
        ModelFinishPoint::OperatingPoint | ModelFinishPoint::Frequency { .. } => {
            (HdlPoint::OperatingPoint, event.call.time)
        }
        ModelFinishPoint::Transient { time } => (HdlPoint::Transient { time }, time),
        ModelFinishPoint::DcSweep { value } => (HdlPoint::DcSweep { value }, event.call.time),
    };
    HdlOutputRecord {
        point,
        tick: 0,
        seconds,
        stream: match fatal_message {
            Some(_) => HdlStream::Diagnostic {
                severity: HdlSeverity::Fatal,
            },
            None => HdlStream::Finish {
                stop: event.call.kind == AnalogTaskKind::Stop,
                level,
            },
        },
        text: fatal_message.unwrap_or_default(),
        origin: HdlOrigin {
            scope: event.instance.into(),
            file: event
                .source
                .map_or_else(|| event.model.into(), |source| source.file.into()),
            line: event.source.map_or(0, |source| source.line),
        },
    }
}

fn format_analog_output(event: &AnalogTaskEvent<'_>) -> String {
    format_analog_arguments(&event.call.arguments, event.instance, event.model)
}

/// The `$display` formatter of the digital host (IEEE 1364-2005 section
/// 17.1.1), with `%m` naming the instance.
#[cfg(feature = "veriloga")]
fn format_analog_arguments(
    arguments: &[AnalogTaskArgument],
    instance: &str,
    model: &str,
) -> String {
    use crate::xspice::verilog::effects::format::{
        FormatArgument, FormatContext, TimeFormat, format,
    };
    use rspice_veriloga::canonical_ir::digital::DigitalRadix;
    use rspice_veriloga::canonical_ir::digital_eval::DigitalScalar;
    let scalars = arguments
        .iter()
        .map(|argument| match argument {
            AnalogTaskArgument::Real(value) => DigitalScalar::Real(*value),
            AnalogTaskArgument::Integer(value) => DigitalScalar::Integer(
                (*value).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            ),
            AnalogTaskArgument::String(_) => DigitalScalar::Effect,
        })
        .collect::<Vec<_>>();
    let arguments = arguments
        .iter()
        .zip(&scalars)
        .map(|(argument, scalar)| match argument {
            AnalogTaskArgument::String(text) => FormatArgument::Literal(text),
            _ => FormatArgument::Value(scalar, true),
        })
        .collect::<Vec<_>>();
    let time_format = TimeFormat::default_for(0);
    format(
        &arguments,
        &FormatContext {
            radix: DigitalRadix::Decimal,
            scope: instance,
            module: model,
            time_unit: 0,
            time_format: &time_format,
        },
    )
}

/// Without the digital host, the arguments in order, as written.
#[cfg(not(feature = "veriloga"))]
fn format_analog_arguments(
    arguments: &[AnalogTaskArgument],
    _instance: &str,
    _model: &str,
) -> String {
    arguments
        .iter()
        .map(|argument| match argument {
            AnalogTaskArgument::Real(value) => format!("{value}"),
            AnalogTaskArgument::Integer(value) => format!("{value}"),
            AnalogTaskArgument::String(text) => text.clone(),
        })
        .collect()
}

impl Engine {
    /// Finish an AC/noise bias point before any frequency result exists. A
    /// finish makes this both the initial and final point of the analysis;
    /// its final equations must converge before the request is published.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn accept_frequency_operating_point(
        &self,
        netlist: &crate::Netlist,
        circuit: &mut CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[f64],
        analysis: u8,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if circuit.has_point_analog_tasks()
            || (solution.is_empty() && circuit.has_any_veriloga_devices())
        {
            Self::evaluate_analog_candidate(circuit, matrix, solution)?;
        }
        let pending =
            Self::candidate_equilibrium_finish(circuit, ModelFinishPoint::OperatingPoint)?;
        if pending.is_some() {
            circuit
                .prepare_veriloga_equilibrium_analysis_point(analysis, true, true)
                .map_err(SimulationError::Circuit)?;
            let final_solution = if solution.is_empty() {
                Vec::new()
            } else {
                self.solve_dc_operating_point_with_startup_and_abort(
                    netlist,
                    circuit,
                    matrix,
                    super::core::DcOpStartup::PreviousSolution(solution),
                    abort,
                )?
            };
            Self::evaluate_analog_candidate(circuit, matrix, &final_solution)?;
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        circuit
            .accept_veriloga_analysis_point()
            .map_err(SimulationError::Circuit)?;
        Self::publish_pending_model_finish(abort, pending)?;
        Self::deliver_accepted_analog_tasks(circuit, abort, ModelFinishPoint::OperatingPoint)?;
        Self::ensure_model_run_active(abort)
    }

    /// Solve and accept one point on a private copy of the bias state. The
    /// caller invokes this in sweep order for point tasks or portless models
    /// whose bodies are not visited by small-signal matrix assembly.
    pub(super) fn solve_accepted_frequency_point<T>(
        circuit: &mut CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        bias: &[f64],
        point: FrequencyModelPoint,
        abort: &dyn AbortSignal,
        mut solve: impl FnMut(&mut CircuitData, bool) -> Result<T, SimulationError>,
    ) -> Result<T, SimulationError> {
        Self::solve_accepted_frequency_group(
            &mut [FrequencyModelState {
                circuit,
                matrix,
                bias,
                analysis: point.analysis,
            }],
            point.frequency,
            point.final_step,
            abort,
            |states, final_step| solve(states[0].circuit, final_step),
        )
    }

    /// Finish every numerical projection before observing tasks. A finish in
    /// either SP phase makes both phases final; no phase can publish control
    /// while another still holds an unvalidated candidate.
    pub(super) fn solve_accepted_frequency_group<T>(
        states: &mut [FrequencyModelState<'_>],
        frequency: f64,
        final_step: bool,
        abort: &dyn AbortSignal,
        mut solve: impl FnMut(&mut [FrequencyModelState<'_>], bool) -> Result<T, SimulationError>,
    ) -> Result<T, SimulationError> {
        let position = ModelFinishPoint::Frequency { frequency };
        let observe = |states: &mut [FrequencyModelState<'_>]| {
            let mut first = None;
            for state in states {
                state
                    .circuit
                    .evaluate_frequency_analog_candidate(state.matrix, state.bias, state.analysis)
                    .map_err(SimulationError::Circuit)?;
                let pending = Self::candidate_equilibrium_finish(state.circuit, position)?;
                if first.is_none() {
                    first = pending;
                }
            }
            Ok::<_, SimulationError>(first)
        };
        let mut result = solve(states, final_step)?;
        let pending = observe(states)?;
        if pending.is_some() && !final_step {
            result = solve(states, true)?;
            observe(states)?;
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        for state in states.iter_mut() {
            state
                .circuit
                .accept_veriloga_analysis_point()
                .map_err(SimulationError::Circuit)?;
        }
        Self::publish_pending_model_finish(abort, pending)?;
        for state in states {
            Self::deliver_accepted_analog_tasks(state.circuit, abort, position)?;
        }
        Ok(result)
    }

    pub(super) fn model_observation_matrix() -> Result<crate::solver::StaticMatrix, SimulationError>
    {
        // The generated stamp adapter requires a nonempty sparse workspace.
        // A circuit with no unknowns uses one unused row only to execute model
        // bodies; it is never solved or included in the returned result.
        crate::solver::StaticMatrix::from_triplets(1, 1, &[]).map_err(SimulationError::Solver)
    }

    pub(super) fn evaluate_analog_candidate(
        circuit: &mut CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[f64],
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga")]
        circuit
            .evaluate_veriloga_timepoint(solution)
            .map_err(SimulationError::Circuit)?;
        #[cfg(feature = "veriloga-builtins-base")]
        circuit
            .evaluate_generated_veriloga_timepoint(matrix, solution)
            .map_err(SimulationError::Circuit)?;
        let _ = (circuit, matrix, solution);
        Ok(())
    }

    pub(super) fn ensure_model_run_active(abort: &dyn AbortSignal) -> Result<(), SimulationError> {
        if let Some(finish) = abort.model_control().and_then(|control| control.finish()) {
            return Err(SimulationError::ModelFinished(Box::new(finish)));
        }
        Ok(())
    }

    pub(super) fn deliver_accepted_analog_tasks(
        circuit: &mut CircuitData,
        abort: &dyn AbortSignal,
        point: ModelFinishPoint,
    ) -> Result<bool, SimulationError> {
        let control = abort.model_control().ok_or_else(|| {
            SimulationError::Circuit("analog task delivery has no simulation run scope".into())
        })?;
        let mut invalid = None;
        let output = circuit.analog_task_output.clone();
        let mut monitors = std::mem::take(&mut circuit.analog_monitor_values);
        let visited = circuit.visit_accepted_analog_tasks(&mut |mut event| {
            if event.call.kind.is_output() {
                if let Some(sink) = &output
                    && let Some(record) = analog_output_record(&event, point, &mut monitors)
                {
                    sink.emit(&record);
                }
                return;
            }
            if event.call.kind.writes_file() {
                let files = event.files.take();
                let records = analog_file_records(&event, point, &mut monitors, files);
                if let Some(sink) = &output {
                    for record in &records {
                        sink.emit(record);
                    }
                }
                return;
            }
            let finish = match model_finish(&event, point) {
                Ok(finish) => finish,
                Err(error) => {
                    invalid = Some(error);
                    return;
                }
            };
            let level = finish.diagnostic_level;
            let fatal_message = finish
                .failed()
                .then(|| finish.message.clone().unwrap_or_default());
            if !control.is_finished() {
                control.request_finish(finish);
            }
            // The accepted finish, whichever path requested it, tells the
            // run's console who ended the run, where and when, once.
            if let Some(sink) = &output
                && control.finish().is_some_and(|finish| {
                    finish.instance == event.instance && finish.site == event.call.site
                })
                && control.claim_finish_report()
            {
                sink.emit(&analog_finish_record(&event, point, level, fatal_message));
            }
        });
        circuit.analog_monitor_values = monitors;
        visited.map_err(SimulationError::Circuit)?;
        #[cfg(feature = "veriloga")]
        for (instance, model, text) in circuit.take_analog_file_warnings() {
            if let Some(sink) = &output
                && let Some(point) = output_point(point)
            {
                use crate::config::{HdlOrigin, HdlOutputRecord, HdlPoint, HdlSeverity, HdlStream};
                let seconds = match point {
                    HdlPoint::Transient { time } => time,
                    _ => 0.0,
                };
                sink.emit(&HdlOutputRecord {
                    point,
                    tick: 0,
                    seconds,
                    stream: HdlStream::Diagnostic {
                        severity: HdlSeverity::Warning,
                    },
                    text,
                    origin: HdlOrigin {
                        scope: instance,
                        file: model,
                        line: 0,
                    },
                });
            }
        }
        if let Some(message) = invalid {
            return Err(SimulationError::Circuit(message.into()));
        }
        Ok(control.is_finished())
    }

    /// A `$finish` the bias candidate of an equilibrium point requested, from
    /// any analog model including a mixed module's held analog half.
    pub(super) fn candidate_equilibrium_finish(
        circuit: &CircuitData,
        point: ModelFinishPoint,
    ) -> Result<Option<ModelFinish>, SimulationError> {
        circuit
            .first_equilibrium_candidate_analog_task(AnalogTaskKind::Finish)
            .map_err(SimulationError::Circuit)?
            .map(|event| {
                circuit
                    .validate_nonmixed_model_acceptance()
                    .map_err(SimulationError::Circuit)?;
                model_finish(&event, point).map_err(|error| SimulationError::Circuit(error.into()))
            })
            .transpose()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn inspect_transient_model_candidate(
        abort: &dyn AbortSignal,
        circuit: &mut CircuitData,
        time: f64,
        dt: f64,
        solution: &[f64],
        companion: crate::circuit::XspiceCompanionPolicy<'_>,
        minimum_timestep: f64,
        initial_step: bool,
        final_step: bool,
        recorded: Option<crate::circuit::MixedInspectionRecord>,
    ) -> Result<TransientModelCandidate, SimulationError> {
        let point = ModelFinishPoint::Transient { time };
        let refinement_time = circuit
            .veriloga_event_refinement_time()
            .map_err(SimulationError::Circuit)?;
        let mut candidate = None;
        let mut invalid = None;
        let mut consume = |event: AnalogTaskEvent<'_>| match model_finish(&event, point) {
            Ok(finish) if candidate.is_none() => {
                candidate = Some(finish);
            }
            Err(error) => invalid = Some(error),
            _ => {}
        };
        if refinement_time.is_none()
            && let Some(event) = circuit
                .first_nonmixed_candidate_analog_task(AnalogTaskKind::Finish)
                .map_err(SimulationError::Circuit)?
        {
            consume(event);
        }
        #[cfg(feature = "veriloga")]
        let (mixed_refinement_time, mixed_event_root, mixed_discontinuity) = {
            let mixed = circuit.visit_mixed_transient_candidate_task(
                abort,
                time,
                dt,
                solution,
                companion,
                minimum_timestep,
                initial_step,
                final_step,
                AnalogTaskKind::Finish,
                false,
                &mut consume,
                recorded,
            )?;
            (
                mixed.refinement,
                mixed.analog_event_root,
                mixed.discontinuity,
            )
        };
        #[cfg(not(feature = "veriloga"))]
        let (mixed_refinement_time, mixed_event_root, mixed_discontinuity) = (None, false, false);
        #[cfg(not(feature = "veriloga"))]
        let _ = (
            abort,
            dt,
            solution,
            companion,
            minimum_timestep,
            initial_step,
            final_step,
            recorded,
        );
        if let Some(error) = invalid {
            return Err(SimulationError::Circuit(error.into()));
        }
        let analog_refinement_time = refinement_time;
        let refinement_time = [analog_refinement_time, mixed_refinement_time]
            .into_iter()
            .flatten()
            .reduce(f64::min);
        // On a tie the analog event's body runs at the landing all the same.
        let analog_event_root = refinement_time.is_some_and(|root| {
            analog_refinement_time == Some(root)
                || (mixed_event_root && mixed_refinement_time == Some(root))
        });
        if candidate.is_some() && refinement_time.is_none() {
            circuit
                .validate_nonmixed_model_acceptance()
                .map_err(SimulationError::Circuit)?;
            #[cfg(feature = "veriloga")]
            circuit.visit_mixed_transient_candidate_task(
                abort,
                time,
                dt,
                solution,
                companion,
                minimum_timestep,
                initial_step,
                final_step,
                AnalogTaskKind::Finish,
                true,
                &mut |_| {},
                None,
            )?;
        }
        Ok(TransientModelCandidate {
            finish: candidate,
            refinement_time,
            analog_event_root,
            discontinuity: circuit.veriloga_discontinuity_rising() || mixed_discontinuity,
        })
    }

    pub(super) fn publish_pending_model_finish(
        abort: &dyn AbortSignal,
        finish: Option<ModelFinish>,
    ) -> Result<(), SimulationError> {
        if let Some(finish) = finish {
            abort
                .model_control()
                .ok_or_else(|| {
                    SimulationError::Circuit("model finish has no simulation run scope".into())
                })?
                .request_finish(finish);
        }
        Ok(())
    }

    pub(super) fn deliver_initial_analog_tasks(
        circuit: &mut CircuitData,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        Self::deliver_accepted_analog_tasks(circuit, abort, ModelFinishPoint::Initialization)?;
        Self::ensure_model_run_active(abort)
    }
}
