//! A transient the desktop writes to a results store as it runs.
//!
//! The engine hands every accepted point to a sink over a segment in this process's store
//! folder, so the run's waveforms never sit in memory: the result's time axis and waveforms are
//! windows of the segment's columns, read when something first asks for their values. Before the
//! first row, the store's volume must have room for the rows the run cannot avoid writing, or the
//! run is refused before it solves; a volume that fills while it runs stops it at that accepted
//! point, keeping every row written. So does the run's storage budget, when its plan set one: every
//! segment the run writes counts against it, and the write that would pass it stops the run.
//! A run that is stopped or fails returns its error, and leaves the rows it wrote to a host that
//! asked for them.
//!
//! A deck whose `.FFT` cards or lead-power outputs read whole waveforms after the run is read
//! back whole, completed by the engine and converted in memory, as before. `.MEAS TRAN` and
//! `.ASSERT` are evaluated from the store a chunk at a time; a measurement or a check that does
//! not stream reads the rows back for its own evaluation only.

use std::sync::Arc;

use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::{SinkTransient, TransientResult, TransientState};
use rspice_core::result_sink::SinkStop;
use rspice_results::store_reader::{SegmentBytes, StoreReader};
use rspice_results::stored_transient::{
    InstanceParameterAdoption, SlotTarget, clear_rows, fill_event_traces, fill_impulses,
    fill_span_unless_stopped, instance_parameters, slot_targets,
};
use rspice_results::waveform::{StoredWindow, WaveformValues, WindowLead};
use rspice_results_store::{
    FileIo, RunStatus, SegmentReader, SegmentState, StopReason, StoreError, StoreSink, WatchedIo,
    WatchedSink,
};
use rspice_simulation_contract::resource_failure::ResourceFailure;
use rspice_simulation_contract::result_storage::ResultStorageFailure;

use super::super::{EngineBridge, ensure_not_aborted};
use crate::error::SimulationError;
use crate::results::{
    SampledWaveform, StorageBudgetReached, TransientStoreReceipt, TransientStoreStop,
};
use crate::results_store::{StoredColumn, StoredEventSignal, StoredRun, TemporaryIo};
use rspice_results::events::points::{EventPoint, EventPoints};
use std::collections::HashMap;

/// What the store's object is called when it cannot be had.
const STORE_OBJECT: &str = "the transient's results store";

/// A transient run into a store, as it came back.
pub(super) enum StoredOutcome {
    /// Its rows stay in the store.
    Stored(StoredTransient),
    /// It was read back whole for the outputs that read whole waveforms after the run, and its
    /// segment is gone.
    ReadBack(TransientResult),
}

/// A transient whose rows stay in its store.
pub(super) struct StoredTransient {
    /// The run's result with its time and saved columns empty and its events read back.
    pub(super) shell: TransientResult,
    pub(super) run: Arc<StoredRun>,
    pub(super) targets: Vec<SlotTarget>,
    /// `(device, parameter)` of each instance-parameter column.
    pub(super) parameters: Vec<(String, String)>,
    pub(super) receipt: TransientStoreReceipt,
}

/// Time limits and startup mode for a stored run.
pub(super) struct RunSettings {
    pub(super) tstop: f64,
    pub(super) tstep: f64,
    pub(super) max_step: f64,
    pub(super) startup_mode: rspice_core::engine::TransientStartupMode,
}

