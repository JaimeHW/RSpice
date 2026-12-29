//! A transient the command line writes to an on-disk results store.
//!
//! The run hands every accepted point to a [`StoreSink`] that writes one segment of a store
//! directory, so its waveforms never sit in memory: the engine returns everything else, and the
//! outputs read the rows back from the segment chunk by chunk. A run published to `out.raw` leaves
//! its store beside it as `out.rsr/`, as Spectre leaves its PSF directory; `--no-store` deletes it
//! once the output is written, and a run with no output deletes it when it ends.
//!
//! The rows stream straight from the store to a rawfile or a delimited table when the deck's
//! outputs are the store's own columns over every accepted step. Any other output reads the whole
//! run back into memory first and goes through the in-memory path unchanged.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rspice_core::AbortSignal;
use rspice_core::analysis::{
    ContinuousMeasureResult, FourierAnalysis, FourierConfig, FourierError, FourierMethod,
    FourierRecord, MeasureResult, TranContinuousStream, TranMeasureStream,
};
use rspice_core::engine::{
    AcceptedTransientRows, ScheduledTransientCheckpoint, SinkTransient, TransientCheckpoint,
    TransientEnd, TransientFftResult, TransientFourierResult, TransientLeadPower,
    TransientOutputProjection, TransientOutputRow, TransientOutputWalk, TransientPostResults,
    TransientResult, TransientStartupMode, TransientState,
};
use rspice_core::execution::{
    EventPoints, EventProjectionError, EventSource, HeldEvents, SignalKind,
};
use rspice_core::io::raw_export::{RawPoints, never_decreases};
use rspice_core::netlist::{
    AnalysisCommand, OutputAnalysisKind, OutputDirectiveKind, OutputScheduleError,
    XyceOutputIntervalSchedule,
};
use rspice_core::result_sink::{SinkReceipt, SinkStop};
use rspice_core::xspice::DigitalValue;
use rspice_output::Durability;
use rspice_results::stored_transient::{
    NonFinite, SlotTarget, StoreEvents, clear_rows, fill_event_traces, fill_impulses, fill_rows,
    fill_span, instance_parameters, slot_name, slot_targets,
};
use rspice_results_store::{
    FileIo, FreeSpace, Manifest, Member, SegmentIo, SegmentReader, SegmentState, StoreDir,
    StoreError, StoreLock, StoreSink, WatchedIo, WatchedSink, sink_stop,
};

use self::row_blocks::RowBlocks;
use self::settling::{SegmentFile, Settling, Unsettled};
use super::context::RunContext;
use crate::cli::{CliError, OutputFormat};
use crate::commands::run_signals::ScalarSignal;

mod row_blocks;
mod settling;

/// Store directories this process has opened, so concurrent runs never share one.
static NEXT_STORE: AtomicU64 = AtomicU64::new(0);

/// A transient whose rows are in a store: the result holds everything else.
pub(super) struct StoredTransient {
    /// The run's result with its time and waveform columns empty.
    pub(super) shell: TransientResult,
    pub(super) rows: StoredRows,
}

/// The rows of one transient in its store.
pub(super) struct StoredRows {
    fft_prefix: Option<rspice_core::engine::TransientFftHistory>,
    store: RunStore,
    reader: SegmentReader<FileIo>,
    /// How many threads may read the store at once.
    workers: usize,
    targets: Vec<SlotTarget>,
    /// `(device, parameter)` of each instance-parameter column.
    parameters: Vec<(String, String)>,
    receipt: SinkReceipt,
    /// The storage filled and the run ended at its last whole chunk.
    stopped: Option<SinkStop>,
    /// The digital and real event histories are in the shell's traces, not only in the store.
    events_held: bool,
    /// The deck's lead power, derived for the rows each fill moves into the shell, with the
    /// number of device traces the shell has before the derived ones.
    lead_power: Option<(TransientLeadPower, usize)>,
    /// The card that makes the run's outputs hold it in memory whole, when one does.
    held_whole_by: Option<WholeCause>,
}

/// A deck card whose output reads a transient's whole waveform at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WholeCause {
    InstanceParameters,
    Assertions,
    VectorChecks,
}

/// The refusal of a run whose `rows` rows of `columns` values each, held in memory whole as
/// `cause` (or its outputs) needs them, need more than the `installed` bytes this computer has.
fn whole_refusal(
    rows: u64,
    columns: u64,
    cause: Option<WholeCause>,
    installed: u64,
) -> Option<String> {
    use rspice_simulation::execution::run_memory::memory_words;
    let needed = rows
        .saturating_mul(columns)
        .saturating_mul(std::mem::size_of::<f64>() as u64);
    if needed <= installed {
        return None;
    }
    let cause = match cause {
        Some(WholeCause::InstanceParameters) => {
            "This transient saves instance parameters, so its whole waveform must be held in \
             memory at once."
        }
        Some(WholeCause::Assertions) => {
            "This transient's .ASSERT cards check its whole waveform, which must be held in \
             memory at once."
        }
        Some(WholeCause::VectorChecks) => {
            "This transient's .VEC cards check its whole waveform, which must be held in memory \
             at once."
        }
        None => {
            "This transient's outputs and measurements read its whole waveform, which must be \
             held in memory at once."
        }
    };
    Some(format!(
        "{cause} That needs about {} of memory, more than the {} this computer has. Run it on a \
         computer with more memory.",
        memory_words(needed),
        memory_words(installed)
    ))
}

/// What becomes of a run's store once the run's outputs are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// It is left beside the output.
    Kept,
    /// It is deleted, unless the outputs fill the disk: then it holds the rows they did not take.
    KeptIfOutputsFail,
    /// It is deleted: there is no output to leave it beside.
    Deleted,
}

/// A store directory, under a private name while its run is open.
struct RunStore {
    dir: PathBuf,
    fate: Fate,
    /// The store beside the output that a resumed run appended to where it was: it is never
    /// moved, and never deleted, since it held the earlier segments' rows before the run began.
    in_place: bool,
    /// The netlist fingerprint of the checkpoints the store's run wrote, which its manifest names.
    fingerprint: Option<u64>,
    /// The store's own lock, held from before it was made (or reopened) until it is placed or
    /// gone: no other run writes it, and a run that sweeps killed runs' stores leaves it alone.
    lock: StoreLock,
    /// The lock on the store beside the output, held from when the run finished solving until
    /// its store is placed, so its output and its store are published together, never
    /// interleaved with another run's onto the same output.
    publication: Option<StoreLock>,
    /// A new store's files on their way to the disk, once its run closed them. It is neither
    /// moved nor deleted before they are there. `None` for a store with no manifest, which its
    /// run always deletes.
    settling: Option<Arc<Settling>>,
}

/// One segment of a checkpointed transient.
#[derive(Clone, Copy)]
pub(super) enum Segment<'c> {
    /// The run to its stop, ending with its checkpoint there.
    Whole,
    /// The deck's run over its own window, to `tstop` with `max_step`, interrupted at the stop
    /// the command line gave it.
    Interrupted { tstop: f64, max_step: f64 },
    /// The run continued from a checkpoint.
    Resumed(&'c TransientCheckpoint),
}

/// A store open for a run: its directory and the sink writing its segment file.
struct OpenStore {
    store: RunStore,
    sink: StoreSink<WatchedIo<SegmentFile>>,
    free: FreeSpace,
}

/// Run the transient into a new store.
///
/// Before the first row, the store's volume must have room for at least the rows the run cannot
/// avoid writing (`tstop` over the largest step, `max_step`), or the run is refused before it
/// solves; a run whose likely size (`tstop` over the smaller of `max_step` and `tstep`) exceeds
/// the free space only warns. While it runs, a write that would leave less free space than the
/// segment needs to close stops it at that accepted point: the segment closes over every chunk
/// written, and the run's outputs are written for what it kept before it ends as stopped.
///
/// The store of a run that completed is left to the system, as its outputs are: nothing waits for
/// the disk to have it.
pub(super) fn run(
    ctx: &RunContext<'_>,
    tstop: f64,
    tstep: f64,
    max_step: f64,
    startup_mode: TransientStartupMode,
    abort: &dyn rspice_core::AbortSignal,
) -> Result<StoredTransient, CliError> {
    let span = StoreSpan {
        start: 0.0,
        tstop,
        tstep,
        max_step,
    };
    run_unsettled(ctx, span, None, Durability::WithSystem, |sink| {
        ctx.engine
            .run_tran_into_sink_with_startup_mode_and_abort(
                ctx.netlist,
                tstop,
                max_step,
                startup_mode,
                abort,
                sink,
            )
            .map(|run| (run, ()))
    })
    .map(|(stored, ())| stored)
}

/// Run one segment of a checkpointed transient into a store, as [`run`] does, and return the
/// checkpoint it ends with. A resumed segment appends to the store of the run it continues, as
/// [`run_with`] says.
pub(super) fn run_segment(
    ctx: &RunContext<'_>,
    segment: Segment<'_>,
    (tstop, tstep, max_step): (f64, f64, f64),
    startup_mode: TransientStartupMode,
    abort: &dyn rspice_core::AbortSignal,
) -> Result<(StoredTransient, TransientEnd), CliError> {
    let (netlist, engine) = (ctx.netlist, ctx.engine);
    let span = |start, max_step| StoreSpan {
        start,
        tstop,
        tstep,
        max_step,
    };
    match segment {
        Segment::Whole => run_with(ctx, span(0.0, max_step), None, |sink| {
            engine.run_tran_checkpointed_into_sink_with_startup_mode_and_abort(
                netlist,
                (tstop, max_step),
                startup_mode,
                abort,
                sink,
            )
        }),
        Segment::Interrupted {
            tstop: deck_stop,
            max_step,
        } => run_with(ctx, span(0.0, max_step), None, |sink| {
            engine.run_tran_checkpointed_at_into_sink_with_startup_mode_and_abort(
                netlist,
                (deck_stop, max_step),
                tstop,
                startup_mode,
                abort,
                sink,
            )
        }),
        Segment::Resumed(checkpoint) => run_with(
            ctx,
            span(checkpoint.time, max_step),
            Some(checkpoint),
            |sink| {
                engine.run_tran_resume_into_sink_with_abort(
                    netlist,
                    checkpoint,
                    (tstop, max_step),
                    abort,
                    sink,
                )
            },
        ),
    }
}

/// What a run writes to its store, for the disk preflight: rows from `start` to `tstop`, none
/// further apart than `max_step` and most no further apart than `tstep`.
#[derive(Debug, Clone, Copy)]
pub(super) struct StoreSpan {
    pub(super) start: f64,
    pub(super) tstop: f64,
    pub(super) tstep: f64,
    pub(super) max_step: f64,
}

impl StoreSpan {
    /// The fewest rows the run writes, none further apart than `max_step`, and the rows it likely
    /// writes. A print step shortens the likely step only when the deck names one: `.TRAN 0 1`
    /// names none, and leaves `max_step` the only estimate.
    fn rows(&self) -> (f64, f64) {
        let rows = self.tstop - self.start;
        let likely_step = if self.tstep > 0.0 {
            self.max_step.min(self.tstep)
        } else {
            self.max_step
        };
        (rows / self.max_step, rows / likely_step)
    }
}

/// The warning for a run that likely writes `likely` bytes to a volume with `free` bytes free.
/// [`WatchedSink::bytes`] saturates at `u64::MAX` past any size it can count, and a count it
/// could not make is no estimate: the run then says nothing.
fn space_warning(likely: u64, free: u64) -> Option<String> {
    (likely < u64::MAX).then(|| {
        format!(
            "Warning: this transient likely writes about {likely} bytes of results and their \
             volume has {free} bytes free; it stops, keeping what it wrote, if the volume fills"
        )
    })
}

/// What a run into a store returns besides its rows: the checkpoints it wrote name the run, so
/// that a run resumed from one of them can find its store.
pub(super) trait StoreRunEnd {
    /// The netlist fingerprint of the checkpoints the run wrote, if it wrote any.
    fn checkpoint_fingerprint(&self) -> Option<u64>;
}

impl StoreRunEnd for () {
    fn checkpoint_fingerprint(&self) -> Option<u64> {
        None
    }
}

impl StoreRunEnd for TransientEnd {
    fn checkpoint_fingerprint(&self) -> Option<u64> {
        match self {
            TransientEnd::Checkpoint(checkpoint) => Some(checkpoint.netlist_fingerprint),
            TransientEnd::Finished(_) => None,
        }
    }
}

impl StoreRunEnd for Vec<ScheduledTransientCheckpoint> {
    fn checkpoint_fingerprint(&self) -> Option<u64> {
        self.first()
            .map(|scheduled| scheduled.checkpoint.netlist_fingerprint)
    }
}

impl StoreRunEnd for Vec<TransientState> {
    fn checkpoint_fingerprint(&self) -> Option<u64> {
        None
    }
}

/// Run a transient into a store through `run`, which hands the engine the store's sink.
///
/// A run resumed from `resume` appends to the store beside its output when that store holds the
/// run the checkpoint continues: its manifest names the checkpoint's netlist fingerprint and its
/// segment has a row at the checkpoint's time. The rows after that row came from a run that went
/// on past it, and are dropped. The store then holds the whole run from its start, and so do the
/// run's outputs. With `--no-store`, beside no such store, or beside another (a note says why), a
/// resumed run writes a store of its own from the checkpoint on.
///
/// A store the run keeps is durable when this returns, so a checkpoint is never written before
/// the rows it continues.
pub(super) fn run_with<T: StoreRunEnd>(
    ctx: &RunContext<'_>,
    span: StoreSpan,
    resume: Option<&TransientCheckpoint>,
    run: impl FnOnce(
        &mut dyn rspice_core::result_sink::ResultSink,
    ) -> Result<(SinkTransient, T), rspice_core::SimulationError>,
) -> Result<(StoredTransient, T), CliError> {
    let (stored, end) = run_unsettled(ctx, span, resume, Durability::OnDisk, run)?;
    Ok((settled(ctx, stored, None)?, end))
}

