//! Atomic persistence of an initialized, settled HDL host. The enclosing mixed
//! circuit must also authenticate physical state, participants and source inputs.
use super::super::store::checkpoint::StoreCheckpoint;
use super::*;
use crate::xspice::event_scheduler::{SchedulerCheckpoint, SchedulerCheckpointLimits};
use rspice_veriloga::canonical_ir::digital_eval::checkpoint::{
    DigitalCheckpointLimits, DigitalCheckpointReader, DigitalDeferredCheckpoint,
    DigitalEventCountCheckpoint, DigitalResumeCheckpoint, DigitalWaitCheckpoint,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct HostCheckpointLimits {
    pub scheduler: SchedulerCheckpointLimits,
    pub digital: DigitalCheckpointLimits,
    pub max_processes: usize,
    /// Total deferred assignments, pending drive edges, charge decay
    /// bits and SDF requests, including updates sharing one wakeup.
    pub max_updates: usize,
}
impl Default for HostCheckpointLimits {
    fn default() -> Self {
        Self {
            scheduler: Default::default(),
            digital: Default::default(),
            max_processes: 1_048_576,
            max_updates: 4_194_304,
        }
    }
}

/// The host image version this build writes.
///
/// Version 2 saves threads rather than process slots, and carries
/// self-tagged sections later lanes fill without a further version step.
/// Version 1 images upcast losslessly: one thread with one frame per process,
/// and every section empty.
const HOST_CHECKPOINT_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[doc(hidden)]
pub struct HostCheckpoint {
    version: u32,
    plan: [u8; 32],
    tick_seconds: u64,
    scheduler: SchedulerCheckpoint,
    store: StoreCheckpoint,
    /// Version 1's per-process slots; empty in a version 2 image.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    slots: Vec<SlotImage>,
    /// Version 2's threads in slot order: one per process, then the threads
    /// `fork` started, with a free slot kept as a finished thread with no
    /// parent so that slot numbers survive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    threads: Vec<ThreadImage>,
    delayed: Vec<(u64, Vec<DigitalDeferredCheckpoint>)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delayed_order: Option<DelayedOrderSection>,
    events: Vec<EventImage>,
    expressions: Vec<(u64, DigitalDeferredCheckpoint)>,
    /// Randomness, `$timeformat`, the active `$monitor`, severity counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effects: Option<EffectsSection>,
    /// The `force` and procedural `assign` overrides in effect; absent when
    /// none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forces: Option<ForcesSection>,
    /// The pending `trireg` charge decays (IEEE 1364-2005 section 7.14.2);
    /// absent when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    strength: Option<StrengthSection>,
    /// The pending updates of delayed drivers and nets (IEEE 1364-2005
    /// sections 6.1.3 and 7.14); absent when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_drives: Option<PendingDrivesSection>,
    /// The `specify` state (IEEE 1364-2005 sections 14 and 15): when each
    /// module path's source last changed, and each timing check's last
    /// events; absent for a design with neither a path nor a check the run
    /// keeps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    specify: Option<SpecifySection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    properties: Option<super::properties::Image>,
    /// Present for a design that can annotate, even before the first call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sdf: Option<SdfSection>,
}

/// An equality witness only. Its queue times are relative integer ticks,
/// so the representation must never be injected as an absolute checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeriodicHostState(HostCheckpoint);

impl DigitalHost {
    pub(crate) fn periodic_state(&self, time: f64) -> Result<PeriodicHostState, String> {
        self.validate_checkpoint_time(time)?;
        let mut image = self.checkpoint(HostCheckpointLimits::default())?;
        if image.properties.is_some() {
            return Err("concurrent assertion history has no periodic boundary".into());
        }
        if image.specify.is_some() || image.sdf.is_some() {
            return Err("specify and SDF timing histories have no periodic boundary".into());
        }
        let origin = match self
            .resolution
            .coincident_tick(time, 32.0 * f64::EPSILON * time)
        {
            Some(tick) => tick,
            None => self
                .resolution
                .seconds_to_floor_ticks(time)
                .map_err(|error| error.to_string())?,
        };
        let relative = |tick: &mut u64| -> Result<(), String> {
            *tick = tick
                .checked_sub(origin)
                .ok_or("a pending update precedes the periodic boundary")?;
            Ok(())
        };
        image
            .scheduler
            .rebase_periodic_queue(origin, self.resolution)?;
        for (tick, _) in &mut image.delayed {
            relative(tick)?;
        }
        if let Some(section) = &mut image.strength {
            for (tick, _) in &mut section.decays {
                relative(tick)?;
            }
        }
        if let Some(section) = &mut image.pending_drives {
            for update in &mut section.updates {
                relative(&mut update.due)?;
            }
        }
        let expressions = image.store.rebase_periodic_store();
        let rekey = |token: &mut u64| -> Result<(), String> {
            *token = *expressions
                .get(token)
                .ok_or("missing live HDL expression subscription")?;
            Ok(())
        };
        for thread in &mut image.threads {
            // The checkpoint requires a drained slot. Every change which
            // could have been blocked by this wait barrier is already past.
            thread.after = 0;
            if let StatusImage::Expression(token) = &mut thread.status {
                rekey(token)?;
            }
        }
        // A periodic image compares only relative capture order. Within each
        // timed bucket the vector already fixes the order among timed writes.
        if let Some(section) = &mut image.delayed_order {
            for token in &mut section.sequences {
                *token = (image.events.partition_point(|e| e.sequence < *token)
                    + image.expressions.partition_point(|(t, _)| *t < *token))
                    as u64;
            }
        }
        for (order, event) in image.events.iter_mut().enumerate() {
            let earlier = image
                .expressions
                .partition_point(|(t, _)| *t < event.sequence);
            event.sequence = (order + earlier) as u64;
        }
        for (token, _) in &mut image.expressions {
            rekey(token)?;
        }
        Ok(PeriodicHostState(image))
    }
}

/// The timed buckets already order their own captures. Only an earlier
/// pending event or expression capture needs a common execution order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DelayedOrderSection {
    version: u32,
    sequences: Vec<u64>,
}

const SDF_SECTION_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SdfSection {
    version: u32,
    requests: Vec<super::sdf::Request>,
}

/// The specify section records each module path's last source change
/// (per bit for parallel connections sharing the same source and edge)
/// and each timing check's last reference, data and trailing edge ticks
/// in plan order. Version 2 adds whether a
/// `$timeskew` or `$fullskew` is active on its timestamp event, which its
/// next event and its timer read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecifySection {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path_changes: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checks: Option<Vec<super::checks::CheckState>>,
}

const SPECIFY_SECTION_VERSION: u32 = 2;

/// The pending drives section, tagged with its own version: each pending
/// update's due tick, owner and value, in due order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingDrivesSection {
    version: u32,
    updates: Vec<super::delays::PendingDriveImage>,
}

const PENDING_DRIVES_SECTION_VERSION: u32 = 1;

/// The strength section, tagged with its own version: each pending charge
/// decay's due tick and the `trireg` bits that decay then, in tick order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrengthSection {
    version: u32,
    decays: Vec<(
        u64,
        Vec<rspice_veriloga::canonical_ir::digital::DigitalNetBit>,
    )>,
}

const STRENGTH_SECTION_VERSION: u32 = 1;

/// The forces section, tagged with its own version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForcesSection {
    version: u32,
    image: super::super::store::OverridesImage,
}

// Section 2 records procedural ownership per bit. The store reader
// expands a section 1 whole-variable assignment to all its positions.
const FORCES_SECTION_VERSION: u32 = 2;

/// The effects section, tagged with its own version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectsSection {
    version: u32,
    image: super::super::effects::checkpoint::EffectsImage,
}

const EFFECTS_SECTION_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotImage {
    status: StatusImage,
    resume: Option<DigitalResumeCheckpoint>,
    after: u64,
    remaining: DigitalEventCountCheckpoint,
}

/// One thread of execution: its process, the thread that forked it, its
/// schedule status, and its frames, outermost first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadImage {
    process: u32,
    parent: Option<u32>,
    status: StatusImage,
    frames: Vec<FrameImage>,
    after: u64,
    remaining: DigitalEventCountCheckpoint,
}

/// What a frame executes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum FrameRoutine {
    Process(u32),
}

/// One activation record: the routine, where it resumes, and its frame
/// slots (none for a process body). A thread inside tasks keeps one frame:
/// its continuation carries the task-enable frames beneath it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FrameImage {
    routine: FrameRoutine,
    resume: Option<DigitalResumeCheckpoint>,
}