impl EngineBridge {
    /// Run the transient into a new segment of this process's store folder. `capture_times`
    /// are the times whose states the deck's small-signal cards take, captured as the run
    /// passes them. `rows` holds what the segment has once the run ends, however it does.
    pub(super) fn run_transient_into_store(
        &self,
        engine: &rspice_core::Engine,
        netlist: &rspice_core::Netlist,
        settings: RunSettings,
        capture_times: &[f64],
        rows: &UnfinishedRows<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<(StoredOutcome, Vec<TransientState>), SimulationError> {
        let (path, io) = crate::results_store::create_segment().map_err(|cause| {
            self.translate_error(rspice_core::SimulationError::ResultSink(SinkStop::Io(
                format!("{STORE_OBJECT} could not be created: {cause}"),
            )))
        })?;
        #[cfg(any(test, feature = "test-support"))]
        let io = io.faulted_for(&netlist.title, &path);
        let dir = path.parent().unwrap_or(&path).to_path_buf();
        let free = crate::results_store::free_space(&path);
        let budget = crate::results_store::storage_budget();
        let store = StoreSink::new(
            WatchedIo::new(io, free.clone())
                .with_budget(budget.clone())
                .with_guard(crate::results_store::disk_guard()),
        );
        let store = if netlist.options.single_precision_saves == Some(true) {
            store.in_single_precision()
        } else {
            store
        };
        let mut sink = WatchedSink::new(
            store,
            free,
            settings.tstop / settings.max_step,
            settings.tstop / settings.max_step.min(settings.tstep),
        )
        .with_space_warning(Box::new({
            let dir = dir.clone();
            move |likely, free| {
                log::warn!(
                    "This transient likely writes about {likely} bytes of results and the volume \
                     holding {} has {free} bytes free; it stops, keeping what it wrote, if the \
                     volume fills",
                    dir.display()
                );
            }
        }));
        // The host draws the rows from the segment while the run writes them, until the run
        // returns.
        let live = crate::results_store::publish_live_segment(&path);
        let mut engine_sink = UnclosedOnStop {
            sink: &mut sink,
            abort: &rows.stopped_unread(abort),
        };
        let ran = if capture_times.is_empty() {
            engine
                .run_tran_into_sink_with_abort(
                    netlist,
                    settings.tstop,
                    settings.max_step,
                    abort,
                    &mut engine_sink,
                )
                .map(|run| (run, Vec::new()))
        } else {
            engine.run_tran_capturing_states_to_stop_into_sink(
                netlist,
                (settings.tstop, settings.max_step),
                settings.startup_mode,
                capture_times,
                abort,
                &mut engine_sink,
            )
        };
        let ran = match ran {
            Ok((
                SinkTransient {
                    result,
                    receipt,
                    stopped,
                },
                states,
            )) => Ok((Some(result), receipt.digest, stopped, states)),
            Err(source) => Err(source),
        };
        drop(live);
        #[cfg(test)]
        tests::AFTER_SOLVE.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook(&path);
            }
        });
        let refused = sink.refused();
        let rows_needed = sink.rows_needed();
        let (inner, free) = sink.into_parts();
        let (shell, digest, stopped, states) = match ran {
            Ok(ran) => ran,
            // The volume filled, or the run reached its storage budget, as the run handed over
            // its events: it stopped there, and its segment keeps every whole chunk it wrote.
            Err(rspice_core::SimulationError::ResultSink(
                stop @ (SinkStop::DiskFull { .. } | SinkStop::StorageBudget { .. }),
            )) if refused.is_none() => (None, None, Some(stop), Vec::new()),
            Err(source) => {
                // A run stopped as its segment closed ends as stopped too, whatever the close
                // answered.
                if matches!(source, rspice_core::SimulationError::Aborted) || abort.is_aborted() {
                    if rows.wanted() {
                        rows.hold_segment(inner, path, RunStatus::Stopped(StopReason::Cancelled));
                    } else {
                        discard_segment(inner, path);
                    }
                    return Err(SimulationError::Aborted);
                }
                if rows.wanted() && refused.is_none() {
                    let ended = RunStatus::Stopped(StopReason::Failed(source.to_string()));
                    rows.hold_segment(inner, path, ended);
                    return Err(self.translate_error(source));
                }
                // The segment closes before it is deleted: a host may refuse to delete an open
                // file.
                drop(inner);
                let _ = std::fs::remove_file(&path);
                return Err(match refused {
                    Some((needed, available)) => {
                        SimulationError::ResultStorage(ResultStorageFailure::Insufficient {
                            rows: rows_needed.ceil() as u64,
                            needed,
                            available,
                            folder: dir.display().to_string(),
                        })
                    }
                    None => self.translate_error(source),
                });
            }
        };
        // Stop answers after the solve too: reading a run of a million devices back is minutes
        // of work in itself, and none of it is worth finishing once the reader asked to stop.
        if abort.is_aborted() {
            if rows.wanted() {
                rows.hold_segment(inner, path, RunStatus::Stopped(StopReason::Cancelled));
            } else {
                discard_segment(inner, path);
            }
            return Err(SimulationError::Aborted);
        }
        abort.observe_phase(rspice_core::EnginePhase::Finishing);
        let reader = match open_segment(inner, &path) {
            Ok(reader) if shell.is_some() || reader.rows() > 0 => reader,
            // A volume that filled, or a budget reached, before the segment held a whole chunk
            // kept nothing.
            Ok(_) => {
                let _ = std::fs::remove_file(&path);
                return Err(SimulationError::ResultStorage(
                    ResultStorageFailure::from_sink_stop(
                        stopped.unwrap_or(SinkStop::DiskFull {
                            needed: None,
                            available: free(),
                        }),
                        Some(dir.display().to_string()),
                    ),
                ));
            }
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(store_failure(&path, error));
            }
        };
        // A run its volume or budget stopped as it handed over its events left its segment
        // without `END`: closed again on the rows it kept, it states its digest, so the run is
        // kept and saved by reference. A volume with no room left for `END` keeps it as it is.
        let reader = match (reader.state(), &stopped) {
            (SegmentState::Recovered, Some(stop)) => {
                let status = RunStatus::Stopped(match stop {
                    SinkStop::StorageBudget { .. } => StopReason::StorageBudget,
                    _ => StopReason::DiskFull,
                });
                drop(reader);
                match crate::results_store::close_recovered_segment(&path, status) {
                    Some(closed) => closed,
                    None => FileIo::open(&path)
                        .map_err(StoreError::from)
                        .and_then(|io| SegmentReader::open(Box::new(io) as SegmentBytes))
                        .map_err(|error| store_failure(&path, error))?,
                }
            }
            _ => reader,
        };
        let digest = digest.or(match reader.state() {
            SegmentState::Complete { digest, .. } => Some(digest.0),
            SegmentState::Recovered => None,
        });
        let bytes = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        let run = StoredRun::temporary(StoreReader::new(reader), path.clone()).shared();
        // Dropping the run deletes its segment, unless its rows are held for a run that does not
        // come to a result from here on.
        rows.hold(
            &run,
            &TransientStoreReceipt {
                path: path.clone(),
                rows: run.rows(),
                bytes,
                digest,
                stopped: None,
            },
        );
        ensure_not_aborted(abort)?;
        let StoredShell {
            shell,
            targets,
            parameters,
        } = read_shell(&run, shell, &path)?;
        let stopped = match stopped {
            Some(SinkStop::DiskFull { .. }) => Some(TransientStoreStop {
                at: last_time(&run),
                free: free(),
                budget: None,
            }),
            // What the run's segments hold once this one closed is what it wrote.
            Some(SinkStop::StorageBudget {
                budget: limit,
                written,
            }) => Some(TransientStoreStop {
                at: last_time(&run),
                free: free(),
                budget: Some(StorageBudgetReached {
                    budget: limit,
                    written: budget.as_ref().map_or(written, |budget| budget.written()),
                }),
            }),
            Some(other) => {
                return Err(SimulationError::ResultStorage(
                    ResultStorageFailure::from_sink_stop(other, Some(dir.display().to_string())),
                ));
            }
            None => None,
        };
        let receipt = TransientStoreReceipt {
            path,
            rows: run.rows(),
            bytes,
            digest,
            stopped,
        };
        let mut stored = StoredTransient {
            shell,
            run,
            targets,
            parameters,
            receipt,
        };
        // A run its volume or budget stopped keeps its rows where they are: the outputs that read
        // whole waveforms once the run ends are not taken over the part it kept.
        if stored.receipt.stopped.is_some()
            || engine.transient_rows_are_whole(netlist, &stored.shell)
        {
            return Ok((StoredOutcome::Stored(stored), states));
        }
        // The deck's `.FFT` spectra and lead powers read the whole waveforms once the run ends.
        ensure_not_aborted(abort)?;
        stored.read_rows(abort)?;
        engine
            .finish_transient_from_rows(netlist, &mut stored.shell, settings.tstop, abort)
            .map_err(|error| self.translate_error(error))?;
        Ok((StoredOutcome::ReadBack(stored.shell), states))
    }
}