/// [`run_with`], returning while the store of a run that completed, which is to be as durable as
/// `kept` if the run keeps it, may still be on its way there.
fn run_unsettled<T: StoreRunEnd>(
    ctx: &RunContext<'_>,
    span: StoreSpan,
    resume: Option<&TransientCheckpoint>,
    kept: Durability,
    run: impl FnOnce(
        &mut dyn rspice_core::result_sink::ResultSink,
    ) -> Result<(SinkTransient, T), rspice_core::SimulationError>,
) -> Result<(StoredTransient, T), CliError> {
    // A control script can choose its transient namespace at runtime. Check
    // it before even opening an earlier segment for an in-place resume.
    if let Some(output) = ctx
        .next_output_path("tran")
        .filter(|_| !super::stdout_table(ctx.args))
    {
        reserve_store(&output, !ctx.args.no_store)?;
    }
    let appended = match resume {
        Some(checkpoint) if !ctx.args.no_store => reopen_beside_output(ctx, checkpoint)?,
        _ => None,
    };
    let OpenStore {
        mut store,
        sink: inner,
        free,
    } = match appended {
        Some(open) => open,
        None => create_store(ctx, kept)?,
    };
    let (rows_needed, rows_likely) = span.rows();
    let mut sink = WatchedSink::new(inner, free, rows_needed, rows_likely).with_space_warning(
        Box::new(|likely, free| {
            if let Some(warning) = space_warning(likely, free) {
                crate::observability::diagnostic("results_store_space", None, warning);
            }
        }),
    );
    let (
        SinkTransient {
            result: shell,
            receipt,
            stopped,
        },
        end,
    ) = match run(&mut sink) {
        Ok(done) => done,
        Err(source) => return Err(stopped_run(ctx, store, sink, source)),
    };
    if !store.in_place {
        store.fingerprint = end.checkpoint_fingerprint();
        if let Some(output) = ctx
            .next_output_path("tran")
            .filter(|_| !super::stdout_table(ctx.args))
        {
            match publication_lock(&store_path_beside(&output)) {
                Ok(lock) => store.publication = Some(lock),
                Err(error) => {
                    store.discard();
                    return Err(error);
                }
            }
        }
    }
    let opened = sink
        .into_parts()
        .0
        .into_io()
        .map(WatchedIo::into_inner)
        .ok_or_else(|| StoreError::Io {
            kind: std::io::ErrorKind::Other,
            message: "the results segment was not closed".to_owned(),
        })
        .and_then(|segment| {
            let (io, flush) = segment.into_parts();
            let reader = SegmentReader::open(io)?;
            match flush {
                // Written now, before the outputs can fill the disk.
                Some(flush) => {
                    let dir = StoreDir::new(&store.dir);
                    let manifest = dir.stage_manifest(&store.manifest(&reader))?;
                    let settling = Settling::start(flush, dir, manifest, store.fate);
                    store.settling = Some(Arc::new(settling));
                }
                None if store.in_place => store.save_manifest(&reader)?,
                None => {}
            }
            Ok(reader)
        });
    let reader = match opened {
        Ok(reader) => reader,
        Err(error) => {
            let failure = store_error(&store.dir, error);
            store.discard();
            return Err(failure);
        }
    };
    let targets = match slot_targets(&reader, &shell) {
        Ok(targets) => targets,
        Err(message) => {
            drop(reader);
            store.discard();
            return Err(CliError::InternalError { message });
        }
    };
    let mut shell = shell;
    // The digital and real event histories stay in the store until an output reads them there
    // or asks for them in memory ([`StoredTransient::hold_events`]).
    if let Err(error) = fill_impulses(&reader, &mut shell) {
        let failure = store_error(&store.dir, error);
        drop(reader);
        store.discard();
        return Err(failure);
    }
    let stored = StoredTransient {
        shell,
        rows: StoredRows {
            fft_prefix: resume.and_then(|checkpoint| checkpoint.fft_history().cloned()),
            parameters: instance_parameters(&reader),
            store,
            reader,
            workers: ctx.engine.config().resource_limits.max_parallel_workers,
            targets,
            receipt,
            stopped,
            events_held: false,
            lead_power: None,
            held_whole_by: None,
        },
    };
    // On a full disk the outputs wait until the store has its last bytes.
    let stored = if stored.rows.stopped() {
        stored.rows.keep_store();
        settled(ctx, stored, None)?
    } else {
        stored
    };
    Ok((stored, end))
}

/// `stored` once its store, if the run keeps it, is durable. A run whose store could not be made
/// so ends as one whose segment could not be closed or whose manifest could not be saved.
/// `published` is the output the store is to be left beside, once the run has resolved it.
pub(super) fn settled(
    ctx: &RunContext<'_>,
    stored: StoredTransient,
    published: Option<&Path>,
) -> Result<StoredTransient, CliError> {
    let Err(cause) = stored.rows.store.settled() else {
        return Ok(stored);
    };
    let StoredRows { store, reader, .. } = stored.rows;
    drop(reader);
    Err(match cause {
        Unsettled::Manifest(error) => {
            let failure = store_error(&store.dir, error);
            store.discard();
            failure
        }
        Unsettled::Segment(error) => {
            let source = rspice_core::SimulationError::ResultSink(sink_stop(error));
            let free = free_space(&store.dir);
            unclosed_run(ctx, store, source, &free, published)
        }
    })
}

/// A new store for a run, under a private name beside its output, as durable as `kept` once the
/// run keeps it.
fn create_store(ctx: &RunContext<'_>, kept: Durability) -> Result<OpenStore, CliError> {
    let store = RunStore::create(
        ctx.output
            .as_deref()
            .filter(|_| !super::stdout_table(ctx.args)),
        !ctx.args.no_store,
    )?;
    let segment = store.dir.join(StoreDir::segment_name(0));
    let io = match SegmentFile::create(&segment, store.fate, kept) {
        Ok(io) => io,
        Err(error) => {
            store.discard();
            return Err(CliError::output_error(&segment, error));
        }
    };
    let free = free_space(&store.dir);
    let guard = disk_guard(&free, &store.dir);
    Ok(OpenStore {
        store,
        sink: StoreSink::new(WatchedIo::new(io, free.clone()).with_guard(guard)),
        free,
    })
}

/// The store beside a resumed run's output, reopened to take the run's rows after the
/// checkpoint's, when it holds the run `checkpoint` continues. Another run's store there is left
/// for the run's own store to replace, with a note. A store another run is writing or publishing
/// over now, a store whose manifest cannot be read, and the run's own store that cannot be
/// reopened are refused, never replaced: each may hold the run's earlier rows.
fn reopen_beside_output(
    ctx: &RunContext<'_>,
    checkpoint: &TransientCheckpoint,
) -> Result<Option<OpenStore>, CliError> {
    let Some(output) = ctx.next_output_path("tran") else {
        return Ok(None);
    };
    let dir = store_path_beside(&output);
    let segment = dir.join(StoreDir::segment_name(0));
    if !segment.is_file() {
        return Ok(None);
    }
    let refuse = |kind: std::io::ErrorKind, why: std::fmt::Arguments<'_>| {
        CliError::output_error(
            &dir,
            std::io::Error::new(
                kind,
                format!(
                    "the resumed transient cannot append to the results store {}: {why}. Its \
                     segment may hold the run's earlier rows, so it is left as it is; pass \
                     --no-store to run without a store",
                    dir.display()
                ),
            ),
        )
    };
    let lock = match StoreLock::try_acquire(&dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            return Err(refuse(
                std::io::ErrorKind::ResourceBusy,
                format_args!("another run is writing it or publishing over it now"),
            ));
        }
        Err(error) => return Err(CliError::output_error(&StoreLock::file_for(&dir), error)),
    };
    let manifest = StoreDir::new(&dir).load_manifest();
    if matches!(manifest, Ok(None)) {
        return Ok(None);
    }
    let note = |why: &dyn std::fmt::Display| {
        crate::observability::diagnostic(
            "results_store_not_resumed",
            None,
            format_args!(
                "Note: the resumed transient writes a new results store in place of {}, which \
                 {why}",
                dir.display()
            ),
        );
    };
    let fingerprint = Some(checkpoint.netlist_fingerprint);
    match manifest {
        Ok(Some(manifest))
            if manifest.members().iter().any(|member| {
                member.index == 0 && member.checkpoint_fingerprint == fingerprint
            }) => {}
        Ok(_) => {
            note(&"is not the store of the run the checkpoint continues");
            return Ok(None);
        }
        Err(error) => {
            return Err(refuse(
                std::io::ErrorKind::InvalidData,
                format_args!("its manifest cannot be read ({error})"),
            ));
        }
    }
    let free = free_space(&dir);
    let reopened = SegmentFile::reopen(&segment)
        .map_err(StoreError::from)
        .and_then(|io| {
            StoreSink::appending(
                WatchedIo::new(io, free.clone()).with_guard(disk_guard(&free, &dir)),
                checkpoint.time,
            )
        });
    match reopened {
        Ok(sink) => Ok(Some(OpenStore {
            store: RunStore {
                dir,
                fate: Fate::Kept,
                in_place: true,
                fingerprint,
                lock,
                publication: None,
                settling: None,
            },
            sink,
            free,
        })),
        Err(StoreError::NoRowAt { .. }) => {
            note(&"has no row at the checkpoint's time");
            Ok(None)
        }
        Err(error) => Err(refuse(
            std::io::ErrorKind::InvalidData,
            format_args!("its segment cannot be reopened ({error})"),
        )),
    }
}

/// The lock on the store `target` beside an output, waited for (with a note) while another run
/// is publishing over it.
fn publication_lock(target: &Path) -> Result<StoreLock, CliError> {
    let failed = |error| CliError::output_error(&StoreLock::file_for(target), error);
    if let Some(own) = StoreLock::held(target) {
        return Ok(own);
    }
    if let Some(lock) = StoreLock::try_acquire(target).map_err(failed)? {
        return Ok(lock);
    }
    crate::observability::diagnostic(
        "results_store_wait",
        None,
        format_args!(
            "Note: waiting for another run to finish publishing its results store to {}",
            target.display()
        ),
    );
    StoreLock::acquire(target).map_err(failed)
}

