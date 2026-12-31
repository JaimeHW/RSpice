//! What a digital design's system tasks do (IEEE 1364-2005 section 17), as
//! the host performs them.
//!
//! # Accepted-only output
//!
//! A system task never writes anywhere directly. It appends an
//! [`HdlOutputRecord`] to the host's journal, and the journal lives inside
//! [`super::host::DigitalHost`], which a mixed trial clones when it opens and
//! restores when the solver rejects it. So a record produced by a rejected
//! trial disappears with the trial, and the coordinator releases the journal
//! to the run's sink only when a trial commits. Randomness, the monitor and
//! the finish request roll back the same way, for the same reason.
//!
//! # The monitor region
//!
//! `$strobe` and `$monitor` print at the end of the time step (sections
//! 17.1.2 and 17.1.3), from argument functions the compiler built for them.
//! Both join one queue, in the order they were scheduled within the step:
//! a `$strobe` when it runs, the active `$monitor` when it is set up, turned
//! back on, or when the first change of a signal it reads happens. That is
//! the order Icarus Verilog prints them in, and a deterministic one. A queued
//! monitor prints only when one of its operands' values moved since its last
//! display (`HdlEffects::monitor_has_news`).
//! `$fstrobe` and `$fmonitor` join the same queue; any number of
//! `$fmonitor`s may be active at once (section 17.2.2).
//!
//! # Files
//!
//! File and string I/O is [`files`], and the value change dump [`dump`]:
//! both write through the same journal, released at the same commit.

pub(crate) mod analog;
pub(crate) mod checkpoint;
mod coverage;
pub(crate) mod dump;
pub(crate) mod files;
mod monitor;
#[doc(hidden)]
pub use rspice_veriloga::canonical_ir::digital_format as format;
pub(crate) mod plusargs;
pub(crate) mod random;

use std::sync::Arc;

use rspice_veriloga::canonical_ir::cfg::{CfgFunction, CfgValueKind};
use rspice_veriloga::canonical_ir::digital::{
    CanonicalDigitalPlan, DigitalElaborationSeverity, DigitalRadix, DigitalScopeKind,
    DigitalSensitivityOrigin, DigitalSourceLine, DigitalSystemArgument, DigitalSystemCall,
    DigitalSystemCallId, DigitalSystemCallKind, DigitalSystemLane, DigitalValueClass,
};
use rspice_veriloga::canonical_ir::digital_eval::{
    DigitalClock, DigitalEvalError, DigitalFunctionOutcome, DigitalScalar, DigitalTaskControl,
    DigitalTaskOutcome,
};
use rspice_veriloga::canonical_ir::digital_value::FourStateValue;
use rspice_veriloga::canonical_ir::ids::DigitalProcessId;
use rspice_veriloga::canonical_ir::ids::{DigitalSignalId, ValueId};
use rspice_veriloga::four_state::FourStateBit;

pub(crate) use crate::config::{HdlOrigin, HdlOutputRecord, HdlPoint, HdlSeverity, HdlStream};
use crate::xspice::verilog::store::DigitalSignalStore;
use format::{FormatArgument, FormatContext, TimeFormat};

/// Elaboration precedes scheduling, including on a cache hit. Compile-only
/// and executing callers see the same scope, source and severity.
pub(super) fn elaboration_records(
    plan: &CanonicalDigitalPlan,
) -> impl Iterator<Item = HdlOutputRecord> + '_ {
    let messages = plan.elaboration_messages.iter().map(|message| {
        let severity = match message.severity {
            DigitalElaborationSeverity::Info => HdlSeverity::Info,
            DigitalElaborationSeverity::Warning => HdlSeverity::Warning,
        };
        HdlOutputRecord {
            point: HdlPoint::Initialization,
            tick: 0,
            seconds: 0.0,
            stream: HdlStream::Diagnostic { severity },
            text: message.text.clone(),
            origin: HdlEffects::source_origin(
                plan.scopes[message.scope.index()].path.to_string(),
                message.origin.as_ref(),
            ),
        }
    });
    // §9.2.2.3 recommends a diagnostic if always_latch cannot model
    // a latch. Test the linked subscription: a function in another
    // root may supply its only input. The process still runs at t=0.
    messages.chain(plan.processes.iter().filter_map(|process| {
        let sensitivity = process.static_sensitivity.as_ref()?;
        if sensitivity.origin != DigitalSensitivityOrigin::AlwaysLatch
            || !sensitivity.terms.is_empty()
        {
            return None;
        }
        Some(HdlOutputRecord {
            point: HdlPoint::Initialization,
            tick: 0,
            seconds: 0.0,
            stream: HdlStream::Diagnostic {
                severity: HdlSeverity::Warning,
            },
            text: "always_latch has no sensitivity and runs only once at time zero".into(),
            origin: HdlEffects::source_origin(String::new(), process.origin.as_ref()),
        })
    }))
}

/// The run options the effects read, fixed for the host's life.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HdlEffectsConfig {
    pub icarus_compatibility: bool,
    pub default_dump_file: Option<String>,
    pub strict_real_format: bool,
    pub delay_select: crate::config::HdlDelaySelect,
    pub plusargs: Vec<String>,
    pub seed: u32,
    /// The run directory, its confinement, and where writes land.
    pub files: files::HdlFileOptions,
}

/// What ended a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[doc(hidden)]
pub enum HdlFinishKind {
    Finish,
    Stop,
    Fatal,
}

/// A `$finish`, `$stop` or `$fatal` the design executed.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[doc(hidden)]
pub struct HdlFinishRequest {
    pub kind: HdlFinishKind,
    pub level: u8,
    pub site: u32,
    pub tick: u64,
    pub seconds: f64,
    /// `$fatal`'s formatted message; `None` for `$finish` and `$stop`.
    pub message: Option<String>,
}

/// One entry of the monitor region's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum MonitorTask {
    /// A `$strobe`'s or `$fstrobe`'s argument function.
    Strobe(u32),
    /// The active `$monitor`.
    Monitor,
    /// An active `$fmonitor`, by its serial number.
    FileMonitor(u32),
}

/// An active `$fmonitor` (section 17.2.2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileMonitor {
    pub serial: u32,
    pub observer: u32,
    /// The descriptor it writes to, read when it first prints: a later
    /// `$fclose` of that descriptor ends it, even if the descriptor's number
    /// is reused.
    pub descriptor: Option<u32>,
    /// Whether it is in this step's queue.
    #[serde(skip)]
    pub queued: bool,
    /// What it last printed; see [`ActiveMonitor::shown`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<Vec<ShownValue>>,
}

/// The active `$monitor` (section 17.1.3: only one at a time).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ActiveMonitor {
    pub observer: u32,
    pub enabled: bool,
    /// The values of the operands it watches as it last printed them, or
    /// `None` when its next display prints whatever changed: the first one,
    /// and the one `$monitoron` asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<Vec<ShownValue>>,
}

/// One watched operand's value as a monitor printed it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum ShownValue {
    Bits(FourStateValue),
    Integer(i32),
    /// A real, by its bit pattern.
    Real(u64),
}

/// Severity task counts, for a front end's exit status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SeverityCounts {
    pub warnings: u32,
    pub errors: u32,
    pub fatals: u32,
}

/// Where a system call is being performed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallOrigin {
    /// A process reached the call.
    Process(DigitalProcessId, usize),
    /// The monitor region is evaluating a `$strobe`/`$monitor`'s arguments.
    Observer,
}

/// IEEE 1800-2017 12.4.2.1 and 16.4. A suspended process keeps its own reports.
/// When a fork branch ends its reports cannot be flushed by a reused slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingViolation {
    pub thread: Option<usize>,
    pub site: DigitalSystemCallId,
}

