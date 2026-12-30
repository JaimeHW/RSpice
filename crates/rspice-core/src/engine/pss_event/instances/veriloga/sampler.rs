//! What a `zi_*` filter keeps between its samples.
//!
//! At its sampling instant `t_n` the filter takes its input `u` and gives
//! `s_n = (Σ b_i·u_(n−i) − Σ a_i·s_(n−i))/a_0` (LRM 4.5.12), which it holds to
//! the next one. With a transition time its output leaves where it stands at
//! `t_n` and ramps to `s_n`; without one it is `s_n` from `t_n` on.
//!
//! The inputs and outputs it keeps, and the value its last ramp left, are
//! values the recurrence holds over a step ([`HeldMove`]). A step that ends at
//! a sample moves each one place on and takes the new ones from its end. The
//! instants themselves are fixed, so no variation moves one.

use crate::Value;
use crate::engine::pss_event::basis::ramp_progress;
use crate::engine::pss_event::instances::{HeldMove, Stamped};
use rspice_veriloga::zfilter::ZiCheckpoint;

/// Where a filter stands on its clock.
#[derive(Clone, Copy)]
struct Clock {
    /// The sample it takes next.
    next: u64,
    /// When its output's last ramp starts and ends, and the values it goes
    /// between.
    ramp: (Value, Value),
    levels: (Value, Value),
}

impl Clock {
    fn of(kept: &ZiCheckpoint) -> Self {
        Self {
            next: kept.next_sample_index,
            ramp: (kept.ramp_start_time, kept.ramp_end_time),
            levels: (kept.ramp_start_value, kept.held),
        }
    }

    /// How fast the output moves where a step ends at `time`: at a ramp's
    /// start it stands still, and at its end it still moves.
    fn slope(&self, time: Value) -> Value {
        let ((start, end), (left, held)) = (self.ramp, self.levels);
        if start < time && time <= end {
            (held - left) / (end - start)
        } else {
            0.0
        }
    }
}

pub(super) struct Sampler {
    /// The unknown that is the sample it takes at a point.
    sample: usize,
    /// `b_i/a_0` and `a_i/a_0`.
    num: Vec<Value>,
    den: Vec<Value>,
    /// How many inputs and outputs it keeps, of these at least the one it
    /// holds.
    inputs: usize,
    outputs: usize,
    /// The place of its first value among those the instances hold: its
    /// inputs, its outputs, each the latest first, and what its ramp left.
    first: usize,
    /// When it was last read, and its clock there; and the clock of the
    /// accepted point before.
    latest: Option<(Value, Clock)>,
    before: Option<Clock>,
}

impl Sampler {
    /// The filter that keeps `kept`, whose sample is the unknown `sample` and
    /// whose values start at place `first`.
    pub(super) fn of(kept: &ZiCheckpoint, sample: usize, first: usize) -> Self {
        let lead = kept.den.first().copied().unwrap_or(1.0);
        let scaled = |values: &[Value]| values.iter().map(|value| value / lead).collect();
        Self {
            sample,
            num: scaled(&kept.num),
            den: scaled(&kept.den),
            inputs: kept.x_hist.len(),
            outputs: kept.y_hist.len().max(1),
            first,
            latest: None,
            before: None,
        }
    }

    /// How many values it holds.
    pub(super) fn held(&self) -> usize {
        self.inputs + self.outputs + 1
    }

    /// The places of the first `count` values it holds.
    pub(super) fn places(&self, count: usize) -> std::ops::Range<usize> {
        self.first..self.first + count
    }

    /// Every entry its rows may fill beside its input's partials.
    pub(super) fn positions(&self, input: usize, output: usize, add: &mut dyn FnMut(usize, usize)) {
        add(output, output);
        add(output, self.sample);
        add(self.sample, self.sample);
        add(self.sample, input);
    }

    /// Whether the filter that keeps `kept` has sampled since it was last read.
    pub(super) fn sampled_since_start(&self, kept: &ZiCheckpoint) -> bool {
        self.latest
            .is_some_and(|(_, clock)| clock.next != kept.next_sample_index)
    }

    /// Add its rows and what its values do over the step to the point at
    /// `time`, where it keeps `kept`, to `stamped`. `false` where the step
    /// passes more than one of its samples.
    pub(super) fn stamp(
        &mut self,
        time: Value,
        kept: &ZiCheckpoint,
        (input, output): (usize, usize),
        stamped: &mut Stamped,
    ) -> bool {
        let now = Clock::of(kept);
        // An instant accepted twice is one point, reached by the step before
        // both.
        if let Some((at, clock)) = self.latest
            && time > at
        {
            self.before = Some(clock);
        }
        self.latest = Some((time, now));
        let before = self.before.unwrap_or(now);
        let sampled = match now.next.checked_sub(before.next) {
            Some(0) => false,
            Some(1) => true,
            _ => return false,
        };
        let jumps = sampled && now.ramp.1 <= now.ramp.0;
        stamped.g.push((output, output, 1.0));
        stamped.g.push((self.sample, self.sample, 1.0));
        let held = self.first + self.inputs;
        let ramp = held + self.outputs;
        let mut moves: Vec<HeldMove> = self.places(self.held()).map(HeldMove::stays).collect();
        if jumps {
            stamped.g.push((output, self.sample, -1.0));
        } else {
            let under_way = if sampled { before } else { now };
            let slope = under_way.slope(time);
            if slope != 0.0 {
                stamped.rates.push((output, slope));
            }
            let done = ramp_progress(under_way.ramp, time);
            moves[held - self.first].enters.push((output, done));
            moves[ramp - self.first].enters.push((output, 1.0 - done));
        }
        if sampled {
            stamped.g.push((self.sample, input, -self.num[0]));
            for (back, value) in self.num.iter().skip(1).enumerate() {
                moves[back].enters.push((self.sample, *value));
            }
            for (back, value) in self.den.iter().skip(1).enumerate() {
                moves[self.inputs + back].enters.push((self.sample, -value));
            }
            for (first, count, latest) in [
                (self.first, self.inputs, input),
                (held, self.outputs, self.sample),
            ] {
                for back in 0..count {
                    let moved = &mut moves[first - self.first + back];
                    (moved.from, moved.takes) = match back.checked_sub(1) {
                        Some(newer) => (Some(first + newer), None),
                        None => (None, Some(latest)),
                    };
                }
            }
            if !jumps {
                let left = &mut moves[ramp - self.first];
                (left.from, left.takes) = (None, Some(output));
            }
            for moved in &mut moves {
                moved.jumps = jumps;
            }
            moves[0].samples = Some(input);
        }
        stamped.held.extend(moves);
        true
    }
}