impl StoredTransient {
    /// Read every row and event into the shell, with each instance parameter as the constant
    /// trace the run kept, so it is the result the run returned in memory.
    ///
    /// The rows are read a chunk of the store at a time into columns sized for the whole run
    /// once, asking `abort` before each chunk: Stop ends a read-back of a long run where it is.
    pub(super) fn read_rows(&mut self, abort: &dyn AbortSignal) -> Result<(), SimulationError> {
        #[cfg(test)]
        tests::READ_BACKS.with(|count| count.set(count.get() + 1));
        let rows = self.rows()?;
        let Self {
            shell,
            run,
            targets,
            parameters,
            receipt,
        } = self;
        let read = run.with_reader(|reader| {
            if !fill_rows_by_chunk(reader, targets, shell, rows, abort)? {
                return Ok(false);
            }
            fill_event_traces(reader, shell)?;
            let mut adoption = InstanceParameterAdoption::of(shell);
            for (slot, &target) in targets.iter().enumerate() {
                let SlotTarget::Parameter(index) = target else {
                    continue;
                };
                let values = reader.read_slot(slot, 0, rows)?;
                let (device, parameter) = &parameters[index];
                adoption.adopt(shell, device, parameter, values);
            }
            Ok(true)
        });
        match read {
            Ok(true) => Ok(()),
            Ok(false) => Err(SimulationError::Aborted),
            Err(error) => Err(store_failure(&receipt.path, error)),
        }
    }