/// Delete each store in `folder` that a run of a process now gone left under its private name, and
/// the lock file of one it had not made or had already moved: those whose lock any process can
/// take, since a store's writer holds its lock from before it makes it.
fn sweep_left_stores(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let store = name.strip_suffix(".lock").unwrap_or(&name);
        if !(store.starts_with(".rspice-store-") && store.ends_with(".rsr")) {
            continue;
        }
        let dir = folder.join(store);
        // The lock's file goes when the lock is let go of.
        if let Ok(Some(_lock)) = StoreLock::try_acquire(&dir) {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// What each `.FOUR` card on a transient reads of its whole run besides the rows of its window:
/// the card's index among the deck's `.FOUR` cards, and a record per operand in the order the
/// operands resolve.
pub(super) type FourierRecords = Vec<(usize, Vec<FourierRecord>)>;

impl StoredTransient {
    /// Read the run's digital and real event histories from the store into the shell's traces,
    /// once, for what reads them in memory: a read-back, a measurement, a `.FOUR` card, and the
    /// caller of a run it hands back.
    pub(super) fn hold_events(&mut self) -> Result<(), CliError> {
        if !self.rows.events_held {
            fill_event_traces(&self.rows.reader, &mut self.shell)
                .map_err(|error| store_error(&self.rows.store.dir, error))?;
            self.rows.events_held = true;
        }
        Ok(())
    }

    /// Read every row back into the result and complete the outputs that read whole waveforms
    /// (`.FFT`, lead power), after which it equals the in-memory run's.
    pub(super) fn read_back(&mut self, ctx: &RunContext<'_>, tstop: f64) -> Result<(), CliError> {
        // Every row's time and slots, as the columns they fill, against the memory installed.
        if let Some(machine) = rspice_simulation::execution::run_memory::machine_memory()
            && let Some(refusal) = whole_refusal(
                self.rows.rows(),
                u64::try_from(self.rows.targets.len())
                    .unwrap_or(u64::MAX)
                    .saturating_add(1),
                self.rows.held_whole_by,
                machine.installed_bytes,
            )
        {
            return Err(CliError::simulation_error_in(refusal, "Transient"));
        }
        self.hold_events()?;
        // The run's own lead power follows the traces it adopts below, as the whole run's does.
        if let Some((_, base)) = self.rows.lead_power.take() {
            self.shell.device_op_traces.truncate(base);
        }
        let rows = self.rows.rows();
        self.rows.fill(&mut self.shell, 0, rows)?;
        let parameters = std::mem::take(&mut self.rows.parameters);
        for (slot, &target) in self.rows.targets.iter().enumerate() {
            let SlotTarget::Parameter(index) = target else {
                continue;
            };
            let values = usize::try_from(rows)
                .map_err(|_| CliError::InternalError {
                    message: "a transient store holds more rows than this host can address"
                        .to_owned(),
                })
                .and_then(|count| {
                    self.rows
                        .reader
                        .read_slot(slot, 0, count)
                        .map_err(|error| store_error(&self.rows.store.dir, error))
                })?;
            let (device, parameter) = &parameters[index];
            self.shell
                .adopt_instance_parameter(device, parameter, values);
        }
        self.rows.parameters = parameters;
        ctx.engine
            .finish_transient_from_rows_with_history(
                ctx.netlist,
                &mut self.shell,
                tstop,
                self.rows.fft_prefix.as_ref(),
                &crate::abort::ProcessAbort,
            )
            .map_err(|source| CliError::CoreSimulationError {
                source,
                analysis: Some("Transient".to_string()),
            })
    }

    /// How the outputs can read this run straight from its store, or `None` when they need it in
    /// memory.
    ///
    /// They can when the deck asserts nothing and checks no `.VEC` file's expected outputs,
    /// whatever its output (a typed document's step sizes, device traces and store traces are
    /// columns of the store too, and it carries no lead power; a `.PRINT TRAN` card's Xyce
    /// `.prn` table is laid out from the store too, and an output schedule's rows are projected
    /// from the store's as they are read); when
    /// every output signal is one of the store's columns, value for value, or a column sampled
    /// from an event trace (`D(node)`, `E(node)`); and when its `.MEASURE TRAN` and `TRAN_CONT`
    /// statements, if any, read only the store's columns in forms measured in passes over the
    /// rows. The signals are checked by projecting the first chunk exactly as the whole run would be,
    /// and the statements by planning them against the same chunk; they are then measured from
    /// the store. Lead power is derived from each span of rows as it is read, and the `.FFT`
    /// spectra are taken in a pass over the rows ([`Self::fft_spectra`]).
    pub(super) fn stream_plan(
        &mut self,
        ctx: &RunContext<'_>,
        tstart: f64,
        tstop: f64,
    ) -> Result<Option<StreamPlan>, CliError> {
        let netlist = ctx.netlist;
        let rows = self.rows.rows();
        let parameters = !self.rows.parameters.is_empty();
        self.rows.held_whole_by = if parameters {
            Some(WholeCause::InstanceParameters)
        } else if !netlist.assertions.is_empty() {
            Some(WholeCause::Assertions)
        } else if !netlist.vector_files.is_empty() {
            Some(WholeCause::VectorChecks)
        } else {
            None
        };
        let whole = if parameters {
            Some("it saves instance parameters")
        } else if !netlist.assertions.is_empty() {
            Some("it has .ASSERT cards")
        } else if !netlist.vector_files.is_empty() {
            Some("it has .VEC cards")
        } else if rows == 0 {
            Some("it has no rows")
        } else if !(tstart.is_finite() && tstart >= 0.0) {
            Some("its start time is not a finite non-negative time")
        } else {
            None
        };
        if let Some(why) = whole {
            log::debug!("the transient is read back whole: {why}");
            return Ok(None);
        }
        if !self.rows.derive_lead_power(netlist, &self.shell) {
            log::debug!("the transient is read back whole: its lead power does not resolve");
            return Ok(None);
        }
        // A typed document also carries the step sizes and every device and store trace, each
        // read from its own column of the store; the lead power derived from the rows is not one.
        if ctx.output.is_some() && matches!(ctx.format, OutputFormat::Json) {
            let why = if self.rows.lead_power.is_some() {
                Some("its JSON carries lead power, which its store does not hold")
            } else if self.rows.json_slots(&self.shell).is_none() {
                Some("its JSON reads a column its store does not hold")
            } else {
                None
            };
            if let Some(why) = why {
                log::debug!("the transient is read back whole: {why}");
                return Ok(None);
            }
        }
        let probe_rows = self
            .rows
            .reader
            .chunk_spans()
            .next()
            .map_or(0, |span| span.1);
        self.rows.fill(&mut self.shell, 0, probe_rows as u64)?;
        // A column sampled from an event trace reads the run's event histories; an event dump
        // writes no table, so it reads them alone.
        let event_dump = ctx.output.is_some() && matches!(ctx.format, OutputFormat::Vcd);
        let events = if event_dump
            || !self.shell.digital_traces.is_empty()
            || !self.shell.real_traces.is_empty()
        {
            Some(self.rows.events(&self.shell)?)
        } else {
            None
        };
        let plan = probe_plan(ctx, &self.shell, &self.rows.targets, events.as_ref());
        drop(events);
        let plan = plan.and_then(|plan| {
            let Some(mut plan) = plan else {
                return Ok(None);
            };
            if plan
                .columns
                .iter()
                .any(|column| matches!(column, Column::Derived(_)))
            {
                if rspice_core::analysis::tran_print_operands_read_digital_nodes(netlist) {
                    self.hold_events()?;
                }
                // An event dump writes no rows; a table or a `.prn` file reads them staged.
                let stage = !event_dump
                    && (ctx.output.is_some()
                        || super::xyce_files::prints(ctx, OutputAnalysisKind::Tran));
                let Some(derived) = self.derive(ctx, &plan, stage)? else {
                    return Ok(None);
                };
                plan.derived = Some(derived);
            }
            if event_dump {
                plan.columns.clear();
            }
            // Planned against the first rows, before the `.MEASURE TRAN` passes change them, and
            // measured after those, which may read the run back whole instead.
            let continuous = if has_continuous(netlist) {
                let limits = ctx.transient_limits();
                let Some(stream) = self.plan_continuous(ctx, &limits, continuous_failed)? else {
                    log::debug!("the transient's .MEASURE TRAN_CONT statements read it back whole");
                    return Ok(None);
                };
                Some(stream)
            } else {
                None
            };
            let measures = netlist
                .measurements
                .iter()
                .any(|statement| statement.analysis.eq_ignore_ascii_case("TRAN"));
            if measures {
                self.hold_events()?;
                let Some(measurements) = self.measure(ctx)? else {
                    log::debug!("the transient's .MEASURE TRAN statements read it back whole");
                    return Ok(None);
                };
                log::debug!(
                    "the transient's {} .MEASURE TRAN statements were measured from its store",
                    measurements.len()
                );
                plan.measurements = Some(measurements);
            }
            if let Some(stream) = continuous {
                plan.continuous = Some(self.measure_continuous(stream, continuous_failed)?);
            }
            if !netlist.fft_analyses.is_empty() {
                let Some(spectra) = self.fft_spectra(ctx, tstop)? else {
                    log::debug!("the transient is read back whole: its .FFT spectra read it whole");
                    return Ok(None);
                };
                self.shell.fft_results = spectra;
            }
            Ok(Some(plan))
        });
        self.rows.clear(&mut self.shell);
        plan
    }

    /// Evaluate `plan`'s derived columns over every chunk of the store exactly as the whole
    /// run's projection evaluates them, the chunk's rows in the shell, and stage their values
    /// in a file for the outputs that write them when `stage` is set. `None` when the run is
    /// read back whole for them instead, which then reports or writes them as it does: a
    /// chunk's projection fails or names other columns than the first chunk's, a derived value
    /// is not finite, or the staged file cannot be written.
    fn derive(
        &mut self,
        ctx: &RunContext<'_>,
        plan: &StreamPlan,
        stage: bool,
    ) -> Result<Option<DerivedColumns>, CliError> {
        let abort = &crate::abort::ProcessAbort;
        let signals = plan
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| matches!(column, Column::Derived(_)))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let whole = |why: &dyn std::fmt::Display| {
            log::debug!("the transient is read back whole: {why}");
            Ok(None)
        };
        let mut derived = DerivedColumns {
            path: stage.then(|| {
                std::env::temp_dir().join(format!(
                    ".rspice-derived-{}-{}",
                    std::process::id(),
                    NEXT_STORE.fetch_add(1, Ordering::Relaxed)
                ))
            }),
            offsets: Vec::new(),
        };
        let mut out = match &derived.path {
            Some(path) => match std::fs::File::create(path) {
                Ok(file) => Some(std::io::BufWriter::new(file)),
                Err(error) => return whole(&format_args!("its derived columns: {error}")),
            },
            None => None,
        };
        let spans = self.rows.reader.chunk_spans().collect::<Vec<_>>();
        let mut offset = 0_u64;
        let mut bytes = Vec::new();
        let modules = ctx.engine.module_variable_units();
        for &(first, count) in &spans {
            self.rows.fill(&mut self.shell, first, count as u64)?;
            let chunk = match crate::commands::run_signals::transient_export_signals(
                ctx.netlist,
                &modules,
                &self.shell,
                ctx.transient_limits(),
                abort,
            ) {
                Ok(chunk) => chunk,
                Err(rspice_core::SimulationError::Aborted) => {
                    return Err(super::cancellation_cli_error(ctx.args.timeout));
                }
                Err(_) => return whole(&"a chunk of its signals does not project"),
            };
            if chunk.len() != plan.signals.len()
                || chunk
                    .iter()
                    .zip(&plan.signals)
                    .any(|(chunk, signal)| chunk.display_name != signal.display_name)
            {
                return whole(&"a chunk of its signals projects other columns");
            }
            derived.offsets.push(offset);
            for &index in &signals {
                let values = &chunk[index].values;
                if values.len() != count {
                    return whole(&"a chunk of its signals projects other rows");
                }
                if values.iter().any(|value| !value.is_finite()) {
                    return whole(&format_args!(
                        "{} has a value that is not finite",
                        chunk[index].display_name
                    ));
                }
                if let Some(out) = &mut out {
                    bytes.clear();
                    for value in values {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                    if let Err(error) = std::io::Write::write_all(out, &bytes) {
                        return whole(&format_args!("its derived columns: {error}"));
                    }
                }
                offset += (count * std::mem::size_of::<f64>()) as u64;
            }
        }
        if let Some(Err(error)) = out.map(|mut out| std::io::Write::flush(&mut out)) {
            return whole(&format_args!("its derived columns: {error}"));
        }
        Ok(Some(derived))
    }

    /// The deck's `.MEASURE TRAN` results, measured in passes over the store's rows (after one
    /// over their axis), planned with the first chunk's rows in the shell; `None` when a
    /// statement needs the run in memory.
    fn measure(&mut self, ctx: &RunContext<'_>) -> Result<Option<Vec<MeasureResult>>, CliError> {
        measure_stored(
            &self.rows.reader,
            &self.rows.targets,
            &mut self.shell,
            ctx.netlist,
            ctx.engine.config().resource_limits,
            &self.rows.store.dir,
            |shell| self.rows.record_lead_power(shell),
        )
    }

    /// The deck's `.MEASURE TRAN_CONT` statements planned with the first chunk's rows in the
    /// shell and budgeted by `limits`; `None` when a statement needs the run in memory. An
    /// evaluation that fails is reported through `failed`, as the route measuring them labels it.
    fn plan_continuous(
        &self,
        ctx: &RunContext<'_>,
        limits: &rspice_core::ResourceLimits,
        failed: fn(rspice_core::SimulationError) -> CliError,
    ) -> Result<Option<TranContinuousStream>, CliError> {
        let columns = self
            .rows
            .targets
            .iter()
            .map(|&target| stream_column(&self.shell, target))
            .collect::<Vec<_>>();
        TranContinuousStream::plan(
            ctx.netlist,
            &self.shell,
            &columns,
            limits,
            &crate::abort::ProcessAbort,
        )
        .map_err(failed)
    }

    /// `stream`'s results, measured in one pass over the store's rows after one over their
    /// axis; an evaluation that fails is reported through `failed`.
    fn measure_continuous(
        &mut self,
        mut stream: TranContinuousStream,
        failed: fn(rspice_core::SimulationError) -> CliError,
    ) -> Result<Vec<ContinuousMeasureResult>, CliError> {
        let abort = &crate::abort::ProcessAbort;
        let rows = &mut self.rows;
        let chunks = rows.reader.chunk_spans().count();
        let dir = rows.store.dir.clone();
        let read = |error| store_error(&dir, error);
        let mut x = Vec::new();
        for chunk in 0..chunks {
            if abort.is_aborted() {
                return Err(failed(rspice_core::SimulationError::Aborted));
            }
            rows.reader.read_chunk_x(chunk, &mut x).map_err(read)?;
            stream.axis(&x);
        }
        let slots = stream.columns().to_vec();
        let mut values = vec![Vec::new(); slots.len()];
        for chunk in 0..chunks {
            if abort.is_aborted() {
                return Err(failed(rspice_core::SimulationError::Aborted));
            }
            rows.reader.read_chunk_x(chunk, &mut x).map_err(read)?;
            for (&slot, values) in slots.iter().zip(&mut values) {
                rows.reader
                    .read_chunk_slot(chunk, slot, values)
                    .map_err(read)?;
            }
            let columns = values.iter().map(Vec::as_slice).collect::<Vec<_>>();
            stream.rows(&x, &columns);
        }
        let measured = stream.finish().map_err(failed)?;
        log::debug!(
            "the transient's {} .MEASURE TRAN_CONT statements were measured from its store",
            measured.len()
        );
        Ok(measured)
    }

    /// The deck's `.FFT` spectra, taken in one pass over the store: each chunk's rows in the
    /// shell, every card's operand is evaluated over them and sampled onto the card's uniform
    /// record. They equal the spectra of the run read back whole. `None` when that one is
    /// needed, which then reports what the whole run does: the run has impulses a spectrum adds,
    /// an operand reads other rows (`sdt`), or a card or a chunk's evaluation fails.
    fn fft_spectra(
        &mut self,
        ctx: &RunContext<'_>,
        tstop: f64,
    ) -> Result<Option<Vec<TransientFftResult>>, CliError> {
        let netlist = ctx.netlist;
        let abort = &crate::abort::ProcessAbort;
        let dir = self.rows.store.dir.clone();
        let first = self
            .rows
            .reader
            .read_x(0, 1)
            .map_err(|error| store_error(&dir, error))?;
        let (Some(&first), Some(last)) = (first.first(), self.rows.last_time()?) else {
            return Ok(None);
        };
        let cancelled = || super::cancellation_cli_error(ctx.args.timeout);
        let mut stream = match ctx.engine.transient_fft_stream_with_history(
            netlist,
            &self.shell,
            tstop,
            (first, last),
            self.rows.fft_prefix.as_ref(),
        ) {
            Ok(Some(stream)) => stream,
            Err(rspice_core::SimulationError::Aborted) => return Err(cancelled()),
            Ok(None) | Err(_) => return Ok(None),
        };
        let spans = self.rows.reader.chunk_spans().collect::<Vec<_>>();
        for (first, count) in spans {
            self.rows.fill(&mut self.shell, first, count as u64)?;
            match stream.rows(netlist, &self.shell, abort) {
                Ok(()) => {}
                Err(rspice_core::SimulationError::Aborted) => return Err(cancelled()),
                Err(_) => {
                    self.rows.clear(&mut self.shell);
                    return Ok(None);
                }
            }
        }
        self.rows.clear(&mut self.shell);
        match stream.finish(netlist, abort) {
            Ok(spectra) => Ok(Some(spectra)),
            Err(rspice_core::SimulationError::Aborted) => Err(cancelled()),
            Err(_) => Ok(None),
        }
    }

    /// Leave in the shell only the rows this transient's `.FOUR` cards read, the ones around the
    /// union of their windows, and return what their operands read of the rest. One pass over
    /// the store evaluates every operand chunk by chunk into its record; a second fills the
    /// rows. With no record that has a window, the shell holds the first two rows, enough for
    /// each card to report its refusal as the whole run would.
    ///
    /// Reads every row back instead, as [`Self::read_back`] does, and returns `None`, when an
    /// operand's chunk is not its share of the whole run: the run has impulses a spectrum counts,
    /// an operand reads other rows (`sdt`), or a chunk's evaluation fails, which the whole run
    /// then reports.
    pub(super) fn fourier_window(
        &mut self,
        ctx: &RunContext<'_>,
        tstop: f64,
    ) -> Result<Option<FourierRecords>, CliError> {
        let netlist = ctx.netlist;
        let abort = &crate::abort::ProcessAbort;
        self.hold_events()?;
        let indices = ctx.fourier_cards_for_current_transient()?;
        let mut whole = self.shell.voltage_impulses.is_some()
            || self.shell.current_impulses.is_some()
            || indices.iter().any(|&index| {
                rspice_core::analysis::tran_four_operands_read_other_rows(netlist, index)
            });
        let mut cards: FourierRecords = indices
            .into_iter()
            .map(|index| (index, Vec::new()))
            .collect();
        let spans = self.rows.reader.chunk_spans().collect::<Vec<_>>();
        'chunks: for &(first, count) in spans.iter().take_while(|_| !whole) {
            self.rows.fill(&mut self.shell, first, count as u64)?;
            for (index, records) in &mut cards {
                let columns =
                    match rspice_core::analysis::evaluate_tran_four_output_requests_with_abort(
                        netlist,
                        &self.shell,
                        *index,
                        ctx.transient_limits(),
                        abort,
                    ) {
                        Ok(columns) => columns,
                        Err(rspice_core::SimulationError::Aborted) => {
                            return Err(super::cancellation_cli_error(ctx.args.timeout));
                        }
                        Err(_) => {
                            whole = true;
                            break 'chunks;
                        }
                    };
                if records.is_empty() {
                    records.resize_with(columns.len(), FourierRecord::new);
                }
                if records.len() != columns.len() {
                    whole = true;
                    break 'chunks;
                }
                for (record, (_, _, values)) in records.iter_mut().zip(&columns) {
                    record.push(&self.shell.time, values);
                }
            }
        }
        if whole {
            self.read_back(ctx, tstop)?;
            return Ok(None);
        }
        let method = FourierMethod::for_dialect(netlist.parse_dialect());
        let fourier_cards = netlist
            .analyses
            .iter()
            .filter(|card| matches!(card, AnalysisCommand::Four { .. }))
            .collect::<Vec<_>>();
        let mut window: Option<(f64, f64)> = None;
        for (index, records) in &cards {
            let Some(config) = fourier_cards
                .get(*index)
                .and_then(|card| FourierConfig::try_from(*card).ok())
            else {
                continue;
            };
            let analysis = FourierAnalysis::new(config.with_method(method));
            for record in records {
                if let Ok((start, stop)) = analysis.record_window(record) {
                    window = Some(window.map_or((start, stop), |(low, high)| {
                        (low.min(start), high.max(stop))
                    }));
                }
            }
        }
        let rows = self.rows.rows();
        let (first, count) = match window {
            // A record with a window has finite, increasing times, so each chunk's share of
            // the rows before the window's start, and through its stop, adds up to the run's.
            Some((start, stop)) => {
                let (mut before, mut through) = (0_u64, 0_u64);
                let mut x = Vec::new();
                for chunk in 0..spans.len() {
                    self.rows
                        .reader
                        .read_chunk_x(chunk, &mut x)
                        .map_err(|error| store_error(&self.rows.store.dir, error))?;
                    before += x.partition_point(|&time| time < start) as u64;
                    through += x.partition_point(|&time| time <= stop) as u64;
                }
                let first = before.saturating_sub(1);
                let last = through.min(rows.saturating_sub(1));
                (first, last.saturating_sub(first) + 1)
            }
            None => (0, rows.min(2)),
        };
        self.rows.fill(&mut self.shell, first, count)?;
        Ok(Some(cards))
    }

    /// The deck's post-processing products measured from the store, equal to the ones
    /// [`rspice_core::engine::evaluate_transient_post_results`] evaluates on the run read back:
    /// its `.FOUR` spectra from the rows around their windows, then its `.MEASURE TRAN`
    /// statements in passes over the rows.
    ///
    /// Reads every row back instead, as [`Self::read_back`] does, and returns `None`, when a
    /// product needs the run in memory: a `.FFT` card, lead power, an instance parameter, a
    /// continuous measurement, an assertion, a `.VEC` check, a statement measured only whole, or
    /// a `.FOUR` card that only the whole run evaluates or that another transient owns.
    pub(super) fn post_results(
        &mut self,
        ctx: &RunContext<'_>,
        tstop: f64,
    ) -> Result<Option<TransientPostResults>, CliError> {
        let netlist = ctx.netlist;
        let abort = &crate::abort::ProcessAbort;
        let failed = |source| CliError::CoreSimulationError {
            source,
            analysis: Some("Transient".to_string()),
        };
        let in_passes = self.rows.rows() > 0
            && self.rows.parameters.is_empty()
            && ctx.engine.transient_rows_are_whole(netlist, &self.shell)
            && netlist.assertions.is_empty()
            && netlist.vector_files.is_empty();
        if !in_passes {
            self.read_back(ctx, tstop)?;
            return Ok(None);
        }
        self.hold_events()?;
        let cards = netlist
            .analyses
            .iter()
            .filter(|card| matches!(card, AnalysisCommand::Four { .. }))
            .collect::<Vec<_>>();
        let fourier = if cards.is_empty() {
            Vec::new()
        } else {
            let every_card =
                ctx.fourier_cards_for_current_transient()? == (0..cards.len()).collect::<Vec<_>>();
            let records = if every_card {
                self.fourier_window(ctx, tstop)?
            } else {
                self.read_back(ctx, tstop)?;
                None
            };
            let Some(records) = records else {
                return Ok(None);
            };
            match self.fourier_spectra(ctx, &cards, &records)? {
                Some(fourier) => fourier,
                None => {
                    self.read_back(ctx, tstop)?;
                    return Ok(None);
                }
            }
        };
        let measurements = if netlist
            .measurements
            .iter()
            .any(|statement| statement.analysis.eq_ignore_ascii_case("TRAN"))
        {
            let probe_rows = self
                .rows
                .reader
                .chunk_spans()
                .next()
                .map_or(0, |span| span.1);
            self.rows.fill(&mut self.shell, 0, probe_rows as u64)?;
            let measured = self.measure(ctx);
            self.rows.clear(&mut self.shell);
            match measured? {
                Some(measurements) => measurements,
                None => {
                    self.read_back(ctx, tstop)?;
                    return Ok(None);
                }
            }
        } else {
            Vec::new()
        };
        let limits = ctx.engine.config().resource_limits;
        let continuous_measurements = if has_continuous(netlist) {
            let probe_rows = self
                .rows
                .reader
                .chunk_spans()
                .next()
                .map_or(0, |span| span.1);
            self.rows.fill(&mut self.shell, 0, probe_rows as u64)?;
            // Labelled as the run read back whole labels its post-processing: a compression
            // evaluates these with the transient, under the engine's limits.
            let planned = self.plan_continuous(ctx, &limits, failed);
            self.rows.clear(&mut self.shell);
            match planned? {
                Some(stream) => self.measure_continuous(stream, failed)?,
                None => {
                    self.read_back(ctx, tstop)?;
                    return Ok(None);
                }
            }
        } else {
            Vec::new()
        };
        // With no assertions, these read no rows.
        let assertions =
            rspice_core::analysis::evaluate_tran_assertions(netlist, &self.shell, abort)
                .map_err(failed)?;
        Ok(Some(TransientPostResults {
            fft: self.shell.fft_results.clone(),
            fourier,
            measurements,
            continuous_measurements,
            assertions,
        }))
    }

    /// Each `.FOUR` card's spectra, analysed from the records [`Self::fourier_window`] took and
    /// the rows it left in the shell, as
    /// [`rspice_core::engine::evaluate_transient_fourier_results`] analyses the run read back;
    /// `None` when a card or an operand fails, which the run read back then reports.
    fn fourier_spectra(
        &self,
        ctx: &RunContext<'_>,
        cards: &[&AnalysisCommand],
        records: &FourierRecords,
    ) -> Result<Option<Vec<TransientFourierResult>>, CliError> {
        let netlist = ctx.netlist;
        let abort = &crate::abort::ProcessAbort;
        let limits = ctx.engine.config().resource_limits;
        let method = FourierMethod::for_dialect(netlist.parse_dialect());
        let mut spectra = Vec::new();
        for (card_index, &card) in cards.iter().enumerate() {
            let &AnalysisCommand::Four {
                fundamental,
                num_harmonics,
                ..
            } = card
            else {
                return Ok(None);
            };
            let Some(config) = (fundamental.is_finite() && fundamental > 0.0 && num_harmonics > 0)
                .then(|| FourierConfig::try_from(card).ok())
                .flatten()
            else {
                return Ok(None);
            };
            let columns = match rspice_core::analysis::evaluate_tran_four_output_requests_with_abort(
                netlist,
                &self.shell,
                card_index,
                limits,
                abort,
            ) {
                Ok(columns) => columns,
                Err(rspice_core::SimulationError::Aborted) => {
                    return Err(super::cancellation_cli_error(ctx.args.timeout));
                }
                Err(_) => return Ok(None),
            };
            let Some(card_records) = records
                .iter()
                .find(|(index, _)| *index == card_index)
                .map(|(_, records)| records)
                .filter(|records| records.len() == columns.len())
            else {
                return Ok(None);
            };
            let analysis = FourierAnalysis::new(config.with_method(method));
            for ((output, physical_type, waveform), record) in columns.into_iter().zip(card_records)
            {
                let spectrum = match analysis.analyze_transient_record_with_abort(
                    record,
                    &self.shell,
                    &waveform,
                    abort,
                ) {
                    Ok(spectrum) => spectrum,
                    Err(FourierError::Aborted) => {
                        return Err(super::cancellation_cli_error(ctx.args.timeout));
                    }
                    Err(_) => return Ok(None),
                };
                spectra.push(TransientFourierResult {
                    card_index,
                    output,
                    physical_type,
                    fundamental,
                    harmonic_count: num_harmonics,
                    spectrum,
                });
            }
        }
        Ok(Some(spectra))
    }
}

/// Measure the accepted rows of a verified transient without materializing its waveform
/// table. The caller supplies the first chunk and any live-only projections (lead power).
pub(crate) fn measure_stored(
    reader: &SegmentReader<FileIo>,
    targets: &[SlotTarget],
    shell: &mut TransientResult,
    netlist: &rspice_core::Netlist,
    limits: rspice_core::ResourceLimits,
    dir: &Path,
    after_fill: impl Fn(&mut TransientResult),
) -> Result<Option<Vec<MeasureResult>>, CliError> {
    let failed = |source| CliError::CoreSimulationError {
        source,
        analysis: Some("Transient measurement projection".to_string()),
    };
    let abort = &crate::abort::ProcessAbort;
    let columns = targets
        .iter()
        .map(|&target| match target {
            SlotTarget::Store(index) => shell
                .store_traces
                .get(index)
                .map(|trace| trace.values.as_slice()),
            _ => stream_column(shell, target),
        })
        .collect::<Vec<_>>();
    let Some(mut stream) =
        TranMeasureStream::plan_with_limits(netlist, shell, &columns, limits, abort)
            .map_err(failed)?
    else {
        return Ok(None);
    };
    let spans = reader.chunk_spans().collect::<Vec<_>>();
    let chunks = spans.len();
    let read = |error| store_error(dir, error);
    let mut x = Vec::new();
    for chunk in 0..chunks {
        if abort.is_aborted() {
            return Err(failed(rspice_core::SimulationError::Aborted));
        }
        reader.read_chunk_x(chunk, &mut x).map_err(read)?;
        stream.axis(&x);
    }
    let slots = stream.columns().to_vec();
    let mut values = vec![Vec::new(); slots.len()];
    loop {
        for (chunk, &(first, count)) in spans.iter().enumerate() {
            if abort.is_aborted() {
                return Err(failed(rspice_core::SimulationError::Aborted));
            }
            reader.read_chunk_x(chunk, &mut x).map_err(read)?;
            for (&slot, values) in slots.iter().zip(&mut values) {
                reader.read_chunk_slot(chunk, slot, values).map_err(read)?;
            }
            // An expression, a differential voltage or an alias is derived from the
            // chunk's rows of every column.
            if stream.derives() {
                fill_rows(reader, targets, shell, first, count).map_err(read)?;
                after_fill(shell);
                if !stream.derive(netlist, shell, abort).map_err(failed)? {
                    return Ok(None);
                }
            }
            let columns = values.iter().map(Vec::as_slice).collect::<Vec<_>>();
            stream.rows(&x, &columns);
        }
        if !stream.next_pass() {
            break;
        }
    }
    fill_span(reader, targets, shell).map_err(read)?;
    after_fill(shell);
    stream.finish(netlist, shell, abort).map_err(failed)
}

/// The result column a slot's values fill, as an output reads it; `None` for one an output
/// reads only from a run read back.
fn stream_column(shell: &TransientResult, target: SlotTarget) -> Option<&[f64]> {
    match target {
        SlotTarget::Voltage(node) => shell.voltages.get(node).map(Vec::as_slice),
        SlotTarget::Current(branch) => shell.branch_currents.get(branch).map(Vec::as_slice),
        SlotTarget::DeviceOp(index) => shell
            .device_op_traces
            .get(index)
            .map(|trace| trace.values.as_slice()),
        SlotTarget::Parameter(_) | SlotTarget::StepSize | SlotTarget::Store(_) => None,
    }
}

/// A stored run on its way to its outputs.
pub(super) struct StoredOutput<'s> {
    pub(super) rows: &'s mut StoredRows,
    /// How the outputs read the rows from the store; `None` when they were read back.
    pub(super) plan: Option<&'s StreamPlan>,
    /// The output the run was published to, which its store is left beside.
    pub(super) published: Option<PathBuf>,
}

