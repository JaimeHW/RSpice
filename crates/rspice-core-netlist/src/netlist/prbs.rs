//! The pseudo-random bit sequence source: HSPICE's `LFSR(...)` and Spectre's
//! `type=prbs`.
//!
//! Bit `k` of the register's sequence (see [`lfsr`]) occupies the bit period
//! that starts at `delay + k * T`. Before the first edge the source holds bit
//! 0's level, as a Spectre `bit` source and an HSPICE `PAT` source hold their
//! first state through the delay. Where bit `k` differs from bit `k - 1` the
//! level ramps linearly, starting at edge `k`'s time: over the rise time
//! when a 0 becomes a 1, over the fall time when a 1 becomes a 0. Jitter
//! moves edge times ([`jitter`]). Ramps that overlap because jitter brought
//! two edges closer than a ramp add, and the sum is held between the two
//! levels.
//!
//! The sequence is never stored. Bits are read from a few cached words,
//! stepped forward as time moves on, and any other bit is reached by a jump
//! that costs a few hundred operations, so a 31-stage register runs in the
//! same memory as a 2-stage one.

mod jitter;
mod lfsr;
mod overlap;
#[cfg(test)]
mod tests;

pub use jitter::{Jitter, JitterShape, JitterTone};
pub use lfsr::{MAX_LENGTH, MIN_LENGTH, standard_taps};

use crate::Value;

/// Switch to summing whole periods for long overlaps. This does not
/// truncate the history or limit the number of active bits.
const DIRECT_BITS: u64 = 256;

/// When a source's bits change and how its edges are shaped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrbsTiming {
    /// When bit 0 starts. Before that the source holds bit 0's level.
    pub delay: Value,
    /// Seconds per bit: the reciprocal of HSPICE's rate, Spectre's `period`.
    pub bit_period: Value,
    /// Seconds a 0-to-1 edge takes.
    pub rise: Value,
    /// Seconds a 1-to-0 edge takes.
    pub fall: Value,
}

/// A pseudo-random bit sequence source. [`Prbs::new`] settles what it means.
#[derive(Debug, Clone)]
pub struct Prbs {
    /// The level of a 0 bit (HSPICE's `vlow`, Spectre's `val0`).
    pub low: Value,
    /// The level of a 1 bit (HSPICE's `vhigh`, Spectre's `val1`).
    pub high: Value,
    timing: PrbsTiming,
    register: lfsr::Register,
    jitter: Jitter,
    /// Every edge time is exact: there is no jitter.
    ideal: bool,
    /// How far random jitter may move an edge: as far as keeps every edge
    /// after the one before it, however periodic jitter has moved both.
    random_limit: Value,
    /// The farthest any edge moves from its ideal time.
    reach: Value,
    memo: lfsr::Memo,
}

impl Prbs {
    /// A source with these levels, timing, register taps (any order; the
    /// largest is the register length) and seed (its low `length` bits are
    /// loaded), and jitter. A refusal is the end of a sentence that starts
    /// by naming the source: "has a tap of 0; taps count stages from 1".
    pub fn new(
        [low, high]: [Value; 2],
        timing: PrbsTiming,
        taps: &[u32],
        seed: u64,
        jitter: Jitter,
    ) -> Result<Self, String> {
        let PrbsTiming {
            delay,
            bit_period,
            rise,
            fall,
        } = timing;
        for (name, value) in [("low level", low), ("high level", high), ("delay", delay)] {
            if !value.is_finite() {
                return Err(format!("has a {name} of {value}, which must be finite"));
            }
        }
        if !(bit_period.is_finite() && bit_period > 0.0) {
            return Err(format!(
                "has a bit period of {bit_period} s; the bit rate must be positive and finite"
            ));
        }
        for (name, value) in [("rise", rise), ("fall", fall)] {
            if !(value.is_finite() && value > 0.0) {
                return Err(format!(
                    "has a {name} time of {value} s, which must be positive"
                ));
            }
        }
        let register = lfsr::Register::new(taps, seed)?;
        jitter.validate()?;
        let fall_per_bit = jitter.periodic_fall_per_bit(bit_period);
        if fall_per_bit >= bit_period {
            return Err(format!(
                "has periodic jitter that can move an edge {fall_per_bit:e} s back from one \
                 bit to the next, past the edge before it; keep that under the bit period \
                 {bit_period:e} s with a smaller PJAMP or a lower PJFREQ"
            ));
        }
        // Consecutive edges stay apart by at least
        // T - fall_per_bit - 2 * random_limit, which this keeps positive.
        let random_limit = 0.5 * (bit_period - fall_per_bit) * (1.0 - 1.0e-9);
        let random_reach = if jitter.is_random() {
            random_limit
        } else {
            0.0
        };
        Ok(Self {
            low,
            high,
            timing,
            register,
            ideal: jitter.is_none(),
            reach: jitter.periodic_peak() + random_reach,
            jitter,
            random_limit,
            memo: lfsr::Memo::default(),
        })
    }

