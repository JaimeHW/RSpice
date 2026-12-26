//! Publish retained analog occurrences through the existing analog causal lane.
use super::*;

const COUNTER_MASK: u32 = i32::MAX as u32;

pub(super) fn bind(
    probes: &[rspice_veriloga::canonical_ir::digital::DigitalAnalogProbe],
    analog: &VerilogADevice,
) -> Result<Box<[(usize, DigitalSignalId)]>, MixedSignalError> {
    use rspice_veriloga::canonical_ir::digital::DigitalAnalogProbeTarget;
    let mut bindings = Vec::new();
    for probe in probes {
        let Some(signal) = probe.event_signal else {
            continue;
        };
        let DigitalAnalogProbeTarget::Variable { name } = &probe.target else {
            unreachable!("validated event probe")
        };
        let slot = analog
            .variable_slot(name)
            .ok_or_else(|| MixedSignalError::InvalidBridge {
                detail: format!("analog event counter '{name}' has no variable slot"),
            })?;
        bindings.push((slot, signal));
    }
    bindings.sort_unstable_by_key(|&(slot, _)| slot);
    Ok(bindings.into_boxed_slice())
}

/// Analog evaluation may withdraw an occurrence after its digital consequence
/// changes an event operand. Delivery cannot withdraw that consequence. Count
/// occurrences relative to each domain's accepted origin, retaining the largest
/// count observed during this trial. Rejection discards this speculative bank.
#[derive(Clone)]
pub(super) struct AnalogEventTrial {
    slot: usize,
    pub(super) signal: DigitalSignalId,
    analog_origin: u32,
    digital_origin: u32,
    occurrences: u32,
}

impl AnalogEventTrial {
    pub(super) fn index(origins: &[Self], slot: usize) -> Result<usize, MixedSignalError> {
        origins
            .binary_search_by_key(&slot, |o| o.slot)
            .map_err(|_| MixedSignalError::InvalidBridge {
                detail: format!("analog occurrence slot {slot} has no digital binding"),
            })
    }

    fn observe(&mut self, counter: u32) -> Option<u32> {
        let occurrence = counter.wrapping_sub(self.analog_origin) & COUNTER_MASK;
        if occurrence <= self.occurrences {
            return None;
        }
        self.occurrences = occurrence;
        Some(occurrence)
    }

    /// Compare a tentative explicit event with the subscriber's live
    /// counter. The full candidate still validates the occurrence journal,
    /// and skips occurrences whose counters have already been published.
    pub(super) fn explicit_target(&self, counter: u32, held: u32) -> Option<u32> {
        let occurrence = counter.wrapping_sub(self.analog_origin) & COUNTER_MASK;
        self.pending(occurrence, held)
            .then(|| self.target(occurrence))
    }

    fn pending(&self, occurrence: u32, held: u32) -> bool {
        (held.wrapping_sub(self.digital_origin) & COUNTER_MASK) < occurrence
    }

    fn target(&self, occurrence: u32) -> u32 {
        self.digital_origin.wrapping_add(occurrence) & COUNTER_MASK
    }
}

impl MixedSignalHost {
    fn analog_event_counter(&self, slot: usize) -> Result<u32, MixedSignalError> {
        let value = self.analog.variable_after_events_at(slot).ok_or_else(|| {
            MixedSignalError::InvalidBridge {
                detail: format!("analog event counter slot {slot} has no retained evaluation"),
            }
        })?;
        if !value.is_finite()
            || value.fract() != 0.0
            || value < 0.0
            || value > f64::from(COUNTER_MASK)
        {
            return Err(MixedSignalError::InvalidBridge {
                detail: format!("invalid analog event counter slot {slot}: {value}"),
            });
        }
        Ok(value as u32)
    }

    pub(super) fn prepare_analog_event_trial(&mut self) -> Result<(), MixedSignalError> {
        self.scratch.trial.analog_events.clear();
        self.scratch.trial.analog_event_order.clear();
        for &(slot, signal) in &self.event_bindings {
            // Both origins are the accepted counts this trial starts from. Before
            // the first accepted timepoint that is zero for a module that has
            // just initialized, but a DC sweep point that continues from the
            // previous point's held equilibrium starts with that point's counts:
            // the analog half's restored counter and the discrete half's adopted
            // signal. Counting from zero there would read the carried
            // occurrences as new ones the analog half never recorded.
            let analog_origin = self.analog_event_counter(slot)?;
            let digital = self
                .state
                .digital
                .read(signal)
                .and_then(FourStateValue::to_u64)
                .filter(|value| *value <= u64::from(COUNTER_MASK));
            // Shared views acquire their initialized counter values when the
            // coordinator starts the first trial. Their logical origin is zero.
            let digital_origin = if self.state.started {
                digital.ok_or_else(|| MixedSignalError::InvalidBridge {
                    detail: "analog event counter lost its initialized signal".into(),
                })? as u32
            } else {
                digital.unwrap_or(0) as u32
            };
            self.scratch.trial.analog_events.push(AnalogEventTrial {
                slot,
                signal,
                analog_origin,
                digital_origin,
                occurrences: 0,
            });
        }
        Ok(())
    }