impl ThreadImage {
    /// A version 1 slot as the single-frame thread it always was.
    fn from_slot(process: usize, slot: SlotImage) -> Self {
        Self {
            process: process as u32,
            parent: None,
            status: slot.status,
            frames: vec![FrameImage {
                routine: FrameRoutine::Process(process as u32),
                resume: slot.resume,
            }],
            after: slot.after,
            remaining: slot.remaining,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum StatusImage {
    Queued,
    Event(DigitalWaitCheckpoint),
    Expression(u64),
    Finished,
    /// At a `join`, waiting for the threads it forked.
    Join,
    Final,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventImage {
    sequence: u64,
    remaining: DigitalEventCountCheckpoint,
    wait: DigitalWaitCheckpoint,
    update: DigitalDeferredCheckpoint,
}

fn check_size(
    processes: usize,
    mut updates: impl Iterator<Item = usize>,
    limits: HostCheckpointLimits,
) -> Result<(), String> {
    if processes > limits.max_processes {
        return Err("host process count exceeds checkpoint limit".into());
    }
    updates
        .try_fold(0usize, |total, count| {
            total
                .checked_add(count)
                .filter(|total| *total <= limits.max_updates)
        })
        .ok_or_else(|| "host update count exceeds checkpoint limit".to_string())?;
    Ok(())
}

impl DigitalHost {
    fn uses_sdf(&self) -> bool {
        self.plan.system_calls.iter().any(|site| {
            site.kind == rspice_veriloga::canonical_ir::digital::DigitalSystemCallKind::SdfAnnotate
        })
    }

    pub(crate) fn validate_checkpoint_time(&self, accepted: f64) -> Result<(), String> {
        use rspice_veriloga::canonical_ir::digital_eval::DigitalEnvironment;
        if self
            .store
            .read_clock()
            .is_some_and(|clock| clock.absolute_seconds > accepted)
        {
            return Err("digital activation is later than the accepted circuit time".into());
        }
        if let Some(tick) = self.next_tick()
            && self
                .resolution
                .ticks_to_seconds(tick)
                .map_err(|e| e.to_string())?
                <= accepted
        {
            return Err("accepted circuit time has an undelivered digital event".into());
        }
        Ok(())
    }

    fn checkpoint_boundary(&self) -> Result<(), String> {
        if !self.elaboration_closed || self.checkpoint_failed {
            return Err("host must be initialized and successfully settled before capture".into());
        }
        if self.effects.finish().is_some() {
            return Err(
                "a run the design ended with `$finish`, `$stop` or `$fatal` cannot be checkpointed"
                    .into(),
            );
        }
        if !self.inactive.is_empty()
            || !self.deferred_start.is_empty()
            || !self.analog_waiters.is_empty()
            || self.analog_ready.is_some()
            || self.analog_activation_seconds.is_some()
            || self.analog_exchange_seconds.is_some()
            || self.slots.iter().any(|slot| {
                matches!(
                    slot.status,
                    ProcessStatus::Inactive | ProcessStatus::AwaitingAnalog(_)
                )
            })
        {
            return Err("host has unfinished same-time execution".into());
        }
        Ok(())
    }

    fn needs_delayed_order(&self) -> bool {
        self.event_updates
            .keys()
            .next()
            .into_iter()
            .chain(self.expression_updates.keys().next())
            .min()
            .is_some_and(|first| {
                self.delayed_updates
                    .values()
                    .any(|bucket| bucket.last().is_some_and(|c| c.order > *first))
            })
    }

    #[doc(hidden)]
    pub fn checkpoint(&self, limits: HostCheckpointLimits) -> Result<HostCheckpoint, String> {
        self.checkpoint_boundary()?;
        if self.properties.as_ref().is_some_and(|p| !p.idle()) {
            return Err("host has an unevaluated clocked property".into());
        }
        if self.store.has_charge_changes() {
            return Err("host has unscheduled charge decays".into());
        }
        if self.store.has_delay_requests() {
            return Err("host has unscheduled delayed drives".into());
        }
        check_size(
            self.slots.len(),
            self.delayed_updates
                .values()
                .map(Vec::len)
                .chain(
                    self.pending
                        .iter()
                        .flat_map(delays::PendingDrives::update_counts),
                )
                .chain([
                    self.event_updates.len(),
                    self.expression_updates.len(),
                    self.properties.as_ref().map_or(0, |p| p.cells()),
                    self.charge
                        .as_ref()
                        .map_or(0, charge::ChargeTimers::decay_count),
                    self.annotations
                        .as_ref()
                        .map_or(0, |state| state.requests.len()),
                ]),
            limits,
        )?;
        let scheduler = self
            .scheduler
            .checkpoint(limits.scheduler)
            .map_err(|e| e.to_string())?;
        let store = self.store.checkpoint()?;
        let reader =
            DigitalCheckpointReader::new(&self.plan, limits.digital).map_err(|e| e.to_string())?;
        self.validate_checkpoint_links(&scheduler, &reader)?;
        let threads = self
            .slots
            .iter()
            .map(|slot| ThreadImage {
                process: slot.process as u32,
                parent: slot.parent.map(|parent| parent as u32),
                status: match &slot.status {
                    ProcessStatus::Queued => StatusImage::Queued,
                    ProcessStatus::AwaitingFinal => StatusImage::Final,
                    ProcessStatus::AwaitingEvent(terms) => {
                        StatusImage::Event(DigitalWaitCheckpoint::capture(
                            &self.plan,
                            &DigitalWaitRequest::Event(terms.clone()),
                        ))
                    }
                    ProcessStatus::AwaitingExpression(token) => StatusImage::Expression(*token),
                    ProcessStatus::AwaitingJoin => StatusImage::Join,
                    ProcessStatus::Finished => StatusImage::Finished,
                    _ => unreachable!("checked drained boundary"),
                },
                frames: vec![FrameImage {
                    routine: FrameRoutine::Process(slot.process as u32),
                    resume: slot.resume.as_ref().map(DigitalResumeCheckpoint::capture),
                }],
                after: slot.wait_after_sequence,
                remaining: DigitalEventCountCheckpoint::capture(&slot.remaining_events),
            })
            .collect();
        let effects = super::super::effects::checkpoint::EffectsImage::capture(&self.effects)?;
        Ok(HostCheckpoint {
            version: HOST_CHECKPOINT_VERSION,
            plan: self.plan.content_identity,
            tick_seconds: self.resolution.seconds_per_tick().to_bits(),
            scheduler,
            store,
            slots: Vec::new(),
            threads,
            effects: Some(EffectsSection {
                version: EFFECTS_SECTION_VERSION,
                image: effects,
            }),
            forces: self
                .store
                .checkpoint_overrides()?
                .map(|image| ForcesSection {
                    version: FORCES_SECTION_VERSION,
                    image,
                }),
            strength: self
                .charge
                .as_ref()
                .map(charge::ChargeTimers::image)
                .filter(|decays| !decays.is_empty())
                .map(|decays| StrengthSection {
                    version: STRENGTH_SECTION_VERSION,
                    decays,
                }),
            pending_drives: self
                .pending
                .as_ref()
                .map(super::delays::PendingDrives::image)
                .filter(|updates| !updates.is_empty())
                .map(|updates| PendingDrivesSection {
                    version: PENDING_DRIVES_SECTION_VERSION,
                    updates,
                }),
            sdf: self.uses_sdf().then(|| SdfSection {
                version: SDF_SECTION_VERSION,
                requests: self
                    .annotations
                    .as_ref()
                    .map_or_else(Vec::new, |state| state.requests.clone()),
            }),
            properties: self.properties.as_ref().map(|p| p.checkpoint()),
            specify: {
                let path_changes = self
                    .pending
                    .as_ref()
                    .and_then(|pending| pending.paths.as_ref())
                    .map(|paths| paths.image().to_vec());
                let checks = self.checks.as_ref().map(|checks| checks.image().to_vec());
                (path_changes.is_some() || checks.is_some()).then_some(SpecifySection {
                    version: SPECIFY_SECTION_VERSION,
                    path_changes,
                    checks,
                })
            },
            delayed: self
                .delayed_updates
                .iter()
                .map(|(tick, updates)| {
                    (
                        *tick,
                        updates
                            .iter()
                            .map(|u| DigitalDeferredCheckpoint::capture(&self.plan, &u.update))
                            .collect(),
                    )
                })
                .collect(),
            delayed_order: self.needs_delayed_order().then(|| DelayedOrderSection {
                version: 1,
                sequences: self
                    .delayed_updates
                    .values()
                    .flatten()
                    .map(|c| c.order)
                    .collect(),
            }),
            events: self
                .event_updates
                .values()
                .map(|event| EventImage {
                    sequence: event.sequence,
                    remaining: DigitalEventCountCheckpoint::capture(&event.remaining),
                    wait: DigitalWaitCheckpoint::capture(
                        &self.plan,
                        &DigitalWaitRequest::Event(event.terms.clone()),
                    ),
                    update: DigitalDeferredCheckpoint::capture(&self.plan, &event.update),
                })
                .collect(),
            expressions: self
                .expression_updates
                .iter()
                .map(|(token, update)| {
                    (
                        *token,
                        DigitalDeferredCheckpoint::capture(&self.plan, update),
                    )
                })
                .collect(),
        })
    }

    /// All decoding, ownership and scheduling checks precede the only live swap.
    /// Input bytes must be bounded by the enclosing circuit file reader.
    #[cfg(test)]
    pub(crate) fn restore_checkpoint(
        &mut self,
        image: &HostCheckpoint,
        limits: HostCheckpointLimits,
    ) -> Result<(), String> {
        let restored = self.restored_checkpoint(image, limits)?;
        *self = restored;
        Ok(())
    }

    #[doc(hidden)]
    pub fn restored_checkpoint(
        &self,
        image: &HostCheckpoint,
        limits: HostCheckpointLimits,
    ) -> Result<Self, String> {
        if !(1..=HOST_CHECKPOINT_VERSION).contains(&image.version)
            || image.plan != self.plan.content_identity
            || image.tick_seconds != self.resolution.seconds_per_tick().to_bits()
        {
            return Err("host checkpoint schema, plan or timing differs".into());
        }
        // A version 1 image is a version 2 image with one single-frame
        // thread per process and no sections.
        let annotations = match (&image.sdf, self.uses_sdf()) {
            (Some(section), true)
                if image.version >= 2 && section.version == SDF_SECTION_VERSION =>
            {
                section.requests.as_slice()
            }
            (None, false) => &[],
            _ => return Err("host SDF section or version differs".into()),
        };
        check_size(
            if image.version == 1 {
                image.slots.len()
            } else {
                image.threads.len()
            },
            image
                .delayed
                .iter()
                .map(|(_, updates)| updates.len())
                .chain(
                    image
                        .strength
                        .iter()
                        .flat_map(|section| section.decays.iter().map(|(_, bits)| bits.len())),
                )
                .chain([
                    image.events.len(),
                    image.expressions.len(),
                    image
                        .properties
                        .as_ref()
                        .map_or(0, super::properties::Image::cells),
                    image
                        .pending_drives
                        .as_ref()
                        .map_or(0, |section| section.updates.len()),
                    annotations.len(),
                ]),
            limits,
        )?;
        let threads: Vec<ThreadImage> = match image.version {
            1 => {
                if !image.threads.is_empty() || image.effects.is_some() {
                    return Err("a version 1 host image carries version 2 fields".into());
                }
                image
                    .slots
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(index, slot)| ThreadImage::from_slot(index, slot))
                    .collect()
            }
            _ => {
                if !image.slots.is_empty() {
                    return Err("a version 2 host image carries version 1 slots".into());
                }
                image.threads.clone()
            }
        };
        let processes = self.plan.processes.len();
        if threads.len() < processes {
            return Err("host process dimensions differ".into());
        }
        let mut slots = Vec::with_capacity(threads.len());
        let mut lineage = Vec::with_capacity(threads.len());
        for (index, thread) in threads.into_iter().enumerate() {
            // Every thread has one frame, running its process; the frames of
            // the tasks it is inside live in that frame's continuation. A
            // process's own thread sits in its process's slot with no parent.
            let [frame] = thread.frames.as_slice() else {
                return Err("host thread does not have exactly one frame".into());
            };
            let process = thread.process as usize;
            let root = index < processes;
            if frame.routine != FrameRoutine::Process(thread.process)
                || process >= processes
                || (root && (process != index || thread.parent.is_some()))
            {
                return Err("host thread belongs to another process or routine".into());
            }
            lineage.push((process, thread.parent.map(|parent| parent as usize)));
            slots.push(SlotImage {
                status: thread.status,
                resume: frame.resume.clone(),
                after: thread.after,
                remaining: thread.remaining,
            });
        }
        let mut reader =
            DigitalCheckpointReader::new(&self.plan, limits.digital).map_err(|e| e.to_string())?;
        let mut restored = self.fresh();
        // Preserve the receiving registration order, including interleaved real
        // and bit participants. No old queued event or accounting is copied.
        // Forked threads' targets come after every other, so the receiver's
        // own are left behind and the image's are interned again in slot
        // order: the kernel then refuses an image whose targets differ.
        let base_targets = self.targets[..processes]
            .iter()
            .chain([&self.nba_target])
            .chain(self.charge.as_ref().map(|timers| &timers.target))
            .chain(self.pending.as_ref().map(|pending| &pending.target))
            .chain(self.check_timer.as_ref())
            .chain(&self.external_targets)
            .chain(&self.external_real_targets)
            .map(|target| usize::from(*target) + 1)
            .max()
            .unwrap_or(0);
        restored.scheduler = self.scheduler.checkpoint_template(base_targets);
        restored.targets = self.targets[..processes].to_vec();
        restored.nba_target = self.nba_target;
        restored.external_targets.clone_from(&self.external_targets);
        restored
            .external_real_targets
            .clone_from(&self.external_real_targets);
        restored.process_of_target = self
            .process_of_target
            .iter()
            .copied()
            .take(base_targets)
            .collect();
        for (index, (process, _)) in lineage.iter().enumerate().skip(processes) {
            restored.intern_thread_target(*process, index);
        }
        restored
            .scheduler
            .restore_checkpoint(&image.scheduler, limits.scheduler)
            .map_err(|e| e.to_string())?;
        let forces = match &image.forces {
            Some(section) if !(1..=FORCES_SECTION_VERSION).contains(&section.version) => {
                return Err("host forces section version differs".into());
            }
            Some(section) => Some(&section.image),
            None => None,
        };
        restored.store = self
            .store
            .restored_checkpoint(&image.store, forces, &mut reader)?;
        match (&image.properties, &mut restored.properties) {
            (None, None) => {}
            (Some(image), Some(properties)) => {
                properties.restore(
                    image,
                    &mut reader,
                    &restored.plan,
                    restored.store.read_clock(),
                )?;
                properties.watch(&mut restored.store);
            }
            _ => return Err("host assertion section and design disagree".into()),
        }
        match &image.strength {
            Some(section) if section.version != STRENGTH_SECTION_VERSION => {
                return Err("host strength section version differs".into());
            }
            Some(section) => restored.restore_charge_timers(&section.decays)?,
            None => {}
        }
        match &image.pending_drives {
            Some(section) if section.version != PENDING_DRIVES_SECTION_VERSION => {
                return Err("host pending_drives section version differs".into());
            }
            Some(section) => restored.restore_pending_drives(&section.updates)?,
            None => {}
        }
        let paths = restored
            .pending
            .as_mut()
            .and_then(|pending| pending.paths.as_mut());
        let empty = SpecifySection {
            version: SPECIFY_SECTION_VERSION,
            path_changes: None,
            checks: None,
        };
        let section = image.specify.as_ref().unwrap_or(&empty);
        if section.version != SPECIFY_SECTION_VERSION {
            return Err("host specify section version differs".into());
        }
        // Source and check histories contain observed events. Only
        // the pending updates and check deadlines can be in the future.
        // Compare integer ticks: adjacent large ticks can share a double.
        let tick = restored.store.read_clock().map_or(0, |clock| clock.tick);
        match (&section.path_changes, paths) {
            (Some(changes), Some(paths)) => {
                if changes.iter().any(|&change| change > tick) {
                    return Err("host specify section contains a future path source change".into());
                }
                paths.restore(changes)?;
            }
            (None, None) => {}
            _ => return Err("host specify section and the design's module paths disagree".into()),
        }
        match (&section.checks, restored.checks.as_mut()) {
            (Some(states), Some(checks)) => checks.restore(states, tick)?,
            (None, None) => {}
            _ => return Err("host specify section and the design's timing checks disagree".into()),
        }
        restored.elaboration_closed = true;
        if let Some(section) = &image.effects {
            if section.version != EFFECTS_SECTION_VERSION {
                return Err("host effects section version differs".into());
            }
            if section
                .image
                .monitor
                .as_ref()
                .is_some_and(|monitor| monitor.observer as usize >= self.plan.observers.len())
            {
                return Err("host effects name an undeclared `$monitor`".into());
            }
            if section
                .image
                .violations
                .iter()
                .any(|report| report.thread.is_some_and(|thread| thread >= slots.len()))
            {
                return Err("checkpoint decision violation names an undeclared thread".into());
            }
            restored.effects.restore_state(&self.plan, &section.image)?;
        }
        for (index, image) in slots.iter().enumerate() {
            let (process, parent) = lineage[index];
            let resume = image
                .resume
                .as_ref()
                .map(|image| reader.restore_thread_resume(image, parent.is_some()))
                .transpose()
                .map_err(|e| e.to_string())?;
            let remaining_events = reader
                .restore_count(&image.remaining)
                .map_err(|e| e.to_string())?;
            let status = match &image.status {
                StatusImage::Queued => ProcessStatus::Queued,
                StatusImage::Final => ProcessStatus::AwaitingFinal,
                StatusImage::Finished => ProcessStatus::Finished,
                StatusImage::Event(image) => {
                    let DigitalWaitRequest::Event(terms) =
                        reader.restore_wait(image).map_err(|e| e.to_string())?
                    else {
                        return Err("process event subscription has the wrong domain".into());
                    };
                    restored.subscribe(index, &terms);
                    ProcessStatus::AwaitingEvent(terms)
                }
                StatusImage::Expression(token) => {
                    if restored
                        .expression_processes
                        .insert(*token, index)
                        .is_some()
                    {
                        return Err("expression subscription has multiple processes".into());
                    }
                    ProcessStatus::AwaitingExpression(*token)
                }
                StatusImage::Join => ProcessStatus::AwaitingJoin,
            };
            let slot = ProcessSlot {
                status,
                resume,
                parent,
                remaining_events,
                wait_after_sequence: image.after,
                ..ProcessSlot::start(process)
            };
            if index < processes {
                restored.slots[index] = slot;
            } else {
                restored.slots.push(slot);
            }
        }
        // A thread's count of live children follows from their parents; a
        // forked slot with no parent is free.
        for index in processes..restored.slots.len() {
            match restored.slots[index].parent {
                Some(parent) => {
                    let Some(forker) = restored.slots.get_mut(parent) else {
                        return Err("forked thread names an unknown parent".into());
                    };
                    forker.children = forker
                        .children
                        .checked_add(1)
                        .ok_or_else(|| "forked thread count overflows".to_string())?;
                }
                None => {
                    restored.free_threads.insert(index);
                }
            }
        }
        // Older images lack the order between pending timed and conditional
        // captures. Only overlapping writes released in the same NBA pass are
        // ambiguous. Treat the timed buckets as older, retaining vector order.
        let mut orders = match &image.delayed_order {
            Some(section) if image.version >= 2 && section.version == 1 => {
                Some(section.sequences.iter())
            }
            Some(_) => return Err("delayed capture order version differs".into()),
            None => None,
        };
        let mut previous = None;
        for (tick, images) in &image.delayed {
            if previous.is_some_and(|previous| previous >= *tick) || images.is_empty() {
                return Err("unordered or empty delayed update bucket".into());
            }
            let mut updates = Vec::with_capacity(images.len());
            for image in images {
                updates.push(ReadyUpdate {
                    order: match &mut orders {
                        Some(seq) => *seq.next().ok_or("missing delayed capture order")?,
                        None => 0,
                    },
                    update: reader.restore_deferred(image).map_err(|e| e.to_string())?,
                });
            }
            restored.delayed_updates.insert(*tick, updates);
            previous = Some(*tick);
        }
        let mut previous = None;
        for image in &image.events {
            if previous.is_some_and(|previous| previous >= image.sequence) {
                return Err("unordered event capture identities".into());
            }
            let DigitalWaitRequest::Event(terms) = reader
                .restore_wait(&image.wait)
                .map_err(|e| e.to_string())?
            else {
                return Err("event capture has the wrong subscription domain".into());
            };
            let remaining = reader
                .restore_count(&image.remaining)
                .map_err(|e| e.to_string())?;
            let update = reader
                .restore_deferred(&image.update)
                .map_err(|e| e.to_string())?;
            for term in &terms {
                if restored.event_waiters[usize::from(term.signal)].insert(image.sequence) {
                    restored.store.watch(term.signal);
                }
            }
            restored.event_updates.insert(
                image.sequence,
                EventCapture {
                    sequence: image.sequence,
                    remaining,
                    terms,
                    update,
                },
            );
            previous = Some(image.sequence);
        }
        let mut previous = None;
        for (token, image) in &image.expressions {
            if previous.is_some_and(|previous| previous >= *token) {
                return Err("unordered expression update identities".into());
            }
            let update = reader.restore_deferred(image).map_err(|e| e.to_string())?;
            restored.expression_updates.insert(*token, update);
            previous = Some(*token);
        }
        if orders.is_some_and(|seq| seq.len() != 0 || !restored.needs_delayed_order()) {
            return Err("unexpected delayed capture order".into());
        }
        restored.restore_annotations(annotations)?;
        restored.validate_checkpoint_links(&image.scheduler, &reader)?;
        // Automatic expression values are cached from the owner's live
        // slots, and are not independent checkpoint state.
        for (&token, &index) in &restored.expression_processes {
            let owner = restored.activation_owner(index);
            if let Some(frame) = &restored.slots[owner].resume {
                restored.store.bind_wait_frame(token, owner, frame.slots());
            }
        }
        restored.sync_change_observers();
        Ok(restored)
    }

    fn validate_checkpoint_links(
        &self,
        scheduler: &SchedulerCheckpoint,
        reader: &DigitalCheckpointReader<'_>,
    ) -> Result<(), String> {
        let sequence = self
            .store
            .current_sequence()
            .ok_or_else(|| "exhausted store sequence".to_string())?;
        self.validate_thread_lineage()?;
        let mut expression_owners = BTreeSet::new();
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.wait_after_sequence > sequence
                || slot
                    .resume
                    .as_ref()
                    .is_some_and(|resume| usize::from(resume.process()) != slot.process)
            {
                return Err("process frame or event barrier belongs to another execution".into());
            }
            if self.plan.processes[slot.process].kind == DigitalProcessKind::StaticInitializer
                && slot.status != ProcessStatus::Finished
            {
                return Err("a static initializer cannot have pending work".into());
            }
            if self.plan.processes[slot.process].kind == DigitalProcessKind::Final
                && !matches!(
                    slot.status,
                    ProcessStatus::AwaitingFinal | ProcessStatus::Finished
                )
            {
                return Err("a final procedure cannot have scheduled events".into());
            }
            let require_frame = || {
                slot.resume
                    .as_ref()
                    .ok_or_else(|| "suspended process has no continuation".to_string())
            };
            match &slot.status {
                ProcessStatus::AwaitingFinal => {
                    let process = &self.plan.processes[slot.process];
                    if slot.parent.is_some()
                        || process.kind != DigitalProcessKind::Final
                        || slot.resume.as_ref().map(|s| s.block()) != process.startup_resume()
                        || slot.resume.as_ref().is_some_and(|s| {
                            s.routine().is_some()
                                || !s.callers().is_empty()
                                || s.analog_instruction().is_some()
                                || s.unwinding().is_some()
                        })
                    {
                        return Err("invalid final procedure continuation".into());
                    }
                }
                ProcessStatus::Queued => reader
                    .validate_timed_resume(require_frame()?)
                    .map_err(|e| e.to_string())?,
                ProcessStatus::AwaitingEvent(terms) => {
                    let repeated = reader
                        .validate_event_resume(
                            require_frame()?,
                            &DigitalWaitRequest::Event(terms.clone()),
                        )
                        .map_err(|e| e.to_string())?;
                    check_remaining(&slot.remaining_events, repeated)?;
                    if self.plan.processes[slot.process].kind
                        == DigitalProcessKind::ContinuousAssign
                        && slot.wait_after_sequence != 0
                    {
                        return Err("continuous driver has a procedural event barrier".into());
                    }
                }
                ProcessStatus::AwaitingExpression(token) => {
                    let (wait, remaining) = self
                        .store
                        .checkpoint_expression(*token)
                        .ok_or_else(|| "process subscription is absent from store".to_string())?;
                    if self.expression_processes.get(token) != Some(&index)
                        || !expression_owners.insert(*token)
                    {
                        return Err("process expression ownership differs".into());
                    }
                    let repeated = reader
                        .validate_event_resume(
                            require_frame()?,
                            &DigitalWaitRequest::Expressions(wait.clone()),
                        )
                        .map_err(|e| e.to_string())?;
                    check_remaining(remaining, repeated)?;
                }
                ProcessStatus::AwaitingJoin => reader
                    .validate_join_resume(require_frame()?)
                    .map_err(|e| e.to_string())?,
                ProcessStatus::Finished => {
                    if slot.parent.is_none()
                        && index < self.plan.processes.len()
                        && self.plan.processes[index].kind == DigitalProcessKind::Always
                    {
                        return Err("always process is marked finished".into());
                    }
                    if slot.resume.is_some() {
                        return Err("finished thread keeps a continuation".into());
                    }
                }
                _ => return Err("host has unfinished same-time execution".into()),
            }
        }
        if expression_owners.len() != self.expression_processes.len() {
            return Err("orphan process expression ownership".into());
        }
        for (token, update) in &self.expression_updates {
            if self.store.checkpoint_expression(*token).is_none()
                || !expression_owners.insert(*token)
                || update.wait.is_some()
            {
                return Err("expression update ownership or capture differs".into());
            }
        }
        if !self
            .store
            .checkpoint_expression_tokens()
            .eq(expression_owners.iter().copied())
        {
            return Err("orphan store expression subscription".into());
        }
        for (token, event) in &self.event_updates {
            if *token == 0
                || *token != event.sequence
                || *token > sequence
                || expression_owners.contains(token)
                || event.remaining.is_zero()
                || event.update.wait.is_some()
            {
                return Err("event capture identity, count or ownership differs".into());
            }
        }
        let mixed_order = self.needs_delayed_order();
        for updates in self.delayed_updates.values() {
            let mut previous = 0;
            for ReadyUpdate { order, update } in updates {
                if *order < previous
                    || *order > sequence
                    || (mixed_order
                        && *order != 0
                        && (self.event_updates.contains_key(order)
                            || !expression_owners.insert(*order)))
                {
                    return Err("invalid delayed capture order".into());
                }
                previous = *order;
                if !matches!(update.wait, Some(DigitalWaitRequest::Delay(delay)) if delay > 0)
                    || self
                        .properties
                        .as_ref()
                        .is_some_and(|p| !p.valid_skew(update))
                {
                    return Err("delayed bucket contains an invalid timed capture".into());
                }
            }
        }

        let processes: BTreeMap<_, _> = self
            .targets
            .iter()
            .copied()
            .enumerate()
            .map(|(index, target)| (target, index))
            .collect();
        let charge_target = self.charge.as_ref().map(|timers| timers.target);
        let pending_target = self.pending.as_ref().map(|pending| pending.target);
        let known: BTreeSet<_> = self
            .targets
            .iter()
            .chain([&self.nba_target])
            .chain(charge_target.as_ref())
            .chain(pending_target.as_ref())
            .chain(self.check_timer.as_ref())
            .chain(&self.external_targets)
            .chain(&self.external_real_targets)
            .copied()
            .collect();
        if known.len() != scheduler.target_count()
            || processes.len() != self.slots.len()
            || processes.contains_key(&self.nba_target)
            || charge_target.is_some_and(|target| processes.contains_key(&target))
            || pending_target.is_some_and(|target| processes.contains_key(&target))
            || self
                .check_timer
                .is_some_and(|target| processes.contains_key(&target))
        {
            return Err("scheduler target registration differs from the host".into());
        }
        // The decay wakeup sits at the earliest pending decay, once, and the
        // delayed drives' at the earliest pending update.
        let next_decay = self.charge.as_ref().and_then(charge::ChargeTimers::next);
        let next_drive = self
            .pending
            .as_ref()
            .and_then(super::delays::PendingDrives::next);
        // And the timing checks' at the earliest limit still running.
        let next_deadline = self
            .checks
            .as_ref()
            .and_then(super::checks::TimingChecks::next_deadline);
        let mut drive_wakeups = 0usize;
        let mut decay_wakeups = 0usize;
        let mut deadline_wakeups = 0usize;
        let mut activations = vec![0usize; self.slots.len()];
        let mut buckets = BTreeSet::new();
        for (at, region, target, value) in scheduler.live_events() {
            if region != SchedulerRegion::Active
                || value != EventValue::Digital(DigitalValue::default())
            {
                return Err("host wakeup region or payload differs".into());
            }
            let tick = self.tick_of(at).map_err(|e| e.to_string())?;
            if self.instant_of(tick) != at {
                return Err("host wakeup is not on its design grid".into());
            }
            if target == self.nba_target {
                if !self.delayed_updates.contains_key(&tick) || !buckets.insert(tick) {
                    return Err("NBA wakeup has no unique delayed bucket".into());
                }
            } else if Some(target) == charge_target {
                decay_wakeups += 1;
                if decay_wakeups != 1 || next_decay != Some(tick) {
                    return Err("charge decay wakeup differs from the pending decays".into());
                }
            } else if Some(target) == pending_target {
                drive_wakeups += 1;
                if drive_wakeups != 1 || next_drive != Some(tick) {
                    return Err("delayed drive wakeup differs from the pending drives".into());
                }
            } else if Some(target) == self.check_timer {
                deadline_wakeups += 1;
                if deadline_wakeups != 1 || next_deadline != Some(tick) {
                    return Err("timing check wakeup differs from the checks' limits".into());
                }
            } else if let Some(index) = processes.get(&target) {
                activations[*index] += 1;
                if activations[*index] != 1 {
                    return Err("process has multiple pending wakeups".into());
                }
            } else {
                return Err("host scheduler contains an unowned wakeup".into());
            }
        }
        if buckets.len() != self.delayed_updates.len() {
            return Err("delayed update bucket has no wakeup".into());
        }
        if next_decay.is_some() && decay_wakeups == 0 {
            return Err("pending charge decay has no wakeup".into());
        }
        if next_drive.is_some() && drive_wakeups == 0 {
            return Err("pending delayed drive has no wakeup".into());
        }
        if next_deadline.is_some() && deadline_wakeups == 0 {
            return Err("running timing check limit has no wakeup".into());
        }
        for (slot, count) in self.slots.iter().zip(activations) {
            if count != usize::from(matches!(slot.status, ProcessStatus::Queued)) {
                return Err("queued process and scheduled wakeup disagree".into());
            }
        }
        Ok(())
    }
}

impl DigitalHost {
    /// A forked thread hangs off a live thread of its own process that waits
    /// at a `join` for exactly its live children, and every chain of parents
    /// ends at a process's own thread. A free slot is a finished forked slot
    /// with no parent, and nothing else is.
    fn validate_thread_lineage(&self) -> Result<(), String> {
        let processes = self.plan.processes.len();
        if self.slots.len() < processes
            || self
                .free_threads
                .iter()
                .any(|index| *index < processes || *index >= self.slots.len())
        {
            return Err("thread slots and free slots differ".into());
        }
        let mut children = vec![0u32; self.slots.len()];
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(parent) = slot.parent else {
                let free = index >= processes;
                if free != self.free_threads.contains(&index)
                    || (free
                        && (slot.status != ProcessStatus::Finished
                            || slot.resume.is_some()
                            || slot.children != 0))
                    || (!free && slot.process != index)
                {
                    return Err("free thread slots differ".into());
                }
                continue;
            };
            let Some(forker) = self
                .slots
                .get(parent)
                .filter(|_| index >= processes && parent != index)
            else {
                return Err("forked thread names an unknown parent".into());
            };
            if forker.process != slot.process
                || forker.status != ProcessStatus::AwaitingJoin
                || slot.status == ProcessStatus::Finished
                || self.free_threads.contains(&index)
            {
                return Err("forked thread and its parent disagree".into());
            }
            children[parent] = children[parent].saturating_add(1);
            let mut ancestor = parent;
            let mut steps = 0;
            while let Some(next) = self.slots[ancestor].parent {
                steps += 1;
                if steps > self.slots.len() {
                    return Err("forked threads form a cycle".into());
                }
                ancestor = next;
            }
            if ancestor >= processes {
                return Err("forked thread descends from no process".into());
            }
        }
        for (slot, count) in self.slots.iter().zip(children) {
            if slot.children != count || (slot.status == ProcessStatus::AwaitingJoin) != (count > 0)
            {
                return Err("thread waits at a join for other threads than it forked".into());
            }
        }
        Ok(())
    }
}

fn check_remaining(count: &DigitalEventCount, repeated: bool) -> Result<(), String> {
    if count.is_zero() || (!repeated && count != &DigitalEventCount::one()) {
        return Err("process event count differs from its source wait".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const SOURCE: &str = r#"
`timescale 1ns/1ns
module resumed;
reg clk,a,b,expr_done; reg [7:0] data,timed,event_q,expr_q,out,prefix;
wire [7:0] bus; real rv,rout;
assign bus=out;
initial begin
  clk=0; a=0; b=1; data=8'h42; prefix=1; out=0; rv=-0.0;
  timed<=#5 data;
  event_q<=repeat(3) @(posedge clk) data;
  expr_q<=@(posedge (a & b)) data;
  out = #7 data;
  #1; rout=rv;
end
initial begin expr_done=0; @(a ^ b) expr_done=1; end
endmodule
"#;
    fn host(source: &str) -> DigitalHost {
        let plan = rspice_veriloga::VerilogACompiler::default()
            .compile_canonical_ir(source)
            .unwrap()
            .digital;
        DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        )
    }
    fn signal(host: &DigitalHost, name: &str) -> DigitalSignalId {
        host.signal(name).unwrap()
    }
    fn force(host: &mut DigitalHost, name: &str, width: u32, value: u64, tick: u64) {
        host.force(
            signal(host, name),
            FourStateValue::from_u64(width, value),
            tick,
        )
        .unwrap();
    }
    fn image(host: &DigitalHost) -> HostCheckpoint {
        host.checkpoint(HostCheckpointLimits::default()).unwrap()
    }
    fn transport(image: &HostCheckpoint) -> HostCheckpoint {
        serde_json::from_slice(&serde_json::to_vec(image).unwrap()).unwrap()
    }

    fn sv_host(source: &str) -> DigitalHost {
        let compiler = rspice_veriloga::VerilogACompiler::default();
        let unit = compiler
            .prepare_testbench_roots(
                &[("checks.sv".into(), source.into())],
                rspice_veriloga::ast::SourceLanguage::SystemVerilog,
                None,
            )
            .unwrap();
        let plan = unit.compile(Some("tb")).unwrap().digital;
        DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        )
    }

    #[test]
    fn clocking_inputs_keep_their_sample_and_subscription_when_restored() {
        let source = r#"`timescale 1ns/1ns
            module tb;
                logic clk, d;
                clocking cb @(posedge clk);
                    input #1step old_d=d;
                    input #0 current=d;
                endclocking
                initial begin
                    clk=0; d=0;
                    #1 clk=1; d<=1;
                    #1 clk=0;
                    $display("held %b %b",cb.old_d,cb.current);
                    #1 clk=1; d<=0;
                end
                always @(cb) $display("edge %b %b",cb.old_d,cb.current);
            endmodule"#;
        let mut host = sv_host(source);
        host.start().unwrap();
        host.advance_to(1).unwrap();
        let first = host.drain_hdl_output();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].text.trim_end(), "edge 0 1");
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for run in [&mut host, &mut restored] {
            run.advance_to(3).unwrap();
            let rows = run.drain_hdl_output();
            let trace = rows
                .iter()
                .map(|r| (r.tick, r.text.trim_end()))
                .collect::<Vec<_>>();
            assert_eq!(trace, [(2, "held 0 1"), (3, "edge 1 0")]);
        }

        let mut corrupted = serde_json::to_value(&saved).unwrap();
        corrupted["properties"]["clocking"][0]["tick"] = serde_json::json!(9);
        let corrupted = serde_json::from_value(corrupted).unwrap();
        assert!(
            host.fresh()
                .restored_checkpoint(&corrupted, Default::default())
                .is_err()
        );
        let changed = sv_host(&source.replace("#1step old_d", "#0     old_d"));
        assert_ne!(host.plan.content_identity, changed.plan.content_identity);
    }