    /// When the bits change and how the edges are shaped.
    #[must_use]
    pub const fn timing(&self) -> PrbsTiming {
        self.timing
    }

    /// How many stages the register has.
    #[must_use]
    pub const fn register_length(&self) -> u32 {
        self.register.length()
    }

    /// The register's taps, largest first.
    #[must_use]
    pub fn taps(&self) -> Vec<u32> {
        self.register.taps()
    }

    /// The register's initial content as an integer, its least significant
    /// bit the first bit out.
    #[must_use]
    pub const fn seed(&self) -> u64 {
        self.register.seed()
    }

    /// How the edges are moved.
    #[must_use]
    pub const fn jitter(&self) -> &Jitter {
        &self.jitter
    }

    /// Scale the levels, as a source multiplier does.
    pub(crate) fn scale_levels(&mut self, factor: Value) {
        self.low *= factor;
        self.high *= factor;
    }

    /// The level of a bit.
    #[must_use]
    pub const fn level(&self, bit: bool) -> Value {
        if bit { self.high } else { self.low }
    }

    /// Bit `index` of the sequence.
    #[must_use]
    pub fn bit(&self, index: u64) -> bool {
        self.register.bits_from(&self.memo, index) & 1 == 1
    }

    /// The first `count` bits, for a preview or a test: never the run's path.
    #[must_use]
    pub fn first_bits(&self, count: usize) -> Vec<bool> {
        self.register.bits().take(count).collect()
    }

    /// When edge `index` (between bits `index - 1` and `index`, `index >= 1`)
    /// would start with no jitter.
    #[must_use]
    #[inline]
    pub fn ideal_edge_time(&self, index: u64) -> Value {
        // The replay origin stays below 2^63. A bit preceding it thus
        // wraps above 2^63 and takes the signed path, too.
        let relative = index.wrapping_sub(self.memo.clock_origin);
        if relative <= 1 << 53 {
            self.timing
                .bit_period
                .mul_add(relative as Value, self.timing.delay)
        } else {
            self.project_late_bit(index)
        }
    }