    /// The store's event signal of each digital and of each real node the run traced, by name.
    /// A later signal of a name takes its place, as [`fill_event_traces`] reads them.
    pub(super) fn event_signals(&self) -> Result<super::EventSignals, SimulationError> {
        let schema = self
            .run
            .reader()
            .schema()
            .map_err(|error| store_failure(&self.receipt.path, error))?;
        let (mut digital, mut real) = (HashMap::new(), HashMap::new());
        for (id, signal) in schema.signals.iter().enumerate() {
            if signal.kind.slots() != 0 {
                continue;
            }
            match signal.quantity.as_str() {
                "digital" => digital.insert(signal.name.clone(), id),
                "real_event" => real.insert(signal.name.clone(), id),
                _ => continue,
            };
        }
        Ok((digital, real))
    }

    /// The history of `node`, store signal `signal`, from `from` on: read from the store when
    /// something asks, never held.
    pub(super) fn event_points<P: EventPoint>(
        &self,
        signal: usize,
        node: &str,
        from: f64,
    ) -> Result<EventPoints<P>, SimulationError> {
        let source = StoredEventSignal::new(Arc::clone(&self.run), signal, node.to_owned());
        EventPoints::stored(source, from).map_err(|cause| {
            SimulationError::ResultStorage(ResultStorageFailure::Io {
                cause: format!(
                    "the transient's results segment {} could not be read back: {cause}",
                    self.receipt.path.display()
                ),
            })
        })
    }

    /// Give the rows and events [`Self::read_rows`] read back their memory, keeping the shell's
    /// `device_traces` traces of its own.
    pub(super) fn drop_rows(&mut self, device_traces: usize) {
        clear_rows(&self.targets, &mut self.shell);
        self.shell.device_op_traces.truncate(device_traces);
        for trace in &mut self.shell.digital_traces {
            trace.points = Vec::new();
        }
        for trace in &mut self.shell.real_traces {
            trace.points = Vec::new();
        }
    }

    /// Read the first and last rows into the shell, each instance parameter included: what the
    /// shape checks and the event history read of the run.
    pub(super) fn read_span(&mut self, abort: &dyn AbortSignal) -> Result<(), SimulationError> {
        let Self {
            shell,
            run,
            targets,
            parameters,
            receipt,
        } = self;
        let read = run.with_reader(|reader| {
            if !fill_span_unless_stopped(reader, targets, shell, &|| abort.is_aborted())? {
                return Ok(false);
            }
            let rows = reader.rows();
            let ends: &[u64] = if rows > 1 { &[0, rows - 1] } else { &[0] };
            let mut adoption = InstanceParameterAdoption::of(shell);
            for (slot, &target) in targets.iter().enumerate() {
                let SlotTarget::Parameter(index) = target else {
                    continue;
                };
                let mut values = Vec::with_capacity(ends.len());
                for &row in ends {
                    values.extend(reader.read_slot(slot, row, 1)?);
                }
                let (device, parameter) = &parameters[index];
                adoption.adopt(shell, device, parameter, values);
            }
            Ok(true)
        });
        match read {
            Ok(true) => Ok(()),
            Ok(false) => Err(SimulationError::Aborted),
            Err(error) => Err(store_failure(&receipt.path, error)),
        }
    }

