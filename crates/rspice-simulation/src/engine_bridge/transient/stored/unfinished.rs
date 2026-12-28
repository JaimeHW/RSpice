//! What a transient that ended without a result had written, left for its host.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use rspice_core::abort_signal::AbortSignal;
use rspice_results::store_reader::StoreReader;
use rspice_results_store::{RunStatus, SegmentState, StoreError, StoreSink, WatchedIo};

use super::{OutputWindow, StoredTransient, open_segment, read_shell};
use crate::error::SimulationError;
use crate::partial_transient::PartialTransient;
use crate::results::{SimulationResult, TransientStoreReceipt};
use crate::results_store::{StoredRun, TemporaryIo};

/// The rows of a transient that has not come to a result: unless [`Self::finished`] is told it
/// has, they are left for the run's host as this drops, whichever way the run ended.
///
/// The rows stay in the segment the run wrote, every one it accepted, and are read no more than
/// a finished run's are: Stop answers as soon as the segment is closed.
pub(in crate::engine_bridge::transient) struct UnfinishedRows<'a> {
    slot: Option<PartialTransient>,
    engine: &'a rspice_core::Engine,
    netlist: &'a rspice_core::Netlist,
    start_time: f64,
    rows: RefCell<Option<(Arc<StoredRun>, TransientStoreReceipt)>>,
}

impl<'a> UnfinishedRows<'a> {
    /// The rows of the transient about to solve `netlist` on this thread, whose result starts
    /// at `start_time`.
    pub(in crate::engine_bridge::transient) fn of(
        engine: &'a rspice_core::Engine,
        netlist: &'a rspice_core::Netlist,
        start_time: f64,
    ) -> Self {
        Self {
            slot: crate::partial_transient::installed(),
            engine,
            netlist,
            start_time,
            rows: RefCell::new(None),
        }
    }

    /// The run came to its result, which holds its rows.
    pub(in crate::engine_bridge::transient) fn finished(self) {
        self.rows.take();
    }

    /// Whether the run's host takes the rows of a run that ends early.
    pub(super) fn wanted(&self) -> bool {
        self.host().wanted()
    }

    /// `abort` as the run's sink is to see it.
    pub(super) fn stopped_unread<'s>(&'s self, abort: &'s dyn AbortSignal) -> StoppedUnread<'s> {
        StoppedUnread {
            abort,
            host: self.host(),
        }
    }

    fn host(&self) -> Host<'_> {
        Host(self.slot.as_ref())
    }

    /// Hold the rows of `run`, which its segment has closed over.
    pub(super) fn hold(&self, run: &Arc<StoredRun>, receipt: &TransientStoreReceipt) {
        if self.wanted() {
            self.rows.replace(Some((Arc::clone(run), receipt.clone())));
        }
    }

    /// Hold the rows of the segment at `path` that `writer` ended with `ended`, or let the
    /// segment go where it holds none.
    pub(super) fn hold_segment(
        &self,
        writer: StoreSink<WatchedIo<TemporaryIo>>,
        path: PathBuf,
        ended: RunStatus,
    ) {
        let opened = open_segment(writer, &path).map(|reader| match reader.state() {
            // A segment its volume had no room to close is closed again on what it kept.
            SegmentState::Recovered => {
                drop(reader);
                crate::results_store::close_recovered_segment(&path, ended)
            }
            SegmentState::Complete { .. } => Some(reader),
        });
        let reader = match opened {
            Ok(Some(reader)) if reader.rows() > 0 => reader,
            kept => {
                // The reader closes before its file is deleted.
                drop(kept);
                let _ = std::fs::remove_file(&path);
                return;
            }
        };
        let digest = match reader.state() {
            SegmentState::Complete { digest, .. } => Some(digest.0),
            SegmentState::Recovered => None,
        };
        let receipt = TransientStoreReceipt {
            rows: reader.rows(),
            bytes: std::fs::metadata(&path).map_or(0, |meta| meta.len()),
            digest,
            stopped: None,
            path: path.clone(),
        };
        // Dropping the run deletes its segment.
        let run = StoredRun::temporary(StoreReader::new(reader), path).shared();
        self.hold(&run, &receipt);
    }

    /// The rows of `run` as the transient's result up to where it ended; `None` where it ended
    /// before the first row its result shows.
    ///
    /// Nothing is measured or judged over them: a figure of the part the run solved is not the
    /// run's.
    fn result_of(
        &self,
        run: Arc<StoredRun>,
        receipt: TransientStoreReceipt,
    ) -> Result<Option<SimulationResult>, SimulationError> {
        let abort = &self.host();
        let super::StoredShell {
            shell,
            targets,
            parameters,
        } = read_shell(&run, None, &receipt.path)?;
        let stored = StoredTransient {
            shell,
            run,
            targets,
            parameters,
            receipt,
        };
        let Some(window) = stored
            .window_from(self.start_time)
            .map_err(|error| super::store_failure(&stored.receipt.path, error))?
        else {
            return Ok(None);
        };
        let events = super::super::collect_event_history(
            &stored.shell,
            self.start_time,
            Some(&stored),
            abort,
        )?;
        let modules = self.engine.module_variable_units();
        let (time, waveforms) = stored.waveforms(&window, &self.netlist.saves, &modules, abort)?;
        Ok(Some(SimulationResult::Transient {
            module_variables: super::super::module_variable_waveforms(&waveforms, &modules),
            time,
            waveforms,
            measurements: Vec::new(),
            periodic_state: None,
            convergence: Default::default(),
            events,
            spectra: Vec::new(),
            hdl_output: Vec::new(),
            checks: Default::default(),
            store: Some(stored.receipt),
        }))
    }
}