    // A large advance can leave adjacent bits near time zero. Recover
    // the ticks the binary64 cast lost, even if it rounded up to 2^64.
    #[cold]
    fn project_late_bit(&self, index: u64) -> Value {
        let signed = i128::from(index) - i128::from(self.memo.clock_origin);
        let PrbsTiming {
            bit_period, delay, ..
        } = self.timing;
        // When the units align, the exact 64-by-53-bit product and the
        // shifted delay fit in a signed 128-bit integer. Convert their sum
        // once and restore the power-of-two scale.
        let exponent = bit_period.to_bits() >> 52;
        let shift = (delay.abs().to_bits() >> 52).wrapping_sub(exponent);
        // A shift below 74 leaves one spare bit for the addition and
        // one for the sign. A normal unit rescales without underflow.
        if exponent > 52 && (delay == 0.0 || shift < 74) {
            let digits = |x: Value| i128::from((x.to_bits() & ((1 << 52) - 1)) | (1 << 52));
            let mut count = signed * digits(bit_period);
            if delay != 0.0 {
                let offset = digits(delay) << shift;
                count += if delay < 0.0 { -offset } else { offset };
            }
            return count as Value * Value::from_bits((exponent - 52) << 52);
        }
        let at = signed as Value;
        let ticks = (signed - at as i128) as Value;
        if ticks == 0.0 {
            return bit_period.mul_add(at, delay);
        }
        // Round once. Adding the omitted ticks to a rounded FMA can send
        // successive starts backwards by a clock tick at a large index.
        rspice_veriloga_runtime::arithmetic::sum_products(
            [(bit_period, at), (bit_period, ticks), (delay, 1.0)].into_iter(),
        )
        .unwrap_or_else(|_| Value::INFINITY.copysign(at))
    }

    /// When edge `index` starts, its jitter included.
    #[must_use]
    #[inline]
    pub fn edge_time(&self, index: u64) -> Value {
        let ideal = self.ideal_edge_time(index);
        if self.ideal {
            return ideal;
        }
        ideal + self.jitter.periodic_at(ideal) + self.jitter.random_at(index, self.random_limit)
    }

    /// The last edge reached at `time` (`0` before the first), where `left`
    /// leaves out an edge at exactly `time`.
    #[inline]
    fn latest_edge(&self, time: Value, left: bool) -> u64 {
        self.latest_corner(time, left, 0.0)
    }

    // Compare on the same clock as the emitted ramp end. Subtracting
    // the duration first is useful only as an estimate near a boundary.
    #[inline]
    fn latest_corner(&self, time: Value, left: bool, duration: Value) -> u64 {
        let reached = |index: u64| {
            index == 0 || {
                let edge = self.edge_time(index) + duration;
                edge < time || (edge == time && !left)
            }
        };
        let time = time - duration;
        let warped = if self.ideal {
            time
        } else {
            time - self.jitter.periodic_at(time)
        };
        let estimate = (warped - self.timing.delay) / self.timing.bit_period;
        let mut index = if self.memo.clock_origin == 0 {
            estimate as u64
        } else {
            (estimate + self.memo.clock_origin as Value) as u64
        };
        if index > 0 && !reached(index) {
            index -= 1;
            if !reached(index) {
                return Self::last_reached(0, index - 1, reached);
            }
        } else if index < u64::MAX && reached(index + 1) {
            index += 1;
            if index < u64::MAX && reached(index + 1) {
                return Self::last_reached(index + 1, u64::MAX, reached);
            }
        }
        index
    }

    // A slow periodic jitter can move a large number of bits. The
    // validated edge ordering bounds the search even far from the estimate.
    #[cold]
    fn last_reached(mut first: u64, mut last: u64, reached: impl Fn(u64) -> bool) -> u64 {
        while first < last {
            let middle = first + (last - first).div_ceil(2);
            if reached(middle) {
                first = middle;
            } else {
                last = middle - 1;
            }
        }
        first
    }

