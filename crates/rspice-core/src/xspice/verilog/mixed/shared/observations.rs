//! Interleave interpolated analog observations with the shared HDL timeline.
use super::*;
use rspice_veriloga::canonical_ir::digital::DigitalAnalogQuantity;
use rspice_veriloga_runtime::absdelta::{
    AbsDeltaControls, AbsDeltaEvent, AbsDeltaInterval, AbsDeltaSample,
};

fn observation_error(error: impl std::fmt::Display) -> MixedSignalError {
    MixedSignalError::Analog {
        detail: format!("absdelta: {error}"),
    }
}

struct PendingObservation {
    signal: DigitalSignalId,
    interval: AbsDeltaInterval,
    next: Option<AbsDeltaEvent>,
}

/// An interior activation observes one common interpolation bank. Invalidation
/// after an HDL write must not cause a second analog operator evaluation.
struct InterpolatedParticipant<'a, 'p> {
    samples: &'a [Option<f64>],
    needs_boundary: bool,
    external: Option<&'p mut dyn DigitalActiveParticipant>,
}

impl DigitalActiveParticipant for InterpolatedParticipant<'_, '_> {
    fn return_explicit_events(
        &mut self,
        _exchange: &DigitalActiveExchange<'_>,
        _triggered: &[usize],
        _returns: &mut std::collections::VecDeque<Vec<(DigitalSignalId, FourStateValue)>>,
    ) -> Result<(), DigitalRunError> {
        // We have no analog solution at this instant. Stop at the end
        // of Active and replay from the accepted state at a real boundary.
        self.needs_boundary = true;
        Ok(())
    }

    fn analog_feedback_pending(&self) -> bool {
        self.needs_boundary
    }

    fn holds_hidden_step_state(&self) -> bool {
        self.external
            .as_ref()
            .is_some_and(|external| external.holds_hidden_step_state())
    }

    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError> {
        match &mut self.external {
            Some(external) => external.settle_active(exchange),
            None => {
                exchange.require_standalone_execution()?;
                Ok(false)
            }
        }
    }