/// The effects half of a running digital design.
#[derive(Debug)]
pub(crate) struct HdlEffects {
    pub(super) config: Arc<HdlEffectsConfig>,
    /// Records not yet released to a sink.
    journal: Vec<HdlOutputRecord>,
    /// The design-global `$random` seed (section 17.9.1).
    random_seed: i32,
    /// Each process's `$urandom` stream, created at its first draw.
    urandom: Vec<Option<random::Pcg32>>,
    time_format: TimeFormat,
    monitor: Option<ActiveMonitor>,
    queue: Vec<MonitorTask>,
    violations: Vec<PendingViolation>,
    monitor_queued: bool,
    pub(super) finish: Option<HdlFinishRequest>,
    severities: SeverityCounts,
    coverage: Option<Box<coverage::Coverage>>,
    design_precision: i8,
    /// Open files and the writes not yet released.
    pub(super) files: files::HdlFiles,
    file_monitors: Vec<FileMonitor>,
    next_monitor_serial: u32,
    /// The monitor-region task whose argument function is running.
    evaluating: Option<MonitorTask>,
    dump: dump::Dump,
    /// The variables the run publishes as traces; run wiring, not design
    /// state, so a checkpoint neither saves nor restores it.
    traced: dump::TracedVariables,
}

/// Written out so that `clone_from` refills what a trial image already holds:
/// the host's image is refilled from the accepted one before every candidate
/// that writes it (`host/image.rs`), and the derived form freed and
/// reallocated every journal, queue, file table and dump buffer to copy them,
/// most of which a step leaves empty or unchanged.
impl Clone for HdlEffects {
    fn clone(&self) -> Self {
        let Self {
            config,
            journal,
            random_seed,
            urandom,
            time_format,
            monitor,
            queue,
            violations,
            monitor_queued,
            finish,
            severities,
            coverage,
            design_precision,
            files,
            file_monitors,
            next_monitor_serial,
            evaluating,
            dump,
            traced,
        } = self;
        Self {
            config: config.clone(),
            journal: journal.clone(),
            random_seed: *random_seed,
            urandom: urandom.clone(),
            time_format: time_format.clone(),
            monitor: monitor.clone(),
            queue: queue.clone(),
            violations: violations.clone(),
            monitor_queued: *monitor_queued,
            finish: finish.clone(),
            severities: *severities,
            coverage: coverage.clone(),
            design_precision: *design_precision,
            files: files.clone(),
            file_monitors: file_monitors.clone(),
            next_monitor_serial: *next_monitor_serial,
            evaluating: *evaluating,
            dump: dump.clone(),
            traced: traced.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            config,
            journal,
            random_seed,
            urandom,
            time_format,
            monitor,
            queue,
            violations,
            monitor_queued,
            finish,
            severities,
            coverage,
            design_precision,
            files,
            file_monitors,
            next_monitor_serial,
            evaluating,
            dump,
            traced,
        } = self;
        config.clone_from(&source.config);
        journal.clone_from(&source.journal);
        *random_seed = source.random_seed;
        urandom.clone_from(&source.urandom);
        time_format.clone_from(&source.time_format);
        monitor.clone_from(&source.monitor);
        queue.clone_from(&source.queue);
        violations.clone_from(&source.violations);
        *monitor_queued = source.monitor_queued;
        finish.clone_from(&source.finish);
        *severities = source.severities;
        coverage.clone_from(&source.coverage);
        *design_precision = source.design_precision;
        files.clone_from(&source.files);
        file_monitors.clone_from(&source.file_monitors);
        *next_monitor_serial = source.next_monitor_serial;
        *evaluating = source.evaluating;
        dump.clone_from(&source.dump);
        traced.clone_from(&source.traced);
        // The shared file registry can change while a sibling runs. Debug
        // formatting a mutex observes its lock state, not the trial image.
        debug_assert!(Arc::ptr_eq(config, &source.config));
        debug_assert_eq!(*journal, source.journal);
        debug_assert_eq!(*random_seed, source.random_seed);
        debug_assert_eq!(*urandom, source.urandom);
        debug_assert_eq!(*time_format, source.time_format);
        debug_assert_eq!(*monitor, source.monitor);
        debug_assert_eq!(*queue, source.queue);
        debug_assert_eq!(*violations, source.violations);
        debug_assert_eq!(*monitor_queued, source.monitor_queued);
        debug_assert_eq!(*finish, source.finish);
        debug_assert_eq!(*severities, source.severities);
        debug_assert_eq!(*coverage, source.coverage);
        debug_assert_eq!(*design_precision, source.design_precision);
        debug_assert!(files.same_step_state(&source.files));
        debug_assert_eq!(*file_monitors, source.file_monitors);
        debug_assert_eq!(*next_monitor_serial, source.next_monitor_serial);
        debug_assert_eq!(*evaluating, source.evaluating);
        debug_assert_eq!(*dump, source.dump);
        debug_assert!(traced.same_image(&source.traced));
    }
}

impl HdlEffects {
    /// Whether this is, for the rest of the time step being settled, the
    /// state `saved` was; see `DigitalHost::repeats`.
    ///
    /// What the effects only write out — the output journal, the dump, the
    /// severity counts — is never read back inside the step, so it is left
    /// out; everything a system task reads again is compared.
    pub(crate) fn same_step_state(&self, saved: &Self) -> bool {
        let Self {
            config: _,
            journal: _,
            random_seed,
            urandom,
            time_format,
            monitor,
            queue,
            violations,
            monitor_queued,
            finish,
            severities: _,
            coverage: _,
            design_precision: _,
            files,
            file_monitors,
            next_monitor_serial,
            evaluating,
            dump: _,
            traced: _,
        } = self;
        finish.is_none()
            && saved.finish.is_none()
            && *random_seed == saved.random_seed
            && *urandom == saved.urandom
            // $sformat can write a formatted time back to the design.
            && *time_format == saved.time_format
            && *monitor == saved.monitor
            && *queue == saved.queue
            && *violations == saved.violations
            && *monitor_queued == saved.monitor_queued
            && *file_monitors == saved.file_monitors
            && *next_monitor_serial == saved.next_monitor_serial
            && *evaluating == saved.evaluating
            && files.same_step_state(&saved.files)
    }

    pub(crate) fn new(plan: &CanonicalDigitalPlan) -> Self {
        Self::with_config(plan, Arc::new(HdlEffectsConfig::default()))
    }

    pub(crate) fn with_config(plan: &CanonicalDigitalPlan, config: Arc<HdlEffectsConfig>) -> Self {
        let design_precision = plan.timing.precision_exponent;
        Self {
            random_seed: config.seed as i32,
            config,
            journal: Vec::new(),
            urandom: vec![None; plan.processes.len()],
            time_format: TimeFormat::default_for(design_precision),
            monitor: None,
            queue: Vec::new(),
            violations: Vec::new(),
            monitor_queued: false,
            finish: None,
            severities: SeverityCounts::default(),
            coverage: coverage::Coverage::new(plan),
            design_precision,
            files: files::HdlFiles::default(),
            file_monitors: Vec::new(),
            next_monitor_serial: 0,
            evaluating: None,
            dump: dump::Dump::default(),
            traced: dump::TracedVariables::default(),
        }
    }

    /// Effects for a host starting an analysis afresh: nothing has run, but
    /// the variables a run traces stay traced.
    pub(crate) fn fresh(plan: &CanonicalDigitalPlan, from: &Self) -> Self {
        let mut fresh = Self::with_config(plan, Arc::clone(&from.config));
        fresh.traced = from.traced.fresh();
        fresh
    }

    /// Publish these variables as traces from now on.
    pub(crate) fn trace_variables(&mut self, vars: Vec<dump::TracedVariable>) {
        self.traced = dump::TracedVariables::new(vars);
    }