    /// Value and slope at `time`; `left` asks for the limit from the left.
    #[must_use]
    pub fn value_and_slope(&self, time: Value, left: bool) -> (Value, Value) {
        if self.needs_replay(time) {
            return self.replay().value_and_slope(time, left);
        }
        let latest = self.latest_edge(time, left);
        if latest == 0 {
            return (self.level(self.bit(0)), 0.0);
        }
        let longest = self.timing.rise.max(self.timing.fall);
        if longest > self.timing.bit_period
            && (time.abs() * Value::EPSILON >= self.timing.bit_period
                || longest > Value::MAX / DIRECT_BITS as Value
                || (longest > self.timing.bit_period * DIRECT_BITS as Value
                    && time >= self.edge_time(DIRECT_BITS + 1)))
        {
            return self.many_ramps(time, left, latest);
        }
        let mut start = latest.saturating_sub(63);
        let mut bits = self.register.bits_from(&self.memo, start);
        let mut bit = |index: u64| {
            if index < start {
                start = index.saturating_sub(63);
                bits = self.register.bits_from(&self.memo, start);
            }
            bits >> (index - start) & 1 == 1
        };
        let mut current = bit(latest);
        let (mut rises, mut falls) = (0_u64, 0_u64);
        let (mut rise_left, mut fall_left) = (0.0, 0.0);
        let (mut active, mut rising, mut elapsed) = (0_u64, false, 0.0);
        let mut index = latest;
        while index >= 1 {
            let edge = self.edge_time(index);
            // Earlier ramps have also finished. Avoid reading another
            // bit window for the common case of a settled level.
            if edge + longest < time || (!left && edge + longest == time) {
                break;
            }
            let (now, before) = (bit(index), bit(index - 1));
            if now != before {
                let duration = if now {
                    self.timing.rise
                } else {
                    self.timing.fall
                };
                let end = edge + duration;
                if time < end || (left && time == end) {
                    rises += u64::from(now);
                    falls += u64::from(!now);
                    // Both limits use exactly the same unfinished ramps
                    // for the voltage. A corner adds only its side's slope.
                    if time == edge {
                        current = before;
                    } else if time < end {
                        active += 1;
                        rising = now;
                        elapsed = (time - edge).min(duration);
                        if now {
                            rise_left += duration - elapsed;
                        } else {
                            fall_left += duration - elapsed;
                        }
                    }
                }
            }
            index -= 1;
        }
        if rises + falls == 0 {
            return (self.level(current), 0.0);
        }
        let (from_low, from_high) = if active == 1 {
            // A short opposite edge can finish before this one does,
            // holding the sum at the newer level until this ramp ends.
            if rising != current {
                return (self.level(current), 0.0);
            }
            let duration = if rising {
                self.timing.rise
            } else {
                self.timing.fall
            };
            let progress = elapsed / duration;
            let remaining = (duration - elapsed) / duration;
            if rising {
                (progress, remaining)
            } else {
                (remaining, progress)
            }
        } else {
            // Divide each total once to retain exact rail crossings.
            let delta = fall_left / self.timing.fall - rise_left / self.timing.rise;
            if current {
                (1.0 + delta, -delta)
            } else {
                (delta, 1.0 - delta)
            }
        };
        self.ramp_output([from_low, from_high], [falls, rises], left)
    }

    fn ramp_output(
        &self,
        [from_low, from_high]: [Value; 2],
        [falls, rises]: [u64; 2],
        left: bool,
    ) -> (Value, Value) {
        let evaluate = |low: Value, high: Value| {
            let span = high - low;
            let (rate, slope) = if rises + falls == 1 {
                if rises == 1 {
                    (1.0, span / self.timing.rise)
                } else {
                    (-1.0, -span / self.timing.fall)
                }
            } else {
                // Preserve the one unmatched ramp in a large group of
                // almost equal rise and fall rates.
                let relative =
                    (self.timing.fall - self.timing.rise) / self.timing.rise.max(self.timing.fall);
                let rate = if relative.abs() < 0.25 {
                    let paired = rises.min(falls);
                    (rises - paired) as Value / self.timing.rise
                        - (falls - paired) as Value / self.timing.fall
                        + paired as Value * relative / self.timing.rise.min(self.timing.fall)
                } else {
                    rises as Value / self.timing.rise - falls as Value / self.timing.fall
                };
                (rate, span * rate)
            };
            // At a crossing only the side outside the rails is flat.
            let direction = if left { -rate } else { rate };
            if from_low < 0.0 || (from_low == 0.0 && direction <= 0.0) {
                return (low, 0.0);
            }
            if from_high < 0.0 || (from_high == 0.0 && direction >= 0.0) {
                return (high, 0.0);
            }
            let value = if from_low <= from_high {
                low + span * from_low
            } else {
                high - span * from_high
            };
            (value, slope)
        };
        if (self.high - self.low).is_finite() {
            evaluate(self.low, self.high)
        } else {
            // Opposite finite levels can span more than f64::MAX even
            // when both the interpolated voltage and slope are finite.
            let (value, slope) = evaluate(0.5 * self.low, 0.5 * self.high);
            (2.0 * value, 2.0 * slope)
        }
    }