    #[test]
    fn cycle_waits_and_pending_clocking_drives_resume_at_their_remaining_edge() {
        let mut host = sv_host(
            r#"`timescale 1ns/1ns
            module tb;
                logic clk;
                logic [3:0] q,d;
                default clocking cb @(posedge clk); output #2 q; endclocking
                initial begin
                    clk=0; d=4'hb;
                    #1 cb.q <= ##1 d;
                    #1 clk=1; d=4'h0;
                    #1 clk=0;
                    #2 clk=1;
                end
                initial begin ##2; ##0; $display("sample"); end
                always @(q) $display("drive %h",q);
            endmodule"#,
        );
        host.start().unwrap();
        host.advance_to(3).unwrap();
        assert!(host.drain_hdl_output().is_empty());
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for run in [&mut host, &mut restored] {
            run.advance_to(8).unwrap();
            let rows = run.drain_hdl_output();
            assert_eq!(
                rows.iter()
                    .map(|r| (r.tick, r.text.trim_end()))
                    .collect::<Vec<_>>(),
                [(5, "sample"), (7, "drive b")]
            );
        }
    }

    #[test]
    fn a_waiting_drive_and_a_skewed_drive_survive_the_same_checkpoint() {
        let source = r#"`timescale 1ns/1ns
            module tb;
                logic clk;
                logic [3:0] q;
                clocking cb @(posedge clk); output #3 q; endclocking
                initial begin
                    clk=0;
                    #1 cb.q <= 4'b10xz;
                    #1 clk=1;
                    #1 clk=0; cb.q <= 4'b0110;
                    #2 clk=1;
                end
                always @(q) $display("%b",q);
            endmodule"#;
        let mut host = sv_host(source);
        host.start().unwrap();
        host.advance_to(3).unwrap();
        assert!(host.drain_hdl_output().is_empty());
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for run in [&mut host, &mut restored] {
            run.advance_to(9).unwrap();
            let rows = run.drain_hdl_output();
            let trace = rows
                .iter()
                .map(|r| (r.tick, r.text.trim_end()))
                .collect::<Vec<_>>();
            assert_eq!(trace, [(5, "10xz"), (8, "0110")]);
        }
        let mut corrupt = serde_json::to_value(&saved).unwrap();
        let width = &mut corrupt["properties"]["drives"][0]["FourState"]["width"];
        assert_eq!(width, 4);
        *width = serde_json::json!(5);
        let wrong_width = serde_json::from_value(corrupt).unwrap();
        assert!(
            host.fresh()
                .restored_checkpoint(&wrong_width, Default::default())
                .is_err()
        );

        let other = sv_host(&source.replace("output #3", "output #4"));
        assert_ne!(host.plan.content_identity, other.plan.content_identity);
        assert!(
            other
                .fresh()
                .restored_checkpoint(&saved, Default::default())
                .is_err()
        );
    }

    #[test]
    fn a_clocking_bus_can_be_the_only_change_in_a_checkpoint_slot() {
        let mut host = sv_host(
            r#"`timescale 1ns/1ns
            module tb;
                bit clk;
                logic [4:0] data;
                clocking cb @(posedge clk); input data; input #0 now=data; endclocking
                always @(cb) $display("%b %b",cb.data,cb.now);
                initial begin
                    data=5;
                    #1 data=5'b1zx00;
                    #1 clk=1; data<=3;
                    #1 clk=0;
                    #1 clk=1;
                end
            endmodule"#,
        );
        host.start().unwrap();
        host.advance_to(1).unwrap();
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for run in [&mut host, &mut restored] {
            run.advance_to(4).unwrap();
            let rows = run.drain_hdl_output();
            let trace = rows
                .iter()
                .map(|r| (r.tick, r.text.trim_end()))
                .collect::<Vec<_>>();
            assert_eq!(trace, [(2, "1zx00 00011"), (4, "00011 00011")]);
        }
        let mut corrupt = serde_json::to_value(&saved).unwrap();
        let vectors = corrupt["properties"]["vectors"].as_object_mut().unwrap();
        assert_eq!(vectors.len(), 1);
        let value = &mut vectors.values_mut().next().unwrap()["FourState"];
        assert_eq!(value["width"], 5);
        value["width"] = serde_json::json!(6);
        let invalid = serde_json::from_value(corrupt).unwrap();
        assert!(
            host.fresh()
                .restored_checkpoint(&invalid, Default::default())
                .is_err()
        );
    }