impl Drop for UnfinishedRows<'_> {
    fn drop(&mut self) {
        let Some((run, receipt)) = self.rows.take() else {
            return;
        };
        // A solve that panicked is reported as one; its rows are not worth a second panic.
        if std::thread::panicking() {
            return;
        }
        match (self.result_of(run, receipt), &self.slot) {
            (Ok(Some(result)), Some(slot)) => slot.leave(result),
            (Ok(_), _) | (Err(SimulationError::Aborted), _) => {}
            (Err(error), _) => {
                log::warn!("The waveforms up to where the transient ended were not kept: {error}");
            }
        }
    }
}

/// Who takes a run's rows, if anybody does. Work on them stops once nobody does.
struct Host<'a>(Option<&'a PartialTransient>);

impl Host<'_> {
    fn wanted(&self) -> bool {
        self.0.is_some_and(PartialTransient::wanted)
    }
}

impl AbortSignal for Host<'_> {
    fn is_aborted(&self) -> bool {
        !self.wanted()
    }
}

/// Stop as a run's sink sees it: a run whose host takes its rows is closed over them, however it
/// ended, and only one nobody reads is left unclosed.
pub(super) struct StoppedUnread<'a> {
    abort: &'a dyn AbortSignal,
    host: Host<'a>,
}

impl AbortSignal for StoppedUnread<'_> {
    fn is_aborted(&self) -> bool {
        self.abort.is_aborted() && !self.host.wanted()
    }
}

impl StoredTransient {
    /// The rows a result that starts at `start_time` shows, found by the time column alone;
    /// `None` where every row is before it.
    fn window_from(&self, start_time: f64) -> Result<Option<OutputWindow>, StoreError> {
        let rows = self.run.rows();
        let time_of = |row: u64| {
            let mut time = [0.0];
            self.run.read(None, row, &mut time)?;
            Ok::<_, StoreError>(time[0])
        };
        let (mut first, mut end) = (0, rows);
        if start_time.is_finite() && start_time > 0.0 {
            // Accepted times only grow.
            while first < end {
                let middle = first + (end - first) / 2;
                if time_of(middle)? < start_time {
                    first = middle + 1;
                } else {
                    end = middle;
                }
            }
        }
        if first == rows {
            return Ok(None);
        }
        let lead = if first > 0 {
            let (lower, upper) = (time_of(first - 1)?, time_of(first)?);
            (upper > start_time)
                .then(|| (first as usize - 1, (start_time - lower) / (upper - lower)))
        } else {
            None
        };
        Ok(Some(OutputWindow {
            start_time,
            start_idx: first as usize,
            sample_count: (rows - first) as usize,
            lead,
        }))
    }
}
