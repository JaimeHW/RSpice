//! Owned two-sided events in an ordinary scalar line's accepted history.
use super::*;
mod promotion;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum TransmissionLineTimeSide {
    Incoming,
    Outgoing,
}

/// Both physical port limits at an accepted event. Port arrays are ordered
/// V1, I1, V2, I2; slope arrays are d(V1+Z0*I1)/dt, d(V2+Z0*I2)/dt.
/// Slopes are finite one-sided derivatives, never jump size divided by dt.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct TransmissionLineHistoryEvent {
    pub time: Value,
    pub incoming: [Value; 4],
    pub outgoing: [Value; 4],
    pub incoming_wave_slopes: [Value; 2],
    pub outgoing_wave_slopes: [Value; 2],
}

#[derive(Debug, Clone, Copy)]
pub(super) struct HistoryEvent {
    pub(super) incoming: TlineStateSample,
    incoming_wave_slopes: [Value; 2],
    outgoing_wave_slopes: [Value; 2],
}

impl HistoryEvent {
    pub(super) fn checkpoint(&self) -> [Value; 9] {
        let s = self.incoming;
        [
            s.time,
            s.v1,
            s.i1,
            s.v2,
            s.i2,
            self.incoming_wave_slopes[0],
            self.incoming_wave_slopes[1],
            self.outgoing_wave_slopes[0],
            self.outgoing_wave_slopes[1],
        ]
    }
    pub(super) fn from_checkpoint(s: [Value; 9]) -> Self {
        Self {
            incoming: TransmissionLine::sample_from_checkpoint([s[0], s[1], s[2], s[3], s[4]]),
            incoming_wave_slopes: [s[5], s[6]],
            outgoing_wave_slopes: [s[7], s[8]],
        }
    }
}

// The first representable receiver clock on or after the exact launch+delay.
// TwoSum retains which side owns a rounded clock; no controller tolerance is
// allowed to consume an event on its incoming side.
fn arrival(time: Value, delay: Value) -> Value {
    let high = time + delay;
    let recovered = high - time;
    let low = (time - (high - recovered)) + (delay - recovered);
    if low > 0.0 { high.next_up() } else { high }
}

impl TransmissionLine {
    #[doc(hidden)]
    pub fn owns_history_event(&self, time: Value) -> bool {
        self.history_event_at(time).is_some()
    }

    #[doc(hidden)]
    pub fn supports_sided_history_events(&self) -> bool {
        self.td.is_finite()
            && self.td > 0.0
            && self.z0.is_finite()
            && self.z0 >= 1e-12
            && self.txl.is_none()
            && !self.has_distributed_rlgc()
            && !self.is_memoryless_two_port()
            && self.attenuation == 1.0
            && self.loss_time_constant == 0.0
    }

    pub(super) fn history_event_at(&self, time: Value) -> Option<&HistoryEvent> {
        self.history_events
            .get(
                self.history_events
                    .partition_point(|event| event.incoming.time < time),
            )
            .filter(|event| event.incoming.time == time)
    }

    pub(super) fn validate_history_events(
        state: &TransmissionLineCheckpoint,
    ) -> Result<(), String> {
        let failure = || {
            format!(
                "transmission line '{}': invalid or unanchored sided history event",
                state.name
            )
        };
        let mut previous = None;
        for event in &state.events {
            if event.iter().any(|value| !value.is_finite())
                || previous.is_some_and(|time| event[0] <= time)
            {
                return Err(failure());
            }
            let index = state
                .state_history
                .partition_point(|sample| sample[0] < event[0]);
            let Some(outgoing) = state
                .state_history
                .get(index)
                .filter(|sample| sample[0] == event[0])
            else {
                return Err(failure());
            };
            if !(event[1] + state.impedance * event[2]).is_finite()
                || !(event[3] + state.impedance * event[4]).is_finite()
                || state.forward_history[index][2].to_bits() != event[7].to_bits()
                || state.backward_history[index][2].to_bits() != event[8].to_bits()
                || outgoing[0] > state.current_time
            {
                return Err(failure());
            }
            if let Some(initial) = state.initial_state
                && initial[0] == event[0]
                && initial[1..]
                    .iter()
                    .zip(&event[1..5])
                    .any(|(a, b)| a.to_bits() != b.to_bits())
            {
                return Err(failure());
            }
            previous = Some(event[0]);
        }
        Ok(())
    }