/// A results store a run left, for the run summary.
#[derive(Debug, Clone)]
pub(crate) struct StoreRecord {
    pub(crate) path: PathBuf,
    pub(crate) rows: u64,
    pub(crate) events: u64,
    pub(crate) bytes: u64,
    pub(crate) digest: Option<String>,
    /// Why the run stopped before completing, for a store a stopped run left.
    pub(crate) stopped: Option<StoppedRecord>,
}

/// Where a run stopped and what it kept.
#[derive(Debug, Clone)]
pub(crate) struct StoppedRecord {
    pub(crate) reason: &'static str,
    pub(crate) at_x: Option<f64>,
    pub(crate) rows_kept: u64,
    pub(crate) bytes_kept: u64,
}

fn remember(record: StoreRecord) {
    STORES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(record);
}

/// Every store the runs of this process left, in the order they finished.
static STORES: std::sync::Mutex<Vec<StoreRecord>> = std::sync::Mutex::new(Vec::new());

/// Leave `rows`' store beside `output` when `keep`, else delete it, and remember a store left.
/// A run its storage stopped ends here as stopped, its outputs written for what it kept.
pub(super) fn record_store(
    mut rows: StoredRows,
    output: Option<&Path>,
    keep: bool,
) -> Result<(), CliError> {
    let receipt = rows.receipt();
    if rows.stopped.is_some() {
        let at = rows.last_time()?;
        let free = free_space(&rows.store.dir)();
        // A store that kept no row is not left behind.
        let kept_at = rows.publish(output, keep && receipt.rows > 0)?;
        return Err(storage_full(at, receipt, kept_at, free));
    }
    if let Some(path) = rows.publish(output, keep)? {
        let record = StoreRecord {
            path,
            rows: receipt.rows,
            events: receipt.events,
            bytes: receipt.bytes,
            digest: receipt.digest.map(hex),
            stopped: None,
        };
        remember(record);
    }
    Ok(())
}

/// The stop of a run that completed but whose outputs filled the disk as they were written: its
/// store, which holds every row, is left beside `output`.
pub(super) fn output_filled(
    mut rows: StoredRows,
    output: Option<&Path>,
    error: &CliError,
) -> CliError {
    let receipt = rows.receipt();
    let at = match rows.last_time() {
        Ok(at) => at,
        Err(failure) => return failure,
    };
    let free = free_space(&rows.store.dir)();
    let kept_at = match rows.publish(output, true) {
        Ok(path) => path,
        Err(failure) => return failure,
    };
    let message = format!(
        "the transient completed to t = {}, but writing its output filled the disk ({error}); \
         all {} points are kept ({} bytes){}{}",
        at.map_or_else(|| "0 s".to_owned(), crate::console::si_seconds),
        receipt.rows,
        receipt.bytes,
        kept_at
            .as_ref()
            .map_or_else(String::new, |path| format!(" in {}", path.display())),
        free.map_or_else(String::new, |free| format!("; {free} bytes free")),
    );
    if let Some(path) = &kept_at {
        remember(StoreRecord {
            path: path.clone(),
            rows: receipt.rows,
            events: receipt.events,
            bytes: receipt.bytes,
            digest: receipt.digest.map(hex),
            stopped: Some(StoppedRecord {
                reason: "output_disk_full",
                at_x: at,
                rows_kept: receipt.rows,
                bytes_kept: receipt.bytes,
            }),
        });
    }
    CliError::StorageFull {
        message,
        store: kept_at,
    }
}

/// A store digest as the run summary writes it.
fn hex(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The stores this process's runs left, by path. A store an abandoned axis set took with it is
/// not one of them.
pub(crate) fn stores_left() -> Vec<StoreRecord> {
    let mut stores: Vec<StoreRecord> = STORES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|record| super::campaign::owns(&record.path) && record.path.is_dir())
        .cloned()
        .collect();
    stores.sort_by(|a, b| a.path.cmp(&b.path));
    stores
}

/// The output signals of a streamed run and the store slot each one reads.
/// Where a transient's outputs read its event histories.
pub(super) enum RunEvents<'r> {
    /// The traces' own points.
    Held(HeldEvents<'r>),
    /// The run's store, a frame at a time.
    Stored(Box<StoreEvents<FileIo>>),
}

impl EventSource for RunEvents<'_> {
    fn digital(&self, index: usize) -> EventPoints<'_, DigitalValue> {
        match self {
            Self::Held(events) => events.digital(index),
            Self::Stored(events) => events.digital(index),
        }
    }

    fn real(&self, index: usize) -> EventPoints<'_, f64> {
        match self {
            Self::Held(events) => events.real(index),
            Self::Stored(events) => events.real(index),
        }
    }

    fn digital_count(&self, index: usize) -> usize {
        match self {
            Self::Held(events) => events.digital_count(index),
            Self::Stored(events) => events.digital_count(index),
        }
    }

    fn real_count(&self, index: usize) -> usize {
        match self {
            Self::Held(events) => events.real_count(index),
            Self::Stored(events) => events.real_count(index),
        }
    }
}

pub(super) struct StreamPlan {
    /// Named and typed as the in-memory projection names them, without samples.
    pub(super) signals: Vec<ScalarSignal>,
    /// Where each signal's values come from; none for an event dump, which reads no rows.
    columns: Vec<Column>,
    /// The deck's `.MEASURE TRAN` results, measured from the store; `None` when it has none.
    pub(super) measurements: Option<Vec<MeasureResult>>,
    /// The deck's `.MEASURE TRAN_CONT` results, measured from the store; `None` when it has
    /// none.
    pub(super) continuous: Option<Vec<ContinuousMeasureResult>>,
    /// The derived columns' values, when a column is one.
    derived: Option<DerivedColumns>,
}

/// The values of a plan's derived columns, evaluated chunk by chunk from the store's columns
/// and staged, when an output writes them, in a file in the system's temporary directory:
/// chunk after chunk, each chunk's values one derived column after another. The file goes when
/// this does.
pub(crate) struct DerivedColumns {
    path: Option<PathBuf>,
    /// Where each chunk's values start in the file.
    offsets: Vec<u64>,
}

impl Drop for DerivedColumns {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl StreamPlan {
    /// Where each output signal's values come from.
    pub(super) fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Whether a column is sampled from an event trace, so that reading the rows reads the
    /// run's event histories too.
    pub(super) fn reads_events(&self) -> bool {
        self.columns
            .iter()
            .any(|column| matches!(column, Column::Digital(_) | Column::Real(_)))
    }
}

/// Where one output column's values come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Column {
    /// A value slot of the store.
    Slot(usize),
    /// The digital event trace at this index among the result's, sampled onto the rows as its
    /// `D(node)` column.
    Digital(usize),
    /// The real event trace at this index among the result's, sampled as its `E(node)` column.
    Real(usize),
    /// The derived column at this index among the plan's, which the projection evaluates from
    /// the store's columns row by row: a printed expression, or a voltage between two nodes.
    Derived(usize),
}