    fn rows(&self) -> Result<usize, SimulationError> {
        usize::try_from(self.run.rows()).map_err(|_| {
            store_failure(
                &self.receipt.path,
                StoreError::Schema("the segment holds more rows than this host can address".into()),
            )
        })
    }

    /// One pass over every chunk: the checks the in-memory result's shape check makes of its
    /// samples, the output window that starts at `start_time`, and the time of each row in
    /// `forced` (ascending).
    pub(super) fn scan(
        &self,
        start_time: f64,
        forced: &[usize],
        abort: &dyn AbortSignal,
    ) -> Result<RowScan, SimulationError> {
        let shell = &self.shell;
        let voltages = shell.voltages.len();
        let mut scan = RowScan {
            rows: self.run.rows(),
            first: 0.0,
            last: 0.0,
            start_idx: 0,
            lead: None,
            forced_times: Vec::with_capacity(forced.len()),
        };
        let mut axis_invalid = false;
        let mut steps_invalid = false;
        // The first trace (in result order) with a non-finite sample, and the first auxiliary
        // trace with a value its check refuses.
        let mut bad_trace: Option<usize> = None;
        let mut bad_device = false;
        let mut bad_store = false;
        let mut before_start: Option<f64> = None;
        let mut start_found = !(start_time.is_finite() && start_time > 0.0);
        let mut next_forced = 0;
        let mut previous: Option<f64> = None;
        self.run
            .with_reader(|reader| {
                let spans = reader.chunk_spans().collect::<Vec<_>>();
                let mut values = Vec::new();
                for (chunk, &(first_row, rows)) in spans.iter().enumerate() {
                    if abort.is_aborted() {
                        return Ok(());
                    }
                    reader.read_chunk_x(chunk, &mut values)?;
                    for (offset, &x) in values.iter().enumerate().take(rows) {
                        let row = first_row as usize + offset;
                        if !x.is_finite() || previous.is_some_and(|previous| x <= previous) {
                            axis_invalid = true;
                        }
                        if row == 0 {
                            scan.first = x;
                        }
                        if !start_found && x >= start_time {
                            start_found = true;
                            scan.start_idx = row;
                            if row > 0 && x > start_time {
                                scan.lead = before_start.map(|lower| (lower, x));
                            }
                        }
                        before_start = Some(x);
                        while forced.get(next_forced) == Some(&row) {
                            scan.forced_times.push(x);
                            next_forced += 1;
                        }
                        previous = Some(x);
                    }
                    for (slot, &target) in self.targets.iter().enumerate() {
                        let trace = match target {
                            SlotTarget::Voltage(node) => Some(node),
                            SlotTarget::Current(branch) => Some(voltages + branch),
                            _ => None,
                        };
                        let checked = match target {
                            SlotTarget::StepSize => !steps_invalid,
                            SlotTarget::DeviceOp(_) | SlotTarget::Parameter(_) => !bad_device,
                            SlotTarget::Store(_) => !bad_store,
                            _ => trace.is_some_and(|trace| bad_trace.is_none_or(|bad| trace < bad)),
                        };
                        if !checked {
                            continue;
                        }
                        reader.read_chunk_slot(chunk, slot, &mut values)?;
                        let values = &values[..rows.min(values.len())];
                        match target {
                            SlotTarget::StepSize => {
                                steps_invalid |=
                                    values.iter().any(|step| !step.is_finite() || *step < 0.0);
                            }
                            SlotTarget::DeviceOp(_) | SlotTarget::Parameter(_) => {
                                bad_device |= values.iter().any(|value| value.is_infinite());
                            }
                            SlotTarget::Store(_) => {
                                bad_store |= values.iter().any(|value| !value.is_finite());
                            }
                            SlotTarget::Voltage(_) | SlotTarget::Current(_) => {
                                if values.iter().any(|value| !value.is_finite()) {
                                    bad_trace = trace;
                                }
                            }
                        }
                    }
                }
                scan.last = previous.unwrap_or(scan.first);
                Ok(())
            })
            .map_err(|error| store_failure(&self.receipt.path, error))?;
        ensure_not_aborted(abort)?;
        if scan.rows == 0 {
            return Err(SimulationError::SolverError(
                "transient engine returned an empty time axis".to_owned(),
            ));
        }
        if steps_invalid {
            return Err(SimulationError::SolverError(
                "transient engine returned an invalid accepted-step history".to_owned(),
            ));
        }
        if axis_invalid {
            return Err(SimulationError::SolverError(
                "transient engine returned a non-finite or non-increasing time axis".to_owned(),
            ));
        }
        if let Some(trace) = bad_trace {
            return Err(SimulationError::SolverError(format!(
                "transient waveform {} contains a non-finite sample",
                trace + 1
            )));
        }
        if bad_device {
            return Err(SimulationError::SolverError(
                "transient engine returned an invalid device operating-point trace".to_owned(),
            ));
        }
        if bad_store {
            return Err(SimulationError::SolverError(
                "transient engine returned an invalid device store trace".to_owned(),
            ));
        }
        if !start_found {
            scan.start_idx = usize::try_from(scan.rows).unwrap_or(usize::MAX);
        }
        Ok(scan)
    }

