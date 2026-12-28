//! The effects section of a host checkpoint image.
//!
//! Randomness, `$timeformat`, the active `$monitor` and the severity counts
//! are design state like any signal, and a resumed run must continue them
//! exactly. The journal is not saved: a checkpoint is taken at an accepted,
//! settled boundary, where the journal has been released, and capture refuses
//! otherwise. The monitor region's queue is saved: a mixed run holds it until
//! time leaves its tick, so an accepted point can carry one. A finished run
//! cannot be checkpointed at all.
//!
//! # Files
//!
//! The file table rides in the same section: every open handle, the active
//! `$fmonitor`s and the dump. A resumed run reopens each written file and
//! cuts it back to what it held at the checkpoint, so whatever the first run
//! wrote after it is discarded; each read file is read again, and must be
//! what the handle was reading.

use super::dump::{Dump, DumpPhase};
use super::files::HandleImage;
use super::{
    ActiveMonitor, FileMonitor, HdlEffects, MonitorTask, SeverityCounts, format::TimeFormat,
    random::Pcg32,
};
use serde::{Deserialize, Serialize};

/// Saved effects state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffectsImage {
    pub random_seed: i32,
    /// Per process; `None` for a process that has not drawn yet.
    pub urandom: Vec<Option<Pcg32>>,
    pub time_format: TimeFormat,
    pub monitor: Option<ActiveMonitor>,
    pub severities: SeverityCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Box<super::coverage::Coverage>>,
    /// The monitor region held at the checkpoint's tick, in scheduling order;
    /// absent when none is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub monitor_region: Vec<MonitorTask>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<super::PendingViolation>,
    /// Open files, `$fmonitor`s and the dump; absent when there are none.
    #[serde(default, skip_serializing_if = "FilesImage::is_empty")]
    pub files: FilesImage,
}

/// The file table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FilesImage {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<HandleImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub monitors: Vec<FileMonitor>,
    #[serde(default)]
    pub next_monitor: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dump: Option<Dump>,
}

impl FilesImage {
    fn is_empty(&self) -> bool {
        self.handles.is_empty()
            && self.monitors.is_empty()
            && self.next_monitor == 0
            && self.dump.is_none()
    }
}

impl EffectsImage {
    pub(crate) fn capture(effects: &HdlEffects) -> Result<Self, String> {
        if effects.finish.is_some() {
            return Err(
                "a run that executed `$finish`, `$stop` or `$fatal` cannot be checkpointed".into(),
            );
        }
        if !effects.journal.is_empty() {
            return Err("HDL output is not drained".into());
        }
        if !effects.traced.is_drained() {
            return Err("traced HDL variable publications are not drained".into());
        }
        if matches!(effects.dump.phase, DumpPhase::Selecting(_)) {
            return Err("a `$dumpvars` selection has not been written".into());
        }
        Ok(Self {
            random_seed: effects.random_seed,
            urandom: effects.urandom.clone(),
            time_format: effects.time_format.clone(),
            monitor: effects.monitor.clone(),
            severities: effects.severities,
            coverage: effects.coverage.clone(),
            monitor_region: effects.queue.clone(),
            violations: effects.violations.clone(),
            files: FilesImage {
                handles: effects.files.capture()?,
                monitors: effects.file_monitors.clone(),
                next_monitor: effects.next_monitor_serial,
                dump: (effects.dump.phase != DumpPhase::Idle || effects.dump.name.is_some())
                    .then(|| effects.dump.clone()),
            },
        })
    }

    pub(crate) fn restore_into(
        &self,
        plan: &rspice_veriloga::canonical_ir::digital::CanonicalDigitalPlan,
        effects: &mut HdlEffects,
    ) -> Result<(), String> {
        if self
            .files
            .monitors
            .iter()
            .any(|monitor| monitor.observer as usize >= plan.observers.len())
        {
            return Err("host effects name an undeclared `$fmonitor`".into());
        }
        if self.files.dump.as_ref().is_some_and(|dump| {
            dump.vars
                .iter()
                .any(|var| var.signal as usize >= plan.signals.len())
        }) {
            return Err("the checkpointed dump names an undeclared signal".into());
        }
        if self.urandom.len() > effects.urandom.len() {
            return Err(
                "checkpoint has more `$urandom` streams than the design has processes".into(),
            );
        }
        if !(-15..=0).contains(&self.time_format.units) {
            return Err("checkpoint `$timeformat` units are out of range".into());
        }
        super::coverage::Coverage::validate(plan, self.coverage.as_deref())?;
        for report in &self.violations {
            if !plan
                .system_calls
                .get(report.site.index())
                .is_some_and(|site| {
                    matches!(
                        site.kind,
                        super::DigitalSystemCallKind::DecisionViolation { .. }
                            | super::DigitalSystemCallKind::DeferredReport {
                                postponed: true,
                                ..
                            }
                    )
                })
            {
                return Err("checkpoint names an undeclared decision violation".into());
            }
        }
        for task in &self.monitor_region {
            let known = match task {
                MonitorTask::Strobe(observer) => (*observer as usize) < plan.observers.len(),
                MonitorTask::Monitor => self.monitor.is_some(),
                MonitorTask::FileMonitor(serial) => self
                    .files
                    .monitors
                    .iter()
                    .any(|monitor| monitor.serial == *serial),
            };
            // A monitor joins the queue once a step; a `$strobe` each time
            // it runs.
            let repeated = !matches!(task, MonitorTask::Strobe(_))
                && self
                    .monitor_region
                    .iter()
                    .filter(|other| *other == task)
                    .count()
                    > 1;
            if !known || repeated {
                return Err(
                    "the checkpointed monitor region names an undeclared or repeated task".into(),
                );
            }
        }
        let options = effects.config.files.clone();
        let mut files = super::files::HdlFiles::default();
        files.restore(&options, &self.files.handles)?;
        let mut dump = self.files.dump.clone().unwrap_or_default();
        if let Some(path) = &dump.path {
            if !options.unrestricted && options.resolve_write(&path.to_string_lossy()).is_err() {
                return Err(format!(
                    "the checkpointed dump file {} is outside this run's directory",
                    path.display()
                ));
            }
            files.journal(super::files::FileOp::Truncate {
                path: path.clone(),
                length: dump.written,
            });
        }
        if dump.last.len() != dump.vars.len() && dump.phase == DumpPhase::Dumping {
            return Err("the checkpointed dump's values do not match its variables".into());
        }
        dump.reindex();
        let processes = effects.urandom.len();
        effects.random_seed = self.random_seed;
        effects.urandom = self.urandom.clone();
        effects.urandom.resize(processes, None);
        effects.time_format = self.time_format.clone();
        effects.monitor = self.monitor.clone();
        effects.severities = self.severities;
        effects.coverage.clone_from(&self.coverage);
        effects.journal.clear();
        effects.queue.clone_from(&self.monitor_region);
        effects.violations.clone_from(&self.violations);
        effects.monitor_queued = self.monitor_region.contains(&MonitorTask::Monitor);
        effects.finish = None;
        effects.files = files;
        effects.file_monitors = self.files.monitors.clone();
        for monitor in &mut effects.file_monitors {
            monitor.queued = self
                .monitor_region
                .contains(&MonitorTask::FileMonitor(monitor.serial));
        }
        effects.next_monitor_serial = self.files.next_monitor;
        effects.evaluating = None;
        effects.dump = dump;
        effects.traced.clear_pending();
        Ok(())
    }
}