    /// Prepare this candidate through the same evaluation used for matrix assembly.
    /// Settlement may precede stamping, especially when accepting a refined root.
    /// Reading retained counters before this preparation would publish old events.
    pub(super) fn analog_event_targets(
        &mut self,
        solution: &[f64],
    ) -> Result<Vec<Vec<(DigitalSignalId, u32)>>, MixedSignalError> {
        if self.event_bindings.is_empty() {
            return Ok(Vec::new());
        }
        self.sample_discrete_inputs()?;
        // A non-finite Newton candidate remains rejectable even when settlement
        // needs its event counters before the matrix assembly does.
        let classify = if self.trial.as_ref().is_some_and(|trial| trial.probe) {
            analog_trial_error
        } else {
            analog_accepted_error
        };
        self.prepared_analog.prepare(
            self.analog.make_mut(),
            &self.discrete_inputs,
            solution,
            classify,
        )?;
        // The analog solution at the candidate is its left limit; the
        // occurrences a digital process wakes on are what the events found
        // there do at the instant, which the evaluation ran on a copy and kept
        // (`VerilogADevice::run_deferred_event_pass`).
        let occurrences = self
            .analog
            .analog_assignment_occurrence_slots(0)
            .map_err(|error| classify(&error))?;
        let trial = self.trial.as_mut().expect("active analog event trial");
        let mut pending_group = None;
        for (slot, counter, group) in occurrences {
            let index = AnalogEventTrial::index(&trial.vectors.analog_events, slot)?;
            if let Some(occurrence) = trial.vectors.analog_events[index].observe(counter) {
                let allocation_error = |_| MixedSignalError::InvalidBridge {
                    detail: "could not retain analog occurrence order".into(),
                };
                if pending_group != Some(group) {
                    trial
                        .vectors
                        .analog_event_order
                        .try_reserve(1)
                        .map_err(allocation_error)?;
                    trial.vectors.analog_event_order.push(Vec::new());
                    pending_group = Some(group);
                }
                let members = trial.vectors.analog_event_order.last_mut().unwrap();
                members.try_reserve(1).map_err(allocation_error)?;
                members.push((index, occurrence));
            }
        }
        // A missing backend record must never silently turn ordered events back
        // into an unordered counter bank.
        let trial = self.trial.as_ref().unwrap();
        for counter in &trial.vectors.analog_events {
            let slot = counter.slot;
            let value = self.analog_event_counter(slot)?;
            if (value.wrapping_sub(counter.analog_origin) & COUNTER_MASK) > counter.occurrences {
                return Err(MixedSignalError::InvalidBridge {
                    detail: format!(
                        "analog event counter slot {slot} advanced without an occurrence record"
                    ),
                });
            }
        }
        let mut targets = Vec::new();
        for group in &trial.vectors.analog_event_order {
            let mut members = Vec::new();
            for &(index, occurrence) in group {
                let signal = trial.vectors.analog_events[index].signal;
                let held = self
                    .state
                    .digital
                    .read(signal)
                    .and_then(FourStateValue::to_u64)
                    .filter(|value| *value <= u64::from(COUNTER_MASK))
                    .ok_or_else(|| MixedSignalError::InvalidBridge {
                        detail: "analog event counter lost its initialized signal".into(),
                    })? as u32;
                let counter = &trial.vectors.analog_events[index];
                if counter.pending(occurrence, held) {
                    members.push((signal, counter.target(occurrence)));
                }
            }
            if !members.is_empty() {
                targets.push(members);
            }
        }
        // Preserve the cause before its digital handler can change the event
        // operand and erase the model's candidate root on reevaluation.
        if targets.iter().flatten().any(|(signal, target)| {
            self.state
                .digital
                .read(*signal)
                .and_then(FourStateValue::to_u64)
                != Some(u64::from(*target))
        }) && let Some(root) = self
            .analog
            .try_transient_event_refinement_time()
            .map_err(|error| classify(&error))?
        {
            let trial = self.trial.as_mut().expect("active analog event trial");
            let start = self.state.accepted_time;
            let tolerance = endpoint_root_window(trial.time_seconds, start, self.analog_step_floor);
            if self.state.started && root > start && trial.time_seconds - root > tolerance {
                trial.observation_refinement = Some(
                    trial
                        .observation_refinement
                        .map_or(root, |previous| previous.min(root)),
                );
            }
        }
        Ok(targets)
    }
    pub(super) fn publish_local_analog_events(
        &mut self,
        solution: &[f64],
    ) -> Result<bool, MixedSignalError> {
        if self.state.digital.is_view() {
            return Ok(false);
        }
        let mut targets = self.analog_event_targets(solution)?;
        // Analog-owned integer ports publish in the same lane; see
        // `analog_drivers.rs`.
        let driven = self.analog_driver_targets(solution)?;
        if !driven.is_empty() {
            targets.push(driven);
        }
        if targets.is_empty() {
            return Ok(false);
        }
        let time = self.trial.as_ref().expect("active trial").time_seconds;
        let tick = hdl_tick(time, |at| at.nearest_tick(self.resolution))?;
        let trial = self.trial.as_mut().unwrap();
        trial.published_tick = trial.published_tick.max(tick);
        let tick = trial.published_tick;
        // Publish every aggregate together. Digital controls may rearm between
        // source assignments, never between members of one assignment.
        for group in targets {
            let drives: Vec<_> = group
                .into_iter()
                .map(|(signal, value)| (signal, FourStateValue::from_u64(32, u64::from(value))))
                .collect();
            self.with_analog_participant(solution, |digital, producer| {
                digital.force_many_from_analog_at(&drives, tick, time, time, producer)
            })?;
        }
        Ok(true)
    }
}