/// Project the probe rows in `shell` and keep the plan only when [`plan_columns`] finds every
/// projected signal's values. A deck's `.PRINT TRAN` columns are derived from the store's when
/// none reads rows other than its own.
fn probe_plan(
    ctx: &RunContext<'_>,
    shell: &TransientResult,
    targets: &[SlotTarget],
    events: Option<&RunEvents<'_>>,
) -> Result<Option<StreamPlan>, CliError> {
    let Ok(mut signals) = crate::commands::run_signals::transient_export_signals(
        ctx.netlist,
        &ctx.engine.module_variable_units(),
        shell,
        ctx.transient_limits(),
        &crate::abort::ProcessAbort,
    ) else {
        // The run read back whole reports the same failure the in-memory run would.
        log::debug!("the transient is read back whole: its signals do not project");
        return Ok(None);
    };
    let events = events.map(|events| events as &dyn EventSource);
    let Some(columns) = plan_columns(shell, targets, &signals, events, print_deck(ctx.netlist))
    else {
        return Ok(None);
    };
    for signal in &mut signals {
        signal.values = Vec::new();
    }
    Ok(Some(StreamPlan {
        signals,
        columns,
        measurements: None,
        continuous: None,
        derived: None,
    }))
}

/// Where each of `signals`, projected from the rows `shell` holds, reads its values over the
/// whole run: the store column the projection names it after, holding its values bit for bit
/// on those rows, or, given the run's `events`, the event trace its `D(node)` or `E(node)`
/// column is sampled from, as [`EventCursor`] samples it, or, for row-local print operands, the
/// projection's own evaluation of the store's columns. `None` when a signal is none of these.
///
/// A digital level is always finite, and a real event value is wherever every one of them is,
/// which this checks, as the in-memory route checks every column; `None` when one is not.
pub(crate) fn plan_columns(
    shell: &TransientResult,
    targets: &[SlotTarget],
    signals: &[ScalarSignal],
    events: Option<&dyn EventSource>,
    print: Option<&rspice_core::Netlist>,
) -> Option<Vec<Column>> {
    let slots = signal_slots(shell, targets, signals)?;
    let derived =
        print.is_some_and(|deck| !rspice_core::analysis::tran_print_operands_read_other_rows(deck));
    let mut real_checked = false;
    let mut columns = Vec::with_capacity(signals.len());
    let mut derived_columns = 0;
    for (signal, slot) in signals.iter().zip(slots) {
        if let Some(slot) = slot {
            columns.push(Column::Slot(slot));
            continue;
        }
        let unplanned = |why: &str| {
            log::debug!("{} is read back whole: {why}", signal.display_name);
            None
        };
        let event = events.and_then(|_| signal_event_column(shell, signal, print));
        let Some(column) = event else {
            if derived {
                columns.push(Column::Derived(derived_columns));
                derived_columns += 1;
                continue;
            }
            return unplanned(if events.is_some() {
                "it is neither a store column nor an event trace's"
            } else {
                "it is no store column"
            });
        };
        let Some(events) = events else {
            return unplanned("it is no store column");
        };
        if matches!(column, Column::Real(_)) && !real_checked {
            if !real_events_finite(events, shell.real_traces.len()) {
                return unplanned("a real event value is not finite");
            }
            real_checked = true;
        }
        columns.push(column);
    }
    Some(columns)
}

fn print_deck(deck: &rspice_core::Netlist) -> Option<&rspice_core::Netlist> {
    deck.output_requests
        .iter()
        .any(|request| {
            matches!(
                request.directive,
                OutputDirectiveKind::Print | OutputDirectiveKind::Plot
            ) && request
                .analysis
                .is_none_or(|analysis| analysis == OutputAnalysisKind::Tran)
        })
        .then_some(deck)
}

fn signal_event_column(
    shell: &TransientResult,
    signal: &ScalarSignal,
    print: Option<&rspice_core::Netlist>,
) -> Option<Column> {
    if let Some(deck) = print {
        // A print operand can name a subcircuit port, or call the deck's
        // own D or E function. Only a digital operand reads an event here.
        if signal.kind != SignalKind::Digital {
            return None;
        }
        if let Some(column @ Column::Digital(_)) = event_column(shell, &signal.display_name) {
            return Some(column);
        }
        return rspice_core::analysis::measure_signals::tran_print_digital_trace_index(
            deck,
            shell,
            &signal.display_name,
        )
        .map(Column::Digital);
    }
    event_column(shell, &signal.display_name)
}

/// A scheduled event column holds the last change at the output clock.
/// The same cursor reads a trace from a store or from a result held in memory.
pub(super) fn project_held_signals(
    deck: &rspice_core::Netlist,
    result: &TransientResult,
    projection: &TransientOutputProjection,
    signals: &mut [ScalarSignal],
) -> Result<(), CliError> {
    let events = HeldEvents {
        digital: &result.digital_traces,
        real: &result.real_traces,
    };
    let interval = deck.options.output_interval_schedule.is_some()
        && (!events.digital.is_empty() || !events.real.is_empty());
    let print = if interval { print_deck(deck) } else { None };
    for signal in signals {
        let values = if interval
            && let Some(column) = signal_event_column(result, signal, print)
            && let Some(mut cursor) = EventCursor::open(&events, column)
        {
            projection
                .times()
                .iter()
                .map(|&time| cursor.at(time))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())
        } else {
            projection.project(&signal.values)
        };
        signal.values =
            values.map_err(|message| CliError::simulation_error_in(message, "Transient"))?;
    }
    Ok(())
}

/// The event trace a signal of `shell`'s projection is sampled from, by the name the
/// projection gives its column: `D(node)` for a digital trace, `E(node)` for a real one. `None`
/// for any other name, or one two traces give.
fn event_column(shell: &TransientResult, name: &str) -> Option<Column> {
    fn node<'n>(name: &'n str, prefix: &str) -> Option<&'n str> {
        name.strip_prefix(prefix)?.strip_suffix(')')
    }
    fn only(mut found: impl Iterator<Item = usize>) -> Option<usize> {
        let index = found.next()?;
        found.next().is_none().then_some(index)
    }
    if let Some(node) = node(name, "D(") {
        return only(
            shell
                .digital_traces
                .iter()
                .enumerate()
                .filter(|(_, trace)| trace.node_name == node)
                .map(|(index, _)| index),
        )
        .map(Column::Digital);
    }
    let node = node(name, "E(")?;
    only(
        shell
            .real_traces
            .iter()
            .enumerate()
            .filter(|(_, trace)| trace.node_name == node)
            .map(|(index, _)| index),
    )
    .map(Column::Real)
}

/// A digital level as its `D(node)` column reads it.
fn digital_level(value: DigitalValue) -> f64 {
    match value.to_bool() {
        Some(false) => 0.0,
        Some(true) => 1.0,
        None => 0.5,
    }
}

/// Like the result projection, each row reads the last change at or before its time.
/// Digital levels read 0, 1 or 0.5 for unknown. Before the first change a digital
/// level reads unknown and a real value reads 0.0.
struct EventCursor<'e> {
    points: EventCursorPoints<'e>,
    value: f64,
    /// The time of the last row sampled.
    time: f64,
}