    fn sample_analog(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<(), DigitalRunError> {
        let samples = exchange
            .analog_sample_requests()
            .into_iter()
            .map(|id| {
                self.samples
                    .get(usize::from(id))
                    .copied()
                    .flatten()
                    .map(|value| (id, value))
                    .ok_or_else(|| DigitalRunError::ExternalExecution {
                        detail: format!("interpolated analog sample {id} is unavailable"),
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        exchange.publish_analog_variables(&samples)
    }
}

impl MixedDigitalCoordinator {
    /// Journal analog-reading display tasks once the candidate is settled,
    /// while a rejected acceptance still rolls back the whole journal. Read
    /// the event lane, just as an Active subscriber does, without evaluating
    /// the model or its analog operators again.
    pub(crate) fn observe_analog_endpoint(
        &mut self,
        cursor: &SharedTrialCursor,
        hosts: &[MixedSignalHost],
    ) -> Result<(), MixedSignalError> {
        if !self.digital.needs_analog_observation() {
            return Ok(());
        }
        for &index in self.trial_hosts.taking() {
            let host = &hosts[index as usize];
            let map = &self.maps[index as usize];
            for (probe, global) in host.analog_probes.iter().zip(&map.analog_probes) {
                if let AnalogProbeWiring::Variable { name, .. } = probe {
                    self.probes[usize::from(*global)] = host.analog.variable_after_events(name);
                }
            }
        }
        let tick = cursor.published_tick.max(hdl_tick(cursor.time, |at| {
            at.nearest_tick(self.resolution)
        })?);
        self.digital
            .make_mut_recycling(&mut self.spare)
            .observe_analog_point(&mut self.probes, tick, cursor.time, true)
            .map_err(|error| self.execution_error(error))
    }

    pub(crate) fn interval_event_limit(&self) -> usize {
        self.max_interval_events
    }

    #[doc(hidden)]
    pub fn set_interval_event_limit(&mut self, limit: usize) {
        self.max_interval_events = limit;
    }

    fn capture_observation_probes(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
    ) -> Result<Vec<Option<f64>>, MixedSignalError> {
        let mut samples = vec![None; self.probes.len()];
        // An instance that takes no trial holds no analog probe and no
        // discrete input; see `TrialHosts`.
        for &index in self.trial_hosts.taking() {
            let index = index as usize;
            let (Some(host), Some(map)) = (hosts.get_mut(index), self.maps.get(index)) else {
                continue;
            };
            if index.is_multiple_of(16) && abort.is_aborted() {
                return Err(MixedSignalError::Aborted);
            }
            host.sample_discrete_inputs()?;
            let classify = if host.trial.as_ref().is_some_and(|trial| trial.probe) {
                analog_trial_error
            } else {
                analog_accepted_error
            };
            host.prepared_analog.prepare(
                host.analog.make_mut(),
                &host.discrete_inputs,
                solution,
                classify,
            )?;
            for (probe, global) in host.analog_probes.iter().zip(&map.analog_probes) {
                samples[usize::from(*global)] = match probe {
                    AnalogProbeWiring::Variable { name, .. } => host.analog.variable(name),
                    _ => probe.sample(solution),
                };
            }
        }
        Ok(samples)
    }

    fn interpolate_observation_probes(
        &self,
        cursor: &SharedTrialCursor,
        endpoint: &[Option<f64>],
        time: f64,
    ) -> Vec<Option<f64>> {
        let start = cursor.observation_time.unwrap_or(cursor.time);
        let fraction = if cursor.time > start {
            ((time - start) / (cursor.time - start)).clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.digital
            .plan()
            .analog_probes
            .iter()
            .enumerate()
            .map(|(index, probe)| {
                let right = endpoint[index]?;
                let left = cursor
                    .observation_probes
                    .get(index)
                    .copied()
                    .flatten()
                    .unwrap_or(right);
                let value = if fraction == 1.0 {
                    right
                } else if probe.retained {
                    left
                } else if (right - left).is_finite() {
                    left + fraction * (right - left)
                } else {
                    (1.0 - fraction) * left + fraction * right
                };
                Some(
                    if probe.quantity == DigitalAnalogQuantity::IntegerVariable {
                        value.round()
                    } else {
                        value
                    },
                )
            })
            .collect()
    }

    pub(super) fn publish_observed_interval(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
        mut participant: Option<&mut dyn DigitalActiveParticipant>,
    ) -> Result<bool, MixedSignalError> {
        if cursor.observation_refinement.is_some() {
            return Ok(false);
        }
        let endpoint = self.capture_observation_probes(abort, hosts, solution)?;
        let mut observers = Vec::with_capacity(cursor.observers.len());
        for (index, observer) in self.digital.plan().absdelta.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(MixedSignalError::Aborted);
            }
            let mut values = [0.0; 5];
            for (value, probe) in values.iter_mut().zip(observer.operands) {
                *value = endpoint[usize::from(probe)].ok_or_else(|| {
                    observation_error(format!("operand {probe} has no analog evaluation"))
                })?;
            }
            let precision = observer
                .time_scale
                .parameter_value("timePrecision")
                .map_err(observation_error)?
                .expect("time precision parameter");
            let mut interval = AbsDeltaInterval::new(
                cursor.observers[index],
                AbsDeltaSample {
                    time: cursor.time,
                    value: values[0],
                },
                AbsDeltaControls {
                    delta: values[1],
                    time_tolerance: values[2],
                    expression_tolerance: self.absdelta_expression_tolerance(values[3]),
                    enable: values[4],
                },
                precision,
                cursor.observation_time.is_none(),
            )
            .map_err(observation_error)?;
            if !observer.enable_bounds.is_empty() && cursor.observation_time.is_some() {
                // These are evaluated real margins, never interpolated booleans.
                // The cursor bank only advances with an accepted or settled interval.
                let bounds = observer.enable_bounds.iter().map(|&(probe, inclusive)| {
                    let id = usize::from(probe);
                    let left = cursor.observation_probes.get(id).copied().flatten();
                    let right = endpoint[id];
                    (
                        left.unwrap_or(f64::NAN),
                        right.unwrap_or(f64::NAN),
                        inclusive,
                    )
                });
                interval = interval
                    .with_enable_bounds(bounds, observer.enable_outside)
                    .map_err(observation_error)?;
            }
            let next = interval.next_event().map_err(observation_error)?;
            observers.push(PendingObservation {
                signal: observer.signal,
                interval,
                next,
            });
        }
        let endpoint_window = endpoint_root_window(
            cursor.time,
            self.accepted_time.unwrap_or(0.0),
            self.analog_step_floor(),
        );
        let mut published = false;
        let mut external_endpoint =
            participant.is_some() && cursor.observation_time != Some(cursor.time);
        loop {
            if abort.is_aborted() {
                return Err(MixedSignalError::Aborted);
            }
            let observation_time = observers
                .iter()
                .filter_map(|entry| entry.next.map(|event| event.sample.time))
                .min_by(f64::total_cmp);
            let scheduled_tick = self.digital.next_tick();
            let scheduled = scheduled_tick
                .map(|tick| self.resolution.ticks_to_seconds(tick))
                .transpose()
                .map_err(DigitalRunError::from)?;
            let external_time = participant
                .as_deref()
                .and_then(DigitalActiveParticipant::next_event_time)
                .filter(|time| *time <= cursor.time);
            let next = [
                observation_time,
                scheduled.filter(|time| *time <= cursor.time),
                external_time,
                external_endpoint.then_some(cursor.time),
            ]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp);
            let Some(time) = next else {
                break;
            };
            // Count independent observations even when they share an instant. A
            // scheduled or external-only slot also consumes work. This counter
            // belongs to the trial, not one settlement call.
            let activations = observers
                .iter()
                .filter(|observer| observer.next.is_some_and(|event| event.sample.time == time))
                .count()
                .saturating_add(usize::from(scheduled == Some(time)))
                .saturating_add(usize::from(external_time == Some(time)))
                .max(1);
            let requested = cursor.observation_work.saturating_add(activations);
            crate::resource::ResourceLimitError::ensure(
                crate::ResourceKind::MixedIntervalEvents,
                requested,
                self.max_interval_events,
            )
            .map_err(MixedSignalError::ResourceLimit)?;
            cursor.observation_work = requested;
            let mut bank = self.interpolate_observation_probes(cursor, &endpoint, time);
            let mut drives = Vec::new();
            let mut publication_tick = cursor.published_tick;
            for (index, observer) in observers.iter_mut().enumerate() {
                if index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(MixedSignalError::Aborted);
                }
                if let Some(event) = observer.next
                    && event.sample.time == time
                {
                    publication_tick = publication_tick
                        .max(hdl_tick(time, |at| at.nearest_tick(self.resolution))?);
                    let held = self
                        .digital
                        .read(observer.signal)
                        .and_then(FourStateValue::to_u64)
                        .ok_or_else(|| observation_error("occurrence signal is not initialized"))?;
                    let count = if held >= i32::MAX as u64 { 0 } else { held + 1 };
                    drives.push((observer.signal, FourStateValue::from_u64(32, count)));
                    cursor.observers[index] = event.state;
                    observer.next = observer.interval.next_event().map_err(observation_error)?;
                }
            }
            let external_due =
                external_time == Some(time) || (external_endpoint && time == cursor.time);
            let converter_due = external_endpoint
                && time == cursor.time
                && cursor.converter_timing != ConverterTiming::Quiet;
            if converter_due {
                publication_tick = publication_tick.max(cursor.converter_tick(self.resolution)?);
            }
            if external_due && (!converter_due || external_time == Some(time)) {
                // The dialect's tick for the event, after coincidence
                // (`Instant::foreign_event_tick`). `time` is the event's own
                // key here, or the endpoint for an analog input's wake.
                let lattice = self.event_lattice();
                let rule = self.foreign_event_tick();
                publication_tick = publication_tick
                    .max(hdl_tick(time, |at| at.foreign_event_tick(lattice, rule))?);
            }
            cursor.published_tick = publication_tick;
            let external = participant
                .as_mut()
                .map(|external| &mut **external as &mut dyn DigitalActiveParticipant);
            // Only an interior observation uses the interpolated sample bank.
            // An edge there requests a shorter trial through the feedback
            // check below. Once landed, use the normal Active exchange so
            // assignment subscribers see each round before #0 and NBA.
            let interior = cursor.time - time > endpoint_window;
            let mut observation;
            let mut boundary;
            let active: &mut dyn DigitalActiveParticipant = if interior {
                observation = InterpolatedParticipant {
                    samples: &bank,
                    needs_boundary: false,
                    external,
                };
                &mut observation
            } else {
                boundary = CircuitAnalogParticipant {
                    hosts,
                    maps: &self.maps,
                    takers: self.trial_hosts.taking(),
                    solution,
                    external,
                };
                &mut boundary
            };
            let digital = self.digital.make_mut();
            digital.sample_analog_probes(&bank);
            if !drives.is_empty() || external_due {
                digital.force_many_from_analog_at(
                    &drives,
                    cursor.published_tick,
                    time,
                    time,
                    active,
                )?;
                published = true;
            }
            if scheduled == Some(time) {
                digital.advance_to_with(scheduled_tick.expect("scheduled event tick"), active)?;
                published = true;
            }
            if time == cursor.time {
                external_endpoint = false;
            }
            let needs_boundary = active.analog_feedback_pending();
            if interior && !needs_boundary && digital.needs_analog_observation() {
                // A strobe scheduled by an interpolated event reads that
                // event's bank, before the next event replaces it.
                digital.observe_analog_point(&mut bank, cursor.published_tick, time, false)?;
            }
            self.synchronize(hosts)?;
            let external_feedback = participant
                .as_deref()
                .is_some_and(DigitalActiveParticipant::analog_feedback_pending);
            // An instance that takes no trial drives nothing the analog side
            // reads; see `TrialHosts`.
            let feedback = self.trial_hosts.taking().iter().try_fold(
                needs_boundary || external_feedback,
                |changed, &index| match hosts.get(index as usize) {
                    Some(host) => host
                        .digital_feedback_since_trial_start()
                        .map(|value| changed || value),
                    None => Ok(changed),
                },
            )?;
            if feedback && interior {
                cursor.observation_refinement = Some(time);
                for host in hosts.iter_mut() {
                    if let Some(trial) = &mut host.trial {
                        trial.observation_refinement = Some(time);
                    }
                }
                return Ok(true);
            }
        }
        for (state, observer) in cursor.observers.iter_mut().zip(observers) {
            *state = observer
                .interval
                .candidate()
                .expect("drained observer interval");
        }
        cursor.observation_time = Some(cursor.time);
        cursor.observation_probes = endpoint;
        self.probes.clone_from(&cursor.observation_probes);
        Ok(self.publish_counter_events_with(cursor, hosts, solution, participant)? || published)
    }
}