    /// The result's waveforms: a window of each saved node's and branch's column over the
    /// output window, and of each device value `saves` names, every one on one window of the
    /// time column.
    pub(super) fn waveforms(
        &self,
        window: &OutputWindow,
        saves: &rspice_core::netlist::SaveSet,
        modules: &rspice_core::execution::ModuleVariableUnits,
        abort: &dyn AbortSignal,
    ) -> Result<
        (
            WaveformValues,
            std::collections::HashMap<String, SampledWaveform>,
        ),
        SimulationError,
    > {
        let stored = |slot: Option<usize>, name: String, lead: WindowLead| {
            let column = StoredColumn::new(Arc::clone(&self.run), slot, name);
            WaveformValues::stored(
                column,
                StoredWindow {
                    first: window.start_idx as u64,
                    rows: window.sample_count as u64,
                    lead,
                },
            )
            .map_err(SimulationError::SolverError)
        };
        let time = stored(
            None,
            "time".to_owned(),
            window
                .lead
                .map_or(WindowLead::None, |_| WindowLead::Value(window.start_time)),
        )?;
        let value_lead = window.lead.map_or(WindowLead::None, |(_, fraction)| {
            WindowLead::Interpolated(fraction)
        });
        let mut waveforms = std::collections::HashMap::new();
        for (slot, &target) in self.targets.iter().enumerate() {
            ensure_not_aborted(abort)?;
            let (name, unit) = match target {
                SlotTarget::Voltage(node) => {
                    let Some((name, unit)) = super::node_waveform(&self.shell, node) else {
                        continue;
                    };
                    (name, unit.to_owned())
                }
                SlotTarget::Current(branch) => (
                    super::branch_waveform_name(&self.shell.branch_names[branch]),
                    "A".to_owned(),
                ),
                SlotTarget::DeviceOp(index) => {
                    let Some(trace) = self.shell.device_op_traces.get(index) else {
                        continue;
                    };
                    // A lead power the rows summed is the device's `P(dev)`, and a
                    // module's variable is `X1:vdiff`, as in a run held in memory.
                    let Some(saved) = super::saved_device_waveform(
                        saves,
                        modules,
                        &trace.device_name,
                        &trace.parameter,
                    ) else {
                        continue;
                    };
                    saved
                }
                _ => continue,
            };
            let values = stored(Some(slot), name.clone(), value_lead)?;
            waveforms.insert(
                name.clone(),
                SampledWaveform::new_time_domain_in_unit(&name, time.clone(), values, unit),
            );
        }
        Ok((time, waveforms))
    }
}

/// What one pass over a stored run's rows found.
pub(super) struct RowScan {
    pub(super) rows: u64,
    /// The first and last rows' times.
    pub(super) first: f64,
    pub(super) last: f64,
    /// The first row at or after the output start.
    pub(super) start_idx: usize,
    /// The times of the rows either side of the output start, when it falls between them.
    pub(super) lead: Option<(f64, f64)>,
    /// The time of each force-accepted row asked for.
    pub(super) forced_times: Vec<f64>,
}