enum EventCursorPoints<'e> {
    Digital(std::iter::Peekable<EventPoints<'e, DigitalValue>>),
    Real(std::iter::Peekable<EventPoints<'e, f64>>),
}

impl<'e> EventCursor<'e> {
    /// A cursor at the start of `column`'s trace in `events`; `None` for a column that is no
    /// event trace's.
    fn open(events: &'e dyn EventSource, column: Column) -> Option<Self> {
        let (points, value) = match column {
            Column::Digital(index) => (
                EventCursorPoints::Digital(events.digital(index).peekable()),
                digital_level(DigitalValue::default()),
            ),
            Column::Real(index) => (EventCursorPoints::Real(events.real(index).peekable()), 0.0),
            Column::Slot(_) | Column::Derived(_) => return None,
        };
        Some(Self {
            points,
            value,
            time: f64::NEG_INFINITY,
        })
    }

    /// The value at a row at `time`, no earlier than the last row sampled.
    fn at(&mut self, time: f64) -> Result<f64, EventProjectionError> {
        self.time = time;
        match &mut self.points {
            EventCursorPoints::Digital(points) => {
                while let Some(point) = points.next_if(|point| due(point, time)) {
                    self.value = digital_level(point?.1);
                }
            }
            EventCursorPoints::Real(points) => {
                while let Some(point) = points.next_if(|point| due(point, time)) {
                    self.value = point?.1;
                }
            }
        }
        Ok(self.value)
    }
}

/// Whether a row whose time `limit` allows reads `point`: a change no later, or a failure.
fn due<T>(point: &Result<(f64, T), EventProjectionError>, limit: f64) -> bool {
    match point {
        Ok((change, _)) => *change <= limit,
        Err(_) => true,
    }
}

/// Each of `signals`' value slot in the store: the store column `shell`'s projection names it
/// after, holding the signal's own values, bit for bit, on the rows `shell` holds; `None` for a
/// signal that is no store column. `None` overall when `shell` has no projection.
fn signal_slots(
    shell: &TransientResult,
    targets: &[SlotTarget],
    signals: &[ScalarSignal],
) -> Option<Vec<Option<usize>>> {
    let column = |target: SlotTarget| stream_column(shell, target);
    let inventory = rspice_core::execution::transient_projection_signals(shell).ok()?;
    // A `.PRINT` operand names its column as the card spells it (`v(out)` for `V(out)`), so a
    // name is matched without case, and one two columns share is no column's.
    let mut by_name: std::collections::HashMap<String, Option<usize>> =
        std::collections::HashMap::new();
    for signal in &inventory {
        let rspice_core::execution::ProjectionValues::Real(values) = signal.values() else {
            continue;
        };
        let slot = targets
            .iter()
            .position(|&target| column(target).map(|c| c.as_ptr()) == Some(values.as_ptr()));
        by_name
            .entry(signal.descriptor().display_name().to_ascii_uppercase())
            .and_modify(|seen| *seen = None)
            .or_insert(slot);
    }
    Some(
        signals
            .iter()
            .map(|signal| {
                let slot = (*by_name.get(&signal.display_name.to_ascii_uppercase())?)?;
                let values = column(*targets.get(slot)?)?;
                let same = signal.values.len() == values.len()
                    && signal
                        .values
                        .iter()
                        .zip(values)
                        .all(|(a, b)| a.to_bits() == b.to_bits());
                same.then_some(slot)
            })
            .collect(),
    )
}

/// Whether every value of the `traces` real event traces in `events` reads as finite.
fn real_events_finite(events: &dyn EventSource, traces: usize) -> bool {
    (0..traces).all(|trace| {
        events
            .real(trace)
            .all(|point| point.is_ok_and(|(_, value)| value.is_finite()))
    })
}

impl StoredRows {
    pub(super) fn rows(&self) -> u64 {
        self.reader.rows()
    }

    /// The storage filled and the run ended at its last whole chunk, before its stop time.
    pub(super) fn stopped(&self) -> bool {
        self.stopped.is_some()
    }

    /// The time of the last row.
    pub(super) fn last_time(&mut self) -> Result<Option<f64>, CliError> {
        let rows = self.rows();
        if rows == 0 {
            return Ok(None);
        }
        let dir = self.store.dir.clone();
        self.reader
            .read_x(rows - 1, 1)
            .map(|x| x.first().copied())
            .map_err(|error| store_error(&dir, error))
    }

    /// The time of row `row`.
    fn time_at(&self, row: u64) -> Result<f64, CliError> {
        self.reader
            .read_x(row, 1)
            .map_err(|error| store_error(&self.store.dir, error))?
            .first()
            .copied()
            .ok_or_else(|| CliError::InternalError {
                message: format!("the transient store has no row {row}"),
            })
    }

    /// The first row accepted at or after `time`, bisecting the rows' increasing times, so
    /// a run of any length is read a few chunks deep; `None` when every row is before it.
    pub(super) fn first_row_from(&self, time: f64) -> Result<Option<(u64, f64)>, CliError> {
        let rows = self.rows();
        let (mut low, mut high) = (0, rows);
        while low < high {
            let middle = low + (high - low) / 2;
            if self.time_at(middle)? < time {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low == rows {
            return Ok(None);
        }
        Ok(Some((low, self.time_at(low)?)))
    }

    /// Each node voltage the store kept at `row`: its index in the result's nodes and its
    /// value.
    pub(super) fn voltages_at(&self, row: u64) -> Result<Vec<(usize, f64)>, CliError> {
        let mut voltages = Vec::new();
        for (slot, target) in self.targets.iter().enumerate() {
            if let SlotTarget::Voltage(node) = *target {
                let value = self
                    .reader
                    .read_slot(slot, row, 1)
                    .map_err(|error| store_error(&self.store.dir, error))?;
                if let Some(&value) = value.first() {
                    voltages.push((node, value));
                }
            }
        }
        Ok(voltages)
    }

    /// Where an output reads `shell`'s event histories: the shell's traces once they are held, or
    /// when it has none, and until then the store, through a reader of its own so that the rows'
    /// reader stays free.
    pub(super) fn events<'r>(&self, shell: &'r TransientResult) -> Result<RunEvents<'r>, CliError> {
        if self.events_held || (shell.digital_traces.is_empty() && shell.real_traces.is_empty()) {
            return Ok(RunEvents::Held(HeldEvents {
                digital: &shell.digital_traces,
                real: &shell.real_traces,
            }));
        }
        let segment = self.store.dir.join(StoreDir::segment_name(0));
        let reader = FileIo::open(&segment)
            .map_err(StoreError::from)
            .and_then(SegmentReader::open)
            .map_err(|error| store_error(&self.store.dir, error))?;
        Ok(RunEvents::Stored(Box::new(StoreEvents::new(reader, shell))))
    }

    /// Move rows `first .. first + count` into `result`'s time and saved columns.
    fn fill(
        &mut self,
        result: &mut TransientResult,
        first: u64,
        count: u64,
    ) -> Result<(), CliError> {
        let count = usize::try_from(count).map_err(|_| CliError::InternalError {
            message: "a transient store holds more rows than this host can address".to_owned(),
        })?;
        fill_rows(&self.reader, &self.targets, result, first, count)
            .map_err(|error| store_error(&self.store.dir, error))?;
        self.record_lead_power(result);
        Ok(())
    }

    fn clear(&self, result: &mut TransientResult) {
        clear_rows(&self.targets, result);
        if let Some((_, base)) = &self.lead_power {
            result.device_op_traces.truncate(*base);
        }
    }

    /// Derive `netlist`'s lead power, if it asks for any, from the rows each fill moves into
    /// `shell` from now on; `false` when its requests do not resolve, which the run read back
    /// then reports.
    fn derive_lead_power(
        &mut self,
        netlist: &rspice_core::Netlist,
        shell: &TransientResult,
    ) -> bool {
        if self.lead_power.is_some() {
            return true;
        }
        match TransientLeadPower::requested(netlist) {
            Ok(requests) => {
                if !requests.is_empty() {
                    self.lead_power = Some((requests, shell.device_op_traces.len()));
                }
                true
            }
            Err(_) => false,
        }
    }

    /// Replace the lead power `result` holds with the one its rows give.
    fn record_lead_power(&self, result: &mut TransientResult) {
        if let Some((requests, base)) = &self.lead_power {
            result.device_op_traces.truncate(*base);
            requests.record(result);
        }
    }

    /// Refuse a non-finite saved value as the in-memory check does: the first column in result
    /// order that has one, at its first such point.
    pub(super) fn ensure_finite(
        &mut self,
        waive: impl FnOnce() -> bool,
        shell: &TransientResult,
    ) -> Result<(), CliError> {
        // The store looked at every value as it took them.
        if self.receipt.all_finite {
            return Ok(());
        }
        let rows = self.rows();
        let chunks = self.reader.chunk_spans().len();
        let found = row_blocks::in_ranges(self.workers, chunks, |chunks| {
            NonFinite::of_chunks(&self.reader, &self.targets, chunks)
        });
        let Some((slot, point, value)) = (found.into_iter())
            .reduce(NonFinite::then)
            .map_or(Ok(None), NonFinite::verdict)
            .map_err(|error| store_error(&self.store.dir, error))?
        else {
            return Ok(());
        };
        if waive() {
            return Ok(());
        }
        let name = slot_name(self.targets[slot], shell, &self.parameters);
        Err(super::shared::non_finite_error(
            "Transient",
            name,
            value,
            point,
            rows,
        ))
    }

    /// The rows an output carries: every accepted step from `tstart` to `tstop`, or the times
    /// the deck's `.OPTIONS OUTPUT` schedule selects, projected from the accepted steps as the
    /// in-memory output projection projects them, from the same time grid, which is the one
    /// column read whole for it.
    pub(super) fn output_view(
        &mut self,
        netlist: &rspice_core::Netlist,
        tstart: f64,
        tstop: f64,
    ) -> Result<OutputView, CliError> {
        let options = &netlist.options;
        if options.output_time_points.is_empty() && options.output_interval_schedule.is_none() {
            let (first, points) = self.output_rows(tstart, tstop)?;
            let points = usize::try_from(points).map_err(|_| CliError::InternalError {
                message: "a transient output has more rows than this host can address".to_owned(),
            })?;
            return Ok(OutputView {
                first,
                points,
                schedule: None,
            });
        }
        let schedule_error = |error| CliError::from(rspice_core::SimulationError::from(error));
        let source_len = usize::try_from(self.rows()).map_err(|_| CliError::InternalError {
            message: "a transient store holds more rows than this host can address".to_owned(),
        })?;
        let chunks = self.reader.chunk_spans().count();
        let mut times = Vec::new();
        if chunks > 0 {
            self.reader
                .read_chunk_x(0, &mut times)
                .map_err(|error| store_error(&self.store.dir, error))?;
        }
        let schedule = OutputSchedule {
            time_points: options.output_time_points.clone(),
            interval: options.output_interval_schedule.clone(),
            start: times.first().map_or(tstart, |&first| tstart.max(first)),
            stop: tstop,
            source_len,
        };
        // The schedule is walked once here to check it and count its rows, and again by
        // each cursor that reads them.
        let mut walk = schedule.walk().map_err(schedule_error)?;
        for chunk in 0..chunks {
            if chunk > 0 {
                self.reader
                    .read_chunk_x(chunk, &mut times)
                    .map_err(|error| store_error(&self.store.dir, error))?;
            }
            for &time in &times {
                walk.push(time, &mut |_| {}).map_err(schedule_error)?;
            }
        }
        let points = walk.finish().map_err(schedule_error)?;
        Ok(OutputView {
            first: 0,
            points,
            schedule: Some(schedule),
        })
    }

    /// The rows an output carries over every accepted step from `tstart` to `tstop`, checked
    /// as the in-memory projection checks the time grid: `(first row, row count)`.
    fn output_rows(&mut self, tstart: f64, tstop: f64) -> Result<(u64, u64), CliError> {
        let invalid = |message: String| {
            CliError::from(rspice_core::SimulationError::from(
                rspice_core::netlist::OutputScheduleError::Invalid(message),
            ))
        };
        let rows = self.rows();
        let dir = self.store.dir.clone();
        let spans = self.reader.chunk_spans().collect::<Vec<_>>();
        let mut previous: Option<f64> = None;
        let (mut output_start, mut first, mut last) = (tstart, 0u64, 0u64);
        if !tstop.is_finite() || tstop < tstart {
            return Err(invalid(format!(
                "invalid transient output window [{tstart}, {tstop}]"
            )));
        }
        if rows == 0 {
            return Err(invalid(
                "transient result has no accepted samples".to_owned(),
            ));
        }
        let read = |chunk, times: &mut Times| {
            times.read = self.reader.read_chunk_x(chunk, &mut times.x);
        };
        row_blocks::read_ahead(self.workers, 0..spans.len(), read, |chunk, times| {
            std::mem::replace(&mut times.read, Ok(())).map_err(|error| store_error(&dir, error))?;
            for (offset, &time) in times.x.iter().enumerate() {
                let index = spans[chunk].0 + offset as u64;
                if !time.is_finite() {
                    return Err(invalid(format!(
                        "transient result time[{index}] is not finite"
                    )));
                }
                match previous {
                    None => output_start = tstart.max(time),
                    Some(previous) if time <= previous => {
                        return Err(invalid(format!(
                            "transient result time grid is not strictly increasing at index {index}"
                        )));
                    }
                    Some(_) => {}
                }
                previous = Some(time);
                if time < output_start {
                    first = index + 1;
                }
                if time <= tstop {
                    last = index + 1;
                }
            }
            Ok(true)
        })?;
        if last <= first {
            return Err(invalid(
                "transient output projection selected no samples".to_owned(),
            ));
        }
        Ok((first, last - first))
    }

    /// Where each channel of `shell`'s compression inventory is in the store; `None` when a
    /// device or store trace is no store column, the store keeps no step sizes, or a column
    /// with no slot is not empty, which the run read back then reports as it is.
    pub(super) fn compression_slots(&self, shell: &TransientResult) -> Option<CompressionSlots> {
        let mut nodes = vec![None; shell.voltages.len()];
        let mut branches = vec![None; shell.branch_currents.len()];
        let mut devices = vec![None; shell.device_op_traces.len()];
        let mut stores = vec![None; shell.store_traces.len()];
        let mut step_size = None;
        for (slot, &target) in self.targets.iter().enumerate() {
            let entry = match target {
                SlotTarget::Voltage(node) => nodes.get_mut(node),
                SlotTarget::Current(branch) => branches.get_mut(branch),
                SlotTarget::DeviceOp(index) => devices.get_mut(index),
                SlotTarget::Store(index) => stores.get_mut(index),
                SlotTarget::StepSize => Some(&mut step_size),
                SlotTarget::Parameter(_) => None,
            };
            if let Some(entry) = entry {
                *entry = Some(slot);
            }
        }
        let unsaved_empty = nodes
            .iter()
            .zip(&shell.voltages)
            .chain(branches.iter().zip(&shell.branch_currents))
            .all(|(slot, column)| slot.is_some() || column.is_empty());
        if !unsaved_empty || devices.iter().chain(&stores).any(Option::is_none) {
            return None;
        }
        Some(CompressionSlots {
            channels: nodes
                .into_iter()
                .chain(branches)
                .chain(devices)
                .chain(stores)
                .collect(),
            step_size: step_size?,
        })
    }

    /// The run's accepted time grid and step sizes, read whole, and a reader of the rest of its
    /// rows at `slots`, a point at a time.
    pub(super) fn compression_rows(
        &mut self,
        slots: CompressionSlots,
    ) -> Result<(Vec<f64>, Vec<f64>, CompressionRows<'_>), CliError> {
        let rows = usize::try_from(self.rows()).map_err(|_| CliError::InternalError {
            message: "a transient store holds more rows than this host can address".to_owned(),
        })?;
        let spans = self.reader.chunk_spans().collect::<Vec<_>>();
        let dir = self.store.dir.as_path();
        let read = |error| store_error(dir, error);
        let (mut time, mut step_sizes) = (Vec::with_capacity(rows), Vec::with_capacity(rows));
        let mut column = Vec::new();
        for chunk in 0..spans.len() {
            self.reader.read_chunk_x(chunk, &mut column).map_err(read)?;
            time.extend_from_slice(&column);
            self.reader
                .read_chunk_slot(chunk, slots.step_size, &mut column)
                .map_err(read)?;
            step_sizes.extend_from_slice(&column);
        }
        let chunk_values = spans
            .iter()
            .map(|&(_, rows)| rows)
            .max()
            .unwrap_or(1)
            .saturating_mul(slots.channels.len())
            .max(1);
        let rows = CompressionRows {
            dir,
            reader: &mut self.reader,
            spans,
            capacity: (COMPRESSION_CACHE_VALUES / chunk_values).max(2),
            slots: slots.channels,
            cache: Vec::new(),
            column,
            error: None,
        };
        Ok((time, step_sizes, rows))
    }

    /// A reader of rows `first ..` for `plan`'s signals, chunk by chunk, with the run's event
    /// histories in `events` when the plan reads an event column.
    pub(super) fn cursor<'r>(
        &'r mut self,
        plan: &'r StreamPlan,
        view: &'r OutputView,
        events: Option<&'r dyn EventSource>,
    ) -> RowCursor<'r> {
        self.cursor_over(&plan.columns, plan, view, events)
    }

    /// [`Self::cursor`] over `columns`: `plan`'s own, then columns of the store beside them.
    pub(super) fn cursor_over<'r>(
        &'r mut self,
        columns: &'r [Column],
        plan: &'r StreamPlan,
        view: &'r OutputView,
        events: Option<&'r dyn EventSource>,
    ) -> RowCursor<'r> {
        let mut cursor = RowCursor::over(
            &self.store.dir,
            &mut self.reader,
            columns,
            events,
            plan.derived.as_ref(),
            view.first,
            self.workers,
        );
        match &view.schedule {
            Some(schedule) => {
                cursor.scheduled = Some(ScheduledRows::new(schedule, columns.len() + 1));
            }
            // `Self::output_rows` refuses any other grid.
            None => cursor.times_increase = true,
        }
        cursor
    }

    /// The store columns a transient's typed document reads beside its output signals: the step
    /// sizes, then each of `shell`'s device traces and store traces; `None` when one is not in
    /// the store.
    pub(super) fn json_slots(&self, shell: &TransientResult) -> Option<Vec<Column>> {
        let slot = |wanted: &dyn Fn(SlotTarget) -> bool| {
            self.targets
                .iter()
                .position(|&target| wanted(target))
                .map(Column::Slot)
        };
        let mut slots = vec![slot(&|target| matches!(target, SlotTarget::StepSize))?];
        for index in 0..shell.device_op_traces.len() {
            slots.push(slot(
                &|target| matches!(target, SlotTarget::DeviceOp(trace) if trace == index),
            )?);
        }
        for index in 0..shell.store_traces.len() {
            slots.push(slot(
                &|target| matches!(target, SlotTarget::Store(trace) if trace == index),
            )?);
        }
        Some(slots)
    }

    /// Leave the store beside `output` as `<stem>.rsr/`, replacing an earlier run's store there,
    /// or delete it when there is no output or `keep` is false. Returns where it was left.
    pub(super) fn publish(
        self,
        output: Option<&Path>,
        keep: bool,
    ) -> Result<Option<PathBuf>, CliError> {
        let Self { store, reader, .. } = self;
        // The segment closes before its store moves or goes: Windows refuses to rename or
        // delete a directory with a file open in it.
        drop(reader);
        store.publish(output, keep)
    }

    /// The run may need its store though it meant to delete it, since the storage filled: make it
    /// durable after all, which [`settled`] waits for.
    pub(super) fn keep_store(&self) {
        if let Some(settling) = &self.store.settling {
            settling.keep();
        }
    }

    /// What an output of the run waits for before it is published, however the run's rows are
    /// borrowed by then: that a store left beside it is durable. The run ends with [`settled`]'s
    /// error when it cannot be.
    pub(super) fn when_settled(&self) -> impl FnOnce() -> Result<(), CliError> + use<> {
        let settling = self.store.settling.clone();
        let dir = self.store.dir.clone();
        move || {
            settling.map_or(Ok(()), |settling| {
                settling.wait().map_err(|cause| match cause {
                    Unsettled::Segment(error) | Unsettled::Manifest(error) => {
                        store_error(&dir, error)
                    }
                })
            })
        }
    }

    /// What the store kept and its digest, for the run summary.
    pub(super) fn receipt(&self) -> SinkReceipt {
        self.receipt
    }
}

/// A chunk's times, read on another thread.
struct Times {
    x: Vec<f64>,
    read: Result<(), StoreError>,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            x: Vec::new(),
            read: Ok(()),
        }
    }
}

/// The rows an output carries, as [`StoredRows::output_view`] selects them: rows `first ..
/// first + points` of the store, or the `points` rows `schedule` selects from all of them.
pub(super) struct OutputView {
    first: u64,
    points: usize,
    schedule: Option<OutputSchedule>,
}

impl OutputView {
    pub(super) fn points(&self) -> usize {
        self.points
    }
}

/// A deck's `.OPTIONS OUTPUT` schedule over a store's rows, walked afresh by each pass over
/// them.
struct OutputSchedule {
    time_points: Vec<f64>,
    interval: Option<XyceOutputIntervalSchedule>,
    start: f64,
    stop: f64,
    source_len: usize,
}

impl OutputSchedule {
    fn walk(&self) -> Result<TransientOutputWalk<'_>, OutputScheduleError> {
        TransientOutputWalk::new(
            self.source_len,
            &self.time_points,
            self.interval.as_ref(),
            self.start,
            self.stop,
            usize::MAX,
        )
    }
}

/// An output schedule's rows as a cursor reads them: the schedule walked over the store's
/// time column a chunk at a time, and the rows it has made due that the cursor has not
/// passed. Its row times are the schedule's, and each row's values are sampled from the
/// store's rows it is read from.
struct ScheduledRows<'r> {
    schedule: &'r OutputSchedule,
    walk: Option<TransientOutputWalk<'r>>,
    /// The time column's next chunk to read, and the times of the one read, fed up to
    /// `offset`.
    chunk: usize,
    times: Vec<f64>,
    offset: usize,
    due: VecDeque<TransientOutputRow>,
    /// The output row `due`'s first row is.
    row: usize,
    /// Each variable's last two values read from the store, by store row: an interpolated row
    /// reads two adjacent store rows, which the next row reads again or moves past by one.
    memo: Vec<[Option<(u64, f64)>; 2]>,
}

impl<'r> ScheduledRows<'r> {
    fn new(schedule: &'r OutputSchedule, variables: usize) -> Self {
        Self {
            schedule,
            walk: None,
            chunk: 0,
            times: Vec::new(),
            offset: 0,
            due: VecDeque::new(),
            row: 0,
            memo: vec![[None; 2]; variables],
        }
    }

    /// Walk the schedule again from its first row.
    fn restart(&mut self) -> Result<(), OutputScheduleError> {
        self.walk = Some(self.schedule.walk()?);
        self.chunk = 0;
        self.times.clear();
        self.offset = 0;
        self.due.clear();
        self.row = 0;
        Ok(())
    }
}

/// Reads the values of an output's rows a chunk at a time: a store column from the store, each
/// column of a chunk decoded once, when it is first asked for, and an event trace's column
/// sampled onto the rows' times as they are read. An error or a non-finite value is recorded
/// rather than returned, since a table writer asks for numbers, and checked once the table is
/// written.
pub(crate) struct RowCursor<'r> {
    dir: &'r Path,
    reader: &'r mut SegmentReader<FileIo>,
    columns: &'r [Column],
    events: Option<&'r dyn EventSource>,
    spans: Vec<(u64, usize)>,
    first: u64,
    /// How many threads may read the store at once.
    workers: usize,
    /// The rows' times are known to increase from each row to the next.
    times_increase: bool,
    chunk: Option<usize>,
    x: Option<Vec<f64>>,
    values: Vec<Option<Vec<f64>>>,
    /// Each event column's place in its trace, where it has one.
    cursors: Vec<Option<EventCursor<'r>>>,
    derived: Option<&'r DerivedColumns>,
    /// The output schedule's rows, when the output has one.
    scheduled: Option<ScheduledRows<'r>>,
    schedule_error: Option<OutputScheduleError>,
    /// The derived columns' staged file, once a row reads one.
    derived_file: Option<std::fs::File>,
    error: Option<StoreError>,
    event_error: Option<EventProjectionError>,
    derived_error: Option<std::io::Error>,
    non_finite: bool,
}