    pub(crate) fn traced_variables(&self) -> &dump::TracedVariables {
        &self.traced
    }

    /// The traced variables' publications since the last drain.
    pub(crate) fn drain_variable_traces(
        &mut self,
        points: &mut Vec<crate::xspice::event_trace::EventTracePoint>,
    ) {
        self.traced.drain_into(points);
    }

    /// The run's file options: its directory, confinement and store.
    pub(crate) fn file_options(&self) -> &files::HdlFileOptions {
        &self.config.files
    }

    /// Install the run's options before anything has run.
    pub(crate) fn configure(&mut self, config: HdlEffectsConfig) {
        self.random_seed = config.seed as i32;
        self.config = Arc::new(config);
    }

    /// The finish request the design made, if it made one.
    pub(crate) fn finish(&self) -> Option<&HdlFinishRequest> {
        self.finish.as_ref()
    }

    pub(crate) fn severities(&self) -> SeverityCounts {
        self.severities
    }

    /// Take every journaled record, and write every journaled file change to
    /// the run's files; called when a trial commits. A file the host cannot
    /// write is reported as a warning record at the end.
    pub(crate) fn drain_journal(&mut self) -> Vec<HdlOutputRecord> {
        let failures = self.files.release(&self.config.files);
        let mut records = std::mem::take(&mut self.journal);
        if !failures.is_empty() {
            let (tick, seconds) = records
                .last()
                .map_or((0, 0.0), |record| (record.tick, record.seconds));
            for failure in failures {
                self.severities.warnings += 1;
                records.push(HdlOutputRecord {
                    point: HdlPoint::Transient { time: seconds },
                    tick,
                    seconds,
                    stream: HdlStream::Diagnostic {
                        severity: HdlSeverity::Warning,
                    },
                    text: format!("HDL file write failed: {failure}"),
                    origin: HdlOrigin {
                        scope: String::new(),
                        file: String::new(),
                        line: 0,
                        card: None,
                    },
                });
            }
        }
        records
    }

    pub(crate) fn has_journal(&self) -> bool {
        !self.journal.is_empty() || self.files.has_pending()
    }

    pub(crate) fn monitor_region_pending(&self) -> bool {
        !self.queue.is_empty() || !self.violations.is_empty()
    }

    #[inline]
    pub(super) fn flush_violations(&mut self, thread: usize) {
        if !self.violations.is_empty() {
            self.violations
                .retain(|report| report.thread != Some(thread));
        }
    }

    pub(super) fn detach_violations(&mut self, thread: usize) {
        for report in &mut self.violations {
            if report.thread == Some(thread) {
                report.thread = None;
            }
        }
    }

    // #0 matures in Observed, before a reactive write wakes the
    // originating process again. Final reports stay flushable until
    // Postponed, including while a coupled trial holds that region.
    pub(super) fn publish_observed(
        &mut self,
        plan: &CanonicalDigitalPlan,
        clock: Option<DigitalClock>,
    ) {
        if !self.violations.is_empty() {
            self.publish_reports(plan, clock, true);
        }
    }

    pub(super) fn publish_violations(
        &mut self,
        plan: &CanonicalDigitalPlan,
        clock: Option<DigitalClock>,
    ) {
        self.publish_reports(plan, clock, false);
    }

    fn publish_reports(
        &mut self,
        plan: &CanonicalDigitalPlan,
        clock: Option<DigitalClock>,
        observed_only: bool,
    ) {
        use rspice_veriloga::canonical_ir::digital::DeferredDiagnostic;
        let mut kept = 0;
        for index in 0..self.violations.len() {
            let pending = self.violations[index];
            let site = &plan.system_calls[pending.site.index()];
            if observed_only
                && !matches!(
                    site.kind,
                    DigitalSystemCallKind::DeferredReport {
                        postponed: false,
                        ..
                    }
                )
            {
                self.violations[kept] = pending;
                kept += 1;
                continue;
            }
            let (severity, text) = match site.kind {
                DigitalSystemCallKind::DeferredReport { diagnostic, .. } => {
                    let [DigitalSystemArgument::String(text)] = site.arguments.as_slice() else {
                        unreachable!("validated deferred report")
                    };
                    let severity = match diagnostic {
                        DeferredDiagnostic::Info => HdlSeverity::Info,
                        DeferredDiagnostic::Warning => HdlSeverity::Warning,
                        DeferredDiagnostic::Error => HdlSeverity::Error,
                    };
                    (severity, text.to_string())
                }
                DigitalSystemCallKind::DecisionViolation { .. } => {
                    (HdlSeverity::Warning, site.kind.name())
                }
                _ => unreachable!("validated pending diagnostic"),
            };
            match severity {
                HdlSeverity::Error => {
                    self.severities.errors = self.severities.errors.saturating_add(1)
                }
                HdlSeverity::Warning => {
                    self.severities.warnings = self.severities.warnings.saturating_add(1)
                }
                _ => {}
            }
            self.record(plan, site, clock, HdlStream::Diagnostic { severity }, text);
        }
        self.violations.truncate(kept);
    }

    /// Take the monitor region's queue in scheduling order.
    pub(crate) fn take_monitor_region(&mut self) -> Vec<MonitorTask> {
        self.monitor_queued = false;
        for monitor in &mut self.file_monitors {
            monitor.queued = false;
        }
        std::mem::take(&mut self.queue)
    }

    /// The argument function a monitor-region task runs, if it still runs
    /// one; the task is what [`Self::system_task`] sees as being evaluated
    /// until the next call.
    pub(crate) fn observer_for(&mut self, task: MonitorTask) -> Option<u32> {
        let observer = self.task_observer(task);
        self.evaluating = observer.map(|_| task);
        observer
    }

    fn task_observer(&self, task: MonitorTask) -> Option<u32> {
        match task {
            MonitorTask::Strobe(observer) => Some(observer),
            // A display a change made due while monitoring was on still
            // prints if `$monitoroff` ran later in the step.
            MonitorTask::Monitor => self.monitor.as_ref().map(|monitor| monitor.observer),
            MonitorTask::FileMonitor(serial) => self
                .file_monitors
                .iter()
                .find(|monitor| monitor.serial == serial)
                .map(|monitor| monitor.observer),
        }
    }

    fn evaluating_monitor(&self) -> Option<&FileMonitor> {
        let Some(MonitorTask::FileMonitor(serial)) = self.evaluating else {
            return None;
        };
        self.file_monitors
            .iter()
            .find(|monitor| monitor.serial == serial)
    }

    fn evaluating_monitor_mut(&mut self) -> Option<&mut FileMonitor> {
        let Some(MonitorTask::FileMonitor(serial)) = self.evaluating else {
            return None;
        };
        self.file_monitors
            .iter_mut()
            .find(|monitor| monitor.serial == serial)
    }

    /// Whether a change of a signal can matter to anything here.
    pub(crate) fn observes_changes(&self) -> bool {
        self.monitor.as_ref().is_some_and(|monitor| monitor.enabled)
            || !self.file_monitors.is_empty()
            || self.dump.watching()
            || !self.traced.is_empty()
    }

    /// A signal changed: a `$monitor` or `$fmonitor` reading it prints at the
    /// end of the step (sections 17.1.3 and 17.2.2), and a dump and a traced
    /// variable record it.
    pub(crate) fn note_change(&mut self, plan: &CanonicalDigitalPlan, signal: DigitalSignalId) {
        let reads = |observer: u32| {
            plan.observers
                .get(observer as usize)
                .is_some_and(|observer| observer.dependencies.binary_search(&signal).is_ok())
        };
        self.queue_matching_monitors(reads);
        if self.dump.watching() {
            self.dump.note_change(signal);
        }
        self.traced.note_change(signal);
    }