    #[test]
    fn checkpoint_identity_includes_the_assertion_contract() {
        let source = r#"`timescale 1ns/1ns
            module tb;
                logic c,req,q;
                p: assert property (@(posedge c) req |-> ##2 q);
                initial begin c=0; req=1; q=0; #1 c=1; #1 c=0; end
            endmodule"#;
        let mut host = sv_host(source);
        host.start().unwrap();
        host.advance_to(1).unwrap();
        let saved = transport(&image(&host));
        sv_host(source)
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        // Keep all offsets and the shape of the live state unchanged.
        for (was, now) in [
            ("##2", "##3"),
            ("|->", "|=>"),
            ("posedge", "negedge"),
            ("##2 q", "##2 c"),
        ] {
            let other = sv_host(&source.replace(was, now));
            assert_ne!(host.plan.content_identity, other.plan.content_identity);
            assert!(matches!(
                other.restored_checkpoint(&saved, Default::default()),
                Err(e) if e.contains("plan or timing differs")
            ));
        }
    }

    #[test]
    fn sampled_word_history_retains_high_bits_and_validates_its_saved_shape() {
        let mut host = sv_host(
            r#"`timescale 1ns/1ns
          module tb;
            bit clk,req;
            logic [64:0] d,q;
            previous: assert property (@(posedge clk) req |-> ##2 q==$past(d,2));
            initial begin
                req=1; d=65'h10000000000000000; q=0;
                #1 clk=1;
                #1 clk=0; d=0;
                #1 clk=1;
                #1 clk=0; req=0;
                #1 clk=1;
                #1 clk=0;
                #1 clk=1;
            end
          endmodule"#,
        );
        host.start().unwrap();
        host.advance_to(3).unwrap();
        let saved = transport(&image(&host));
        let mut resumed = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&resumed), saved);
        for run in [&mut host, &mut resumed] {
            run.advance_to(7).unwrap();
            let stats = run.property_reports();
            assert_eq!((stats[0].passed, stats[0].failed), (1, 1));
            let records = run.drain_hdl_output();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].tick, 5);
            assert!(records[0].text.contains("$past(d,2)=1000"));
        }
        for field in ["length", "width"] {
            let mut value = serde_json::to_value(&saved).unwrap();
            let queue = &mut value["properties"]["words"][0];
            if field == "length" {
                queue.as_array_mut().unwrap().pop();
            } else {
                queue[0]["FourState"]["width"] = json!(66);
            }
            let invalid: HostCheckpoint = serde_json::from_value(value).unwrap();
            assert!(
                host.fresh()
                    .restored_checkpoint(&invalid, Default::default())
                    .is_err()
            );
        }
    }

    #[test]
    fn repeated_consequent_preserves_partial_matches_across_resume() {
        let mut host = sv_host(
            r#"`timescale 1ns/1ns
          module tb;
            bit clk,req,d;
            hold: assert property (@(posedge clk) req |-> d[*3]);
            initial begin
                req=1; d=1;
                #1 clk=1;
                #1 clk=0;
                #1 clk=1;
                #1 clk=0; req=0;
                #1 clk=1;
                #1 clk=0; d=0;
                #1 clk=1;
            end
          endmodule"#,
        );
        host.start().unwrap();
        host.advance_to(3).unwrap();
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for run in [&mut host, &mut restored] {
            run.advance_to(7).unwrap();
            let checks = run.property_reports();
            let p = &checks[0];
            assert_eq!((p.passed, p.failed, p.pending), (1, 1, 0), "{p:?}");
            let records = run.drain_hdl_output();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].tick, 7);
            assert!(records[0].text.contains("from tick 3"));
        }
        for invalid in [0, 3] {
            let mut value = serde_json::to_value(&saved).unwrap();
            value["properties"]["states"][0]["consecutive"] = json!(invalid);
            let invalid: HostCheckpoint = serde_json::from_value(value).unwrap();
            assert!(
                host.fresh()
                    .restored_checkpoint(&invalid, Default::default())
                    .is_err()
            );
        }
    }

    #[test]
    fn pending_implications_and_sampled_history_resume_once_after_retry() {
        let mut accepted = sv_host(
            r#"`timescale 1ns/1ns
            module tb;
                logic clk, req, d;
                old: assert property (@(posedge clk) req |-> ##2 $past(d,2));
                initial begin
                    clk=0; req=1; d=0;
                    #1 clk=1;
                    #1 clk=0; d=1;
                    #1 clk=1;
                    #1 clk=0; req=0;
                    #1 clk=1;
                    #1 clk=0;
                    #1 clk=1;
                end
            endmodule"#,
        );
        accepted.start().unwrap();
        accepted.advance_to(3).unwrap();
        let saved = transport(&image(&accepted));
        let limits = HostCheckpointLimits {
            max_updates: 2,
            ..Default::default()
        };
        assert!(accepted.checkpoint(limits).is_err());
        assert!(
            accepted
                .fresh()
                .restored_checkpoint(&saved, limits)
                .is_err()
        );
        let mut retry = accepted.clone();
        retry.advance_to(7).unwrap();
        assert_eq!(retry.hdl_severities().errors, 1);
        retry.clone_from(&accepted);
        assert_eq!(retry.hdl_severities().errors, 0);
        assert!(retry.drain_hdl_output().is_empty());
        let mut restored = accepted
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut accepted, &mut retry, &mut restored] {
            host.advance_to(7).unwrap();
            let stats = host.property_reports();
            let p = &stats[0];
            assert_eq!(
                (
                    p.samples, p.attempts, p.vacuous, p.passed, p.failed, p.pending
                ),
                (4, 2, 2, 1, 1, 0)
            );
            host.end_hdl_run(7, 7e-9);
            host.end_hdl_run(7, 7e-9);
            let records = host.drain_hdl_output();
            assert_eq!(records.len(), 1, "{records:?}");
            assert_eq!(records[0].tick, 5);
            assert!(records[0].text.contains("from tick 1"));
            assert!(records[0].text.contains("$past(d,2)=0"), "{records:?}");
        }
        for field in ["history", "pending", "failed", "canceled"] {
            let mut value = serde_json::to_value(&saved).unwrap();
            let state = &mut value["properties"]["states"][0];
            if field == "history" {
                state["history"][0] = json!([]);
            } else if field == "pending" {
                state["pending"][1]["sample"] = json!(1);
            } else {
                state[field] = json!(u64::MAX);
            }
            let invalid: HostCheckpoint = serde_json::from_value(value).unwrap();
            assert!(
                accepted
                    .fresh()
                    .restored_checkpoint(&invalid, Default::default())
                    .is_err()
            );
        }
    }

    #[test]
    fn physical_clock_crossings_at_the_same_tick_have_distinct_samples() {
        let mut host = sv_host(
            r#"`timescale 1ns/1ns
            module tb;
                logic clk, d;
                p: assert property (@(posedge clk) d);
                prior: assert property (@(posedge clk) d |-> !$past(d));
                initial begin clk=0;d=0; end
            endmodule"#,
        );
        host.start().unwrap();
        host.advance_to(0).unwrap();
        let (clk, d) = (signal(&host, "clk"), signal(&host, "d"));
        let crossing = |host: &mut DigitalHost, time, level, data| {
            host.force_many_from_analog_at(
                &[
                    (clk, FourStateValue::from_u64(1, level)),
                    (d, FourStateValue::from_u64(1, data)),
                ],
                1,
                time,
                0.95e-9,
                &mut NoActiveParticipant,
            )
            .unwrap();
        };
        crossing(&mut host, 0.55e-9, 1, 1);
        let failures = host.drain_hdl_output();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].tick, 1);
        assert_eq!(failures[0].seconds, 0.55e-9);
        assert!(failures[0].text.contains(" d=0"));
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        for h in [&mut host, &mut restored] {
            crossing(h, 0.65e-9, 0, 1);
            crossing(h, 0.85e-9, 1, 0);
            assert!(h.drain_hdl_output().is_empty());
            assert_eq!(h.hdl_severities().errors, 1);
        }
    }

    #[test]
    fn final_deferred_assertion_pending_in_a_held_slot_survives_retry_and_resume_once() {
        let mut host = sv_host(
            r#"`timescale 1ns/1ns
module tb;
    initial begin
        assert #0 (0) else $warning("observed");
        assert final (0) else $error("postponed");
    end
endmodule"#,
        );
        host.hold_monitor_region();
        host.start().unwrap();
        host.advance_to(0).unwrap();
        assert_eq!(host.hdl_severities().warnings, 1);
        assert_eq!(host.hdl_severities().errors, 0);
        let accepted = host.drain_hdl_output();
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].text, "observed");
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        let mut retry = host.clone();
        retry.release_monitor_region().unwrap();
        assert_eq!(retry.hdl_severities().errors, 1);
        retry.clone_from(&host);
        for resumed in [&mut host, &mut retry, &mut restored] {
            resumed.release_monitor_region().unwrap();
            resumed.release_monitor_region().unwrap();
            let reports = resumed.drain_hdl_output();
            assert_eq!(reports.len(), 1, "{reports:?}");
            assert_eq!(reports[0].text, "postponed");
            assert_eq!(resumed.hdl_severities().errors, 1);
            assert_eq!(resumed.hdl_severities().warnings, 1);
        }
    }

    #[test]
    fn cover_counters_and_failure_records_follow_retry_and_checkpoint_boundaries() {
        let source = "`timescale 1ns/1ns
            module tb;
                initial repeat(3) begin
                    cover (1);
                    #1;
                    assert (0);
                end
            endmodule";
        let compiler = rspice_veriloga::VerilogACompiler::default();
        let unit = compiler
            .prepare_testbench_roots(
                &[("coverage.sv".into(), source.into())],
                rspice_veriloga::ast::SourceLanguage::SystemVerilog,
                None,
            )
            .unwrap();
        let plan = unit.compile(Some("tb")).unwrap().digital;
        let mut accepted = DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        );
        accepted.start().unwrap();
        accepted.advance_to(0).unwrap();
        let saved = transport(&image(&accepted));
        let mut retry = accepted.clone();
        retry.advance_to(2).unwrap();
        assert_eq!(retry.hdl_severities().errors, 2);
        retry.clone_from(&accepted);
        assert_eq!(retry.hdl_severities().errors, 0);
        assert!(retry.drain_hdl_output().is_empty());
        let mut restored = accepted
            .fresh()
            .restored_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        for host in [&mut accepted, &mut retry, &mut restored] {
            host.advance_to(3).unwrap();
            host.end_hdl_run(3, 3e-9);
            host.end_hdl_run(3, 3e-9);
            let records = host.drain_hdl_output();
            assert_eq!(host.hdl_severities().errors, 3);
            assert_eq!(records.len(), 4);
            assert_eq!(records[3].text, "immediate cover evaluations=3 successes=3");
        }
        let mut bad = saved;
        bad.effects
            .as_mut()
            .unwrap()
            .image
            .coverage
            .as_mut()
            .unwrap()
            .counts[0]
            .succeeded = 2;
        assert!(
            accepted
                .fresh()
                .restored_checkpoint(&bad, HostCheckpointLimits::default())
                .is_err()
        );
    }

    #[test]
    fn terminal_trial_restores_waiting_final_and_reports_once_after_acceptance() {
        let source = r#"`timescale 1ns/1ns
            module tb;
                logic q;
                initial begin q=0; #2 q=1; end
                final begin
                    cover(q);
                    $display("final %0d %b",$time,q);
                end
            endmodule"#;
        let compiler = rspice_veriloga::VerilogACompiler::default();
        let unit = compiler
            .prepare_testbench_roots(
                &[("last.sv".into(), source.into())],
                rspice_veriloga::ast::SourceLanguage::SystemVerilog,
                None,
            )
            .unwrap();
        let plan = unit.compile(Some("tb")).unwrap().digital;
        let mut host = DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        );
        host.start().unwrap();
        host.advance_to(1).unwrap();
        let saved = transport(&image(&host));
        host.close_segment_dump(1, 1e-9);
        assert!(host.drain_hdl_output().is_empty());
        let mut resumed = host
            .fresh()
            .restored_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        let mut retry = host.clone();
        retry.run_final_processes(1, 1e-9).unwrap();
        retry.end_hdl_run(1, 1e-9);
        retry.clone_from(&host);
        for run in [&mut host, &mut retry, &mut resumed] {
            run.advance_to(2).unwrap();
            for _ in 0..2 {
                run.run_final_processes(3, 3e-9).unwrap();
                run.end_hdl_run(3, 3e-9);
            }
            let records = run.drain_hdl_output();
            assert_eq!(records.len(), 2);
            assert_eq!(records[0].text, "final 3 1\n");
            assert_eq!(records[1].text, "immediate cover evaluations=1 successes=1");
        }
    }

    #[test]
    fn qualified_reports_survive_held_checkpoints_once_and_validate_owners() {
        let source = "`timescale 1ns/1ns
            module tb;
                initial begin
                    unique if (0) ;
                    #1;
                end
            endmodule";
        let compiler = rspice_veriloga::VerilogACompiler::default();
        let unit = compiler
            .prepare_testbench_roots(
                &[("decision.sv".into(), source.into())],
                rspice_veriloga::ast::SourceLanguage::Verilog2005,
                None,
            )
            .unwrap();
        let plan = unit.compile(Some("tb")).unwrap().digital;
        let mut host = DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        );
        host.hold_monitor_region();
        host.start().unwrap();
        host.advance_to(0).unwrap();
        assert_eq!(host.hdl_severities().warnings, 0);
        let saved = transport(&image(&host));
        let mut restored = host
            .fresh()
            .restored_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        for run in [&mut host, &mut restored] {
            run.release_monitor_region().unwrap();
            run.release_monitor_region().unwrap();
            assert_eq!(run.hdl_severities().warnings, 1);
            let records = run.drain_hdl_output();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].origin.line, 4);
        }
        for bad_owner in [true, false] {
            let mut bad = transport(&saved);
            let report = &mut bad.effects.as_mut().unwrap().image.violations[0];
            if bad_owner {
                report.thread = Some(usize::MAX);
            } else {
                report.site.0 = u32::MAX;
            }
            assert!(
                host.fresh()
                    .restored_checkpoint(&bad, HostCheckpointLimits::default())
                    .is_err()
            );
        }
    }

    /// The store queues only a change something waits for, so its counts of
    /// waiters must follow the host's lists through every way a wait begins
    /// and ends: a wake, a `disable`, a captured event and a restored image.
    #[test]
    fn the_store_counts_each_signals_waiters() {
        fn check(host: &DigitalHost, tick: u64) {
            for signal in &host.plan.signals {
                let index = usize::from(signal.id);
                assert_eq!(
                    host.store.watcher_count(signal.id),
                    host.waiters[index].len() + host.event_waiters[index].len(),
                    "`{}` at {tick}",
                    signal.name
                );
            }
        }
        let mut host = host(
            r#"
`timescale 1ns/1ns
module waits;
reg clk, a, b;
integer total, woken, captured, k;
always #1 clk=~clk;
always @(a or b) woken=woken+1;
always @(posedge clk) begin a<=~a; b<=a; end
initial begin
  clk=0; a=0; b=0; woken=0; captured=0;
  captured<=repeat(2) @(posedge clk) 7;
  total=0;
  for (k=0; k<100; k=k+1) total=total+k;
  begin : held
    fork
      @(negedge a) woken=woken+1;
      #3 disable held;
    join
  end
end
endmodule
"#,
        );
        host.start().unwrap();
        for tick in 0..12 {
            host.advance_to(tick).unwrap();
            check(&host, tick);
        }
        assert_eq!(
            host.read(signal(&host, "total")).unwrap().to_u64(),
            Some(4950)
        );
        assert_eq!(
            host.read(signal(&host, "captured")).unwrap().to_u64(),
            Some(7)
        );
        let mut restored = host
            .fresh()
            .restored_checkpoint(&image(&host), HostCheckpointLimits::default())
            .unwrap();
        check(&restored, 12);
        for tick in 12..20 {
            host.advance_to(tick).unwrap();
            restored.advance_to(tick).unwrap();
            check(&restored, tick);
        }
        assert_eq!(
            restored.read(signal(&restored, "woken")),
            host.read(signal(&host, "woken"))
        );
    }

    #[test]
    fn wakeup_rearms_shared_waiters_once_and_restores_their_order() {
        let mut original = host(
            r#"
`timescale 1ns/1ns
module repeated;
reg a,b;
integer n, rising, twice;
initial begin n=0; rising=0; twice=0; end
always @(a or b) n=n+1;
always @(posedge a) rising=rising+1;
always begin repeat(2) @(a or b); twice=twice+1; end
endmodule
"#,
        );
        original.start().unwrap();
        let drives = |v| {
            [
                (signal(&original, "a"), FourStateValue::from_u64(1, v)),
                (signal(&original, "b"), FourStateValue::from_u64(1, v)),
            ]
        };
        let low = drives(0);
        let high = drives(1);
        original.force_many(&low, 1).unwrap();
        // Both inputs change in a single publication. Icarus 13.0 with
        // {a,b} alternating between 00 and 11 also wakes @(a or b) once
        // per tick. Take the checkpoint halfway through the first repeat.
        assert_eq!(
            original.read(signal(&original, "twice")).unwrap().to_u64(),
            Some(0)
        );
        let checkpoint = transport(&image(&original));
        let mut resumed = original
            .restored_checkpoint(&checkpoint, HostCheckpointLimits::default())
            .unwrap();
        for tick in 2..=9 {
            for host in [&mut original, &mut resumed] {
                host.force_many_from_analog_with(
                    if tick % 2 == 0 { &high } else { &low },
                    tick,
                    tick as f64 * 1e-9,
                    &mut NoActiveParticipant,
                )
                .unwrap();
                for (name, expected) in [("n", tick), ("rising", tick / 2), ("twice", tick / 2)] {
                    assert_eq!(
                        host.read(signal(host, name)).unwrap().to_u64(),
                        Some(expected),
                        "{name} at {tick}"
                    );
                }
            }
            assert_eq!(image(&original), image(&resumed));
        }
    }

    #[test]
    fn delayed_nba_keeps_its_order_before_a_later_same_tick_write() {
        // Icarus 13 -g2012 gives 1101 for both forms. The process due at
        // tick 5 is queued before the whole-vector NBA is captured at 1.
        for delay in ["", "#0"] {
            let mut direct = host(&format!(
                "`timescale 1ns/1ns
                 module overlap;
                   reg [3:0] y, seen;
                   initial begin y=0; #5 y[2:1] <= {delay} 2'd2; #0 seen=y; end
                   initial begin #1 y<=#4 4'hb; end
                 endmodule"
            ));
            direct.start().unwrap();
            direct.advance_to(1).unwrap();
            let saved = transport(&image(&direct));
            assert!(saved.delayed_order.is_none());
            let mut resumed = direct
                .restored_checkpoint(&saved, Default::default())
                .unwrap();
            for h in [&mut direct, &mut resumed] {
                h.advance_to(5).unwrap();
                assert_eq!(h.read(signal(h, "seen")).unwrap().to_u64(), Some(0));
                assert_eq!(h.read(signal(h, "y")).unwrap().to_u64(), Some(0b1101));
            }
            assert_eq!(image(&direct), image(&resumed));
        }
    }

    #[test]
    fn timed_and_conditional_nbas_share_execution_order_across_restore() {
        // IEEE 1800-2023 §§4.6, 10.4.2: both statements execute in this
        // process before the clock edge, so the second write wins. Verilator
        // 5.048 --timing gives 0101. Icarus 13 gives 1111, favoring the
        // delayed write in either order.
        let mut direct = host(
            "`timescale 1ns/1ns
             module overlap;
               reg s, clk, enable, a, b, c, d;
               initial begin s=0; #1 s=1; end
               always @(posedge s) begin
                 clk=0; enable=1;
                 a<=#5 1; a<=@(posedge clk) 0;
                 b<=@(posedge clk) 0; b<=#5 1;
                 c<=#5 1; c<=@(posedge (clk & enable)) 0;
                 d<=@(posedge (clk & enable)) 0; d<=#5 1;
                 #5 clk=1;
               end
             endmodule",
        );
        direct.start().unwrap();
        direct.advance_to(1).unwrap();
        let saved = transport(&image(&direct));
        let mut resumed = direct
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&resumed), saved);
        let mut legacy = saved.clone();
        legacy.delayed_order = None;
        let mut old = direct
            .restored_checkpoint(&transport(&legacy), Default::default())
            .unwrap();
        assert_eq!(image(&old), legacy);
        for corrupt in 0..6 {
            let mut bad = saved.clone();
            let order = bad.delayed_order.as_mut().unwrap();
            match corrupt {
                0 => order.version += 1,
                1 => order.sequences.truncate(1),
                2 => order.sequences.push(0),
                3 => order.sequences.swap(1, 2),
                4 => order.sequences[0] = saved.events[0].sequence,
                _ => order.sequences[3] = u64::MAX,
            }
            assert!(direct.restore_checkpoint(&bad, Default::default()).is_err());
            assert_eq!(image(&direct), saved);
        }
        for (h, expected) in [(&mut direct, 1), (&mut resumed, 1), (&mut old, 0)] {
            h.advance_to(6).unwrap();
            for (name, value) in [("a", 0), ("b", expected), ("c", 0), ("d", expected)] {
                assert_eq!(
                    h.read(signal(h, name)).unwrap().to_u64(),
                    Some(value),
                    "{name}"
                );
            }
        }
        assert_eq!(image(&direct), image(&resumed));
    }

    #[test]
    fn wakeup_preserves_same_process_nba_order_and_independent_event_release() {
        // Icarus Verilog 13.0, -g2012, yields q=1, r=0, e=1. The event
        // capture has a separate destination so no driver race sets the result.
        let mut original = host(
            r#"
`timescale 1ns/1ns
module controls;
reg trig, q, r, e;
initial begin
  trig=0; q=0; r=1; e=0;
  #1;
  q <= #2 0; q <= #2 1;
  r <= #2 1; r <= #2 0;
  e <= @(posedge trig) 1;
  #2; #0 trig=1;
end
endmodule
"#,
        );
        original.start().unwrap();
        original.advance_to(2).unwrap();
        let checkpoint = transport(&image(&original));
        let mut resumed = original
            .restored_checkpoint(&checkpoint, HostCheckpointLimits::default())
            .unwrap();
        for host in [&mut original, &mut resumed] {
            host.advance_to(4).unwrap();
            for (name, expected) in [("q", 1), ("r", 0), ("e", 1)] {
                assert_eq!(
                    host.read(signal(host, name)).unwrap().to_u64(),
                    Some(expected),
                    "{name}"
                );
            }
        }
        assert_eq!(image(&original), image(&resumed));
    }

    // Build the subscriber bank outside the timed section. Interned targets
    // and dispatch are real, but no process activation or HDL compilation is
    // charged to the transition that wakes them.
    fn wakeup_fanout(count: usize, reverse: bool) -> std::time::Duration {
        let mut host = host("module bank; reg a,b,q; always @(a or b) q=a; endmodule");
        let a = signal(&host, "a");
        let b = signal(&host, "b");
        host.set_reverse_active(reverse);
        host.analog_ready = Some(Vec::new());
        for index in 0..count {
            if index >= host.slots.len() {
                host.intern_thread_target(0, index);
                host.slots.push(ProcessSlot::start(0));
            }
            let terms = vec![
                DigitalSensitivityTerm::whole(a, None),
                DigitalSensitivityTerm::whole(b, None),
            ];
            host.subscribe(index, &terms);
            host.slots[index].status = ProcessStatus::AwaitingEvent(terms);
        }
        let start = std::time::Instant::now();
        host.prepare_forces(&[(a, FourStateValue::from_u64(1, 0))], 1)
            .unwrap();
        let elapsed = start.elapsed();
        assert!(host.waiters[usize::from(a)].is_empty());
        assert!(host.waiters[usize::from(b)].is_empty());
        let ready = host.analog_ready.as_ref().unwrap();
        assert_eq!(ready.len(), count);
        for (position, target) in ready.iter().enumerate() {
            let index = if reverse {
                count - 1 - position
            } else {
                position
            };
            assert_eq!(*target, host.targets[index]);
        }
        elapsed
    }

    #[test]
    fn wakeup_compacts_both_lists_in_the_selected_order() {
        for reverse in [false, true] {
            wakeup_fanout(100, reverse);
        }
    }

    #[test]
    #[ignore = "manual release-mode timing sweep"]
    fn wakeup_fanout_sweep() {
        for count in [100, 1_000, 10_000] {
            let mut times = [std::time::Duration::ZERO; 11];
            for time in &mut times {
                *time = wakeup_fanout(count, false);
            }
            times.sort_unstable();
            eprintln!("{count} subscribers, median {:?}", times[times.len() / 2]);
        }
    }

    fn prepared() -> DigitalHost {
        let mut host = host(SOURCE);
        host.start().unwrap();
        force(&mut host, "clk", 1, 1, 1);
        force(&mut host, "clk", 1, 0, 1);
        force(&mut host, "data", 8, 0x99, 1);
        force(&mut host, "prefix", 8, 100, 1);
        host
    }
    fn finish(host: &mut DigitalHost) {
        force(host, "clk", 1, 1, 2);
        force(host, "clk", 1, 0, 2);
        force(host, "a", 1, 1, 3);
        force(host, "clk", 1, 1, 4);
        host.advance_to(8).unwrap();
        for name in ["timed", "event_q", "expr_q", "out", "bus"] {
            assert_eq!(
                host.read(signal(host, name)).unwrap().to_u64(),
                Some(0x42),
                "{name}"
            );
        }
        assert_eq!(
            host.read(signal(host, "prefix")).unwrap().to_u64(),
            Some(100)
        );
        assert_eq!(
            host.read(signal(host, "expr_done")).unwrap().to_u64(),
            Some(1)
        );
        assert_eq!(
            host.read_real(signal(host, "rout")).unwrap().to_bits(),
            (-0.0f64).to_bits()
        );
    }

    #[test]
    fn host_checkpoint_resumes_timers_captured_updates_and_repeated_expression_events() {
        let mut original = prepared();
        let saved = transport(&image(&original));
        let mut restored = host(SOURCE);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        finish(&mut original);
        finish(&mut restored);
        assert_eq!(image(&restored), image(&original));
    }

    #[test]
    fn checkpoint_limit_counts_individual_updates_across_shared_wakeups() {
        let mut original = host(
            "`timescale 1ns/1ns
             module del;
               reg d, en, q;
               trireg #(0,0,5) a, b;
               bufif1 (a, d, en), (b, d, en);
               wire y;
               wire #6 z;
               assign #6 y = d;
               assign z = d;
               initial begin d = 1; en = 1; q <= #6 d; #1 en = 0; end
             endmodule",
        );
        original.start().unwrap();
        original.advance_to(2).unwrap();
        // At tick six, two decays, two drive edges and one NBA are due.
        let exact = HostCheckpointLimits {
            max_updates: 5,
            ..Default::default()
        };
        let short = HostCheckpointLimits {
            max_updates: 4,
            ..exact
        };
        let saved = transport(&original.checkpoint(exact).unwrap());
        assert!(original.checkpoint(short).is_err());
        assert!(original.restored_checkpoint(&saved, short).is_err());
        let mut restored = original.restored_checkpoint(&saved, exact).unwrap();
        assert_eq!(image(&restored), saved);
        restored.advance_to(6).unwrap();
        let values = ["a", "b", "y", "z", "q"]
            .map(|name| restored.read(signal(&restored, name)).unwrap().spelling());
        assert_eq!(values, ["x", "x", "1", "1", "1"]);
        restored
            .checkpoint(HostCheckpointLimits {
                max_updates: 0,
                ..exact
            })
            .unwrap();
    }

    /// IEEE 1364-2005 section 7.14.2: an image taken while two `trireg`s
    /// decay carries their decays in its `strength` section, and the restored
    /// host decays each at the tick the original does. An image whose
    /// section disagrees with its scheduler is refused whole.
    #[test]
    fn host_checkpoint_resumes_trireg_charge_decay_mid_decay() {
        const TRIREG: &str = "`timescale 1ns/1ns\nmodule cap;\n  reg d, en;\n  \
             trireg (large) #(0, 0, 5) t;\n  trireg #(0, 0, 8) u;\n  bufif1 (t, d, en);\n  \
             bufif1 (u, d, en);\n  initial begin d = 1; en = 1; #1 en = 0; end\nendmodule\n";
        let mut original = host(TRIREG);
        original.start().unwrap();
        original.advance_to(3).unwrap();
        let saved = transport(&image(&original));
        let section = serde_json::to_value(&saved).unwrap()["strength"].clone();
        assert_eq!(section["version"], json!(1), "{section}");
        let ticks: Vec<_> = section["decays"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bucket| bucket[0].as_u64().unwrap())
            .collect();
        assert_eq!(ticks, [6, 9]);
        let mut restored = host(TRIREG);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            let held = |host: &DigitalHost| {
                ["t", "u"]
                    .map(|name| host.read(signal(host, name)).unwrap().spelling())
                    .concat()
            };
            assert_eq!(host.next_tick(), Some(6));
            host.advance_to(5).unwrap();
            assert_eq!(held(host), "11");
            host.advance_to(6).unwrap();
            assert_eq!(held(host), "x1");
            assert_eq!(host.next_tick(), Some(9));
            host.advance_to(9).unwrap();
            assert_eq!(held(host), "xx");
            assert_eq!(host.next_tick(), None);
        }
        let base = serde_json::to_value(&saved).unwrap();
        for edit in [
            |value: &mut Value| value["strength"] = Value::Null,
            |value: &mut Value| value["strength"]["decays"][0][0] = json!(7),
        ] {
            let mut value = base.clone();
            edit(&mut value);
            let bad: HostCheckpoint = serde_json::from_value(value).unwrap();
            let error = host(TRIREG)
                .restore_checkpoint(&bad, HostCheckpointLimits::default())
                .unwrap_err();
            assert!(error.contains("charge decay"), "{error}");
        }
    }

    /// A 1 fs design 18 s in has its next femtoseconds pending at one double
    /// of seconds, told apart by rank: the image carries each rank, only
    /// where it is not zero, and the restored host runs the same ticks in the
    /// same order to the same image.
    #[test]
    fn host_checkpoint_resumes_ticks_that_share_their_seconds() {
        const FAR: u64 = 1 << 54;
        const SOURCE: &str = "`timescale 1fs/1fs\nmodule far;\n  reg q;\n  integer n;\n  \
             initial begin q = 0; n = 0; #(64'd18014398509481984) q = 1; \
             #1 q = 0; #1 q = 1; #1 q = 0; end\n  always @(q) n = n + 1;\nendmodule\n";
        let femtosecond_host = || {
            let plan = rspice_veriloga::VerilogACompiler::default()
                .compile_canonical_ir(SOURCE)
                .unwrap()
                .digital;
            DigitalHost::new(
                &plan,
                TimeResolution::new(-15).unwrap(),
                SchedulerLimits::default(),
            )
        };
        let mut original = femtosecond_host();
        original.start().unwrap();
        original.advance_to(FAR).unwrap();
        let saved = transport(&image(&original));
        let ranks: Vec<_> = serde_json::to_value(&saved).unwrap()["scheduler"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event.get("at_rank").cloned())
            .collect();
        assert_eq!(
            ranks,
            [Some(json!(1))],
            "the pending tick FAR + 1 shares FAR's seconds"
        );
        let mut restored = femtosecond_host();
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            let count = |host: &DigitalHost| host.read(signal(host, "n")).unwrap().to_u64();
            let before = count(host).unwrap();
            for (tick, q) in [(FAR + 1, 0), (FAR + 2, 1), (FAR + 3, 0)] {
                assert_eq!(host.next_tick(), Some(tick));
                host.advance_to(tick).unwrap();
                assert_eq!(host.read(signal(host, "q")).unwrap().to_u64(), Some(q));
            }
            assert_eq!(host.next_tick(), None);
            assert_eq!(count(host), Some(before + 3), "one wake per tick");
        }
        assert_eq!(image(&restored), image(&original));
    }

    /// IEEE 1364-2005 sections 6.1.3 and 7.14: an image taken while a
    /// delayed driver and a delayed net have updates pending carries them in
    /// its `pending_drives` section, and the restored host applies each at the
    /// tick the original does. An image whose section disagrees with its
    /// scheduler is refused whole.
    #[test]
    fn host_checkpoint_resumes_pending_delayed_drives() {
        const DELAYED: &str = "`timescale 1ns/1ns\nmodule del;\n  reg a;\n  wire y;\n  \
             wire #3 n;\n  assign #(4, 6) y = a;\n  assign n = a;\n  \
             initial begin a = 0; #10 a = 1; end\nendmodule\n";
        let mut original = host(DELAYED);
        original.start().unwrap();
        original.advance_to(11).unwrap();
        let saved = transport(&image(&original));
        let section = serde_json::to_value(&saved).unwrap()["pending_drives"].clone();
        assert_eq!(section["version"], json!(1), "{section}");
        let due: Vec<_> = section["updates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|update| update["due"].as_u64().unwrap())
            .collect();
        assert_eq!(due, [13, 14]);
        let mut restored = host(DELAYED);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            let read = |host: &DigitalHost| {
                ["y", "n"]
                    .map(|name| host.read(signal(host, name)).unwrap().spelling())
                    .concat()
            };
            assert_eq!(host.next_tick(), Some(13));
            host.advance_to(12).unwrap();
            assert_eq!(read(host), "00");
            host.advance_to(13).unwrap();
            assert_eq!(read(host), "01");
            assert_eq!(host.next_tick(), Some(14));
            host.advance_to(14).unwrap();
            assert_eq!(read(host), "11");
            assert_eq!(host.next_tick(), None);
        }
        let base = serde_json::to_value(&saved).unwrap();
        for edit in [
            |value: &mut Value| value["pending_drives"] = Value::Null,
            |value: &mut Value| value["pending_drives"]["updates"][0]["due"] = json!(15),
        ] {
            let mut value = base.clone();
            edit(&mut value);
            let bad: HostCheckpoint = serde_json::from_value(value).unwrap();
            let error = host(DELAYED)
                .restore_checkpoint(&bad, HostCheckpointLimits::default())
                .unwrap_err();
            assert!(error.contains("drive"), "{error}");
        }
    }

    #[test]
    fn specify_history_stops_at_the_checkpoint_tick() {
        const SOURCE: &str = "`timescale 1ns/1ns
            module p(input a, output y);
              assign y=a;
              specify (a=>y)=0; $period(posedge a,10); endspecify
            endmodule";
        for tick in [0, u64::MAX - 1, u64::MAX] {
            let mut original = host(SOURCE);
            original.start().unwrap();
            force(&mut original, "a", 1, 1, tick);
            let saved = transport(&image(&original));
            let mut restored = original
                .restored_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            assert_eq!(image(&restored), saved);
            let Some(future) = tick.checked_add(1) else {
                continue;
            };
            let base = serde_json::to_value(&saved).unwrap();
            assert_eq!(base["specify"]["path_changes"][0], tick);
            assert_eq!(base["specify"]["checks"][0]["reference"], tick);
            for field in ["path_changes", "reference", "data", "trailing"] {
                let mut bad = base.clone();
                if field == "path_changes" {
                    bad["specify"][field][0] = json!(future);
                } else {
                    bad["specify"]["checks"][0][field] = json!(future);
                }
                let bad = serde_json::from_value(bad).unwrap();
                let err = restored
                    .restore_checkpoint(&bad, HostCheckpointLimits::default())
                    .unwrap_err();
                assert!(err.contains("future"), "{err}");
                assert_eq!(image(&restored), saved);
            }
        }
    }

    /// IEEE 1364-2005 section 14.4: an image taken after a module path's
    /// source changed, while the distributed delay behind the destination is
    /// still pending, carries that change in its `specify` section, so the
    /// restored host still counts the path delay from it: `y` follows `a` 4
    /// after `a` changes at 10, not at once when the 3 of the assignment
    /// ends. An image whose section disagrees with the design is refused.
    /// The section of a design without timing checks is exactly the one a
    /// build before them wrote, so such an image resumes unchanged.
    #[test]
    fn host_checkpoint_resumes_a_module_path_from_its_source_change() {
        const PATH: &str = "`timescale 1ns/1ns\nmodule p(input a, output y);\n  \
             assign #3 y = a;\n  specify (a => y) = (4, 6); endspecify\nendmodule\n";
        let mut original = host(PATH);
        original.start().unwrap();
        force(&mut original, "a", 1, 0, 1);
        original.advance_to(7).unwrap();
        force(&mut original, "a", 1, 1, 10);
        original.advance_to(11).unwrap();
        let saved = transport(&image(&original));
        let section = serde_json::to_value(&saved).unwrap()["specify"].clone();
        assert_eq!(section, json!({"version": 2, "path_changes": [10]}));
        let mut restored = host(PATH);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            let y = |host: &DigitalHost| host.read(signal(host, "y")).unwrap().spelling();
            assert_eq!(y(host), "0");
            assert_eq!(host.next_tick(), Some(13));
            host.advance_to(13).unwrap();
            assert_eq!(y(host), "0");
            assert_eq!(host.next_tick(), Some(14));
            host.advance_to(14).unwrap();
            assert_eq!(y(host), "1");
        }
        let base = serde_json::to_value(&saved).unwrap();
        for edit in [
            |value: &mut Value| value["specify"] = Value::Null,
            |value: &mut Value| value["specify"]["path_changes"] = json!([10, 10]),
            |value: &mut Value| value["specify"]["version"] = json!(1),
        ] {
            let mut value = base.clone();
            edit(&mut value);
            let bad: HostCheckpoint = serde_json::from_value(value).unwrap();
            let error = host(PATH)
                .restore_checkpoint(&bad, HostCheckpointLimits::default())
                .unwrap_err();
            assert!(error.contains("specify"), "{error}");
        }
    }

    /// IEEE 1364-2005 section 15: an image taken in the middle of two
    /// timing checks carries each one's last event ticks in its `specify`
    /// section, and the restored host completes both as the original does.
    /// `$width` measures the high phase from 10 to 15, under its limit of 6.
    /// `$setup` sees `d` change 9 before the edge at 10, which is legal, and
    /// 3 before the edge at 16, under its limit of 5, so its notifier goes
    /// from `x` to 0 (section 15.5). The values are
    /// the LRM's closed form. An image whose section disagrees with the
    /// design's checks is refused.
    #[test]
    fn host_checkpoint_resumes_timing_checks_mid_check() {
        const CHECKS: &str = "`timescale 1ns/1ns\nmodule c(input d, input k);\n  reg ntf;\n  \
             specify $setup(d, posedge k, 5, ntf); $width(posedge k, 6); endspecify\n\
             endmodule\n";
        let mut original = host(CHECKS);
        original.start().unwrap();
        force(&mut original, "k", 1, 0, 1);
        force(&mut original, "d", 1, 0, 1);
        force(&mut original, "k", 1, 1, 10);
        force(&mut original, "d", 1, 1, 13);
        original.advance_to(14).unwrap();
        assert!(original.drain_hdl_output().is_empty());
        let saved = transport(&image(&original));
        let section = serde_json::to_value(&saved).unwrap()["specify"].clone();
        assert_eq!(
            section,
            json!({"version": 2, "checks": [
                {"reference": 10, "data": 13},
                {"reference": 10, "data": 1},
            ]})
        );
        let mut restored = host(CHECKS);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            force(host, "k", 1, 0, 15);
            force(host, "k", 1, 1, 16);
            let warnings: Vec<String> = host
                .drain_hdl_output()
                .into_iter()
                .map(|record| record.text)
                .collect();
            assert_eq!(
                warnings,
                [
                    "$width(posedge k, 6) violated at 15 ns",
                    "$setup(d, posedge k, 5) violated at 16 ns",
                ]
            );
            assert_eq!(host.read(signal(host, "ntf")).unwrap().spelling(), "0");
            let resumed = serde_json::to_value(image(host)).unwrap();
            assert_eq!(
                resumed["specify"]["checks"][1],
                json!({"reference": 16, "data": 15})
            );
        }
        let base = serde_json::to_value(&saved).unwrap();
        for edit in [
            |value: &mut Value| value["specify"] = Value::Null,
            |value: &mut Value| value["specify"]["checks"] = json!([{}]),
        ] {
            let mut value = base.clone();
            edit(&mut value);
            let bad: HostCheckpoint = serde_json::from_value(value).unwrap();
            let error = host(CHECKS)
                .restore_checkpoint(&bad, HostCheckpointLimits::default())
                .unwrap_err();
            assert!(error.contains("specify"), "{error}");
        }
    }

    #[test]
    fn checkpoint_keeps_an_edge_qualified_before_the_clock_fell() {
        const SOURCE: &str = r#"`timescale 1ns/1ns
module c;
  reg k;
  specify $period(posedge k &&& k, 5); endspecify
  initial begin k=0; #10 k=1; k=0; #2 k=1; end
endmodule"#;
        let mut original = host(SOURCE);
        original.start().unwrap();
        original.advance_to(11).unwrap();
        let mut restored = host(SOURCE);
        restored
            .restore_checkpoint(
                &transport(&image(&original)),
                HostCheckpointLimits::default(),
            )
            .unwrap();
        for host in [&mut original, &mut restored] {
            host.advance_to(12).unwrap();
            let warnings = host.drain_hdl_output();
            assert_eq!(warnings.len(), 1);
            assert_eq!(
                warnings[0].text,
                "$period(posedge k &&& k, 5) violated at 12 ns"
            );
        }
    }

    /// IEEE 1364-2005 section 15.3: an image taken while a timer-based
    /// `$timeskew` waits for its data event carries the check's timestamp
    /// event, that it is active, and the host's wakeup at its deadline. The
    /// reference edge at 10 under a limit of 4 is violated at 15, the first
    /// tick past 14, on the original and the restored host alike, and the
    /// notifier goes from `x` to 0. An image that claims an active check
    /// with no timestamp, or no wakeup for a running limit, is refused.
    #[test]
    fn host_checkpoint_resumes_a_timer_based_skew_check() {
        const SKEW: &str = "`timescale 1ns/1ns\nmodule s(input d, input k);\n  reg ntf;\n  \
             specify $timeskew(posedge k, d, 4, ntf); endspecify\nendmodule\n";
        let mut original = host(SKEW);
        original.start().unwrap();
        force(&mut original, "k", 1, 0, 1);
        force(&mut original, "k", 1, 1, 10);
        original.advance_to(12).unwrap();
        assert!(original.drain_hdl_output().is_empty());
        let saved = transport(&image(&original));
        let section = serde_json::to_value(&saved).unwrap()["specify"].clone();
        assert_eq!(
            section,
            json!({"version": 2, "checks": [{"reference": 10, "active": true}]})
        );
        let mut restored = host(SKEW);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            host.advance_to(20).unwrap();
            let warnings: Vec<String> = host
                .drain_hdl_output()
                .into_iter()
                .map(|record| record.text)
                .collect();
            assert_eq!(warnings, ["$timeskew(posedge k, d, 4) violated at 15 ns"]);
            assert_eq!(host.read(signal(host, "ntf")).unwrap().spelling(), "0");
        }
        let base = serde_json::to_value(&saved).unwrap();
        for edit in [
            |value: &mut Value| value["specify"]["checks"] = json!([{"active": true}]),
            |value: &mut Value| value["specify"]["checks"] = json!([{"reference": 10}]),
        ] {
            let mut value = base.clone();
            edit(&mut value);
            let bad: HostCheckpoint = serde_json::from_value(value).unwrap();
            assert!(
                host(SKEW)
                    .restore_checkpoint(&bad, HostCheckpointLimits::default())
                    .is_err()
            );
        }
    }

    #[test]
    fn a_skew_check_only_arms_a_representable_deadline_across_restore() {
        const SKEW: &str = "`timescale 1ns/1ns\nmodule s(input d, input k);\n  \
             specify $timeskew(posedge k, d, 4); endspecify\nendmodule\n";
        for remaining in [1, 4, 5] {
            let mut original = host(SKEW);
            original.start().unwrap();
            force(&mut original, "k", 1, 0, 1);
            force(&mut original, "k", 1, 1, u64::MAX - remaining);
            let expected = (remaining == 5).then_some(u64::MAX);
            assert_eq!(original.next_tick(), expected);
            let saved = transport(&image(&original));
            let mut restored = host(SKEW);
            restored
                .restore_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            for host in [&mut original, &mut restored] {
                assert_eq!(host.next_tick(), expected);
                host.advance_to(u64::MAX).unwrap();
                let warnings = host.drain_hdl_output();
                assert_eq!(warnings.len(), usize::from(expected.is_some()));
                if let Some(tick) = expected {
                    assert_eq!(
                        warnings[0].text,
                        format!("$timeskew(posedge k, d, 4) violated at {tick} ns")
                    );
                }
            }
        }
    }

    #[test]
    fn module_path_delay_checks_the_source_tick_across_restore() {
        for distributed in ["", "#3"] {
            let source = format!(
                "`timescale 1ns/1ns\nmodule p(input a, output y);
                   assign {distributed} y = a;
                   specify (a => y) = 7; endspecify
                 endmodule"
            );
            for remaining in [6, 7] {
                let mut original = host(&source);
                original.start().unwrap();
                force(&mut original, "a", 1, 0, 1);
                original.advance_to(9).unwrap();
                let at = u64::MAX - remaining;
                let a = signal(&original, "a");
                let result = original
                    .force(a, FourStateValue::from_u64(1, 1), at)
                    .and_then(|()| {
                        // With a distributed delay the path is evaluated
                        // only after the pending driver is restored.
                        let mut resumed = original
                            .restored_checkpoint(&image(&original), HostCheckpointLimits::default())
                            .unwrap();
                        let y = signal(&resumed, "y");
                        resumed.advance_to(u64::MAX - 1)?;
                        assert_eq!(resumed.read(y).unwrap().spelling(), "0");
                        resumed.advance_to(u64::MAX)?;
                        assert_eq!(resumed.read(y).unwrap().spelling(), "1");
                        Ok(())
                    });
                if remaining == 7 {
                    result.unwrap();
                } else {
                    assert!(matches!(
                        result,
                        Err(DigitalRunError::DelayPastTimeRange { tick, delay: 7, .. }) if tick == at
                    ));
                }
            }
        }
    }

    /// IEEE 1364-2005 sections 15.5.1 and 15.5.2: an image taken inside the
    /// windows of two `$setuphold` checks that share the delayed clock `dk`
    /// resumes both. The second check's setup of -4 delays `dk` by 4, so the
    /// edge of `k` at 10 reaches `dk` at 14; the image carries that path's
    /// source change and both checks' last event ticks. The first check's
    /// timestamp and timecheck condition `s` holds throughout: `d` at 13
    /// (rel 3, inside (2, 6)) violates it, and `e` at 15 (rel 5, inside
    /// (4, 8)) the second.
    #[test]
    fn host_checkpoint_resumes_shared_and_conditioned_checks_mid_window() {
        const CHECKS: &str = "`timescale 1ns/1ns\nmodule c(input d, input e, input k, input s);\n  \
             wire dk, dd, de;\n  specify\n    $setuphold(posedge k, d, -2, 6, , s, s, dk, dd);\n    \
             $setuphold(posedge k, e, -4, 8, , , , dk, de);\n  endspecify\nendmodule\n";
        let mut original = host(CHECKS);
        original.start().unwrap();
        for (name, value) in [("s", 1), ("e", 0), ("d", 0), ("k", 0)] {
            force(&mut original, name, 1, value, 1);
        }
        force(&mut original, "k", 1, 1, 10);
        original.advance_to(11).unwrap();
        assert!(original.drain_hdl_output().is_empty());
        let saved = transport(&image(&original));
        let section = serde_json::to_value(&saved).unwrap()["specify"].clone();
        assert_eq!(
            section,
            json!({"version": 2, "path_changes": [10], "checks": [
                {"reference": 10, "data": 1},
                {"reference": 10, "data": 1},
            ]})
        );
        let mut restored = host(CHECKS);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            let dk = |host: &DigitalHost| host.read(signal(host, "dk")).unwrap().spelling();
            force(host, "d", 1, 1, 13);
            assert_eq!(dk(host), "0");
            host.advance_to(14).unwrap();
            assert_eq!(dk(host), "1");
            force(host, "e", 1, 1, 15);
            let warnings: Vec<String> = host
                .drain_hdl_output()
                .into_iter()
                .map(|record| record.text)
                .collect();
            assert_eq!(
                warnings,
                [
                    "$setuphold(posedge k, d, -2, 6) violated at 13 ns",
                    "$setuphold(posedge k, e, -4, 8) violated at 15 ns",
                ]
            );
        }
    }

    /// `hdl_path_delays=no`: a host that leaves its module paths out writes
    /// no `specify` section, and a host restored from its image, like one
    /// started anew from it, leaves them out as well: `y` follows `a` 3
    /// after it changes at 10 (the assignment's delay), not 4.
    #[test]
    fn host_checkpoint_keeps_module_paths_left_out() {
        const PATH: &str = "`timescale 1ns/1ns\nmodule p(input a, output y);\n  \
             assign #3 y = a;\n  specify (a => y) = (4, 6); endspecify\nendmodule\n";
        let mut original = host(PATH);
        original.drop_path_delays();
        assert!(original.fresh().drops.paths);
        original.start().unwrap();
        force(&mut original, "a", 1, 0, 1);
        original.advance_to(7).unwrap();
        force(&mut original, "a", 1, 1, 10);
        original.advance_to(11).unwrap();
        let saved = transport(&image(&original));
        assert!(serde_json::to_value(&saved).unwrap()["specify"].is_null());
        let mut restored = host(PATH);
        restored.drop_path_delays();
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            assert_eq!(host.next_tick(), Some(13));
            host.advance_to(13).unwrap();
            assert_eq!(host.read(signal(host, "y")).unwrap().spelling(), "1");
        }
    }

    /// IEEE 1364-2005 section 14.6.1: a path whose pulse limits are 0 passes
    /// a pulse, so its destination holds both edges pending (`a` falls at 10
    /// and rises at 14, due 19 and 21): the image's `pending_drives` section
    /// names the destination twice, and the restored host fires both. An
    /// image naming them out of order is refused.
    #[test]
    fn host_checkpoint_resumes_a_pulse_a_module_path_passes() {
        const PULSE: &str = "`timescale 1ns/1ns\nmodule p(input a, output y);\n  \
             assign y = a;\n  specify specparam PATHPULSE$ = (0); (a => y) = (7, 9); \
             endspecify\nendmodule\n";
        let mut original = host(PULSE);
        original.start().unwrap();
        force(&mut original, "a", 1, 1, 1);
        original.advance_to(9).unwrap();
        force(&mut original, "a", 1, 0, 10);
        force(&mut original, "a", 1, 1, 14);
        original.advance_to(15).unwrap();
        let saved = transport(&image(&original));
        let value = serde_json::to_value(&saved).unwrap();
        let dues: Vec<_> = value["pending_drives"]["updates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|update| update["due"].as_u64().unwrap())
            .collect();
        assert_eq!(dues, [19, 21]);
        let one = HostCheckpointLimits {
            max_updates: 1,
            ..Default::default()
        };
        assert!(original.checkpoint(one).is_err());
        assert!(original.restored_checkpoint(&saved, one).is_err());
        let mut restored = host(PULSE);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for host in [&mut original, &mut restored] {
            let y = |host: &DigitalHost| host.read(signal(host, "y")).unwrap().spelling();
            assert_eq!(y(host), "1");
            host.advance_to(19).unwrap();
            assert_eq!(y(host), "0");
            host.advance_to(21).unwrap();
            assert_eq!(y(host), "1");
        }
        let mut swapped = value.clone();
        let updates = swapped["pending_drives"]["updates"].as_array_mut().unwrap();
        updates.swap(0, 1);
        let bad: HostCheckpoint = serde_json::from_value(swapped).unwrap();
        let error = host(PULSE)
            .restore_checkpoint(&bad, HostCheckpointLimits::default())
            .unwrap_err();
        assert!(error.contains("out of order"), "{error}");
    }

    #[test]
    fn cancelled_path_pulses_due_now_publish_before_the_next_wakeup() {
        let mut original = host(
            "`timescale 1ns/1ns
             module p(input a, output y0, y2);
               assign y0=a; assign #2 y2=a;
               specify
                 pulsestyle_onevent y0,y2; showcancelled y0,y2;
                 (a => y0)=(0,8); (a => y2)=(2,8);
               endspecify
             endmodule",
        );
        let read = |host: &DigitalHost| {
            ["y0", "y2"]
                .map(|name| host.read(signal(host, name)).unwrap().spelling())
                .concat()
        };
        original.start().unwrap();
        force(&mut original, "a", 1, 0, 1);
        original.advance_to(9).unwrap();
        force(&mut original, "a", 1, 1, 10);
        original.advance_to(12).unwrap();
        assert_eq!(read(&original), "11");
        // Both falls are due at 24. The rise at 20 overtakes them
        // immediately on y0 and after the assignment delay on y2.
        force(&mut original, "a", 1, 0, 16);
        original.advance_to(18).unwrap();
        force(&mut original, "a", 1, 1, 20);
        assert_eq!(read(&original), "x1");
        let mut restored = original
            .restored_checkpoint(
                &transport(&image(&original)),
                HostCheckpointLimits::default(),
            )
            .unwrap();
        for (tick, expected) in [(22, "xx"), (24, "11")] {
            for host in [&mut original, &mut restored] {
                assert_eq!(host.next_tick(), Some(tick));
                host.advance_to(tick).unwrap();
                assert_eq!(read(host), expected);
            }
            assert_eq!(image(&original), image(&restored));
        }
    }

    /// IEEE 1364-2005 §14.2.5 pairs the bits of a parallel connection
    /// by significance. Compare opposite declaration directions against
    /// two independent scalar paths, including cancelled and narrow pulses.
    #[test]
    fn parallel_paths_resume_independent_edges_and_pulses() {
        let outputs = |host: &DigitalHost| {
            let read = |name| host.read(signal(host, name)).unwrap().spelling();
            let bus = read("y");
            assert_eq!(bus, [read("yh"), read("yl")].concat());
            bus
        };
        let drive = |host: &mut DigitalHost, tick, value: u64| {
            let drives = [("a", 2, value), ("h", 1, value >> 1), ("l", 1, value & 1)].map(
                |(name, width, bits)| (signal(host, name), FourStateValue::from_u64(width, bits)),
            );
            host.force_many(&drives, tick).unwrap();
        };
        for style in ["", "pulsestyle_onevent", "pulsestyle_ondetect"] {
            let pulse = if style.is_empty() {
                String::new()
            } else {
                format!("{style} y,yh,yl; showcancelled y,yh,yl; specparam PATHPULSE$=(1,5);")
            };
            let source = format!(
                "`timescale 1ns/1ns
                 module p(input [0:1] a, input h,l, output [1:0] y, output yh,yl);
                   assign y=a; assign yh=h; assign yl=l;
                   specify
                     {pulse}
                     (a => y)=(2,5); (h => yh)=(2,5); (l => yl)=(2,5);
                   endspecify
                 endmodule"
            );
            let mut original = host(&source);
            original.start().unwrap();
            drive(&mut original, 1, 1);
            original.advance_to(3).unwrap();
            assert_eq!(
                outputs(&original),
                if style.is_empty() { "x1" } else { "xx" }
            );
            original.advance_to(6).unwrap();
            assert_eq!(outputs(&original), "01");
            drive(&mut original, 8, 2);
            let saved = transport(&image(&original));
            let mut restored = original
                .restored_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            let base = serde_json::to_value(&saved).unwrap();
            for edit in [
                |value: &mut Value| value["specify"]["path_changes"] = json!([8, 8, 8]),
                |value: &mut Value| {
                    let edge = value["pending_drives"]["updates"]
                        .as_array_mut()
                        .unwrap()
                        .iter_mut()
                        .find(|edge| edge["owner"]["Bit"].is_array())
                        .unwrap();
                    edge["owner"]["Bit"][1] = json!(2);
                },
            ] {
                let mut bad = base.clone();
                edit(&mut bad);
                let bad = serde_json::from_value(bad).unwrap();
                assert!(
                    restored
                        .restore_checkpoint(&bad, HostCheckpointLimits::default())
                        .is_err()
                );
                assert_eq!(image(&restored), saved);
            }
            for tick in 9..=30 {
                for host in [&mut original, &mut restored] {
                    match tick {
                        16 | 23 => drive(host, tick, 0),
                        17 | 19 | 27 => drive(host, tick, 1),
                        18 => drive(host, tick, 3),
                        _ => host.advance_to(tick).unwrap(),
                    }
                    let bus = outputs(host);
                    if tick == 10 {
                        assert_eq!(bus, "11");
                    }
                    if tick == 28 && !style.is_empty() {
                        assert_eq!(bus, "0x");
                    }
                }
                if tick == 27 {
                    restored = original
                        .restored_checkpoint(
                            &transport(&image(&original)),
                            HostCheckpointLimits::default(),
                        )
                        .unwrap();
                }
                assert_eq!(image(&original), image(&restored));
            }
        }
    }

    #[test]
    fn path_pulse_checkpoints_convert_only_two_state_destinations() {
        const PULSE: &str = r#"`timescale 1ns/1ns
`begin_keywords "1800-2017"
nettype bit b_t;
module p(input a, output b_t ev2, output b_t det2, output ev4, output det4);
  assign ev2 = a;
  assign det2 = a;
  assign ev4 = a;
  assign det4 = a;
  specify
    pulsestyle_ondetect det2, det4;
    showcancelled ev2, det2, ev4, det4;
    specparam PATHPULSE$ = (1, 5);
    (a => ev2) = (7, 9);
    (a => det2) = (7, 9);
    (a => ev4) = (7, 9);
    (a => det4) = (7, 9);
  endspecify
endmodule
`end_keywords
"#;
        let outputs = |host: &DigitalHost| {
            ["ev2", "det2", "ev4", "det4"]
                .map(|name| host.read(signal(host, name)).unwrap().spelling())
                .concat()
        };
        // The fall is due at 19. A rise due at 21 shows a narrow pulse,
        // while one due at 18 shows a cancelled pulse.
        for (rise, begin, end) in [(14, 19, 21), (11, 18, 19)] {
            let mut original = host(PULSE);
            original.start().unwrap();
            force(&mut original, "a", 1, 1, 1);
            original.advance_to(9).unwrap();
            force(&mut original, "a", 1, 0, 10);
            force(&mut original, "a", 1, 1, rise);
            original.advance_to(15).unwrap();
            assert_eq!(outputs(&original), "101x");
            let saved = transport(&image(&original));
            let mut restored = original
                .restored_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            assert_eq!(image(&restored), saved);
            let mut bad = serde_json::to_value(&saved).unwrap();
            let ev2 = json!(signal(&original, "ev2"));
            let edge = bad["pending_drives"]["updates"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|update| update["owner"]["Net"] == ev2)
                .unwrap();
            edge["value"]["bval"] = json!([1]);
            let bad = serde_json::from_value(bad).unwrap();
            let err = restored
                .restore_checkpoint(&bad, HostCheckpointLimits::default())
                .unwrap_err();
            assert!(err.contains("two-state"), "{err}");
            assert_eq!(image(&restored), saved);
            for (tick, expected) in [(begin, "00xx"), (end, "1111")] {
                for host in [&mut original, &mut restored] {
                    host.advance_to(tick).unwrap();
                    assert_eq!(outputs(host), expected);
                }
                assert_eq!(image(&restored), image(&original));
            }
        }
    }

    #[test]
    fn path_queue_replaces_coincident_edges_after_repeated_firing() {
        let mut original = host(
            "`timescale 1ns/1ns
             module p(input a, output y);
               assign y = a;
               specify specparam PATHPULSE$ = (0); (a => y) = (7, 9); endspecify
             endmodule",
        );
        original.start().unwrap();
        // Each rise lands at the preceding fall's tick and replaces it.
        // Stop after a fall so the last pending edge still drives zero.
        for tick in (1..=49).step_by(2) {
            original.advance_to(tick).unwrap();
            force(&mut original, "a", 1, (tick / 2) % 2, tick);
        }
        let saved = transport(&image(&original));
        let mut restored = original
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        for run in [&mut original, &mut restored] {
            for (tick, expected) in [(50, "1"), (54, "1"), (58, "0")] {
                assert_eq!(run.next_tick(), Some(tick));
                run.advance_to(tick).unwrap();
                assert_eq!(run.read(signal(run, "y")).unwrap().spelling(), expected);
            }
            assert_eq!(run.next_tick(), None);
        }
    }

    /// A rejected trial takes back the pending updates
    /// with the rest of the host. A trial in which a pulse shorter than the
    /// delay cancels a pending update, so that it stops being the next tick,
    /// rolls back to the update pending at its original tick.
    #[test]
    fn a_rolled_back_trial_restores_a_cancelled_delayed_drive() {
        const PULSE: &str = "`timescale 1ns/1ns\nmodule del;\n  reg a;\n  wire y;\n  \
             assign #5 y = a;\nendmodule\n";
        let mut host = host(PULSE);
        host.start().unwrap();
        force(&mut host, "a", 1, 0, 1);
        host.advance_to(6).unwrap();
        force(&mut host, "a", 1, 1, 7);
        assert_eq!(host.next_tick(), Some(12));
        let accepted = host.clone();
        force(&mut host, "a", 1, 0, 8);
        assert_eq!(host.next_tick(), None, "the pulse cancelled the update");
        host.advance_to(20).unwrap();
        assert_eq!(host.read(signal(&host, "y")).unwrap().spelling(), "0");
        let mut host = accepted;
        assert_eq!(host.next_tick(), Some(12));
        host.advance_to(11).unwrap();
        assert_eq!(host.read(signal(&host, "y")).unwrap().spelling(), "0");
        host.advance_to(12).unwrap();
        assert_eq!(host.read(signal(&host, "y")).unwrap().spelling(), "1");
    }

    #[test]
    fn variable_delay_samples_each_stage_once_and_resumes_pending_edges() {
        const SOURCE: &str = r#"`timescale 1ns/1ns
module variable_delay;
    reg a = 0;
    reg [3:0] period = 8;
    wire y;
    wire #(period/2.0) n;
    assign #(period,2) y = a;
    assign n = y;
endmodule"#;
        let mut original = host(SOURCE);
        original.start().unwrap();
        original.advance_to(9).unwrap();
        force(&mut original, "a", 1, 1, 10);
        assert_eq!(original.next_tick(), Some(18));
        // The driver's pending rise keeps eight ticks. The downstream
        // net sees the new period and rounds 2.5 up to three.
        force(&mut original, "period", 4, 5, 11);
        assert_eq!(original.next_tick(), Some(18));
        let saved = transport(&image(&original));
        let mut restored = host(SOURCE);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();

        let mut trial = original.clone();
        force(&mut trial, "a", 1, 0, 12);
        assert_eq!(
            trial.next_tick(),
            None,
            "short pulse cancels the pending rise"
        );
        for host in [&mut original, &mut restored] {
            let read = |host: &DigitalHost| {
                ["y", "n"]
                    .map(|name| host.read(signal(host, name)).unwrap().spelling())
                    .concat()
            };
            for (tick, expected) in [(17, "00"), (18, "10"), (20, "10"), (21, "11")] {
                host.advance_to(tick).unwrap();
                assert_eq!(read(host), expected, "t={tick}");
            }
            force(host, "a", 1, 0, 22);
            assert_eq!(host.next_tick(), Some(24));
            host.advance_to(24).unwrap();
            assert_eq!(read(host), "01");
            assert_eq!(host.next_tick(), Some(27));
            host.advance_to(27).unwrap();
            assert_eq!(read(host), "00");
        }
    }

    #[test]
    fn delayed_real_driver_preserves_its_payload_and_rejects_a_short_pulse() {
        const SOURCE: &str = r#"`timescale 1ns/1ns
module real_delay;
    wire real result;
    real drive;
    assign #4 result = drive;
    initial begin
        drive = -2.25;
        #7 drive = 0.75;
        #2 drive = -2.25;
        #8 drive = 1.125;
    end
endmodule"#;
        let mut original = host(SOURCE);
        original.start().unwrap();
        original.advance_to(2).unwrap();
        assert_eq!(original.next_tick(), Some(4));
        let saved = transport(&image(&original));
        let mut restored = host(SOURCE);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        for host in [&mut original, &mut restored] {
            for (tick, expected) in [
                (3, 0.0),
                (4, -2.25),
                (10, -2.25),
                (11, -2.25),
                (20, -2.25),
                (21, 1.125),
            ] {
                host.advance_to(tick).unwrap();
                assert_eq!(
                    host.read_real(signal(host, "result")),
                    Some(expected),
                    "t={tick}"
                );
            }
        }
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile_canonical_ir(&SOURCE.replace("#4 result", "#(4,2) result"))
            .expect_err("a real has no four-state transition classes")
            .to_string();
        assert!(error.contains("single delay"), "{error}");
    }

    #[test]
    fn selected_variable_overrides_retain_per_bit_ownership_after_resume() {
        const SOURCE: &str = r#"`timescale 1ns/1ns
module partial;
    reg [3:0] bus = 0;
    reg [1:0] src = 2'b10;
    initial begin
        #1 assign bus[3:2] = src;
        #1 force bus[2:1] = 2'b11;
        #1 bus = 4'b0001;
        #1 src = 0;
        #1 release bus[2:1];
        #1 deassign bus[3:2];
        #1 bus = 0;
    end
endmodule"#;
        use rspice_veriloga::{CompilerOptions, VerilogACompiler};
        let error = VerilogACompiler::default()
            .compile_canonical_ir(SOURCE)
            .expect_err("strict IEEE 1364 disallows selected variables")
            .to_string();
        assert!(
            error.contains("bit- or part-select of the variable"),
            "{error}"
        );
        let compiler = VerilogACompiler::new(CompilerOptions {
            icarus_extensions: true,
            ..Default::default()
        });
        let plan = compiler.compile_canonical_ir(SOURCE).unwrap().digital;
        let make = || {
            DigitalHost::new(
                &plan,
                TimeResolution::new(-9).unwrap(),
                SchedulerLimits::default(),
            )
        };
        let mut original = make();
        original.start().unwrap();
        original.advance_to(3).unwrap();
        let saved = transport(&image(&original));
        let mut restored = make();
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        for host in [&mut original, &mut restored] {
            for (tick, expected) in [
                (3, "1111"),
                (4, "0111"),
                (5, "0011"),
                (6, "0011"),
                (7, "0000"),
            ] {
                host.advance_to(tick).unwrap();
                assert_eq!(
                    host.read(signal(host, "bus")).unwrap().spelling(),
                    expected,
                    "t={tick}"
                );
            }
        }
        let mut bad = serde_json::to_value(&saved).unwrap();
        let assignments = &mut bad["forces"]["image"]["signals"][0]["assignments"];
        assignments[0] = assignments[2].clone();
        let bad = serde_json::from_value(bad).unwrap();
        assert!(
            make()
                .restore_checkpoint(&bad, HostCheckpointLimits::default())
                .is_err()
        );
    }

    #[test]
    fn net_array_forces_resolve_words_and_ignore_invalid_icarus_coordinates() {
        let source = r#"`timescale 1ns/1ns
module words;
    wire [1:0] bus[2:1];
    wire real levels[1:0];
    reg [1:0] stimulus;
    reg [3:0] seen;
    real held;
    assign bus[1] = 0;
    assign bus[2] = 0;
    assign levels[0] = 0.0;
    assign levels[1] = 0.0;
    initial begin
        stimulus = 1;
        force bus[2] = stimulus;
        force bus['bx] = 2;
        force bus[3] = 2;
        force levels[0] = 1.25;
        #1 stimulus = 2;
        #1 seen = {bus[2], bus[1]};
        held = levels[0];
        release levels[0];
        release bus[2];
    end
endmodule"#;
        let plan = rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
            icarus_extensions: true,
            ..Default::default()
        })
        .compile_canonical_ir(source)
        .unwrap()
        .digital;
        let mut host = DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        );
        host.start().unwrap();
        host.advance_to(3).unwrap();
        assert_eq!(host.read(signal(&host, "seen")).unwrap().spelling(), "1000");
        assert_eq!(host.read_real(signal(&host, "held")), Some(1.25));
    }

    /// A version 1 image (per-process slots, no
    /// sections) restores as the version 2 image of the same state.
    #[test]
    fn a_version_one_host_image_upcasts_to_single_frame_threads() {
        let original = prepared();
        let saved = image(&original);
        let mut value = serde_json::to_value(&saved).unwrap();
        let threads = value["threads"].as_array().unwrap().clone();
        let slots: Vec<Value> = threads
            .iter()
            .map(|thread| {
                json!({
                    "status": thread["status"],
                    "resume": thread["frames"][0]["resume"],
                    "after": thread["after"],
                    "remaining": thread["remaining"],
                })
            })
            .collect();
        let object = value.as_object_mut().unwrap();
        object.remove("threads");
        object.remove("effects");
        object.insert("slots".into(), Value::Array(slots));
        object.insert("version".into(), json!(1));
        let version_one: HostCheckpoint = serde_json::from_value(value).unwrap();
        let mut restored = host(SOURCE);
        restored
            .restore_checkpoint(&version_one, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
    }

    const THREADS: &str = r#"`timescale 1ns/1ns
module th;
  reg [7:0] a, b, c, t, u, w;
  reg go;
  event e;
  task automatic bump(inout [7:0] v, input [7:0] by);
    begin #2 v = v + by; end
  endtask
  task stat;
    begin
      fork
        #3 u = u + 1;
        begin @(e) u = u + 8'h10; end
      join
      #1 u = u + 2;
    end
  endtask
  initial begin
    a = 0; b = 0; c = 0; t = 0; u = 0; w = 0; go = 0;
    fork
      begin #2 a = 1; #4 a = 2; end
      begin @(posedge go) b = 5; #1 b = 6; end
      begin
        fork
          #3 c = 7;
          #5 c = c + 1;
        join
        c = c + 10;
      end
    join
    w = 1;
  end
  initial begin
    bump(t, 3);
    bump(t, 4);
  end
  initial begin
    #1 stat;
  end
  initial begin
    #4 go = 1;
    #1 -> e;
  end
endmodule
"#;

    /// Threads checkpoint mid-fork and mid-task. At
    /// tick 1 the first process waits at a join for three children, one of
    /// them at a join of its own; the second sleeps inside an automatic task;
    /// the third waits at a join inside a static task, whose two children run
    /// in that task's frame. A host restored at any tick resumes every thread
    /// exactly: Icarus 13 ends at a=2 b=6 c=18 t=7 u=19 w=1.
    #[test]
    fn host_checkpoint_resumes_threads_mid_fork_and_mid_task() {
        let mut original = host(THREADS);
        original.start().unwrap();
        for tick in [1, 3, 4, 5] {
            original.advance_to(tick).unwrap();
            let saved = transport(&image(&original));
            let mut restored = host(THREADS);
            restored
                .restore_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            assert_eq!(image(&restored), saved, "tick {tick}");
            let mut reference = original.clone();
            reference.advance_to(20).unwrap();
            restored.advance_to(20).unwrap();
            assert_eq!(image(&restored), image(&reference), "tick {tick}");
            for (name, value) in [("a", 2), ("b", 6), ("c", 18), ("t", 7), ("u", 19), ("w", 1)] {
                assert_eq!(
                    restored.read(signal(&restored, name)).unwrap().to_u64(),
                    Some(value),
                    "{name} after a restore at tick {tick}"
                );
            }
        }
        // The first image really held forked threads, joins and task frames.
        let mut early = host(THREADS);
        early.start().unwrap();
        early.advance_to(1).unwrap();
        let value = serde_json::to_value(image(&early)).unwrap();
        let threads = value["threads"].as_array().unwrap();
        assert!(threads.len() > early.plan.processes.len() + 4);
        assert_eq!(
            threads
                .iter()
                .filter(|thread| thread["status"] == "Join")
                .count(),
            3
        );
        let in_task = |thread: &Value| {
            !thread["frames"][0]["resume"]["callers"]
                .as_array()
                .unwrap()
                .is_empty()
        };
        assert!(in_task(&threads[1]) && in_task(&threads[2]));
    }

    #[test]
    fn automatic_fork_observers_share_only_their_own_activation_across_restore() {
        // Covers concurrent activations, a same-delta pulse, named events,
        // packed edges, a global array indexed by a local, and real changes.
        let source = r#"`timescale 1ns/1ns
module observers;
    reg [7:0] left, right;
    reg [1:0] bus[2:1];
    task automatic sample(input integer n, output reg [7:0] result);
        reg [1:0] flags;
        real level;
        event changed;
        begin
            result = 0; flags = 0; level = 0.0;
            fork : branches
                integer j;
                begin
                    #n flags[1] = 1; flags[1] = 0;
                    #1 level = n;
                    #1 level = n;
                    #1 level = n+1;
                    #1 ->changed;
                    #1 bus[n] = n;
                end
                begin
                    @(posedge flags[1]) result = n;
                    @(level) result = result + 4;
                    @(level) result = result + 8;
                    @changed result = result + 16;
                    j = n;
                    @(bus[j]) result = result + (bus[j] << 5);
                end
            join
        end
    endtask
    initial fork sample(1, left); sample(2, right); join
endmodule"#;
        let mut original = host(source);
        original.start().unwrap();
        for tick in [0, 1, 3, 4, 5, 6] {
            original.advance_to(tick).unwrap();
            let saved = transport(&image(&original));
            let mut restored = host(source);
            restored
                .restore_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            assert_eq!(image(&restored), saved);
            restored.advance_to(8).unwrap();
            for (name, expected) in [("left", 61), ("right", 94)] {
                assert_eq!(
                    restored.read(signal(&restored, name)).unwrap().to_u64(),
                    Some(expected),
                    "{name} at {tick}"
                );
            }
        }
    }

    #[test]
    fn implicit_fork_waits_follow_their_activation_across_restore() {
        // Each reader wakes on its sibling's scalar and real writes, then on
        // words[3] even though @* only reads words[0]. Both wait for kick.
        let source = r#"`timescale 1ns/1ns
module implicit_forks;
    reg [7:0] left, right;
    reg kick;
    task automatic sample(input integer n, output reg [7:0] result);
        reg ready;
        real level;
        reg [7:0] words[3:-1];
        begin
            ready=0; level=0.0; words[0]=n; words[3]=0;
            fork : workers
                begin
                    #n ready=1;
                    #1 level=2.0;
                    #1 words[3]=1;
                end
                begin
                    @* result=ready;
                    @* result=result+$rtoi(level);
                    @* result=result+words[0]+kick;
                    @* result=result+ready+kick;
                end
            join
        end
    endtask
    initial begin kick=0; #7 kick=1; end
    initial fork sample(1,left); sample(4,right); join
endmodule"#;
        let mut original = host(source);
        original.start().unwrap();
        for tick in 0..=7 {
            original.advance_to(tick).unwrap();
            let saved = transport(&image(&original));
            let mut restored = host(source);
            restored
                .restore_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            assert_eq!(image(&restored), saved);
            restored.advance_to(8).unwrap();
            for (name, expected) in [("left", 6), ("right", 9)] {
                assert_eq!(
                    restored.read(signal(&restored, name)).unwrap().to_u64(),
                    Some(expected),
                    "{name} at {tick}"
                );
            }
        }
    }

    #[test]
    fn recursive_forks_copy_outputs_back_to_the_enabling_activation() {
        let source = r#"`timescale 1ns/1ns
module recurse;
    integer left, right, observed;
    task automatic product(input integer n, output integer result);
        integer partial;
        fork
            begin
                if (n > 1) product(n-1, partial); else partial = 1;
                #1 result = n * partial;
            end
            @result observed = observed + 1;
        join
    endtask
    initial begin observed = 0; fork product(3, left); product(5, right); join end
endmodule"#;
        let mut original = host(source);
        original.start().unwrap();
        original.advance_to(2).unwrap();
        let saved = transport(&image(&original));
        let mut restored = host(source);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        for candidate in [&mut original, &mut restored] {
            candidate.advance_to(7).unwrap();
            for (name, expected) in [("left", 6), ("right", 120), ("observed", 8)] {
                assert_eq!(
                    candidate.read(signal(candidate, name)).unwrap().to_u64(),
                    Some(expected),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn automatic_arrays_keep_independent_coordinates_and_waits_through_reentry() {
        let source = r#"`timescale 1ns/1ns
module memories;
    reg [7:0] first, second;
    integer invalid;
    task automatic fill(input integer n, output reg [7:0] result);
        reg [7:0] words[1:-1];
        integer j;
        event ready;
        begin
            j = -1;
            fork
                begin
                    #n words[j] = n;
                    #1 words[j][7:4] = n + 2;
                    words[-2] = 9;
                    words['bx] = 7;
                    if (words[-2] !== 8'hxx || words['bz] !== 8'hxx) invalid = 1;
                    ->ready;
                end
                begin
                    @(words[j]) result = words[j];
                    @ready result[7:4] = words[-1][7:4];
                end
            join
        end
    endtask
    initial begin invalid = 0; fork fill(1,first); fill(2,second); join end
endmodule"#;
        let mut original = host(source);
        original.start().unwrap();
        original.advance_to(1).unwrap();
        let saved = transport(&image(&original));
        let mut restored = host(source);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        for candidate in [&mut original, &mut restored] {
            candidate.advance_to(4).unwrap();
            for (name, expected) in [("first", 0x31), ("second", 0x42), ("invalid", 0)] {
                assert_eq!(
                    candidate.read(signal(candidate, name)).unwrap().to_u64(),
                    Some(expected),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn static_routine_arrays_persist_but_constant_calls_get_fresh_elements() {
        let source = r#"`timescale 1ns/1ns
module memory;
    parameter A = 3, WORDS = 1 << A;
    function [7:0] swap(input [7:0] data);
        reg [3:0] words[2:1];
        begin
            {words[2],words[1]} = data;
            swap = {words[1],words[2]};
        end
    endfunction
    localparam RESULT = swap(8'hb6);
    reg [7:0] old;
    task save(input [7:0] data);
        begin : block
            reg [7:0] saved[1:WORDS];
            old = saved[1];
            saved[1] = data;
        end
    endtask
    initial begin save(RESULT); #1 save(0); end
endmodule"#;
        let mut original = host(source);
        original.start().unwrap();
        let saved = transport(&image(&original));
        let mut restored = host(source);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        restored.advance_to(1).unwrap();
        assert_eq!(
            restored.read(signal(&restored, "old")).unwrap().to_u64(),
            Some(0x6b)
        );
    }

    /// A forked thread whose parent, process, status or kernel target does
    /// not fit the rest of the image is refused, and the receiver is left as
    /// it was.
    #[test]
    fn host_checkpoint_rejects_threads_that_do_not_fit_their_lineage() {
        let mut receiver = host(THREADS);
        receiver.start().unwrap();
        receiver.advance_to(1).unwrap();
        let before = image(&receiver);
        let base = serde_json::to_value(&before).unwrap();
        let processes = receiver.plan.processes.len();
        let child = processes;
        let mut bad: Vec<Value> = Vec::new();
        let mut value = base.clone();
        value["threads"][child]["parent"] = json!(3);
        bad.push(value);
        let mut value = base.clone();
        value["threads"][child]["process"] = json!(1);
        bad.push(value);
        let mut value = base.clone();
        value["threads"][child]["status"] = json!("Finished");
        value["threads"][child]["frames"][0]["resume"] = Value::Null;
        bad.push(value);
        let mut value = base.clone();
        value["threads"].as_array_mut().unwrap().pop();
        bad.push(value);
        let mut value = base.clone();
        value["threads"][child]["parent"] = json!(child);
        bad.push(value);
        let mut value = base.clone();
        let targets = value["scheduler"]["targets"].as_array_mut().unwrap();
        let last = targets.len() - 1;
        targets[last]["instance"] = json!("initial#0 thread 99");
        bad.push(value);
        for (case, value) in bad.into_iter().enumerate() {
            let bad: HostCheckpoint = serde_json::from_value(value).unwrap();
            assert!(
                receiver
                    .restore_checkpoint(&bad, HostCheckpointLimits::default())
                    .is_err(),
                "case {case}"
            );
            assert_eq!(image(&receiver), before, "case {case} changed receiver");
        }
    }

    /// `$random`'s global seed and a process's `$urandom` stream are design
    /// state: a resumed run continues them exactly.
    #[test]
    fn host_checkpoint_continues_random_streams() {
        let source = "`timescale 1ns/1ns\nmodule rng; integer a, b; initial begin a = $random; b = $urandom; #5; a = $random; b = $urandom; end endmodule";
        let mut original = host(source);
        original.start().unwrap();
        let saved = transport(&image(&original));
        let mut restored = host(source);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        original.advance_to(5).unwrap();
        restored.advance_to(5).unwrap();
        for name in ["a", "b"] {
            assert_eq!(
                restored.read(signal(&restored, name)),
                original.read(signal(&original, name)),
                "{name}"
            );
        }
    }

    #[test]
    fn host_checkpoint_preserves_an_analog_clock_with_an_undelivered_same_tick_timer() {
        let source = "`timescale 1ns/1ns\nmodule causal; reg a,q; real observed; initial begin a=0; q=0; #1; q=1; end always @(a) observed=$abstime; endmodule";
        let mut original = host(source);
        original.start().unwrap();
        original
            .force_many_from_analog_at(
                &[(signal(&original, "a"), FourStateValue::from_u64(1, 1))],
                1,
                0.4e-9,
                0.6e-9,
                &mut NoActiveParticipant,
            )
            .unwrap();
        assert_eq!(
            original.read(signal(&original, "q")).unwrap().to_u64(),
            Some(0)
        );
        assert_eq!(
            original.read_real(signal(&original, "observed")),
            Some(0.4e-9)
        );
        let saved = transport(&image(&original));
        let mut restored = host(source);
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        original.advance_to(1).unwrap();
        restored.advance_to(1).unwrap();
        assert_eq!(
            restored.read(signal(&restored, "q")).unwrap().to_u64(),
            Some(1)
        );
        assert_eq!(image(&restored), image(&original));
    }

    #[test]
    fn sv_module_static_initializers_run_once_per_fresh_store_and_never_on_restore() {
        const SOURCE: &str = r#"`timescale 1ns/1ns
            module tb;
              int calls;
              function automatic int next();
                calls = calls + 1;
                return calls;
              endfunction
              int saved=next();
              initial begin #1 saved=9; #1 saved=saved+calls; end
            endmodule"#;
        let values =
            |h: &DigitalHost| ["calls", "saved"].map(|n| h.read(signal(h, n)).unwrap().to_u64());
        let cold = sv_host(SOURCE);
        let warm: CanonicalDigitalPlan =
            serde_json::from_slice(&serde_json::to_vec(cold.plan.as_ref()).unwrap()).unwrap();
        assert_eq!(warm.content_identity, cold.plan.content_identity);
        for staged in [false, true] {
            let make = || {
                let mut host = DigitalHost::new(
                    &warm,
                    TimeResolution::new(-9).unwrap(),
                    SchedulerLimits::default(),
                );
                host.set_staged_start(staged);
                host
            };
            let mut original = make();
            original.start().unwrap();
            original.advance_to(0).unwrap();
            assert_eq!(values(&original), [Some(1), Some(1)]);
            original.advance_to(1).unwrap();
            assert_eq!(values(&original), [Some(1), Some(9)]);
            let saved = transport(&image(&original));
            let mut restored = make();
            restored
                .restore_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            assert_eq!(image(&restored), saved);
            restored.advance_to(2).unwrap();
            original.advance_to(2).unwrap();
            assert_eq!(values(&restored), [Some(1), Some(10)]);
            assert_eq!(image(&restored), image(&original));
            let mut fresh = make();
            fresh.start().unwrap();
            fresh.advance_to(0).unwrap();
            assert_eq!(values(&fresh), [Some(1), Some(1)]);
        }
    }

    #[test]
    fn package_initialization_survives_codec_fresh_start_and_resume() {
        let host = sv_host(
            r#"`timescale 1ns/1ns
            package p;
              int calls;
              function automatic int next();
                  calls=calls+1;
                  return 5;
              endfunction
              int value=next();
            endpackage
            module leaf;
              import p::*;
              initial begin #1 value=value+7; #2 value=value+calls; end
            endmodule
            module tb;
              leaf dut();
              initial #4 $display("%0d %0d",p::value,p::calls);
            endmodule"#,
        );
        let plan: CanonicalDigitalPlan =
            serde_json::from_slice(&serde_json::to_vec(host.plan.as_ref()).unwrap()).unwrap();
        plan.validate().unwrap();
        assert_eq!(plan.package_variables.len(), 2);
        assert_eq!(
            plan.package_variables
                .iter()
                .filter(|v| v.initializer.is_some())
                .count(),
            1
        );
        let mut fresh = DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        );
        let mut cold = host.fresh();
        cold.start().unwrap();
        cold.advance_to(2).unwrap();
        let saved = transport(&image(&cold));
        let mut restored = fresh
            .fresh()
            .restored_checkpoint(&saved, Default::default())
            .unwrap();
        fresh.start().unwrap();
        for instance in [&mut cold, &mut restored, &mut fresh] {
            instance.advance_to(4).unwrap();
            let rows = instance.drain_hdl_output();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].text.trim_end(), "13 1");
        }
    }

    #[test]
    fn static_initializer_can_end_the_run_before_startup() {
        use crate::xspice::verilog::effects::HdlFinishKind;
        for (action, kind) in [
            ("$finish", HdlFinishKind::Finish),
            ("$stop", HdlFinishKind::Stop),
            (r#"$fatal(1, "halt")"#, HdlFinishKind::Fatal),
        ] {
            for declaration in [
                "initial begin static logic saved=startup(); ran=saved; end",
                "logic saved=startup(); initial ran=saved;",
            ] {
                let mut host = sv_host(&format!(
                    r#"`timescale 1ns/1ns
                    module tb;
                        logic ran;
                        function automatic logic startup();
                            begin {action}; startup=1; end
                        endfunction
                        initial ran=1;
                        {declaration}
                    endmodule"#
                ));
                host.start().unwrap();
                let finish = host.hdl_finish().unwrap();
                assert_eq!((finish.kind, finish.tick), (kind, 0));
                assert_eq!(host.read(signal(&host, "ran")).unwrap().spelling(), "x");
                assert!(host.checkpoint(HostCheckpointLimits::default()).is_err());
            }
        }
    }

    #[test]
    fn static_initialization_precedes_every_process_and_survives_final_restore() {
        const SOURCE: &str = r#"`timescale 1ns/1ns
module tb;
  bit x;
  logic clk, early, comb, toggled;
  function automatic logic sample(); return x; endfunction
  initial begin x=1; clk=0; #2 clk=1; #1 clk=0; #1 clk=1; end
  initial begin static logic saved=x; #1 early=saved; end
  always_comb begin static logic saved=sample(); comb=saved^clk; end
  always @(posedge clk) begin
    static logic state=x;
    state=~state;
    toggled=state;
  end
  final begin static logic saved=x; $display("final %b %b", saved, x); end
endmodule"#;
        for (staged, reverse) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut host = sv_host(SOURCE);
            host.set_staged_start(staged);
            host.set_reverse_active(reverse);
            host.start().unwrap();
            host.advance_to(1).unwrap();
            let read = |h: &DigitalHost, name| h.read(signal(h, name)).unwrap().spelling();
            assert_eq!(read(&host, "early"), "0");
            assert_eq!(read(&host, "comb"), "0");
            let saved = transport(&image(&host));
            let mut resumed = host
                .fresh()
                .restored_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            let mut broken = saved.clone();
            let index = host
                .slots
                .iter()
                .position(|s| s.status == ProcessStatus::AwaitingFinal)
                .unwrap();
            broken.threads[index].frames[0].resume = None;
            assert!(
                resumed
                    .restore_checkpoint(&broken, HostCheckpointLimits::default())
                    .is_err()
            );
            assert_eq!(image(&resumed), saved);
            for run in [&mut host, &mut resumed] {
                run.advance_to(2).unwrap();
                assert_eq!(read(run, "comb"), "1");
                assert_eq!(read(run, "toggled"), "1");
                run.advance_to(4).unwrap();
                assert_eq!(read(run, "toggled"), "0");
                run.run_final_processes(4, 4e-9).unwrap();
                run.end_hdl_run(4, 4e-9);
                assert_eq!(run.drain_hdl_output()[0].text, "final 0 1\n");
            }
        }
    }

    #[test]
    fn systemverilog_startup_and_bit_subscriptions_survive_checkpoint() {
        const SOURCE: &str = r#"`timescale 1ns/1ns
module tb;
  logic constant,observed,changed;
  logic [7:0] data;
  logic save;
  always_comb constant=1;
  always_comb save=data[4];
  always @(posedge constant) changed=1;
  initial begin observed=constant; data=8'h10; end
endmodule"#;
        let compiler = rspice_veriloga::VerilogACompiler::default();
        let unit = compiler
            .prepare_testbench_roots(
                &[("tb.sv".into(), SOURCE.into())],
                rspice_veriloga::ast::SourceLanguage::Verilog2005,
                None,
            )
            .unwrap();
        let plan = unit.compile(Some("tb")).unwrap().digital;
        for staged in [false, true] {
            let make = || {
                let mut host = DigitalHost::new(
                    &plan,
                    TimeResolution::new(-9).unwrap(),
                    SchedulerLimits::default(),
                );
                host.set_staged_start(staged);
                host
            };
            let values = |h: &DigitalHost| {
                ["constant", "observed", "changed", "save"]
                    .map(|n| h.read(signal(h, n)).unwrap().spelling())
                    .concat()
            };
            let mut original = make();
            original.start().unwrap();
            original.advance_to(0).unwrap();
            assert_eq!(values(&original), "1x11");
            let saved = transport(&image(&original));
            let mut restored = make();
            restored
                .restore_checkpoint(&saved, HostCheckpointLimits::default())
                .unwrap();
            assert_eq!(image(&restored), saved);
            let mut bad = serde_json::to_value(&saved).unwrap();
            let index = original.slots.iter().position(|s|matches!(&s.status, ProcessStatus::AwaitingEvent(t) if t.first().is_some_and(|x|x.bits.is_some()))).unwrap();
            let selection =
                &mut bad["threads"][index]["status"]["Event"]["base"]["Event"][0]["bits"];
            assert_eq!(selection, &json!([4, 5]));
            *selection = json!([3, 4]);
            let bad = serde_json::from_value(bad).unwrap();
            assert!(
                restored
                    .restore_checkpoint(&bad, HostCheckpointLimits::default())
                    .is_err()
            );
            assert_eq!(image(&restored), saved);
            for h in [&mut original, &mut restored] {
                force(h, "data", 8, 0x18, 1);
                assert_eq!(values(h), "1x11");
                force(h, "data", 8, 0x08, 2);
                assert_eq!(values(h), "1x10");
                assert_eq!(h.next_tick(), None);
            }
            assert_eq!(image(&restored), image(&original));
        }
    }

    #[test]
    fn two_state_analog_stimulus_notifies_only_effective_transitions() {
        use rspice_veriloga::four_state::FourStateBit::{HighImpedance, One, Unknown, Zero};
        let mut original = host(
            r#"`timescale 1ns/1ns
`begin_keywords "1800-2017"
module tb;
  logic src=0;
  bit dst;
  integer raw=0, effective=0;
  always @(src) raw=raw+1;
  always @(dst) effective=effective+1;
endmodule
`end_keywords
"#,
        );
        original.start().unwrap();
        original.advance_to(0).unwrap();
        let mut resumed = original
            .restored_checkpoint(
                &transport(&image(&original)),
                HostCheckpointLimits::default(),
            )
            .unwrap();
        for (tick, bit, expected) in [
            (1, Unknown, 0),
            (2, One, 1),
            (3, HighImpedance, 2),
            (4, Zero, 2),
        ] {
            for host in [&mut original, &mut resumed] {
                let drives =
                    ["src", "dst"].map(|name| (signal(host, name), FourStateValue::splat(1, bit)));
                host.force_many_from_analog_with(
                    &drives,
                    tick,
                    tick as f64 * 1e-9,
                    &mut NoActiveParticipant,
                )
                .unwrap();
                let read = |name| host.read(signal(host, name)).unwrap().to_u64();
                assert_eq!(
                    (read("raw"), read("effective")),
                    (Some(tick), Some(expected))
                );
            }
            assert_eq!(image(&original), image(&resumed));
        }
    }

    #[test]
    fn two_state_restore_preserves_converted_updates_and_rejects_unknown_planes() {
        let source = r#"`timescale 1ns/1ns
            module tb;
                logic src = 0;
                bit dst, held;
                integer changes = 0;
                initial begin
                    force held = src;
                    #1 src = 1'bx;
                    #2 src = 1;
                    #2 src = 1'bz;
                    #2 src = 0;
                end
                always @(src) dst <= #2 src;
                always @(dst) changes = changes + 1;
            endmodule"#;
        let compiler = rspice_veriloga::VerilogACompiler::default();
        let unit = compiler
            .prepare_testbench_roots(
                &[("tb.sv".into(), source.into())],
                rspice_veriloga::ast::SourceLanguage::Verilog2005,
                None,
            )
            .unwrap();
        let plan = unit.compile(Some("tb")).unwrap().digital;
        let mut original = DigitalHost::new(
            &plan,
            TimeResolution::new(-9).unwrap(),
            SchedulerLimits::default(),
        );
        original.start().unwrap();
        original.advance_to(0).unwrap();
        let mut restored = original
            .restored_checkpoint(
                &transport(&image(&original)),
                HostCheckpointLimits::default(),
            )
            .unwrap();
        for host in [&mut original, &mut restored] {
            host.advance_to(1).unwrap();
            assert_eq!(host.read(signal(host, "src")).unwrap().spelling(), "x");
            assert_eq!(host.read(signal(host, "held")).unwrap().spelling(), "0");
        }
        let saved = transport(&image(&original));
        assert_eq!(image(&restored), saved);
        let dst = usize::from(signal(&original, "dst"));
        for path in [
            format!("/store/values/{dst}/FourState/bval"),
            "/delayed/0/1/0/value/FourState/bval".into(),
            "/forces/image/signals/0/forced/FourState/bval".into(),
            "/forces/image/signals/0/base/FourState/bval".into(),
        ] {
            let mut bad = serde_json::to_value(&saved).unwrap();
            let plane = bad.pointer_mut(&path).unwrap_or_else(|| panic!("{path}"));
            assert_eq!(*plane, json!([0]));
            *plane = json!([1]);
            let bad = serde_json::from_value(bad).unwrap();
            assert!(
                restored
                    .restore_checkpoint(&bad, HostCheckpointLimits::default())
                    .is_err(),
                "{path}"
            );
            assert_eq!(image(&restored), saved);
        }
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        for host in [&mut original, &mut restored] {
            for (tick, data, changes) in [(3, 0, 0), (5, 1, 1), (7, 0, 2), (9, 0, 2)] {
                host.advance_to(tick).unwrap();
                let read = |name| host.read(signal(host, name)).unwrap().to_u64();
                assert_eq!((read("dst"), read("changes")), (Some(data), Some(changes)));
            }
        }
        assert_eq!(image(&restored), image(&original));
    }

    #[test]
    fn host_checkpoint_rejects_orphaned_frames_wakeups_and_subscriptions_atomically() {
        let mut receiver = prepared();
        let before = image(&receiver);
        let base = serde_json::to_value(&before).unwrap();
        let queued = receiver
            .slots
            .iter()
            .position(|slot| matches!(slot.status, ProcessStatus::Queued))
            .unwrap();
        let event = receiver
            .slots
            .iter()
            .position(|slot| matches!(slot.status, ProcessStatus::AwaitingEvent(_)))
            .unwrap();
        let expression = receiver
            .slots
            .iter()
            .position(|slot| matches!(slot.status, ProcessStatus::AwaitingExpression(_)))
            .unwrap();
        let mut bad: Vec<Value> = Vec::new();
        let mut value = base.clone();
        value["scheduler"]["events"].as_array_mut().unwrap().pop();
        bad.push(value);
        let mut value = base.clone();
        value["threads"][queued]["status"] = json!("Finished");
        bad.push(value);
        let mut value = base.clone();
        value["threads"][queued]["frames"][0]["resume"] = Value::Null;
        bad.push(value);
        let mut value = base.clone();
        value["threads"][event]["status"]["Event"]["base"]["Event"][0]["signal"] =
            json!(signal(&receiver, "data").index());
        bad.push(value);
        let mut value = base.clone();
        value["threads"][queued]["status"] = value["threads"][expression]["status"].clone();
        bad.push(value);
        // A process's own thread that names another process or a parent, and
        // a second frame (task frames live in the continuation), are refused.
        let mut value = base.clone();
        value["threads"][queued]["process"] = json!(event);
        bad.push(value);
        let mut value = base.clone();
        value["threads"][queued]["parent"] = json!(0);
        bad.push(value);
        let mut value = base.clone();
        let frame = value["threads"][queued]["frames"][0].clone();
        value["threads"][queued]["frames"]
            .as_array_mut()
            .unwrap()
            .push(frame);
        bad.push(value);
        let mut value = base.clone();
        value["store"]["expressions"].as_array_mut().unwrap().pop();
        bad.push(value);
        let mut value = base.clone();
        value["delayed"] = json!([]);
        bad.push(value);
        let mut value = base.clone();
        value["threads"][event]["after"] = json!(u64::MAX);
        bad.push(value);
        let mut value = base.clone();
        value["tick_seconds"] = json!(0);
        bad.push(value);
        let mut value = base.clone();
        value["events"][0]["remaining"]["aval"] = json!([0]);
        bad.push(value);
        for (case, value) in bad.into_iter().enumerate() {
            let bad: HostCheckpoint = serde_json::from_value(value).unwrap();
            assert!(
                receiver
                    .restore_checkpoint(&bad, HostCheckpointLimits::default())
                    .is_err(),
                "case {case}"
            );
            assert_eq!(image(&receiver), before, "case {case} changed receiver");
        }
        assert!(
            receiver
                .restore_checkpoint(
                    &before,
                    HostCheckpointLimits {
                        max_updates: 0,
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert_eq!(image(&receiver), before);
    }

    #[test]
    fn host_checkpoint_refuses_failed_settlement_and_recovers_only_through_valid_restore() {
        let mut receiver = host("module done; reg q; initial q=1; endmodule");
        assert!(
            receiver
                .checkpoint(HostCheckpointLimits::default())
                .is_err()
        );
        receiver.start().unwrap();
        let saved = image(&receiver);
        struct Fail;
        impl DigitalActiveParticipant for Fail {
            fn settle_active(
                &mut self,
                _: &mut DigitalActiveExchange<'_>,
            ) -> Result<bool, DigitalRunError> {
                Err(DigitalRunError::ExternalExecution {
                    detail: "fixture participant failure".into(),
                })
            }
        }
        assert!(receiver.settle_with(1, &mut Fail).is_err());
        assert!(
            receiver
                .checkpoint(HostCheckpointLimits::default())
                .is_err()
        );
        receiver
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&receiver), saved);
    }

    #[test]
    fn host_checkpoint_retains_interleaved_external_registration_and_driver_accounting() {
        use crate::xspice::verilog::store::{
            DigitalBitConnection, ExternalBitDriverId, ExternalRealDriverId,
        };
        fn enrolled() -> (DigitalHost, ExternalBitDriverId, ExternalRealDriverId) {
            let mut host = host(
                "module enrolled; wire d; wreal r; reg q; real captured; initial @(posedge d) q=1; always @(r) captured=r; endmodule",
            );
            let d = signal(&host, "d");
            let r = signal(&host, "r");
            host.connect_bits(&[vec![DigitalBitConnection { signal: d, bit: 0 }]])
                .unwrap();
            let target = |name: &str| EventTarget {
                node_id: usize::MAX,
                port_name: "out".into(),
                driver_index: 0,
                instance: name.into(),
            };
            // Deliberately opposite to fresh()'s registration order.
            let real = host
                .attach_external_reals(&[r], &[(r, target("real"))])
                .unwrap()[0];
            let bit = host
                .attach_external_bits(&[0], &[(0, target("bit"))])
                .unwrap()[0];
            (host, bit, real)
        }
        struct Driver {
            bits: Vec<(ExternalBitDriverId, DigitalValue)>,
            reals: Vec<(ExternalRealDriverId, f64)>,
        }
        impl DigitalActiveParticipant for Driver {
            fn settle_active(
                &mut self,
                exchange: &mut DigitalActiveExchange<'_>,
            ) -> Result<bool, DigitalRunError> {
                let mut changed = !exchange.take_event_changes().is_empty();
                if !self.bits.is_empty() || !self.reals.is_empty() {
                    exchange.drive_bank(&self.bits, &self.reals)?;
                    self.bits.clear();
                    self.reals.clear();
                    changed = true;
                }
                Ok(changed)
            }
        }
        let (mut original, bit, real) = enrolled();
        original.prepare_start().unwrap();
        original
            .settle_with(
                0,
                &mut Driver {
                    bits: vec![(bit, DigitalValue::zero())],
                    reals: vec![(real, 1.25)],
                },
            )
            .unwrap();
        let saved = transport(&image(&original));
        let (mut restored, restored_bit, _) = enrolled();
        restored
            .restore_checkpoint(&saved, HostCheckpointLimits::default())
            .unwrap();
        assert_eq!(image(&restored), saved);
        original
            .settle_with(
                2,
                &mut Driver {
                    bits: vec![(bit, DigitalValue::one())],
                    reals: vec![],
                },
            )
            .unwrap();
        restored
            .settle_with(
                2,
                &mut Driver {
                    bits: vec![(restored_bit, DigitalValue::one())],
                    reals: vec![],
                },
            )
            .unwrap();
        assert_eq!(
            restored.read(signal(&restored, "q")).unwrap().to_u64(),
            Some(1)
        );
        assert_eq!(
            restored.read_real(signal(&restored, "captured")),
            Some(1.25)
        );
        assert_eq!(image(&restored), image(&original));
    }
}