    // Reserve room on the clock for both the active ramps and the run.
    // Only an ideal clock can discard whole periods of bit history.
    #[inline]
    fn needs_replay(&self, time: Value) -> bool {
        let period = self.timing.bit_period;
        self.timing.delay < 0.0
            && self.ideal
            && time >= 0.0
            && -self.timing.delay > period * (1_u64 << 63) as Value
            && self.timing.rise.max(self.timing.fall) < period * (1_u64 << 62) as Value
    }

    #[cold]
    fn replay(&self) -> Self {
        let period = self.timing.bit_period;
        let count = self.sequence_period();
        // Divide the advance by one bit period exactly, keeping only the
        // phase within the sequence. Scaling by powers of two bounds this
        // by the binary64 exponent range, even if the quotient overflows.
        let mut remainder = -self.timing.delay;
        let mut power = period;
        while power <= remainder * 0.5 {
            power *= 2.0;
        }
        let mut phase = 0_u64;
        loop {
            phase *= 2;
            if remainder >= power {
                remainder -= power;
                phase += 1;
            }
            phase %= count;
            if power == period {
                break;
            }
            power *= 0.5;
        }
        // Keep enough prior bits to include any unfinished ramps. Store
        // their integer offset separately so it cannot round away the
        // fractional part of the clock near time zero.
        let keep = (self.timing.rise.max(self.timing.fall) / period).ceil() as u64 + 1;
        let mut local = self.clone();
        let _ = local.memo.period.set(count);
        local.memo.clock_origin = keep + (phase + count - keep % count) % count;
        local.timing.delay = -remainder;
        local
    }