    fn queue_matching_monitors(&mut self, reads: impl Fn(u32) -> bool) {
        if let Some(observer) = self.enabled_monitor()
            && reads(observer)
        {
            self.queue_monitor();
        }
        for monitor in &mut self.file_monitors {
            if !monitor.queued && reads(monitor.observer) {
                monitor.queued = true;
                self.queue.push(MonitorTask::FileMonitor(monitor.serial));
            }
        }
    }

    /// The active `$monitor`'s argument function, if it is enabled.
    pub(crate) fn enabled_monitor(&self) -> Option<u32> {
        self.monitor
            .as_ref()
            .filter(|monitor| monitor.enabled)
            .map(|monitor| monitor.observer)
    }

    fn queue_monitor(&mut self) {
        if !self.monitor_queued && self.enabled_monitor().is_some() {
            self.monitor_queued = true;
            self.queue.push(MonitorTask::Monitor);
        }
    }

    /// Whether the monitor-region task being evaluated prints `args`.
    ///
    /// A `$monitor` or `$fmonitor` prints at the end of a step in which one
    /// of its operands changed value (sections 17.1.3 and 17.2.2). A change
    /// of a signal it reads queues it, but need not change an operand: a
    /// change of `bs[0]` leaves `bs[1]` as it was. So it prints when an
    /// operand differed at any point (the transition observer then clears
    /// `shown`), or when nothing has printed since setup or re-enable. `$time`,
    /// `$stime` and `$realtime`, which the section excepts, read no signal,
    /// and neither does a constant. A `$strobe` always prints.
    fn monitor_has_news(&mut self, plan: &CanonicalDigitalPlan, args: &[DigitalScalar]) -> bool {
        let watching = match self.evaluating {
            Some(MonitorTask::Monitor) => self
                .monitor
                .as_mut()
                .map(|monitor| (monitor.observer, &mut monitor.shown)),
            Some(MonitorTask::FileMonitor(_)) => self
                .evaluating_monitor_mut()
                .map(|monitor| (monitor.observer, &mut monitor.shown)),
            _ => None,
        };
        let Some((observer, shown)) = watching else {
            return true;
        };
        let now = watched_values(plan, observer, args);
        let news = shown.as_ref() != Some(&now);
        *shown = Some(now);
        news
    }

    pub(super) fn report_elaboration(&mut self, plan: &CanonicalDigitalPlan) {
        for record in elaboration_records(plan) {
            if matches!(
                record.stream,
                HdlStream::Diagnostic {
                    severity: HdlSeverity::Warning
                }
            ) {
                self.severities.warnings = self.severities.warnings.saturating_add(1);
            }
            self.journal.push(record);
        }
    }

    fn origin(plan: &CanonicalDigitalPlan, site: &DigitalSystemCall) -> HdlOrigin {
        let scope = plan
            .scopes
            .get(site.scope.index())
            .map_or_else(String::new, |scope| scope.path.to_string());
        Self::source_origin(scope, site.origin.as_ref())
    }

    fn source_origin(scope: String, origin: Option<&DigitalSourceLine>) -> HdlOrigin {
        match origin {
            Some(line) => HdlOrigin {
                scope,
                file: line.file.to_string(),
                line: line.line,
                card: None,
            },
            None => HdlOrigin {
                scope,
                file: String::new(),
                line: 0,
                card: None,
            },
        }
    }

    pub(super) fn record(
        &mut self,
        plan: &CanonicalDigitalPlan,
        site: &DigitalSystemCall,
        clock: Option<DigitalClock>,
        stream: HdlStream,
        text: String,
    ) {
        let (tick, seconds) = clock.map_or((0, 0.0), |clock| (clock.tick, clock.absolute_seconds));
        self.journal.push(HdlOutputRecord {
            point: HdlPoint::Transient { time: seconds },
            tick,
            seconds,
            stream,
            text,
            origin: Self::origin(plan, site),
        });
    }

    /// A record no call site wrote: the dump's own output at the end of a
    /// step.
    fn record_unsited(&mut self, clock: Option<DigitalClock>, stream: HdlStream, text: String) {
        let (tick, seconds) = clock.map_or((0, 0.0), |clock| (clock.tick, clock.absolute_seconds));
        self.journal.push(HdlOutputRecord {
            point: HdlPoint::Transient { time: seconds },
            tick,
            seconds,
            stream,
            text,
            origin: HdlOrigin {
                scope: String::new(),
                file: String::new(),
                line: 0,
                card: None,
            },
        });
    }