/// The rows a transient's output shows: from `start_idx` on, after the authored start itself
/// when it falls between two rows (`lead`: the row before's index and the fraction of the way
/// from it to `start_idx`).
pub(super) struct OutputWindow {
    pub(super) start_time: f64,
    pub(super) start_idx: usize,
    pub(super) sample_count: usize,
    pub(super) lead: Option<(usize, f64)>,
}

/// The segment at `path` that `writer` wrote, open for reading.
fn open_segment(
    writer: StoreSink<WatchedIo<TemporaryIo>>,
    path: &std::path::Path,
) -> Result<SegmentReader<SegmentBytes>, StoreError> {
    match writer.into_io() {
        Some(io) => SegmentReader::open(Box::new(io.into_inner().into_file()) as SegmentBytes),
        None => FileIo::open(path)
            .map_err(StoreError::from)
            .and_then(|io| SegmentReader::open(Box::new(io) as SegmentBytes)),
    }
}

struct StoredShell {
    shell: TransientResult,
    targets: Vec<SlotTarget>,
    parameters: Vec<(String, String)>,
}

/// `shell`, or for a run that ended with an error and returned none the one its segment names,
/// with the run's impulses read, the column each slot of the segment fills, and the instance
/// parameter each parameter column is.
fn read_shell(
    run: &StoredRun,
    shell: Option<TransientResult>,
    path: &std::path::Path,
) -> Result<StoredShell, SimulationError> {
    run.with_reader(|reader| {
        let mut shell = match shell {
            Some(shell) => shell,
            None => match reader.annotation(rspice_core::engine::TRANSIENT_SHELL_ANNOTATION) {
                Some(bytes) => rspice_core::engine::decode_transient_shell(bytes),
                None => rspice_results::stored_transient::transient_shell(reader.schema()),
            }
            .map_err(StoreError::Schema)?,
        };
        let targets = slot_targets(reader, &shell).map_err(StoreError::Schema)?;
        // The digital and real histories stay in the store: a view reads the window it shows,
        // and the outputs that read them whole read them back.
        fill_impulses(reader, &mut shell)?;
        Ok(StoredShell {
            shell,
            targets,
            parameters: instance_parameters(reader),
        })
    })
    .map_err(|error| store_failure(path, error))
}

/// Every row of the store into `shell`'s time and saved columns, a chunk at a time, each column
/// sized for the `rows` once: false, with the rows read so far, once `abort` says to stop.
fn fill_rows_by_chunk<I: rspice_results_store::SegmentIo>(
    reader: &rspice_results_store::SegmentReader<I>,
    targets: &[SlotTarget],
    shell: &mut TransientResult,
    rows: usize,
    abort: &dyn AbortSignal,
) -> Result<bool, StoreError> {
    shell.time = Vec::with_capacity(rows);
    for &target in targets {
        if let Some(column) = target.column(shell) {
            *column = Vec::with_capacity(rows);
        }
    }
    let mut block = Vec::new();
    for (chunk, _) in reader.chunk_spans().enumerate() {
        if abort.is_aborted() {
            return Ok(false);
        }
        #[cfg(test)]
        tests::CHUNKS_READ_BACK.with(|count| count.set(count.get() + 1));
        reader.read_chunk_x(chunk, &mut block)?;
        shell.time.extend_from_slice(&block);
        for (slot, &target) in targets.iter().enumerate() {
            if target.column(shell).is_none() {
                continue;
            }
            reader.read_chunk_slot(chunk, slot, &mut block)?;
            if let Some(column) = target.column(shell) {
                column.extend_from_slice(&block);
            }
        }
    }
    Ok(true)
}

/// The time of a stored run's last row.
fn last_time(run: &StoredRun) -> Option<f64> {
    let last = run.rows().checked_sub(1)?;
    let mut time = [0.0];
    run.read(None, last, &mut time).ok()?;
    Some(time[0])
}

/// A failure to read the run's own segment back, naming the segment.
fn store_failure(path: &std::path::Path, error: StoreError) -> SimulationError {
    match error {
        StoreError::Allocation {
            object,
            bytes,
            source,
        } => SimulationError::ResourceFailure(ResourceFailure::Allocation {
            object: object.to_owned(),
            bytes: bytes as u64,
            detail: source.to_string(),
        }),
        error => SimulationError::ResultStorage(ResultStorageFailure::Io {
            cause: format!(
                "the transient's results segment {} could not be read back: {error}",
                path.display()
            ),
        }),
    }
}