    /// Both corners of every ramp starting by `stop`, in edge order.
    pub fn edges_until(&self, stop: Value) -> impl Iterator<Item = Value> + '_ {
        let last = if self.is_constant() {
            0
        } else {
            self.latest_edge(stop, false)
        };
        self.ramp_times(0, last)
    }

    /// Only corners in this inclusive window, including ends of ramps
    /// started before it. Jump across expired bits and gaps between the
    /// three possible windows of contributing starts.
    #[doc(hidden)]
    pub fn edges_between(&self, from: Value, stop: Value) -> impl Iterator<Item = Value> + '_ {
        let PrbsTiming { rise, fall, .. } = self.timing;
        let mut previous = 0;
        let enabled = from <= stop && !self.is_constant();
        let scale = from.abs().max(stop.abs()).max(rise).max(fall);
        let compressed = enabled
            && (self.needs_replay(from) || scale * Value::EPSILON >= self.timing.bit_period);
        let active = enabled && !compressed;
        [rise.max(fall), rise.min(fall), 0.0]
            .into_iter()
            .filter_map(move |duration| {
                if !active {
                    return None;
                }
                let last = self.latest_corner(stop, false, duration);
                if last <= previous {
                    return None;
                }
                let before = previous.max(self.latest_corner(from, true, duration));
                previous = last;
                (before < last).then_some((before, last))
            })
            .flat_map(move |(before, last)| self.ramp_times(before, last))
            .filter(move |&edge| edge >= from && edge <= stop)
            .chain(self.compressed_corners(from, stop, compressed))
    }

    // When many adjacent indices share a binary64 clock, seek past
    // that whole group. Starts and the two possible ends can collapse
    // independently, so each stream needs its own cursor.
    fn compressed_corners(
        &self,
        from: Value,
        stop: Value,
        enabled: bool,
    ) -> impl Iterator<Item = Value> + '_ {
        [
            (0.0, None),
            (self.timing.rise, Some(true)),
            (self.timing.fall, Some(false)),
        ]
        .into_iter()
        .flat_map(move |(duration, target)| {
            let replay = (enabled && self.needs_replay(from)).then(|| Box::new(self.replay()));
            let source = replay.as_deref().unwrap_or(self);
            let (mut before, last) = if enabled {
                (
                    source.latest_corner(from, true, duration),
                    source.latest_corner(stop, false, duration),
                )
            } else {
                (0, 0)
            };
            std::iter::from_fn(move || {
                if before >= last {
                    return None;
                }
                let source = replay.as_deref().unwrap_or(self);
                let (index, _, _) = source
                    .bit_pairs(before, last)
                    .find(|&(_, prior, now)| prior != now && target.is_none_or(|bit| bit == now))?;
                let clock = source.edge_time(index) + duration;
                before = source.latest_corner(clock, false, duration).max(index);
                Some(clock)
            })
        })
    }

    fn ramp_times(&self, mut index: u64, last: u64) -> impl Iterator<Item = Value> + '_ {
        let mut bits = self.register.bits_starting_at(index);
        let mut before = bits.next().unwrap_or(false);
        std::iter::from_fn(move || {
            while index < last {
                index += 1;
                let now = bits.next().unwrap_or(false);
                if now == before {
                    continue;
                }
                before = now;
                let edge = self.edge_time(index);
                let duration = if now {
                    self.timing.rise
                } else {
                    self.timing.fall
                };
                return Some([edge, edge + duration]);
            }
            None
        })
        .flatten()
    }

    /// Whether the source never leaves its first level.
    #[must_use]
    pub fn is_constant(&self) -> bool {
        self.low == self.high || self.first_change().is_none()
    }

    /// The index of the first edge whose bit differs from the one before.
    /// A sequence that has not changed within twice the register length
    /// holds an all-ones register that feeds back a one, and never will.
    fn first_change(&self) -> Option<u64> {
        let mut bits = self.register.bits();
        let first = bits.next()?;
        let horizon = 2 * u64::from(self.register.length()) + 1;
        (1..=horizon)
            .zip(bits)
            .find(|&(_, bit)| bit != first)
            .map(|(index, _)| index)
    }

    /// When the source first leaves its starting level, or `None` if it
    /// never does.
    #[must_use]
    pub fn first_ramp(&self) -> Option<Value> {
        if self.low == self.high {
            return None;
        }
        self.first_change().map(|index| self.edge_time(index))
    }

    /// How many bits the sequence takes to repeat.
    #[must_use]
    pub fn sequence_period(&self) -> u64 {
        *self.memo.period.get_or_init(|| self.register.period())
    }

    /// The periods the source repeats with, and when it starts repeating,
    /// or `None` if random jitter means it never repeats.
    #[must_use]
    pub fn repeats(&self) -> Option<(Vec<Value>, Value)> {
        if self.jitter.is_random() {
            return None;
        }
        let mut periods = vec![self.sequence_period() as Value * self.timing.bit_period];
        periods.extend(self.jitter.tone_periods());
        let longest = self.timing.rise.max(self.timing.fall);
        // Bit 0 has no edge before it; a repeat of it does.
        let from = self.timing.delay + self.timing.bit_period + longest + self.reach;
        Some((periods, from))
    }
}

impl super::SourceSpec {
    /// The pseudo-random bit sequence this source plays, if it plays one.
    #[must_use]
    pub fn prbs(&self) -> Option<&Prbs> {
        match self {
            Self::Prbs(prbs) => Some(prbs),
            Self::Distortion { inner, .. }
            | Self::RfPort { inner, .. }
            | Self::DcTransient {
                transient: inner, ..
            }
            | Self::AcTransient {
                transient: inner, ..
            }
            | Self::DcAcTransient {
                transient: inner, ..
            } => inner.prbs(),
            _ => None,
        }
    }
}