    /// A delayed implication reports the failure edge, not the edge
    /// that launched the attempt. Honor the live $timeformat settings.
    #[cold]
    pub(super) fn property_message(
        &self,
        plan: &CanonicalDigitalPlan,
        scope: &rspice_veriloga::canonical_ir::digital::DigitalScope,
        args: &[rspice_veriloga::canonical_ir::digital_properties::PropertyArgument],
        clock: DigitalClock,
    ) -> Result<String, DigitalEvalError> {
        use rspice_veriloga::canonical_ir::digital_eval::clock_value;
        use rspice_veriloga::canonical_ir::digital_properties::PropertyArgument as Arg;
        let scale = scope.time_scale;
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push(match arg {
                Arg::Bits(bits, _) => DigitalScalar::FourState(bits.clone()),
                Arg::Real(v) => DigitalScalar::Real(*v),
                Arg::Time(query) => clock_value(clock, plan, scale, *query)?,
                Arg::Empty | Arg::Literal(_) => continue,
            });
        }
        let mut values = values.iter();
        let decimals = scale
            .unit_exponent()
            .saturating_sub(scale.precision_exponent())
            .max(0)
            .unsigned_abs();
        let args: Vec<_> = args
            .iter()
            .map(|arg| match arg {
                Arg::Empty => FormatArgument::Empty,
                Arg::Literal(text) => FormatArgument::Literal(text),
                _ => {
                    let value = values.next().expect("one value per numeric argument");
                    match arg {
                        Arg::Time(_) if matches!(value, DigitalScalar::Real(_)) => {
                            FormatArgument::RealTime(value, decimals)
                        }
                        _ => FormatArgument::Value(
                            value,
                            matches!(arg, Arg::Bits(_, true) | Arg::Real(_)),
                        ),
                    }
                }
            })
            .collect();
        Ok(format::format_with_real_mode(
            &args,
            &FormatContext {
                radix: DigitalRadix::Decimal,
                scope: &scope.path,
                module: &scope.module,
                time_unit: scale.unit_exponent(),
                time_format: &self.time_format,
            },
            self.config.strict_real_format,
        ))
    }

    /// Record in the same journal as immediate assertions so a rejected
    /// coupled trial cannot leak diagnostics or increment accepted counts.
    pub(super) fn report_property(
        &mut self,
        plan: &CanonicalDigitalPlan,
        property: &rspice_veriloga::canonical_ir::digital_properties::DigitalProperty,
        clock: DigitalClock,
        failed: bool,
        detail: String,
    ) {
        let scope = &plan.scopes[property.scope.index()];
        let severity = if failed {
            self.severities.errors = self.severities.errors.saturating_add(1);
            HdlSeverity::Error
        } else {
            HdlSeverity::Info
        };
        let label = property.label.as_deref().unwrap_or("<unnamed>");
        self.journal.push(HdlOutputRecord {
            point: HdlPoint::Transient {
                time: clock.absolute_seconds,
            },
            tick: clock.tick,
            seconds: clock.absolute_seconds,
            stream: HdlStream::Diagnostic { severity },
            text: format!(
                "{} property {label} {detail}",
                if property.assumption {
                    "assume"
                } else {
                    "assert"
                }
            ),
            origin: HdlOrigin {
                scope: scope.path.to_string(),
                file: property
                    .origin
                    .as_ref()
                    .map_or_else(String::new, |o| o.file.to_string()),
                line: property.origin.as_ref().map_or(0, |o| o.line),
                card: None,
            },
        });
    }

    /// A warning record no call site wrote: the dump's own failures.
    pub(crate) fn warn_unsited(&mut self, clock: Option<DigitalClock>, message: &str) {
        self.warn_at(clock, message, None);
    }

    /// A warning record no call site wrote, placed at `origin`: a timing
    /// check's violation at the check (IEEE 1364-2005 section 15).
    pub(crate) fn warn_at(
        &mut self,
        clock: Option<DigitalClock>,
        message: &str,
        origin: Option<&DigitalSourceLine>,
    ) {
        self.severities.warnings += 1;
        let (tick, seconds) = clock.map_or((0, 0.0), |clock| (clock.tick, clock.absolute_seconds));
        self.journal.push(HdlOutputRecord {
            point: HdlPoint::Transient { time: seconds },
            tick,
            seconds,
            stream: HdlStream::Diagnostic {
                severity: HdlSeverity::Warning,
            },
            text: message.to_owned(),
            origin: HdlOrigin {
                scope: String::new(),
                file: origin.map_or_else(String::new, |origin| origin.file.to_string()),
                line: origin.map_or(0, |origin| origin.line),
                card: None,
            },
        });
    }

    /// Format a display-family call's arguments, starting at `first`.
    fn format(
        &self,
        plan: &CanonicalDigitalPlan,
        site: &DigitalSystemCall,
        args: &[DigitalScalar],
        first: usize,
        (radix, store): (DigitalRadix, &DigitalSignalStore),
    ) -> Result<String, DigitalEvalError> {
        self.format_with(plan, site, args, first, (radix, store), None)
    }

    /// Format arguments from `first`, led by `leading`, a format string
    /// `$sformat` read from a variable rather than a literal.
    fn format_with(
        &self,
        plan: &CanonicalDigitalPlan,
        site: &DigitalSystemCall,
        args: &[DigitalScalar],
        first: usize,
        (radix, store): (DigitalRadix, &DigitalSignalStore),
        leading: Option<&str>,
    ) -> Result<String, DigitalEvalError> {
        self.format_checked(plan, site, args, first, (radix, store), (leading, None))
    }

    fn format_checked(
        &self,
        plan: &CanonicalDigitalPlan,
        site: &DigitalSystemCall,
        args: &[DigitalScalar],
        first: usize,
        (radix, store): (DigitalRadix, &DigitalSignalStore),
        (leading, notices): (Option<&str>, Option<&mut Vec<String>>),
    ) -> Result<String, DigitalEvalError> {
        // The `%v` text of each whole-net operand, read now: a strength is
        // the net's, not the value the operand evaluated to.
        let strengths: Vec<(u32, String)> = site
            .nets
            .iter()
            .map(|net| {
                let text = store
                    .strengths_of(net.signal)
                    .iter()
                    .rev()
                    .map(|bit| bit.display())
                    .collect::<Vec<_>>()
                    // Icarus Verilog joins a vector's bits with `_`.
                    .join("_");
                (net.operand, text)
            })
            .collect();
        let scope = plan.scopes.get(site.scope.index());
        let context = FormatContext {
            radix,
            scope: scope.map_or("", |scope| scope.path.as_str()),
            module: scope.map_or("", |scope| scope.module.as_str()),
            time_unit: site.time_scale.unit_exponent(),
            time_format: &self.time_format,
        };
        let inputs = &site.arguments[first.min(site.arguments.len())..];
        // Fixed slots keep borrowed texts stable while evaluating nested
        // calls. Ordinary output sites need no string storage here.
        let count = inputs
            .iter()
            .filter(|arg| matches!(arg, DigitalSystemArgument::Format { .. }))
            .count();
        let mut texts = vec![String::new(); count];
        let mut slots = texts.iter_mut();
        let mut arguments = Vec::with_capacity(inputs.len() + 1);
        if let Some(leading) = leading {
            arguments.push(FormatArgument::Literal(leading));
        }
        for argument in inputs {
            if let DigitalSystemArgument::Format { inputs } = argument {
                let start = arguments
                    .len()
                    .checked_sub(*inputs as usize)
                    .ok_or_else(|| DigitalEvalError::SystemCallFailed {
                        site: site.id,
                        detail: "nested format input count is out of range".into(),
                    })?;
                let slot = slots.next().expect("one slot per nested format");
                *slot = format::format_with_real_mode(
                    &arguments[start..],
                    &FormatContext {
                        radix: DigitalRadix::Decimal,
                        ..context
                    },
                    self.config.strict_real_format,
                );
                arguments.truncate(start);
                arguments.push(FormatArgument::Text(slot));
                continue;
            }
            arguments.push(match argument {
                DigitalSystemArgument::Empty => FormatArgument::Empty,
                DigitalSystemArgument::String(text) => FormatArgument::Literal(text.as_str()),
                DigitalSystemArgument::Value { operand, class } => {
                    let value = args.get(*operand as usize).ok_or_else(|| {
                        DigitalEvalError::SystemCallFailed {
                            site: site.id,
                            detail: "an operand the site names is missing".into(),
                        }
                    })?;
                    let signed = matches!(class, DigitalValueClass::FourState { signed: true, .. });
                    match strengths.iter().find(|(net, _)| net == operand) {
                        Some((_, text)) => FormatArgument::Net(value, signed, text),
                        None => FormatArgument::Value(value, signed),
                    }
                }
                DigitalSystemArgument::RealTime { operand } => {
                    let value = args.get(*operand as usize).ok_or_else(|| {
                        DigitalEvalError::SystemCallFailed {
                            site: site.id,
                            detail: "an operand the site names is missing".into(),
                        }
                    })?;
                    let decimals = site
                        .time_scale
                        .unit_exponent()
                        .saturating_sub(site.time_scale.precision_exponent())
                        .max(0)
                        .unsigned_abs();
                    FormatArgument::RealTime(value, decimals)
                }
                // A display-family call has no other argument kinds.
                _ => FormatArgument::Empty,
            });
        }
        Ok(format::format_with_notices(
            &arguments,
            &context,
            self.config.strict_real_format,
            notices,
        ))
    }

    /// Perform a system task enable. `store` is the design's signals, which
    /// `$readmem*` and `$fread` load and the dump reads.
    pub(crate) fn system_task(
        &mut self,
        plan: &CanonicalDigitalPlan,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
        clock: Option<DigitalClock>,
        origin: CallOrigin,
        store: &mut DigitalSignalStore,
    ) -> Result<DigitalTaskOutcome, DigitalEvalError> {
        let site =
            plan.system_calls
                .get(site.index())
                .ok_or(DigitalEvalError::SystemCallUnavailable {
                    site,
                    detail: "the plan declares no such site".into(),
                })?;
        if site.kind.lane() == DigitalSystemLane::Files && !site.kind.is_function() {
            return self.file_task(plan, site, args, clock, origin, store);
        }
        let mut outcome = DigitalTaskOutcome::CONTINUE;
        match site.kind {
            DigitalSystemCallKind::Display(radix) | DigitalSystemCallKind::Write(radix) => {
                let mut notices = Vec::new();
                let collect = self.config.icarus_compatibility.then_some(&mut notices);
                let mut text =
                    self.format_checked(plan, site, args, 0, (radix, store), (None, collect))?;
                for notice in notices {
                    self.warn(plan, site, clock, &notice);
                }
                if matches!(site.kind, DigitalSystemCallKind::Display(_)) {
                    text.push('\n');
                }
                self.record(plan, site, clock, HdlStream::Stdout, text);
            }
            DigitalSystemCallKind::Strobe(radix) | DigitalSystemCallKind::Monitor(radix) => {
                match origin {
                    CallOrigin::Observer => {
                        if !self.monitor_has_news(plan, args) {
                            return Ok(outcome);
                        }
                        let mut text = self.format(plan, site, args, 0, (radix, store))?;
                        text.push('\n');
                        self.record(plan, site, clock, HdlStream::Stdout, text);
                    }
                    CallOrigin::Process(..) => {
                        let observer = site.observer.ok_or(DigitalEvalError::SystemCallFailed {
                            site: site.id,
                            detail: "an observer call has no argument function".into(),
                        })?;
                        if matches!(site.kind, DigitalSystemCallKind::Strobe(_)) {
                            self.queue.push(MonitorTask::Strobe(observer));
                        } else {
                            // Section 17.1.3: a new `$monitor` replaces the
                            // active one and prints at the end of this step.
                            self.monitor = Some(ActiveMonitor {
                                observer,
                                enabled: true,
                                shown: None,
                            });
                            self.queue.retain(|task| *task != MonitorTask::Monitor);
                            self.monitor_queued = false;
                            self.queue_monitor();
                        }
                    }
                }
            }
            DigitalSystemCallKind::MonitorOn => {
                if let Some(monitor) = &mut self.monitor {
                    monitor.enabled = true;
                    monitor.shown = None;
                }
                // Section 17.1.3: turning monitoring on prints the arguments
                // at the end of this step whether or not they changed.
                self.queue_monitor();
            }
            DigitalSystemCallKind::MonitorOff => {
                // Section 17.1.3 turns the watching off. A display an earlier
                // change in this step made due is left to print, as Icarus
                // Verilog prints it; the section does not withdraw it. A
                // change the running process made is not dispatched until it
                // yields, so it is found among the store's changes.
                self.observe_monitor(plan, store, store.pending_changes());
                if let Some(monitor) = &mut self.monitor {
                    monitor.enabled = false;
                }
            }
            DigitalSystemCallKind::Finish | DigitalSystemCallKind::Stop => {
                let stop = site.kind == DigitalSystemCallKind::Stop;
                let level = site.level.unwrap_or(1);
                self.halt(
                    plan,
                    site,
                    clock,
                    if stop {
                        HdlFinishKind::Stop
                    } else {
                        HdlFinishKind::Finish
                    },
                    level,
                    None,
                );
                self.record(
                    plan,
                    site,
                    clock,
                    HdlStream::Finish { stop, level },
                    String::new(),
                );
                outcome.control = DigitalTaskControl::Halt;
            }
            DigitalSystemCallKind::DecisionViolation { .. }
            | DigitalSystemCallKind::DeferredReport { .. } => {
                if let CallOrigin::Process(_, thread) = origin {
                    self.violations.push(PendingViolation {
                        thread: Some(thread),
                        site: site.id,
                    });
                } else {
                    // An observer cannot enqueue new assertion actions.
                    if matches!(site.kind, DigitalSystemCallKind::DeferredReport { .. }) {
                        return Err(DigitalEvalError::SystemCallUnavailable {
                            site: site.id,
                            detail: "deferred assertion inside a monitor argument".into(),
                        });
                    }
                    // A monitor argument is already executing after settling.
                    self.severities.warnings += 1;
                    self.record(
                        plan,
                        site,
                        clock,
                        HdlStream::Diagnostic {
                            severity: HdlSeverity::Warning,
                        },
                        site.kind.name(),
                    );
                }
            }
            DigitalSystemCallKind::Info
            | DigitalSystemCallKind::Warning
            | DigitalSystemCallKind::Error
            | DigitalSystemCallKind::Fatal => {
                let severity = match site.kind {
                    DigitalSystemCallKind::Info => HdlSeverity::Info,
                    DigitalSystemCallKind::Warning => {
                        self.severities.warnings += 1;
                        HdlSeverity::Warning
                    }
                    DigitalSystemCallKind::Error => {
                        self.severities.errors += 1;
                        HdlSeverity::Error
                    }
                    _ => {
                        self.severities.fatals += 1;
                        HdlSeverity::Fatal
                    }
                };
                let text = self.format(plan, site, args, 0, (DigitalRadix::Decimal, store))?;
                let message = (site.kind == DigitalSystemCallKind::Fatal)
                    .then(|| text.trim_end_matches(['\r', '\n']).to_owned());
                self.record(plan, site, clock, HdlStream::Diagnostic { severity }, text);
                if let Some(message) = message {
                    self.halt(
                        plan,
                        site,
                        clock,
                        HdlFinishKind::Fatal,
                        site.level.unwrap_or(1),
                        Some(message),
                    );
                    outcome.control = DigitalTaskControl::Halt;
                }
            }
            DigitalSystemCallKind::TimeFormat => {
                self.time_format = self.time_format_from(site, args)?;
            }
            DigitalSystemCallKind::PrintTimeScale => {
                // IEEE 1364-2005 section 17.4.2 uses the enclosing module for
                // a bare call. The finer lexical scope still belongs to %m.
                let scope = match site.arguments.as_slice() {
                    [] => std::iter::successors(plan.scopes.get(site.scope.index()), |scope| {
                        scope.parent.and_then(|id| plan.scopes.get(id.index()))
                    })
                    .take(plan.scopes.len())
                    .find(|scope| scope.kind == DigitalScopeKind::Module),
                    [DigitalSystemArgument::Scope(id)] => plan
                        .scopes
                        .get(id.index())
                        .filter(|scope| scope.kind == DigitalScopeKind::Module),
                    _ => None,
                }
                .ok_or_else(|| DigitalEvalError::SystemCallFailed {
                    site: site.id,
                    detail: "$printtimescale requires a declared module instance".into(),
                })?;
                let text = format!(
                    "Time scale of ({}) is {} / {}\n",
                    scope.path,
                    format::time_unit_name(scope.time_scale.unit_exponent()),
                    format::time_unit_name(scope.time_scale.precision_exponent())
                );
                self.record(plan, site, clock, HdlStream::Stdout, text);
            }
            kind if kind.is_function() => {
                // A function enabled as a task: its value is discarded, its
                // outputs still land.
                let process = match origin {
                    CallOrigin::Process(process, _) => Some(process),
                    CallOrigin::Observer => None,
                };
                let result = self.function(plan, site, args, process, clock, store)?;
                outcome.outputs = result.outputs;
            }
            other => {
                return Err(DigitalEvalError::SystemCallUnavailable {
                    site: site.id,
                    detail: format!("`{}` has no task behaviour", other.name()),
                });
            }
        }
        Ok(outcome)
    }

    fn halt(
        &mut self,
        plan: &CanonicalDigitalPlan,
        site: &DigitalSystemCall,
        clock: Option<DigitalClock>,
        kind: HdlFinishKind,
        level: u8,
        message: Option<String>,
    ) {
        if self.finish.is_none() {
            self.dump_end(plan, Some(site), clock);
            let (tick, seconds) =
                clock.map_or((0, 0.0), |clock| (clock.tick, clock.absolute_seconds));
            self.finish = Some(HdlFinishRequest {
                kind,
                level,
                site: site.id.0,
                tick,
                seconds,
                message,
            });
        }
    }

    /// `$timeformat(units, precision, suffix, minimum_width)`, or the
    /// defaults with no arguments (section 17.3.2).
    fn time_format_from(
        &self,
        site: &DigitalSystemCall,
        args: &[DigitalScalar],
    ) -> Result<TimeFormat, DigitalEvalError> {
        let mut format = TimeFormat::default_for(self.design_precision);
        for (position, argument) in site.arguments.iter().enumerate() {
            match (position, argument) {
                (2, DigitalSystemArgument::String(text)) => format.suffix = text.to_string(),
                (_, DigitalSystemArgument::Value { operand, class }) => {
                    let signed = matches!(class, DigitalValueClass::FourState { signed: true, .. });
                    let value = integer_of(args.get(*operand as usize), signed).ok_or(
                        DigitalEvalError::SystemCallFailed {
                            site: site.id,
                            detail: "a `$timeformat` argument is not a known integer".into(),
                        },
                    )?;
                    match position {
                        0 => {
                            if !(-15..=0).contains(&value) {
                                return Err(DigitalEvalError::SystemCallFailed {
                                    site: site.id,
                                    detail: format!(
                                        "`$timeformat` units {value} are outside 0 to -15 \
                                         (IEEE 1364-2005 table 17-9)"
                                    ),
                                });
                            }
                            format.units = value as i8;
                        }
                        1 => format.precision = value.clamp(0, 30) as u8,
                        3 => format.min_width = value.clamp(0, 1 << 20) as u32,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(format)
    }

    /// Call a system function.
    pub(crate) fn system_function(
        &mut self,
        plan: &CanonicalDigitalPlan,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
        process: Option<DigitalProcessId>,
        clock: Option<DigitalClock>,
        store: &mut DigitalSignalStore,
    ) -> Result<DigitalFunctionOutcome, DigitalEvalError> {
        let site =
            plan.system_calls
                .get(site.index())
                .ok_or(DigitalEvalError::SystemCallUnavailable {
                    site,
                    detail: "the plan declares no such site".into(),
                })?;
        self.function(plan, site, args, process, clock, store)
    }

    fn function(
        &mut self,
        plan: &CanonicalDigitalPlan,
        site: &DigitalSystemCall,
        args: &[DigitalScalar],
        process: Option<DigitalProcessId>,
        clock: Option<DigitalClock>,
        store: &mut DigitalSignalStore,
    ) -> Result<DigitalFunctionOutcome, DigitalEvalError> {
        use DigitalSystemCallKind as Kind;
        if site.kind.lane() == DigitalSystemLane::Files {
            return self.file_function(plan, site, args, clock, store);
        }
        let operand = |index: usize| -> Option<(&DigitalScalar, bool)> {
            let (operand, class) = match site.arguments.get(index)? {
                DigitalSystemArgument::Value { operand, class } => (*operand, *class),
                DigitalSystemArgument::Output {
                    operand: Some(operand),
                    class,
                    ..
                } => (*operand, *class),
                _ => return None,
            };
            let signed = matches!(class, DigitalValueClass::FourState { signed: true, .. });
            args.get(operand as usize).map(|value| (value, signed))
        };
        let integer_argument = |index: usize| -> Result<i32, DigitalEvalError> {
            let (value, signed) = operand(index).ok_or(DigitalEvalError::SystemCallFailed {
                site: site.id,
                detail: format!("argument {} is missing", index + 1),
            })?;
            Ok(integer_of(Some(value), signed).map_or(0, |value| value as i32))
        };
        let signed_word = |value: i32| {
            DigitalScalar::FourState(FourStateValue::from_u64(32, value as u32 as u64))
        };
        let output_word = |value: i32, index: usize| -> DigitalScalar {
            match site.arguments.get(index) {
                Some(DigitalSystemArgument::Output {
                    class: DigitalValueClass::Real,
                    ..
                }) => DigitalScalar::Real(f64::from(value)),
                _ => signed_word(value),
            }
        };
        let seeded = |this: &mut Self,
                      draw: &dyn Fn(&mut i32) -> random::Distribution|
         -> Result<DigitalFunctionOutcome, DigitalEvalError> {
            let mut seed = integer_argument(0)?;
            match draw(&mut seed) {
                random::Distribution::Value(value) => Ok(DigitalFunctionOutcome {
                    value: signed_word(value),
                    outputs: vec![output_word(seed, 0)],
                }),
                random::Distribution::Invalid(message) => {
                    this.warn(plan, site, clock, message);
                    Ok(DigitalFunctionOutcome {
                        value: signed_word(0),
                        outputs: vec![output_word(seed, 0)],
                    })
                }
            }
        };
        match site.kind {
            Kind::ImmediateCover | Kind::ImmediateCheck { .. } => {
                let success = integer_argument(0)? == 1;
                self.observe_immediate(site.id, success)?;
                Ok(DigitalFunctionOutcome {
                    value: signed_word(i32::from(success)),
                    outputs: Vec::new(),
                })
            }
            Kind::Random => {
                if site.arguments.is_empty() {
                    let value = random::random(&mut self.random_seed);
                    Ok(DigitalFunctionOutcome {
                        value: signed_word(value),
                        outputs: Vec::new(),
                    })
                } else {
                    let mut seed = integer_argument(0)?;
                    let value = random::random(&mut seed);
                    Ok(DigitalFunctionOutcome {
                        value: signed_word(value),
                        outputs: vec![output_word(seed, 0)],
                    })
                }
            }
            Kind::DistUniform => {
                let (start, end) = (integer_argument(1)?, integer_argument(2)?);
                seeded(self, &|seed| {
                    random::Distribution::Value(random::dist_uniform(seed, start, end))
                })
            }
            Kind::DistNormal => {
                let (mean, deviation) = (integer_argument(1)?, integer_argument(2)?);
                seeded(self, &|seed| random::dist_normal(seed, mean, deviation))
            }
            Kind::DistExponential => {
                let mean = integer_argument(1)?;
                seeded(self, &|seed| random::dist_exponential(seed, mean))
            }
            Kind::DistPoisson => {
                let mean = integer_argument(1)?;
                seeded(self, &|seed| random::dist_poisson(seed, mean))
            }
            Kind::DistChiSquare => {
                let degrees = integer_argument(1)?;
                seeded(self, &|seed| random::dist_chi_square(seed, degrees))
            }
            Kind::DistT => {
                let degrees = integer_argument(1)?;
                seeded(self, &|seed| random::dist_t(seed, degrees))
            }
            Kind::DistErlang => {
                let (k, mean) = (integer_argument(1)?, integer_argument(2)?);
                seeded(self, &|seed| random::dist_erlang(seed, k, mean))
            }
            Kind::Urandom | Kind::UrandomRange => {
                // 1800 section 18.13.1: an explicit seed restarts the calling
                // thread's stream; section 18.13.2 swaps reversed bounds.
                let reseed = if site.kind == Kind::Urandom && !site.arguments.is_empty() {
                    Some(integer_argument(0)? as u32)
                } else {
                    None
                };
                let range = if site.kind == Kind::UrandomRange {
                    let maximum = integer_argument(0)? as u32;
                    let minimum = if site.arguments.len() > 1 {
                        integer_argument(1)? as u32
                    } else {
                        0
                    };
                    Some((maximum, minimum))
                } else {
                    None
                };
                let generator = self.urandom_stream(plan, process, site)?;
                if let Some(seed) = reseed {
                    *generator = random::Pcg32::from_seed(seed);
                }
                let value = match range {
                    Some((maximum, minimum)) => generator.range(maximum, minimum),
                    None => generator.next_u32(),
                };
                Ok(DigitalFunctionOutcome {
                    value: DigitalScalar::FourState(FourStateValue::from_u64(32, u64::from(value))),
                    outputs: Vec::new(),
                })
            }
            Kind::TestPlusargs => {
                let name =
                    string_argument(site, args, 0).ok_or(DigitalEvalError::SystemCallFailed {
                        site: site.id,
                        detail: "`$test$plusargs` needs a string".into(),
                    })?;
                let found = plusargs::test(&self.config.plusargs, &name);
                Ok(DigitalFunctionOutcome {
                    value: signed_word(i32::from(found)),
                    outputs: Vec::new(),
                })
            }
            Kind::ValuePlusargs => {
                let format =
                    string_argument(site, args, 0).ok_or(DigitalEvalError::SystemCallFailed {
                        site: site.id,
                        detail: "`$value$plusargs` needs a format string".into(),
                    })?;
                let Some(DigitalSystemArgument::Output { class, .. }) = site.arguments.get(1)
                else {
                    return Err(DigitalEvalError::SystemCallFailed {
                        site: site.id,
                        detail: "`$value$plusargs` needs a variable to assign".into(),
                    });
                };
                let converted =
                    plusargs::value(&self.config.plusargs, &format, *class).map_err(|detail| {
                        DigitalEvalError::SystemCallFailed {
                            site: site.id,
                            detail,
                        }
                    })?;
                // An unmatched plusarg leaves the variable alone (section
                // 17.10.2), which is a write-back of what it already holds.
                let (found, output) = match converted {
                    Some(value) => (1, value),
                    None => (
                        0,
                        current_output(site, args).unwrap_or_else(|| unknown_of(*class)),
                    ),
                };
                Ok(DigitalFunctionOutcome {
                    value: signed_word(found),
                    outputs: vec![output],
                })
            }
            other => Err(DigitalEvalError::SystemCallUnavailable {
                site: site.id,
                detail: format!("`{}` has no function behaviour", other.name()),
            }),
        }
    }

    fn urandom_stream(
        &mut self,
        plan: &CanonicalDigitalPlan,
        process: Option<DigitalProcessId>,
        site: &DigitalSystemCall,
    ) -> Result<&mut random::Pcg32, DigitalEvalError> {
        let process = process.ok_or(DigitalEvalError::SystemCallFailed {
            site: site.id,
            detail: "`$urandom` runs only in a process".into(),
        })?;
        let index = usize::from(process);
        if index >= self.urandom.len() {
            self.urandom.resize(index + 1, None);
        }
        if self.urandom[index].is_none() {
            // The process's identity is its scope path and where it was
            // written, so adding a process elsewhere moves nothing here.
            let scope = plan
                .scopes
                .get(site.scope.index())
                .map_or("", |scope| scope.path.as_str());
            let span = plan
                .process(process)
                .map_or(0, |process| process.span.start);
            let identity = format!("{scope}@{span}");
            self.urandom[index] = Some(random::Pcg32::for_process(self.config.seed, &identity));
        }
        Ok(self.urandom[index].as_mut().expect("seeded stream"))
    }

    fn warn(
        &mut self,
        plan: &CanonicalDigitalPlan,
        site: &DigitalSystemCall,
        clock: Option<DigitalClock>,
        message: &str,
    ) {
        self.severities.warnings += 1;
        let text = format!("{}: {message}", site.kind.name());
        self.record(
            plan,
            site,
            clock,
            HdlStream::Diagnostic {
                severity: HdlSeverity::Warning,
            },
            text,
        );
    }

    /// Restore the state a checkpoint saved for `plan`.
    pub(crate) fn restore_state(
        &mut self,
        plan: &CanonicalDigitalPlan,
        image: &checkpoint::EffectsImage,
    ) -> Result<(), String> {
        image.restore_into(plan, self)
    }
}

fn observer_operands(function: &CfgFunction) -> &[ValueId] {
    function
        .values
        .iter()
        .rev()
        .find_map(|value| match &value.kind {
            CfgValueKind::DigitalSystemTask { args, .. } => Some(args.as_slice()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The values of observer `observer`'s operands that read a signal, from the
/// operands `args` its system task node received.
fn watched_values(
    plan: &CanonicalDigitalPlan,
    observer: u32,
    args: &[DigitalScalar],
) -> Vec<ShownValue> {
    let Some(function) = plan
        .observers
        .get(observer as usize)
        .map(|observer| &observer.function)
    else {
        return Vec::new();
    };
    let mut memo = vec![None; function.values.len()];
    observer_operands(function)
        .iter()
        .zip(args)
        .filter(|(operand, _)| reads_signal(function, **operand, &mut memo))
        .map(|(_, value)| match value {
            DigitalScalar::FourState(bits) => ShownValue::Bits(bits.clone()),
            DigitalScalar::Integer(integer) => ShownValue::Integer(*integer),
            DigitalScalar::Real(real) => ShownValue::Real(real.to_bits()),
            DigitalScalar::Effect => ShownValue::Integer(0),
        })
        .collect()
}

/// Whether `value` reads a signal, directly or through its operands: the
/// reads an observer's dependencies are made of.
fn reads_signal(function: &CfgFunction, value: ValueId, memo: &mut [Option<bool>]) -> bool {
    let index = usize::from(value);
    if let Some(known) = memo.get(index).copied().flatten() {
        return known;
    }
    let kind = &function.value(value).kind;
    let reads = matches!(
        kind,
        CfgValueKind::DigitalSignalRead { .. }
            | CfgValueKind::DigitalRealSignalRead { .. }
            | CfgValueKind::DigitalArrayRead { .. }
            | CfgValueKind::DigitalAnalogVariable { .. }
            | CfgValueKind::DigitalAnalogPotential { .. }
            | CfgValueKind::DigitalAnalogFlow { .. }
    ) || kind
        .operands()
        .into_iter()
        .any(|operand| reads_signal(function, operand, memo));
    if let Some(slot) = memo.get_mut(index) {
        *slot = Some(reads);
    }
    reads
}

fn unknown_of(class: DigitalValueClass) -> DigitalScalar {
    match class {
        DigitalValueClass::FourState { width, .. } => {
            DigitalScalar::FourState(FourStateValue::splat(width, FourStateBit::Unknown))
        }
        DigitalValueClass::Real => DigitalScalar::Real(0.0),
    }
}

/// The value an output argument held before the call, when it was read.
fn current_output(site: &DigitalSystemCall, args: &[DigitalScalar]) -> Option<DigitalScalar> {
    site.arguments.iter().find_map(|argument| match argument {
        DigitalSystemArgument::Output {
            operand: Some(operand),
            ..
        } => args.get(*operand as usize).cloned(),
        _ => None,
    })
}

/// A known integer's value, two's complement under `signed`.
fn integer_of(value: Option<&DigitalScalar>, signed: bool) -> Option<i64> {
    match value? {
        DigitalScalar::FourState(bits) => {
            let low = bits.resized(bits.width().min(64));
            let value = low.to_integer(signed && bits.width() <= 64)?;
            // A value wider than 64 bits keeps its low 64, as a C cast does.
            Some(i64::try_from(value).unwrap_or(value as i64))
        }
        DigitalScalar::Integer(value) => Some(i64::from(*value)),
        DigitalScalar::Real(value) => value.is_finite().then(|| value.round() as i64),
        DigitalScalar::Effect => None,
    }
}

/// A string argument: a literal, or a packed value read eight bits per
/// character with leading NULs dropped.
pub(super) fn string_argument(
    site: &DigitalSystemCall,
    args: &[DigitalScalar],
    index: usize,
) -> Option<String> {
    match site.arguments.get(index)? {
        DigitalSystemArgument::String(text) => Some(text.to_string()),
        DigitalSystemArgument::Value { operand, .. } => {
            let DigitalScalar::FourState(bits) = args.get(*operand as usize)? else {
                return None;
            };
            let bytes = bits.width().div_ceil(8);
            let mut text = String::new();
            for byte in (0..bytes).rev() {
                let value = (0..8).fold(0u8, |value, bit| {
                    let index = byte * 8 + bit;
                    if index < bits.width() && bits.bit(index) == FourStateBit::One {
                        value | 1 << bit
                    } else {
                        value
                    }
                });
                if value != 0 {
                    text.push(char::from(value));
                }
            }
            Some(text)
        }
        _ => None,
    }
}