    pub(super) fn validate_event_arrivals(
        events: &[[Value; 9]],
        delay: Value,
    ) -> Result<(), String> {
        let mut previous = None;
        for event in events {
            let clock = arrival(event[0], delay);
            if previous.is_some_and(|old| clock <= old) {
                return Err(
                    "transmission-line event arrivals are too dense for the receiver clock".into(),
                );
            }
            previous = Some(clock);
        }
        Ok(())
    }

    /// Commit a solved ideal event without integrating its jump. Existing
    /// accepted history is unchanged on invalid input. Distributed/convolution
    /// lines require their own event equations and are not admitted here.
    #[doc(hidden)]
    pub fn accept_history_event(
        &mut self,
        event: TransmissionLineHistoryEvent,
    ) -> Result<(), String> {
        self.validate_history_event(&event)?;
        self.commit_history_event(event);
        Ok(())
    }

    #[doc(hidden)]
    pub fn history_revision(&self) -> u64 {
        self.history_revision
    }

    #[doc(hidden)]
    pub fn accepted_port_history(&self) -> Option<[Value; 5]> {
        self.state_history
            .back()
            .copied()
            .map(Self::checkpoint_sample)
    }

    #[doc(hidden)]
    pub fn validate_history_event(
        &self,
        event: &TransmissionLineHistoryEvent,
    ) -> Result<(), String> {
        if !self.supports_sided_history_events() {
            return Err(
                "sided transmission-line events require an ordinary lossless scalar delay".into(),
            );
        }
        let incoming = Self::sample_from_checkpoint([
            event.time,
            event.incoming[0],
            event.incoming[1],
            event.incoming[2],
            event.incoming[3],
        ]);
        let retained = HistoryEvent {
            incoming,
            incoming_wave_slopes: event.incoming_wave_slopes,
            outgoing_wave_slopes: event.outgoing_wave_slopes,
        };
        if !event.time.is_finite()
            || event.time < 0.0
            || event.time < self.current_time
            || retained
                .checkpoint()
                .iter()
                .chain(&event.outgoing)
                .any(|value| !value.is_finite())
            || self
                .history_events
                .back()
                .is_some_and(|last| last.incoming.time >= event.time)
            || [event.incoming, event.outgoing].iter().any(|port| {
                !(port[0] + self.z0 * port[1]).is_finite()
                    || !(port[2] + self.z0 * port[3]).is_finite()
            })
        {
            return Err("invalid transmission-line event values, slopes or accepted clock".into());
        }
        if let Some(last) = self.history_events.back()
            && arrival(last.incoming.time, self.td) >= arrival(event.time, self.td)
        {
            return Err(
                "transmission-line event arrivals are too dense for the receiver clock".into(),
            );
        }
        let replacing = self
            .state_history
            .back()
            .is_some_and(|last| last.time == event.time);
        if replacing {
            let previous = Self::checkpoint_sample(*self.state_history.back().unwrap());
            if previous[1..]
                .iter()
                .zip(event.incoming)
                .any(|(a, b)| a.to_bits() != b.to_bits())
            {
                return Err(
                    "transmission-line event incoming state differs from its accepted anchor"
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// Commit a validated event on the same unchanged history. All fallible
    /// preparation, including other devices, must precede this barrier.
    #[doc(hidden)]
    pub fn commit_history_event(&mut self, event: TransmissionLineHistoryEvent) {
        self.history_revision = self.history_revision.wrapping_add(1);
        let incoming = Self::sample_from_checkpoint([
            event.time,
            event.incoming[0],
            event.incoming[1],
            event.incoming[2],
            event.incoming[3],
        ]);
        let retained = HistoryEvent {
            incoming,
            incoming_wave_slopes: event.incoming_wave_slopes,
            outgoing_wave_slopes: event.outgoing_wave_slopes,
        };
        let replacing = self
            .state_history
            .back()
            .is_some_and(|last| last.time == event.time);
        let was_empty = self.state_history.is_empty();
        if replacing {
            let outgoing = self.state_history.back_mut().unwrap();
            *outgoing = Self::sample_from_checkpoint([
                event.time,
                event.outgoing[0],
                event.outgoing[1],
                event.outgoing[2],
                event.outgoing[3],
            ]);
            self.launched_forward = event.outgoing[0] + self.z0 * event.outgoing[1];
            self.launched_backward = event.outgoing[2] + self.z0 * event.outgoing[3];
        } else {
            self.update_history(
                event.time,
                event.outgoing[0],
                event.outgoing[1],
                event.outgoing[2],
                event.outgoing[3],
            );
        }
        if was_empty {
            self.initial_state = Some(incoming);
        }
        self.history_forward.replace_endpoint(
            event.time,
            self.launched_forward,
            event.outgoing_wave_slopes[0],
        );
        self.history_backward.replace_endpoint(
            event.time,
            self.launched_backward,
            event.outgoing_wave_slopes[1],
        );
        self.history_events.push_back(retained);
        if self.event_launches(&retained) {
            self.launching_events.push_back((
                retained.incoming.time,
                arrival(retained.incoming.time, self.td),
            ));
        }
        self.distributed_rlc_cache.set(None);
    }

    /// Index the retained events that launch a wave, from the restored
    /// history they are judged on.
    pub(super) fn index_launching_events(&mut self) {
        let launching = self
            .history_events
            .iter()
            .filter(|event| self.event_launches(event))
            .map(|event| (event.incoming.time, arrival(event.incoming.time, self.td)))
            .collect();
        self.launching_events = launching;
    }

    /// Whether accepted history reaches the delayed clock of a port equation
    /// at `time`: the newest accepted sample's own arrival, rounded as event
    /// arrivals are, is not before it. `time - delay` rounds past that sample
    /// at an arrival whose sum rounded up, and must not refuse it.
    #[doc(hidden)]
    pub fn history_reaches(&self, time: Value) -> bool {
        !self.state_history.is_empty() && time <= arrival(self.current_time, self.td)
    }

    /// Next arrival of an owned event that changed a launched wave, including
    /// a slope-only corner ([`Self::event_launches`]).
    #[doc(hidden)]
    pub fn next_history_event_arrival_after(&self, time: Value) -> Result<Option<Value>, String> {
        if !time.is_finite() {
            return Err("invalid transmission-line event query clock".into());
        }
        let index = self
            .launching_events
            .partition_point(|&(_, arrival)| arrival <= time);
        Ok(self
            .launching_events
            .get(index)
            .map(|&(_, arrival)| arrival)
            .filter(|clock| clock.is_finite()))
    }

    /// Whether an event changed either launched wave enough to arrive at the
    /// other port as an event of its own ([`Self::arrival_matters`]).
    ///
    /// Every event commits on every line, so without this each arrival is
    /// an event that arrives again one delay later, forever: a pulse corner
    /// on a mismatched line came back every round trip after its reflections
    /// had shrunk below any tolerance. ngspice and Xyce launch an arrival
    /// only where a wave turns (traacct.c:84-117, N_DEV_TRA.C:1393-1404);
    /// this keeps every corner either of them would, and the smaller ones
    /// the transient tolerance can see.
    fn event_launches(&self, event: &HistoryEvent) -> bool {
        let clock = event.incoming.time;
        let index = self
            .state_history
            .partition_point(|sample| sample.time < clock);
        let Some(outgoing) = self
            .state_history
            .get(index)
            .filter(|sample| sample.time == clock)
        else {
            return true;
        };
        [true, false].into_iter().any(|forward| {
            let wave = |sample: &TlineStateSample| {
                if forward {
                    sample.v1 + self.z0 * sample.i1
                } else {
                    sample.v2 + self.z0 * sample.i2
                }
            };
            let (before, after) = (wave(&event.incoming), wave(outgoing));
            self.arrival_matters(
                before.abs().max(after.abs()),
                after - before,
                event.slope(forward, TransmissionLineTimeSide::Outgoing)
                    - event.slope(forward, TransmissionLineTimeSide::Incoming),
            )
        })
    }

    /// Native delayed launched wave on one side of its physical arrival.
    #[doc(hidden)]
    pub fn lossless_wave_on_side(
        &self,
        time: Value,
        forward: bool,
        side: TransmissionLineTimeSide,
    ) -> Value {
        self.history_event_limit(time, forward, side)
            .unwrap_or_else(|| self.lossless_wave_at_on_side(time - self.td, forward, side))
    }

    pub(super) fn history_event_limit(
        &self,
        time: Value,
        forward: bool,
        side: TransmissionLineTimeSide,
    ) -> Option<Value> {
        self.history_event_value_and_slope(time, forward, side)
            .map(|sample| sample.0)
    }

    /// Preserve the exact side when a history-coordinate translation rounds
    /// onto an event. The selected grid clock may have been rounded outward.
    #[doc(hidden)]
    pub fn lossless_shifted_wave_at(
        &self,
        clock: Value,
        origin: Value,
        offset: Value,
        forward: bool,
        side: TransmissionLineTimeSide,
    ) -> Value {
        let high = origin + offset;
        let recovered = high - origin;
        let low = (origin - (high - recovered)) + (offset - recovered);
        let remainder = (high - clock) + low;
        if let Some(event) = self.history_event_at(clock) {
            let side = if remainder < 0.0 {
                TransmissionLineTimeSide::Incoming
            } else if remainder > 0.0 {
                TransmissionLineTimeSide::Outgoing
            } else {
                side
            };
            return event.slope(forward, side).mul_add(
                remainder,
                self.lossless_wave_at_on_side(clock, forward, side),
            );
        }
        self.lossless_wave_at_on_side(clock, forward, side)
    }

    fn history_event_value_and_slope(
        &self,
        time: Value,
        forward: bool,
        side: TransmissionLineTimeSide,
    ) -> Option<(Value, Value)> {
        if self.history_events.is_empty() {
            return None;
        }
        let high = time - self.td;
        // The incoming equation at a rounded arrival belongs to the event,
        // even when the exact subtraction is slightly past its launch clock.
        let index = self
            .history_events
            .partition_point(|event| arrival(event.incoming.time, self.td) < time);
        if let Some(event) = self.history_events.get(index)
            && arrival(event.incoming.time, self.td) == time
        {
            return Some((
                self.lossless_wave_at_on_side(event.incoming.time, forward, side),
                event.slope(forward, side),
            ));
        }
        let recovered = time - high;
        let low = (time - (high + recovered)) + (recovered - self.td);
        if let Some(event) = self.history_event_at(high) {
            let selected = if low < 0.0 {
                TransmissionLineTimeSide::Incoming
            } else if low > 0.0 {
                TransmissionLineTimeSide::Outgoing
            } else {
                side
            };
            let value = self.lossless_wave_at_on_side(high, forward, selected);
            let slope = event.slope(forward, selected);
            return Some((slope.mul_add(low, value), slope));
        }
        None
    }

    /// Finite derivative of the same delayed wave used by the native Norton
    /// stamp. Event limits use solved rates; ordinary samples use the selected
    /// native polynomial, never a jump divided by its neighboring clock gap.
    #[doc(hidden)]
    pub fn lossless_wave_slope_on_side(
        &self,
        time: Value,
        forward: bool,
        side: TransmissionLineTimeSide,
    ) -> Result<Value, String> {
        if !self.supports_sided_history_events() || !time.is_finite() {
            return Err("invalid scalar lossless-line slope query".into());
        }
        let slope =
            if let Some((_, slope)) = self.history_event_value_and_slope(time, forward, side) {
                slope
            } else {
                self.lossless_wave_slope_at(time - self.td, forward, side)
            };
        if slope.is_finite() {
            Ok(slope)
        } else {
            Err(format!(
                "transmission line '{}': nonfinite delayed wave slope",
                self.name
            ))
        }
    }

    fn lossless_wave_slope_at(
        &self,
        target: Value,
        forward: bool,
        side: TransmissionLineTimeSide,
    ) -> Value {
        if let Some(event) = self.history_event_at(target) {
            return event.slope(forward, side);
        }
        let initial = self.initial_state();
        if self.state_history.is_empty()
            || target < initial.time
            || (target == initial.time && side == TransmissionLineTimeSide::Incoming)
        {
            return 0.0;
        }
        let next = self.state_history.partition_point(|sample| {
            sample.time < target
                || (sample.time == target && side == TransmissionLineTimeSide::Outgoing)
        });
        let Some(next_sample) = self.state_history.get(next) else {
            // Native sampling holds the last accepted value outside history.
            return 0.0;
        };
        let Some(previous) = next.checked_sub(1).and_then(|i| self.state_history.get(i)) else {
            return 0.0;
        };
        let next_sample = self
            .history_event_at(next_sample.time)
            .map_or(next_sample, |event| &event.incoming);
        Self::delayed_interpolate_with_slope(
            self.lossless_interpolation_mode,
            self.lossless_third_sample(next),
            previous,
            next_sample,
            target,
            |sample| {
                if forward {
                    sample.v1 + self.z0 * sample.i1
                } else {
                    sample.v2 + self.z0 * sample.i2
                }
            },
        )
        .1
    }

    /// The sample a launched wave's quadratic reads the accepted interval
    /// ending at `state_history[next]` with, beside the interval's two ends;
    /// `None` reads it linearly.
    ///
    /// The sample before the interval, unless the interval starts at an
    /// event: the event may turn the wave (a source corner, or a corner
    /// arriving at the other port), so the sample before it can be on the far
    /// side of a corner, and a quadratic through it bends across it. The
    /// quadratic takes the sample after the interval instead, on the event's
    /// outgoing side, unless the interval also ends at an event. A wave is as
    /// smooth after an event as anywhere else, and reading it linearly strays
    /// from it by up to its curvature times `h^2/8`: 2.8 mV for a 1 V,
    /// 300 MHz sine at 80 ps. The linear and Xyce TRA readings keep their own
    /// rule: Xyce reads the interval after a corner linearly
    /// (N_DEV_TRA.C:1079-1120).
    pub(super) fn lossless_third_sample(&self, next: usize) -> Option<&TlineStateSample> {
        let start = next
            .checked_sub(1)
            .and_then(|i| self.state_history.get(i))?;
        if self.history_event_at(start.time).is_none() {
            return next.checked_sub(2).and_then(|i| self.state_history.get(i));
        }
        let end = self.state_history.get(next)?;
        if self.lossless_interpolation_mode != DelayedInterpolationMode::Quadratic
            || self.history_event_at(end.time).is_some()
        {
            return None;
        }
        let after = self.state_history.get(next + 1)?;
        // Adjacent represented clocks carry the two sides of an ideal edge.
        if end.time.next_up() == after.time {
            return None;
        }
        Some(
            self.history_event_at(after.time)
                .map_or(after, |event| &event.incoming),
        )
    }

    pub(super) fn incoming_buffer_sample(
        &self,
        time: Value,
        forward: bool,
    ) -> Option<(Value, Value)> {
        self.history_event_at(time).map(|event| {
            let state = event.incoming;
            let wave = if forward {
                state.v1 + self.z0 * state.i1
            } else {
                state.v2 + self.z0 * state.i2
            };
            (wave, event.incoming_wave_slopes[usize::from(!forward)])
        })
    }
}

impl HistoryEvent {
    fn slope(&self, forward: bool, side: TransmissionLineTimeSide) -> Value {
        let slopes = match side {
            TransmissionLineTimeSide::Incoming => self.incoming_wave_slopes,
            TransmissionLineTimeSide::Outgoing => self.outgoing_wave_slopes,
        };
        slopes[usize::from(!forward)]
    }
}

#[cfg(test)]
mod tests;