/// Close and delete, off the solve thread, the segment of a run that was stopped: its writer
/// drains the chunks it still holds before it closes, seconds of work on a million-device run,
/// and Stop is not kept waiting for a file nobody reads. A host that exits first leaves the
/// segment to the sweep of abandoned stores.
fn discard_segment<W: Send + 'static>(writer: W, path: std::path::PathBuf) {
    let discard = move || {
        // The segment closes before it is deleted: a host may refuse to delete an open file.
        drop(writer);
        let _ = std::fs::remove_file(&path);
    };
    let discarding = std::thread::Builder::new()
        .name("rspice-segment-discard".to_owned())
        .spawn(discard);
    // A test reads the folder as the run returns, so it waits for the discard to be done.
    #[cfg(test)]
    if let Ok(discarding) = discarding {
        let _ = discarding.join();
    }
    #[cfg(not(test))]
    drop(discarding);
}

/// The run's sink as the engine writes it, except that a run stopped by the reader is not
/// closed, nor waited for while it closes: its segment is deleted as the run returns, and
/// closing it writes `END`, a digest of every column, which on a million-device run is seconds
/// of work thrown away. `abort` says so only of a run whose rows nobody takes.
struct UnclosedOnStop<'a, S: ClosesUnlessStopped> {
    sink: &'a mut S,
    abort: &'a dyn AbortSignal,
}

/// A sink whose close a stopped run need not wait for.
trait ClosesUnlessStopped: rspice_core::result_sink::ResultSink {
    /// End the run with `status`, unless `stopped` says it was stopped before the close is done.
    fn end_unless(
        &mut self,
        status: rspice_core::result_sink::RunStatus,
        stopped: &dyn Fn() -> bool,
    ) -> Result<rspice_core::result_sink::SinkReceipt, SinkStop>;
}

impl<I: rspice_results_store::RunIo> ClosesUnlessStopped for WatchedSink<I> {
    fn end_unless(
        &mut self,
        status: rspice_core::result_sink::RunStatus,
        stopped: &dyn Fn() -> bool,
    ) -> Result<rspice_core::result_sink::SinkReceipt, SinkStop> {
        WatchedSink::end_unless(self, status, stopped)
    }
}

impl<S: ClosesUnlessStopped> rspice_core::result_sink::ResultSink for UnclosedOnStop<'_, S> {
    fn begin(
        &mut self,
        schema: &rspice_core::result_sink::ResultSchema,
        meta: &rspice_core::result_sink::RunMeta,
    ) -> Result<(), SinkStop> {
        self.sink.begin(schema, meta)
    }

    fn row(&mut self, x: f64, values: &[f64]) -> Result<(), SinkStop> {
        self.sink.row(x, values)
    }

    fn amend_open_row(&mut self, row: u64, column: u32, value: f64) -> Result<(), SinkStop> {
        self.sink.amend_open_row(row, column, value)
    }

    fn events(
        &mut self,
        changes: &[rspice_core::result_sink::EventChange],
    ) -> Result<(), SinkStop> {
        self.sink.events(changes)
    }

    fn restart(&mut self) -> Result<(), SinkStop> {
        self.sink.restart()
    }

    fn end(
        &mut self,
        status: rspice_core::result_sink::RunStatus,
    ) -> Result<rspice_core::result_sink::SinkReceipt, SinkStop> {
        let stopped = matches!(
            status,
            rspice_core::result_sink::RunStatus::Stopped(
                rspice_core::result_sink::StopReason::Cancelled
            )
        );
        if stopped && self.abort.is_aborted() {
            return Err(SinkStop::Io(
                "the run was stopped before it closed".to_owned(),
            ));
        }
        let abort = self.abort;
        self.sink.end_unless(status, &|| abort.is_aborted())
    }

    fn annotate(&mut self, key: &str, bytes: &[u8]) -> Result<(), SinkStop> {
        self.sink.annotate(key, bytes)
    }
}

mod assert;
mod measure;
mod unfinished;

pub(super) use unfinished::UnfinishedRows;

#[cfg(test)]
mod tests;