/// A typed document reads its rows' values as a table does, a NaN for a read that failed.
impl rspice_core::execution::TransientColumns for RowCursor<'_> {
    fn value(&mut self, column: usize, row: usize) -> f64 {
        RowCursor::value(self, row, column)
    }
}

impl RawPoints for RowCursor<'_> {
    fn value(&mut self, row: usize, variable: usize) -> (f64, f64) {
        (RowCursor::value(self, row, variable), 0.0)
    }

    fn scale_never_decreases(&mut self, rows: usize) -> bool {
        self.times_increase || never_decreases((0..rows).map(|row| RowCursor::value(self, row, 0)))
    }

    /// The rows whose values are all the store's own columns, a chunk at a time. A chunk that
    /// cannot be read ends them, and the values asked for after it find the failure again.
    fn write_first(
        &mut self,
        rows: usize,
        writer: &mut dyn std::io::Write,
    ) -> std::io::Result<usize> {
        if self.scheduled.is_some() {
            return Ok(0);
        }
        let blocks = RowBlocks::new(self.reader, &self.spans, self.columns, (self.first, rows));
        let Some(blocks) = blocks else {
            return Ok(0);
        };
        let (written, finite) = blocks.write(self.workers, writer)?;
        self.non_finite |= !finite;
        Ok(written)
    }
}

/// Why [`RowCursor::write_column`] stopped.
pub(crate) enum ColumnStop {
    /// The value at this output row is not finite.
    NonFinite(usize),
    /// A read or the write failed.
    Failed(CliError),
}

impl<'r> RowCursor<'r> {
    /// A cursor over rows `first..` of the store in `dir` that `reader` reads, whose output
    /// signal `n` (variable `n + 1`) is `columns[n]`, an event trace's read from `events` and a
    /// derived column's from `derived`. Up to `workers` threads read the store at once.
    pub(crate) fn over(
        dir: &'r Path,
        reader: &'r mut SegmentReader<FileIo>,
        columns: &'r [Column],
        events: Option<&'r dyn EventSource>,
        derived: Option<&'r DerivedColumns>,
        first: u64,
        workers: usize,
    ) -> Self {
        let spans = reader.chunk_spans().collect();
        Self {
            dir,
            reader,
            columns,
            events,
            spans,
            first,
            workers,
            times_increase: false,
            chunk: None,
            x: None,
            values: vec![None; columns.len()],
            cursors: columns.iter().map(|_| None).collect(),
            derived,
            scheduled: None,
            schedule_error: None,
            derived_file: None,
            error: None,
            event_error: None,
            derived_error: None,
            non_finite: false,
        }
    }

    /// Variable `variable` (0 is time, then each output signal) of output row `row`.
    pub(crate) fn value(&mut self, row: usize, variable: usize) -> f64 {
        let value = match self.scheduled {
            None => self.stored(row, variable),
            Some(_) => self.scheduled_row(row).and_then(|output| {
                let Some(column) = variable.checked_sub(1) else {
                    return Some(output.time());
                };
                match self.columns.get(column).copied()? {
                    event @ (Column::Digital(_) | Column::Real(_)) => {
                        self.event_value(column, event, output.time())
                    }
                    Column::Slot(_) | Column::Derived(_) => {
                        Some(output.sample(|index| self.sampled(index as u64, variable)))
                    }
                }
            }),
        };
        let value = value.unwrap_or(f64::NAN);
        if !value.is_finite() {
            self.non_finite = true;
        }
        value
    }

    /// Output row `row` of the output schedule, walking it on from the last row read, or from
    /// its start when `row` is earlier.
    fn scheduled_row(&mut self, row: usize) -> Option<TransientOutputRow> {
        let scheduled = self.scheduled.as_mut()?;
        if (scheduled.walk.is_none() || row < scheduled.row)
            && let Err(error) = scheduled.restart()
        {
            self.schedule_error.get_or_insert(error);
            return None;
        }
        loop {
            if row < scheduled.row + scheduled.due.len() {
                scheduled.due.drain(..row - scheduled.row);
                scheduled.row = row;
                return scheduled.due.front().copied();
            }
            scheduled.row += scheduled.due.len();
            scheduled.due.clear();
            if scheduled.offset == scheduled.times.len() {
                if scheduled.chunk >= self.spans.len() {
                    return None;
                }
                if let Err(error) = self
                    .reader
                    .read_chunk_x(scheduled.chunk, &mut scheduled.times)
                {
                    self.error.get_or_insert(error);
                    return None;
                }
                scheduled.chunk += 1;
                scheduled.offset = 0;
                continue;
            }
            let time = scheduled.times[scheduled.offset];
            scheduled.offset += 1;
            let due = &mut scheduled.due;
            let walk = scheduled.walk.as_mut()?;
            if let Err(error) = walk.push(time, &mut |output| due.push_back(output)) {
                self.schedule_error.get_or_insert(error);
                return None;
            }
        }
    }

    /// Variable `variable` of store row `row`, which a scheduled row is sampled from.
    fn sampled(&mut self, row: u64, variable: usize) -> f64 {
        let memo = self
            .scheduled
            .as_ref()
            .and_then(|scheduled| scheduled.memo.get(variable));
        if let Some(&(_, value)) = memo
            .into_iter()
            .flatten()
            .flatten()
            .find(|(read, _)| *read == row)
        {
            return value;
        }
        let value = usize::try_from(row)
            .ok()
            .and_then(|row| self.stored(row, variable))
            .unwrap_or(f64::NAN);
        if let Some(memo) = self
            .scheduled
            .as_mut()
            .and_then(|scheduled| scheduled.memo.get_mut(variable))
        {
            let older = match memo {
                [None, _] => 0,
                [_, None] => 1,
                [Some((first, _)), Some((second, _))] => usize::from(second < first),
            };
            memo[older] = Some((row, value));
        }
        value
    }

    /// Variable `variable` of row `first + row` of the store.
    fn stored(&mut self, row: usize, variable: usize) -> Option<f64> {
        let row = self.first + row as u64;
        let chunk = match self.chunk {
            Some(chunk) if self.spans[chunk].0 <= row => {
                let (start, rows) = self.spans[chunk];
                if row < start + rows as u64 {
                    chunk
                } else {
                    self.load(row)
                }
            }
            _ => self.load(row),
        };
        let offset = (row - self.spans[chunk].0) as usize;
        match variable.checked_sub(1) {
            None => self.time(chunk, offset),
            Some(column) => match self.columns.get(column).copied() {
                Some(Column::Slot(slot)) => {
                    if self.values[column].is_none() {
                        let mut values = Vec::new();
                        if let Err(error) = self.reader.read_chunk_slot(chunk, slot, &mut values) {
                            self.error.get_or_insert(error);
                        }
                        self.values[column] = Some(values);
                    }
                    self.values[column]
                        .as_ref()
                        .and_then(|values| values.get(offset))
                        .copied()
                }
                Some(Column::Derived(derived)) => {
                    if self.values[column].is_none() {
                        let values = self.read_derived(chunk, derived);
                        self.values[column] = Some(values);
                    }
                    self.values[column]
                        .as_ref()
                        .and_then(|values| values.get(offset))
                        .copied()
                }
                Some(event) => self
                    .time(chunk, offset)
                    .and_then(|time| self.event_value(column, event, time)),
                None => None,
            },
        }
    }

    /// The time of row `offset` of chunk `chunk`, the chunk the cursor holds.
    fn time(&mut self, chunk: usize, offset: usize) -> Option<f64> {
        if self.x.is_none() {
            let mut x = Vec::new();
            if let Err(error) = self.reader.read_chunk_x(chunk, &mut x) {
                self.error.get_or_insert(error);
            }
            self.x = Some(x);
        }
        self.x.as_ref().and_then(|x| x.get(offset)).copied()
    }

    /// Derived column `derived`'s values over chunk `chunk`, from the staged file; none when
    /// the read fails, which is kept for [`Self::read_failure`].
    fn read_derived(&mut self, chunk: usize, derived: usize) -> Vec<f64> {
        use std::io::{Read as _, Seek as _};
        let rows = self.spans[chunk].1;
        let width = rows * std::mem::size_of::<f64>();
        let read = |cursor: &mut Self| -> std::io::Result<Vec<f64>> {
            let staged = cursor
                .derived
                .ok_or_else(|| std::io::Error::other("a derived column has no staged values"))?;
            let start = staged
                .offsets
                .get(chunk)
                .copied()
                .ok_or_else(|| std::io::Error::other("a chunk has no staged values"))?;
            if cursor.derived_file.is_none() {
                let path = staged
                    .path
                    .as_deref()
                    .ok_or_else(|| std::io::Error::other("the derived columns were not staged"))?;
                cursor.derived_file = Some(std::fs::File::open(path)?);
            }
            let file = cursor
                .derived_file
                .as_mut()
                .ok_or_else(|| std::io::Error::other("the staged file is not open"))?;
            file.seek(std::io::SeekFrom::Start(start + (derived * width) as u64))?;
            let mut bytes = vec![0_u8; width];
            file.read_exact(&mut bytes)?;
            Ok(bytes
                .chunks_exact(std::mem::size_of::<f64>())
                .map(|value| f64::from_le_bytes(value.try_into().unwrap_or_default()))
                .collect())
        };
        read(self).unwrap_or_else(|error| {
            self.derived_error.get_or_insert(error);
            Vec::new()
        })
    }

    /// Event column `column`, `event`'s trace, at a row at `time`: read on from the last row
    /// it read, or from the trace's start when this row is earlier.
    fn event_value(&mut self, column: usize, event: Column, time: f64) -> Option<f64> {
        let events = self.events?;
        let cursor = self.cursors.get_mut(column)?;
        if cursor.as_ref().is_none_or(|cursor| time < cursor.time) {
            *cursor = EventCursor::open(events, event);
        }
        match cursor.as_mut()?.at(time) {
            Ok(value) => Some(value),
            Err(error) => {
                self.event_error.get_or_insert(error);
                None
            }
        }
    }

    /// Write variable `variable` (as [`Self::value`] numbers it) of output rows `0..rows` to
    /// `out` as the little-endian bytes of its values, a chunk's worth at a time.
    pub(crate) fn write_column(
        &mut self,
        variable: usize,
        rows: usize,
        out: &mut dyn std::io::Write,
        path: &Path,
    ) -> Result<(), ColumnStop> {
        let mut bytes = Vec::with_capacity(1 << 16);
        for row in 0..rows {
            let value = self.value(row, variable);
            if !value.is_finite() {
                return Err(match self.read_failure(path) {
                    Some(error) => ColumnStop::Failed(error),
                    None => ColumnStop::NonFinite(row),
                });
            }
            bytes.extend_from_slice(&value.to_le_bytes());
            if bytes.len() >= 1 << 16 || row + 1 == rows {
                out.write_all(&bytes)
                    .map_err(|error| ColumnStop::Failed(CliError::output_error(path, error)))?;
                bytes.clear();
            }
        }
        Ok(())
    }

    fn load(&mut self, row: u64) -> usize {
        let chunk = self
            .spans
            .partition_point(|&(start, rows)| start + rows as u64 <= row)
            .min(self.spans.len().saturating_sub(1));
        self.chunk = Some(chunk);
        self.x = None;
        self.values.iter_mut().for_each(|column| *column = None);
        chunk
    }

    /// The read that failed, if one did: of the store, or of an event history, which names
    /// `path`, the output it was being written to.
    pub(crate) fn read_failure(&mut self, path: &Path) -> Option<CliError> {
        if let Some(error) = self.error.take() {
            return Some(store_error(self.dir, error));
        }
        if let Some(error) = self.schedule_error.take() {
            return Some(CliError::from(rspice_core::SimulationError::from(error)));
        }
        if let Some(error) = self.derived_error.take() {
            return Some(CliError::output_error(
                self.derived
                    .and_then(|derived| derived.path.as_deref())
                    .unwrap_or(self.dir),
                error,
            ));
        }
        self.event_error
            .take()
            .map(|error| CliError::ConversionError {
                message: format!("{}: {error}", path.display()),
            })
    }

    /// Fail when a read failed or a value was not finite, as a table that held them would.
    pub(crate) fn finish(mut self, path: &Path) -> Result<(), CliError> {
        if let Some(error) = self.read_failure(path) {
            return Err(error);
        }
        if self.non_finite {
            return Err(crate::commands::export_table::invalid_samples(path));
        }
        Ok(())
    }
}

/// Decoded values a compression's row cache keeps at most: chunks of a wide run hold up to 1 Mi
/// values each, so this keeps a few of them, and more of a narrow run's.
const COMPRESSION_CACHE_VALUES: usize = 8 << 20;

/// Where each channel of a compression's inventory is in a store: its value slot, none for a
/// node or branch the run did not save; and the step sizes' slot.
pub(super) struct CompressionSlots {
    channels: Vec<Option<usize>>,
    step_size: usize,
}

/// A transient's rows in its store as a compression reads them, a point at a time: every
/// channel's values at one accepted point, from the chunks a cache keeps decoded, the most
/// recently read last. A read that fails is kept for [`Self::finish`] to report.
pub(super) struct CompressionRows<'r> {
    dir: &'r Path,
    reader: &'r mut SegmentReader<FileIo>,
    spans: Vec<(u64, usize)>,
    slots: Vec<Option<usize>>,
    cache: Vec<CachedChunk>,
    capacity: usize,
    column: Vec<f64>,
    error: Option<StoreError>,
}

/// One decoded chunk: its rows' channel values, row after row.
struct CachedChunk {
    chunk: usize,
    first: u64,
    rows: usize,
    values: Vec<f64>,
}

impl CompressionRows<'_> {
    /// Make the cache's last chunk the one holding row `row`, decoding it when it holds none.
    fn load(&mut self, row: u64) -> Result<(), StoreError> {
        let chunk = self
            .spans
            .partition_point(|&(start, rows)| start + rows as u64 <= row);
        let Some(&(first, rows)) = self.spans.get(chunk) else {
            return Err(StoreError::OutOfRange(format!(
                "row {row} of a segment with {} rows",
                self.reader.rows()
            )));
        };
        if let Some(cached) = self.cache.iter().position(|cached| cached.chunk == chunk) {
            let cached = self.cache.remove(cached);
            self.cache.push(cached);
            return Ok(());
        }
        let mut values = if self.cache.len() >= self.capacity {
            self.cache.remove(0).values
        } else {
            Vec::new()
        };
        let width = self.slots.len();
        values.clear();
        values.resize(rows * width, f64::NAN);
        for (channel, &slot) in self.slots.iter().enumerate() {
            let Some(slot) = slot else {
                continue;
            };
            self.reader.read_chunk_slot(chunk, slot, &mut self.column)?;
            for (row, &value) in self.column.iter().enumerate() {
                values[row * width + channel] = value;
            }
        }
        self.cache.push(CachedChunk {
            chunk,
            first,
            rows,
            values,
        });
        Ok(())
    }

    /// `compressed`, unless a read of the store failed, which is then what failed.
    pub(super) fn finish<T>(self, compressed: Result<T, CliError>) -> Result<T, CliError> {
        match self.error {
            Some(error) => Err(store_error(self.dir, error)),
            None => compressed,
        }
    }
}

impl AcceptedTransientRows for CompressionRows<'_> {
    fn saved(&self, channel: usize) -> bool {
        self.slots.get(channel).is_some_and(Option::is_some)
    }

    fn row(&mut self, index: usize, row: &mut [f64]) -> Result<(), rspice_core::SimulationError> {
        let index = index as u64;
        let cached = |cached: &CachedChunk| {
            cached.first <= index && index < cached.first + cached.rows as u64
        };
        if !self.cache.last().is_some_and(cached)
            && let Err(error) = self.load(index)
        {
            let failed = rspice_core::SimulationError::Circuit(format!(
                "the transient's results store could not be read: {error}"
            ));
            self.error.get_or_insert(error);
            return Err(failed);
        }
        let width = self.slots.len();
        let values = self
            .cache
            .last()
            .and_then(|cached| {
                let offset = (index - cached.first) as usize * width;
                cached.values.get(offset..offset + width)
            })
            .unwrap_or_default();
        for (value, &cached) in row.iter_mut().zip(values) {
            *value = cached;
        }
        Ok(())
    }
}

impl RunStore {
    /// A new store under a private name: beside `output` when there is one, to be left there if
    /// the run is to `keep` it, else in the system's temporary directory.
    fn create(output: Option<&Path>, keep: bool) -> Result<Self, CliError> {
        let ordinal = NEXT_STORE.fetch_add(1, Ordering::Relaxed);
        let name = format!(".rspice-store-{}-{ordinal}.rsr", std::process::id());
        let folder = match output {
            Some(output) => output
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_path_buf(),
            None => std::env::temp_dir(),
        };
        sweep_left_stores(&folder);
        // The output's folder may not be made yet: its store's lock is taken there first.
        std::fs::create_dir_all(&folder).map_err(|error| CliError::output_error(&folder, error))?;
        let dir = folder.join(name);
        // Only another run's sweep can hold the lock of a name no other run uses, and it lets go
        // of it at once.
        let lock = StoreLock::acquire(&dir)
            .map_err(|error| CliError::output_error(&StoreLock::file_for(&dir), error))?;
        let store = StoreDir::new(&dir);
        store.create().map_err(|error| store_error(&dir, error))?;
        Ok(Self {
            dir,
            fate: match output {
                Some(_) if keep => Fate::Kept,
                Some(_) => Fate::KeptIfOutputsFail,
                None => Fate::Deleted,
            },
            in_place: false,
            fingerprint: None,
            lock,
            publication: None,
            settling: None,
        })
    }

    /// Wait until the files of a store the run keeps are on the disk, or could not be put there.
    /// None is open for it after this.
    fn settled(&self) -> Result<(), Unsettled> {
        self.settling
            .as_ref()
            .map_or(Ok(()), |settling| settling.wait())
    }

    fn save_manifest(&self, reader: &SegmentReader<FileIo>) -> Result<(), StoreError> {
        StoreDir::new(&self.dir).save_manifest(&self.manifest(reader))
    }

    /// The manifest that names the store's one segment, which `reader` reads.
    fn manifest(&self, reader: &SegmentReader<FileIo>) -> Manifest {
        let (status, digest) = match reader.state() {
            SegmentState::Complete { status, digest } => (Some(status.clone()), Some(*digest)),
            SegmentState::Recovered => (None, None),
        };
        let mut manifest = Manifest::default();
        manifest.upsert(Member {
            index: 0,
            segment: StoreDir::segment_name(0),
            analysis: reader.run_meta().analysis.clone(),
            status,
            digest,
            checkpoint_fingerprint: self.fingerprint,
            ..Member::default()
        });
        manifest
    }

    fn publish(self, output: Option<&Path>, keep: bool) -> Result<Option<PathBuf>, CliError> {
        if self.in_place {
            // The store a resumed run appended to is already beside its output.
            return Ok(keep.then_some(self.dir));
        }
        let keep = keep && self.fate != Fate::Deleted;
        let Some(output) = output.filter(|path| keep && path.as_os_str() != "-") else {
            self.discard();
            return Ok(None);
        };
        // A store joins the publication its output joins: an axis set's stores are placed with
        // the set's artifacts, or not at all. Until it is placed it stays locked under its private
        // name, so no sweep takes it for a killed run's.
        let target = store_path_beside(output);
        let Self {
            dir,
            lock,
            publication,
            ..
        } = self;
        STAGED_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((dir.clone(), lock));
        let placed =
            crate::commands::publish::directory(&dir, &target, place_store, discard_staged_store);
        drop(publication);
        placed?;
        Ok(Some(target))
    }

    fn discard(self) {
        // A store a resumed run appended to held the earlier segments' rows before the run began,
        // so it stays, closed over whatever the run wrote. A store that cannot be removed is left
        // under its private name; the run's own outcome is what the caller reports.
        if self.in_place {
            return;
        }
        let _ = self.settled();
        let Self {
            dir,
            lock: _lock,
            settling,
            ..
        } = self;
        // The files of one that was not to be made durable are open until now.
        drop(settling);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Delete the store at `dir`, its manifest last. A run killed meanwhile leaves a folder with a
/// manifest or an empty one, and a later run replaces both.
fn delete_store(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == StoreDir::MANIFEST {
            continue;
        }
        // What cannot be deleted here stops the deletion of the folder, which says so.
        let _ = if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())
        } else {
            std::fs::remove_file(entry.path())
        };
    }
    std::fs::remove_dir_all(dir)
}

/// Move the store at `staged` to `target`, replacing an earlier results store there but nothing
/// else. A store that cannot be placed is deleted.
fn place_store(staged: &Path, target: &Path) -> Result<(), CliError> {
    let discard = || {
        let _ = std::fs::remove_dir_all(staged);
    };
    let _staged = {
        let mut locks = STAGED_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let position = locks.iter().position(|(dir, _)| dir == staged);
        position.map(|position| locks.swap_remove(position))
    };
    // Shared with the run's own publication lock when it holds one; a placement a publication
    // set makes later takes it afresh.
    let _publication = match publication_lock(target) {
        Ok(lock) => lock,
        Err(error) => {
            discard();
            return Err(error);
        }
    };
    if target.exists() {
        let earlier_store = target.is_dir() && target.join(StoreDir::MANIFEST).is_file();
        // All that is left when a run is killed as it deletes the last of an earlier store.
        let empty = || std::fs::read_dir(target).is_ok_and(|mut left| left.next().is_none());
        if !earlier_store && !empty() {
            discard();
            return Err(CliError::output_error(
                target,
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "the results store would replace something that is not a results store",
                ),
            ));
        }
        if let Err(error) = delete_store(target) {
            discard();
            return Err(CliError::output_error(target, error));
        }
    }
    if let Err(error) = std::fs::rename(staged, target) {
        discard();
        return Err(CliError::output_error(target, error));
    }
    Ok(())
}

/// Remove a store staged for a publication set the run abandoned, then let go of its lock, whose
/// file goes with it. A lock left in [`STAGED_LOCKS`] would be held until the process ends, and
/// a process ends without dropping it, so its file would stay beside the output.
fn discard_staged_store(staged: &Path) {
    // A store that cannot be removed stays under its private name, for the next run to sweep.
    let _ = std::fs::remove_dir_all(staged);
    let released = {
        let mut locks = STAGED_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let position = locks.iter().position(|(dir, _)| dir == staged);
        position.map(|position| locks.swap_remove(position))
    };
    drop(released);
}

/// The locks of the stores waiting under their private names to be placed, by private directory.
static STAGED_LOCKS: std::sync::Mutex<Vec<(PathBuf, StoreLock)>> =
    std::sync::Mutex::new(Vec::new());

/// The store a run of this process left beside `output`, if one did.
pub(crate) fn store_left_beside(output: &Path) -> Option<PathBuf> {
    let target = store_path_beside(output);
    STORES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|record| record.path == target)
        .then_some(target)
}

pub(super) fn reserve_store(output: &Path, keep: bool) -> Result<(), CliError> {
    let Some(registry) = crate::commands::publish::destinations::current() else {
        return Ok(());
    };
    let store = store_path_beside(output);
    if keep {
        if store.is_symlink() {
            return Err(CliError::InvalidArgument {
                message: format!("results store '{}' is a symlink", store.display()),
                suggestion: Some("choose a separate results directory".into()),
            });
        }
        registry.reserve(&store, crate::commands::publish::destinations::Role::STORE)?;
    }
    registry.reserve(
        &StoreLock::file_for(&store),
        crate::commands::publish::destinations::Role::STORE_LOCK,
    )
}

/// `out.raw` keeps its store in `out.rsr/`.
pub(super) fn store_path_beside(output: &Path) -> PathBuf {
    let target = output.with_extension("rsr");
    if target == output {
        let mut name = output.as_os_str().to_owned();
        name.push(".rsr");
        PathBuf::from(name)
    } else {
        target
    }
}

fn store_error(dir: &Path, error: StoreError) -> CliError {
    match error {
        // The host refused the memory a read asked for: the run's typed allocation failure, with
        // the bytes it needed, as a refusal while solving is.
        StoreError::Allocation {
            object,
            bytes,
            source,
        } => CliError::CoreSimulationError {
            source: rspice_core::SimulationError::Allocation {
                object,
                bytes,
                source,
            },
            analysis: Some("Transient".to_string()),
        },
        error => CliError::output_error(
            dir,
            std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()),
        ),
    }
}

/// The error a run that did not complete ends with. A run refused before solving, or stopped for
/// any reason but full storage, leaves nothing; one its storage stopped keeps its store, readable
/// to its last whole chunk, beside where its output would have gone.
fn stopped_run(
    ctx: &RunContext<'_>,
    store: RunStore,
    sink: WatchedSink<SegmentFile>,
    source: rspice_core::SimulationError,
) -> CliError {
    let (refused, rows_needed) = (sink.refused(), sink.rows_needed());
    let (mut inner, free) = sink.into_parts();
    if store.in_place {
        // A resumed run that failed before it began leaves the store it reopened closed over the
        // rows it held; one that began was closed with how it stopped, and refuses a second end.
        let _ = rspice_core::result_sink::ResultSink::end(
            &mut inner,
            rspice_core::result_sink::RunStatus::Stopped(
                rspice_core::result_sink::StopReason::Failed(source.to_string()),
            ),
        );
    }
    // The segment closes before its store is read, moved or deleted: Windows refuses to rename
    // or delete a directory with a file open in it.
    drop(inner);
    if let Some((needed, available)) = refused {
        store.discard();
        return CliError::CoreSimulationError {
            source: rspice_core::SimulationError::ResultSink(SinkStop::DiskFull {
                needed: Some(needed),
                available: Some(available),
            }),
            analysis: Some(format!(
                "Transient, refused before solving: its results store needs at least {needed} \
                 bytes for {:.0} rows on a volume with {available} bytes free",
                rows_needed.ceil()
            )),
        };
    }
    unclosed_run(ctx, store, source, &free, None)
}

/// The error of a run that ended with `source` before its segment was closed and durable. One
/// its storage stopped keeps its store beside `published`, or where its output would have gone,
/// on the volume whose free space `free` reads; any other leaves nothing.
fn unclosed_run(
    ctx: &RunContext<'_>,
    store: RunStore,
    source: rspice_core::SimulationError,
    free: &FreeSpace,
    published: Option<&Path>,
) -> CliError {
    let filled = matches!(
        source,
        rspice_core::SimulationError::ResultSink(
            SinkStop::DiskFull { .. } | SinkStop::StorageBudget { .. }
        )
    );
    if !filled {
        store.discard();
        return CliError::CoreSimulationError {
            source,
            analysis: Some("Transient".to_string()),
        };
    }
    let segment = store.dir.join(StoreDir::segment_name(0));
    let kept = FileIo::open_writable(&segment)
        .map_err(StoreError::from)
        .and_then(|mut segment| {
            // What a new store's segment holds was not flushed as it was written.
            let _ = segment.flush();
            SegmentReader::open(segment)
        })
        .and_then(|reader| {
            store.save_manifest(&reader)?;
            Ok(reader)
        });
    // A disk that filled before the segment held a readable chunk kept nothing.
    let Ok(reader) = kept else {
        let free = free();
        store.discard();
        return storage_full(None, SinkReceipt::default(), None, free);
    };
    let rows = reader.rows();
    let at = rows
        .checked_sub(1)
        .and_then(|last| reader.read_x(last, 1).ok())
        .and_then(|x| x.first().copied());
    drop(reader);
    let bytes = std::fs::metadata(&segment).map_or(0, |meta| meta.len());
    let output = published
        .map(Path::to_path_buf)
        .or_else(|| ctx.resolve_output("tran").map(|resolved| resolved.path));
    let kept_at = match store.publish(output.as_deref(), true) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let receipt = SinkReceipt {
        rows,
        bytes,
        ..SinkReceipt::default()
    };
    storage_full(at, receipt, kept_at, free())
}

/// The stop of a run whose storage filled at `at`, with what `receipt` says it kept in the store
/// at `kept_at`, remembered for the run summary.
fn storage_full(
    at: Option<f64>,
    receipt: SinkReceipt,
    kept_at: Option<PathBuf>,
    free: Option<u64>,
) -> CliError {
    let (rows, bytes) = (receipt.rows, receipt.bytes);
    let message = format!(
        "the transient stopped at t = {} with {rows} points kept ({bytes} bytes){}{}",
        at.map_or_else(|| "0 s".to_owned(), crate::console::si_seconds),
        kept_at
            .as_ref()
            .map_or_else(String::new, |path| format!(" in {}", path.display())),
        free.map_or_else(String::new, |free| format!("; {free} bytes free")),
    );
    if let Some(path) = &kept_at {
        remember(StoreRecord {
            path: path.clone(),
            rows,
            events: receipt.events,
            bytes,
            digest: receipt.digest.map(hex),
            stopped: Some(StoppedRecord {
                reason: "disk_full",
                at_x: at,
                rows_kept: rows,
                bytes_kept: bytes,
            }),
        });
    }
    CliError::StorageFull {
        message,
        store: kept_at,
    }
}

/// The guard that pauses a run where the drive of its store at `dir`, whose free space `free`
/// reads, comes down to the reserve, until there is room again or the run is stopped.
fn disk_guard(
    free: &FreeSpace,
    dir: &Path,
) -> Option<(
    std::sync::Arc<rspice_results_store::DiskGuard>,
    rspice_results_store::Stopped,
)> {
    // A test's quota is a volume that fills: its run stops there, as a run does whose drive fills
    // before the guard sees it.
    #[cfg(test)]
    if tests::QUOTA.with(std::cell::Cell::get).is_some() {
        return None;
    }
    let drive = rspice_simulation::execution::run_disk::drive_of(dir);
    Some((
        crate::disk_pause::guard(std::sync::Arc::clone(free), drive),
        crate::disk_pause::stopped(),
    ))
}

fn free_space(dir: &Path) -> FreeSpace {
    #[cfg(test)]
    if let Some(quota) = tests::QUOTA.with(std::cell::Cell::get) {
        return tests::quota(&dir.join(StoreDir::segment_name(0)), quota);
    }
    rspice_results_store::volume_free_space(dir)
}

#[cfg(test)]
mod tests;

/// Whether the deck has `.MEASURE TRAN_CONT` statements.
fn has_continuous(netlist: &rspice_core::Netlist) -> bool {
    netlist
        .measurements
        .iter()
        .any(|statement| statement.analysis.eq_ignore_ascii_case("TRAN_CONT"))
}

/// A `.MEASURE TRAN_CONT` evaluation's failure, labelled as the run in memory labels it.
fn continuous_failed(source: rspice_core::SimulationError) -> CliError {
    CliError::CoreSimulationError {
        source,
        analysis: Some("TRAN continuous measurement projection".to_string()),
    }
}
