//! The repeating `EXP` source: `EXP(V1 V2 TD1 TAU1 TD2 TAU2 PERIOD [N [BURST]])`.
//!
//! QSPICE and LTspice both read values past SPICE's six and mean different
//! things by them, so a deck says which it was written for (`.options
//! rspice_exp_repeat=`, QSPICE's reading by default):
//!
//! - QSPICE counts `TD2` from `TD1` and picks each repeated pulse up on the
//!   first pulse's curve, at the level that pulse had reached when the repeat
//!   began, so a train that overlaps its own tail jumps at each repeat.
//! - LTspice keeps SPICE's absolute `TD2` and adds each pulse to the tails of
//!   the ones before it.

use crate::Value;

/// Past this many time constants an exponential has settled to within 1e-18.
const SETTLED_TIME_CONSTANTS: Value = 41.5;

/// Whose meaning a repeating `EXP` carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ExpTrainDialect {
    #[default]
    Qspice,
    Ltspice,
}

/// A repeating `EXP` waveform. [`ExpTrain::new`] settles what its values mean.
#[derive(Debug, Clone)]
pub struct ExpTrain {
    pub v1: Value,
    pub v2: Value,
    pub td1: Value,
    pub tau1: Value,
    pub td2: Value,
    pub tau2: Value,
    /// Spacing of the pulses in a train.
    pub period: Value,
    /// Pulses per train, never zero; `None` repeats for ever.
    pulses: Option<u64>,
    /// Spacing of the trains.
    burst: Option<Value>,
    dialect: ExpTrainDialect,
    /// How far along the first pulse's curve a repeated pulse starts, and
    /// how much further the first pulse of a later train does (QSPICE).
    pulse_shift: Value,
    burst_shift: Value,
}

impl ExpTrain {
    /// `timing` is `[TD1, TAU1, TD2, TAU2, PERIOD]`. A count or spacing that
    /// repeats nothing leaves a single pulse, as the simulator named does;
    /// what QSPICE refuses or answers with NaN for is refused here by name.
    pub(crate) fn new(
        dialect: ExpTrainDialect,
        [v1, v2]: [Value; 2],
        [td1, tau1, td2, tau2, period]: [Value; 5],
        pulses: Option<u64>,
        burst: Option<Value>,
    ) -> Result<Self, String> {
        let mut train = Self {
            v1,
            v2,
            td1,
            tau1,
            td2,
            tau2,
            period,
            pulses,
            burst: burst.filter(|burst| *burst > 0.0),
            dialect,
            pulse_shift: 0.0,
            burst_shift: 0.0,
        };
        match dialect {
            ExpTrainDialect::Qspice => train.settle_qspice()?,
            ExpTrainDialect::Ltspice => train.settle_ltspice(),
        }
        Ok(train)
    }

    fn settle_ltspice(&mut self) {
        if self.period <= 0.0 || self.pulses == Some(0) {
            self.period = 0.0;
            self.pulses = Some(1);
            self.burst = None;
        }
    }

    fn settle_qspice(&mut self) -> Result<(), String> {
        if self.tau1 <= 0.0 || self.tau2 <= 0.0 {
            return Err("EXP: a repeating pulse needs positive TAU1 and TAU2".to_owned());
        }
        if self.period <= 0.0 || self.period < self.td2 {
            return Err("EXP: the repeat delay TD3 must be positive and at least TD2".to_owned());
        }
        self.pulses = self.pulses.filter(|pulses| *pulses > 0);
        if let Some(burst) = self.burst {
            let Some(pulses) = self.pulses else {
                return Err("EXP: TPERIOD repeats a counted train, so it needs N1".to_owned());
            };
            if (pulses - 1) as Value * self.period >= burst {
                return Err("EXP: all N1 pulses must start within TPERIOD".to_owned());
            }
        }
        self.pulse_shift = self.shift_to_level(self.period);
        if let (Some(burst), Some(pulses)) = (self.burst, self.pulses) {
            let elapsed = burst - (pulses - 1) as Value * self.period;
            self.burst_shift = self.shift_to_level(elapsed + self.pulse_shift);
        }
        if !(self.pulse_shift.is_finite() && self.burst_shift.is_finite()) {
            return Err(
                "EXP: the pulse reaches V2 where a repeat begins, leaving it \
                        no level to resume from"
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// Where on the rise a pulse reaches the level the first pulse had `s`
    /// after it began. QSPICE applies the fall term here at any `s`, even
    /// ahead of `TD2`, unlike on the curve itself.
    fn shift_to_level(&self, s: Value) -> Value {
        let rise = -(-s / self.tau1).exp_m1();
        let fall = -(-(s - self.td2) / self.tau2).exp_m1();
        -self.tau1 * (1.0 - (rise - fall)).ln()
    }

    /// The earliest time this source can differ from `V1`.
    #[doc(hidden)]
    pub fn first_edge(&self) -> Value {
        match self.dialect {
            ExpTrainDialect::Qspice => self.td1,
            ExpTrainDialect::Ltspice => self.td1.min(self.td2),
        }
    }

    /// Scale the levels, as a source multiplier does.
    pub(crate) fn scale_levels(&mut self, factor: Value) {
        self.v1 *= factor;
        self.v2 *= factor;
    }

    /// Value and slope at `time`; `left` asks for the limit from the left.
    #[doc(hidden)]
    pub fn value_and_slope(&self, time: Value, left: bool) -> (Value, Value) {
        if let Some(active) = self.advanced_playback(time) {
            return active.playback_value_and_slope(time, left);
        }
        self.playback_value_and_slope(time, left)
    }

    fn playback_value_and_slope(&self, time: Value, left: bool) -> (Value, Value) {
        let (shape, slope) = match self.dialect {
            ExpTrainDialect::Qspice => self.qspice_shape(time, left),
            ExpTrainDialect::Ltspice => self.ltspice_shape(time, left),
        };
        let span = self.v2 - self.v1;
        (self.v1 + span * shape, span * slope)
    }

    fn repeat_shift(&self, train: u64, index: u64) -> Value {
        let pulse = if index >= 1 { self.pulse_shift } else { 0.0 };
        let burst = if train >= 1 { self.burst_shift } else { 0.0 };
        pulse + burst
    }

    // Reduce only whole cycles before t=0. Keep two earlier cycles for
    // QSPICE's first-pulse distinction and incoming limit, and every
    // unsettled tail in LTspice's additive waveform.
    fn advanced_playback(&self, from: Value) -> Option<Self> {
        let spacing = self.burst.unwrap_or(self.period);
        let additive = self.dialect == ExpTrainDialect::Ltspice;
        let last = if additive {
            self.td1.max(self.td2)
        } else {
            self.td1
        };
        if spacing <= 0.0 || last >= -2.0 * spacing || from < -spacing {
            return None;
        }
        // Keep the zero seam exact when an authored absolute delay is an
        // integral number of periods. At enormous indices the rounded
        // product ceases to distinguish a true seam from a partial cycle.
        let whole = |origin: Value| {
            let cycles = -origin / spacing;
            cycles < 0.125 / Value::EPSILON && spacing * cycles.round() == -origin
        };
        let first = self.first_edge();
        let origin = if whole(first) { first } else { last };
        let keep = if additive {
            let span = if self.burst.is_some() {
                (self.pulses? - 1) as Value * self.period
            } else {
                0.0
            };
            let tail = SETTLED_TIME_CONSTANTS * self.tau1.max(self.tau2).max(0.0);
            ((last - origin + span + tail) / spacing).ceil().max(2.0)
        } else {
            2.0
        };
        let cycles = -origin / spacing;
        let aligned = whole(origin);
        let skip = if aligned {
            cycles.round()
        } else {
            cycles.floor()
        } - keep;
        if skip < 1.0 || !keep.is_finite() {
            return None;
        }
        let mut local = self.clone();
        if self.burst.is_none()
            && let Some(count) = self.pulses
        {
            if skip as u64 >= count {
                return None;
            }
            local.pulses = Some(count - skip as u64);
        }
        let anchor = -keep * spacing + if aligned { 0.0 } else { origin % spacing };
        local.td1 = anchor + (self.td1 - origin);
        if additive {
            local.td2 = anchor + (self.td2 - origin);
        }
        Some(local)
    }

    fn qspice_shape(&self, time: Value, left: bool) -> (Value, Value) {
        if time < self.td1 || (left && time == self.td1) {
            return (0.0, 0.0);
        }
        let (train, index, start) = self.qspice_pulse(time, left);
        self.qspice_curve(time, start, self.repeat_shift(train, index), left)
    }

    fn qspice_pulse(&self, time: Value, left: bool) -> (u64, u64, Value) {
        let train = self
            .burst
            .map_or(0, |burst| latest_index(time, self.td1, burst, left));
        let train_start = self.td1 + train as Value * self.burst.unwrap_or(0.0);
        let mut index = latest_index(time, train_start, self.period, left);
        if let Some(pulses) = self.pulses {
            index = index.min(pulses - 1);
        }
        (train, index, train_start + index as Value * self.period)
    }

    fn qspice_onsets(&self, start: Value, shift: Value) -> [Value; 2] {
        [start - shift, start + self.td2 - shift]
    }

    /// The first pulse's curve. A repeat that picks up below `V1`, on a tail
    /// that undershot, holds `V1` until its shifted time reaches zero.
    fn qspice_curve(&self, time: Value, start: Value, shift: Value, left: bool) -> (Value, Value) {
        let [rise, fall] = self.qspice_onsets(start, shift);
        if time < rise || (left && time == rise) {
            return (0.0, 0.0);
        }
        // Choose the side on the same absolute clock used for breakpoints.
        // Reconstructing local time can put an exact corner on either side.
        let s = if time == rise {
            0.0
        } else if time == fall {
            self.td2
        } else {
            (time - start + shift).max(0.0)
        };
        let mut value = -(-s / self.tau1).exp_m1();
        let mut slope = (-s / self.tau1).exp() / self.tau1;
        if time > fall || (!left && time == fall) {
            let decay = -(s - self.td2).max(0.0) / self.tau2;
            value += decay.exp_m1();
            slope -= decay.exp() / self.tau2;
        }
        (value, slope)
    }

    fn ltspice_shape(&self, time: Value, left: bool) -> (Value, Value) {
        let (mut shape, mut slope) = (0.0, 0.0);
        self.visit_ltspice_pulses(time, |start| {
            let (rise, rise_slope, rise_settled) =
                onset(time - (self.td1 + start), self.tau1, left);
            let (fall, fall_slope, fall_settled) =
                onset(time - (self.td2 + start), self.tau2, left);
            shape += rise - fall;
            slope += rise_slope - fall_slope;
            rise_settled && fall_settled
        });
        (shape, slope)
    }

    /// Newest first within each train. A true result means that no
    /// older pulse can change the answer.
    fn visit_ltspice_pulses(&self, time: Value, mut done: impl FnMut(Value) -> bool) {
        let first = self.first_edge();
        let spacing = self.burst.unwrap_or(0.0);
        let latest_train = self
            .burst
            .map_or(0, |burst| latest_index(time, first, burst, false));
        let trains_are_disjoint = self
            .pulses
            .is_some_and(|pulses| pulses as Value * self.period <= spacing);
        'trains: for train in (0..=latest_train).rev() {
            let train_start = train as Value * spacing;
            let mut latest = latest_offset_index(time, first, train_start, self.period, false);
            if let Some(pulses) = self.pulses {
                latest = latest.min(pulses - 1);
            }
            for index in (0..=latest).rev() {
                let start = train_start + index as Value * self.period;
                if done(start) {
                    if index == latest && trains_are_disjoint {
                        break 'trains;
                    }
                    break;
                }
            }
        }
    }

    /// Most recent rise and fall clocks controlling the active tails.
    /// A QSPICE repeat replaces the old curve. LTspice superposes the
    /// tails, so the newest rise and fall can belong to different pulses.
    #[doc(hidden)]
    pub fn recent_edges(&self, time: Value) -> [Option<Value>; 2] {
        if let Some(active) = self.advanced_playback(time) {
            return active.recent_playback_edges(time);
        }
        self.recent_playback_edges(time)
    }

    fn recent_playback_edges(&self, time: Value) -> [Option<Value>; 2] {
        if time < self.first_edge() {
            return [None; 2];
        }
        match self.dialect {
            ExpTrainDialect::Qspice => {
                let (train, index, start) = self.qspice_pulse(time, false);
                let [rise, fall] = self.qspice_onsets(start, self.repeat_shift(train, index));
                [rise.max(start), fall.max(start).max(rise)].map(|t| (t <= time).then_some(t))
            }
            ExpTrainDialect::Ltspice => {
                let mut recent: [Option<Value>; 2] = [None; 2];
                self.visit_ltspice_pulses(time, |start| {
                    for (latest, td) in recent.iter_mut().zip([self.td1, self.td2]) {
                        let edge = td + start;
                        if edge <= time && latest.is_none_or(|t| t < edge) {
                            *latest = Some(edge);
                        }
                    }
                    time >= self.td1 + start && time >= self.td2 + start
                });
                recent
            }
        }
    }

    /// Every rise and fall edge up to `stop`, in pulse order.
    pub fn edges_until(&self, stop: Value) -> impl Iterator<Item = Value> + '_ {
        self.edges_between(self.first_edge(), stop)
    }

    /// Lower bound for budgeting clocks before iterating a large schedule.
    /// Count either the burst starts or one pulse sequence, never both:
    /// trains can overlap and their starts can coincide.
    #[doc(hidden)]
    pub fn complete_cycles_between(&self, from: Value, stop: Value) -> Value {
        if self.period <= 0.0 || stop <= from {
            return 0.0;
        }
        let starts = |origin: Value| {
            let pulses = |start: Value| {
                let end = self.pulses.map_or(stop, |count| {
                    stop.min(start + (count - 1) as Value * self.period)
                });
                (end - start.max(from)).max(0.0) / self.period
            };
            let Some(burst) = self.burst else {
                return pulses(origin);
            };
            let current = origin + ((from - origin) / burst).floor().max(0.0) * burst;
            let trains = (stop - origin.max(from)).max(0.0) / burst;
            trains.max(pulses(current)).max(pulses(current + burst))
        };
        let rises = starts(self.td1);
        match self.dialect {
            ExpTrainDialect::Qspice => rises,
            ExpTrainDialect::Ltspice => rises.max(starts(self.td2)),
        }
    }

    /// Physical events in an inclusive window, without visiting expired
    /// trains or scanning between widely separated rising and falling edges.
    pub fn edges_between(&self, from: Value, stop: Value) -> impl Iterator<Item = Value> + '_ {
        let advanced = self.advanced_playback(from);
        let active = advanced.as_ref().unwrap_or(self);
        let spacing = active.burst.unwrap_or(0.0);
        let period = active.period;
        let count = active.pulses.unwrap_or(u64::MAX);
        let (origins, tail) = if active.dialect == ExpTrainDialect::Ltspice {
            let tail = active
                .pulses
                .map_or(Value::INFINITY, |p| (p - 1) as Value * period);
            (
                [active.td1.max(active.td2), active.td1.min(active.td2)],
                tail,
            )
        } else {
            ([active.td1; 2], 0.0)
        };
        let trains = if spacing > 0.0 { u64::MAX } else { 1 };
        window_indices(origins, spacing, tail, trains, from, stop)
            .flat_map(move |train| {
                let train_offset = train as Value * spacing;
                window_indices(
                    origins.map(|edge| edge + train_offset),
                    period,
                    0.0,
                    count,
                    from,
                    stop,
                )
                .map(move |index| (train, index))
            })
            .flat_map(move |(train, index)| {
                advanced
                    .as_ref()
                    .unwrap_or(self)
                    .pulse_corners(train, index)
                    .into_iter()
                    .flatten()
            })
            .filter(move |&edge| edge >= from && edge <= stop)
    }

    fn pulse_corners(&self, train: u64, index: u64) -> [Option<Value>; 3] {
        let [start, fall] = self.pulse_edges(train, index);
        if self.dialect == ExpTrainDialect::Ltspice {
            return [Some(start), None, Some(fall)];
        }
        let shift = self.repeat_shift(train, index);
        let [rise, _] = self.qspice_onsets(start, shift);
        // A replacement supersedes any remaining edges of the old pulse.
        let next = if self.pulses.is_none_or(|count| index < count - 1) {
            let origin = self.td1 + train as Value * self.burst.unwrap_or(0.0);
            origin + (index as Value + 1.0) * self.period
        } else {
            self.burst.map_or(Value::INFINITY, |spacing| {
                self.td1 + (train as Value + 1.0) * spacing
            })
        };
        [
            Some(start),
            (rise > start && rise < fall && rise < next).then_some(rise),
            (fall < next).then_some(fall),
        ]
    }

    fn pulse_edges(&self, train: u64, index: u64) -> [Value; 2] {
        let train_offset = train as Value * self.burst.unwrap_or(0.0);
        match self.dialect {
            ExpTrainDialect::Qspice => {
                let start = self.td1 + train_offset + index as Value * self.period;
                let [rise, fall] = self.qspice_onsets(start, self.repeat_shift(train, index));
                [start, fall.max(start).max(rise)]
            }
            ExpTrainDialect::Ltspice => {
                let offset = train_offset + index as Value * self.period;
                [self.td1 + offset, self.td2 + offset]
            }
        }
    }
}

/// Index windows for later and earlier onsets, in that order. Their union
/// stays in pulse order even when the two spans overlap. Keep one neighbour
/// for endpoint rounding and the last bounded pulse for its shifted tail.
fn window_indices(
    origins: [Value; 2],
    spacing: Value,
    tail: Value,
    count: u64,
    from: Value,
    stop: Value,
) -> impl Iterator<Item = u64> {
    let range = |start: Value| {
        if from > stop || start > stop {
            return 0..0;
        }
        let first = latest_index(from, start + tail, spacing, false)
            .saturating_sub(1)
            .min(count - 1);
        let end = latest_index(stop, start, spacing, false)
            .saturating_add(2)
            .min(count);
        first..end
    };
    let [early, late] = origins.map(range);
    let next = early.end.max(late.start);
    early.chain(next..late.end)
}

/// Value, slope and whether settled, `x` after one exponential onset.
fn onset(x: Value, tau: Value, left: bool) -> (Value, Value, bool) {
    if x < 0.0 || (x == 0.0 && left) {
        return (0.0, 0.0, false);
    }
    if tau <= 0.0 {
        return (1.0, 0.0, true);
    }
    let ratio = -x / tau;
    (
        -ratio.exp_m1(),
        ratio.exp() / tau,
        -ratio > SETTLED_TIME_CONSTANTS,
    )
}

/// The last index whose start `base + index * period` has been reached at
/// `time`. The division can round across a boundary, so the answer is settled
/// on the same sum the breakpoints land on.
fn latest_index(time: Value, base: Value, period: Value, left: bool) -> u64 {
    latest_offset_index(time, base, 0.0, period, left)
}

// LTspice adds both offsets before applying the absolute TD1 or TD2.
// Regrouping the sum can delay a published corner by one clock tick.
fn latest_offset_index(time: Value, base: Value, offset: Value, period: Value, left: bool) -> u64 {
    if period <= 0.0 || time <= base + offset {
        return 0;
    }
    let reached = |index: u64| {
        let boundary = base + (offset + index as Value * period);
        time > boundary || (time == boundary && !left)
    };
    let index = ((time - (base + offset)) / period).floor() as u64;
    if index < u64::MAX && reached(index + 1) {
        index + 1
    } else if index > 0 && !reached(index) {
        index - 1
    } else {
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: Value = 1e-6;

    fn train(
        dialect: ExpTrainDialect,
        timing: [Value; 5],
        pulses: Option<u64>,
        burst: Option<Value>,
    ) -> Result<ExpTrain, String> {
        ExpTrain::new(
            dialect,
            [0.0, 1.0],
            timing.map(|time| time * US),
            pulses,
            burst.map(|burst| burst * US),
        )
    }

    fn qspice(timing: [Value; 5], pulses: Option<u64>, burst: Option<Value>) -> ExpTrain {
        train(ExpTrainDialect::Qspice, timing, pulses, burst).expect("QSPICE runs this source")
    }

    fn ltspice(timing: [Value; 5], pulses: Option<u64>, burst: Option<Value>) -> ExpTrain {
        train(ExpTrainDialect::Ltspice, timing, pulses, burst).expect("LTspice runs this source")
    }

    #[test]
    fn advanced_exp_trains_preserve_the_active_waveform_and_its_clocks() {
        let unit = 2.0_f64.powi(-34);
        let width = 5.0 * unit;
        for dialect in [ExpTrainDialect::Qspice, ExpTrainDialect::Ltspice] {
            for burst in [None, Some(8.0 * width)] {
                let make = |td1: Value| {
                    let td2 = match dialect {
                        ExpTrainDialect::Qspice => width,
                        // At this offset one representable tick is four units.
                        ExpTrainDialect::Ltspice => td1 + 4.0 * unit,
                    };
                    ExpTrain::new(
                        dialect,
                        [0.0, 1.0],
                        [td1, width / 4.0, td2, width / 4.0, 2.0 * width],
                        burst.map(|_| 3),
                        burst,
                    )
                    .unwrap()
                };
                let ordinary = make(-128.0 * width);
                let advanced = make(-1_310_720.0); // 2^51 periods
                let clocks =
                    |train: &ExpTrain| train.edges_between(0.0, 20.0 * width).collect::<Vec<_>>();
                let edges = clocks(&advanced);
                assert_eq!(edges, clocks(&ordinary));
                assert_eq!(edges[0], 0.0);
                for edge in edges {
                    for t in [edge.next_down(), edge, edge.next_up(), edge + unit] {
                        for left in [false, true] {
                            assert_eq!(
                                advanced.value_and_slope(t, left),
                                ordinary.value_and_slope(t, left)
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn ltspice_burst_clocks_agree_at_and_around_every_onset() {
        for (start, unit) in [(-12.0 * 1e-9, 1e-9), (-0.75, 3e-9)] {
            let train = ExpTrain::new(
                ExpTrainDialect::Ltspice,
                [0.0, 1.0],
                [start, unit / 4.0, start + unit, unit / 4.0, 2.0 * unit],
                Some(3),
                Some(8.0 * unit),
            )
            .unwrap();
            let edges = train.edges_between(0.0, 60.0 * unit).collect::<Vec<_>>();
            if start == -0.75 {
                assert_eq!(edges[0], 0.0);
            }
            for edge in edges {
                assert!(!train.recent_edges(edge.next_down()).contains(&Some(edge)));
                assert!(train.recent_edges(edge).contains(&Some(edge)));
                assert!(train.recent_edges(edge.next_up()).contains(&Some(edge)));
            }
        }
    }

    fn assert_samples(train: &ExpTrain, samples: &[(Value, Value)]) {
        for &(time, expected) in samples {
            let value = train.value_and_slope(time * US, false).0;
            assert!(
                (value - expected).abs() < 5e-5,
                "{time} us: {value} vs {expected}"
            );
        }
    }

    // QSPICE64 build Oct 27 2026: a repeat jumps down to where the first pulse
    // stood, from the end of the pulse before it.
    #[test]
    fn a_repeat_resumes_on_the_first_pulse_curve_and_jumps() {
        let train = qspice([1.0, 1.0, 5.0, 2.0, 7.0], None, None);
        assert_samples(
            &train,
            &[(14.9, 0.307066), (14.99, 0.293581), (15.01, 0.373266)],
        );
        let repeat = train.edges_until(30.0 * US).nth(4).expect("third pulse");
        let left = train.value_and_slope(repeat, true).0;
        assert!((left - 0.292120).abs() < 5e-5, "{left}");
        let right = train.value_and_slope(repeat, false).0;
        assert!((right - 0.366968).abs() < 5e-5, "{right}");
    }

    // QSPICE64 build Oct 27 2026: a tail that undershot leaves the repeat at
    // V1 for a while.
    #[test]
    fn a_repeat_from_an_undershoot_holds_v1_first() {
        let train = qspice([1.0, 10.0, 5.0, 1.0, 20.0], None, None);
        assert_samples(
            &train,
            &[
                (10.0, -0.388254),
                (21.5, 0.0),
                (22.0, 0.0),
                (23.0, 0.070466),
                (25.0, 0.238962),
            ],
        );
    }

    #[test]
    fn shifted_recovery_and_fall_have_distinct_incoming_and_outgoing_slopes() {
        let train = qspice([1., 10., 5., 1., 20.], None, None);
        let clocks = train.edges_until(42. * US).collect::<Vec<_>>();
        assert_eq!(clocks.len(), 6, "{clocks:?}");
        let recovery = clocks[3];
        assert!((recovery / US - 22.269277416050663).abs() < 1e-12);
        assert_eq!(train.recent_edges(recovery.next_down()), [None, None]);
        assert_eq!(train.recent_edges(recovery), [Some(recovery), None]);
        assert_eq!(train.value_and_slope(recovery, true), (0., 0.));
        assert_eq!(
            train.value_and_slope(recovery, false),
            (0., 1. / train.tau1)
        );
        for fall in [clocks[1], clocks[4]] {
            let (value, before) = train.value_and_slope(fall, true);
            let (other, after) = train.value_and_slope(fall, false);
            assert_eq!(value, other);
            assert!((before * US - (-0.5_f64).exp() / 10.).abs() < 1e-14);
            assert!(((before - after) * US - 1.).abs() < 1e-14);
        }
    }

    // QSPICE64 build Oct 27 2026: the level a later train resumes from is
    // read one repeat shift past the end of the last pulse, with the fall term
    // applied even ahead of TD2.
    #[test]
    fn a_later_train_resumes_from_the_shifted_end_level() {
        let one_pulse = qspice([1.0, 1.0, 5.0, 20.0, 7.0], Some(1), Some(20.0));
        assert_samples(
            &one_pulse,
            &[(21.01, 0.425925), (22.0, 0.786687), (24.0, 0.971131)],
        );
        let early_fall = qspice([1.0, 1.0, 3.0, 20.0, 7.0], Some(2), Some(8.0));
        assert_samples(&early_fall, &[(9.01, 0.948470), (12.0, 0.860030)]);
    }

    // QSPICE64 build Oct 27 2026 stops on the first three and returns NaN for
    // the rest.
    #[test]
    fn a_repeat_qspice_cannot_run_is_refused() {
        for (timing, pulses, burst, why) in [
            ([1.0, 1.0, 20.0, 2.0, 7.0], None, None, "at least TD2"),
            ([1.0, 1.0, 5.0, 2.0, 0.0], None, None, "at least TD2"),
            (
                [1.0, 1.0, 5.0, 2.0, 7.0],
                Some(10),
                Some(50.0),
                "within TPERIOD",
            ),
            ([1.0, 0.0, 5.0, 2.0, 7.0], None, None, "positive TAU1"),
            ([1.0, 1.0, 5.0, 0.0, 7.0], None, None, "positive TAU1"),
            ([1.0, 1.0, 5.0, 2.0, 7.0], Some(0), Some(50.0), "needs N1"),
            ([1.0, 1.0, 5.0, 2.0, 7.0], Some(8), Some(50.0), "no level"),
        ] {
            let refusal = train(ExpTrainDialect::Qspice, timing, pulses, burst)
                .expect_err("QSPICE does not run this source");
            assert!(refusal.contains(why), "{refusal}");
        }
    }

    // LTspice 26.1.1: TD2 is absolute, so a fall scheduled ahead of its rise
    // dips below V1, once for every repeat.
    #[test]
    fn an_early_fall_dips_below_v1_at_every_repeat() {
        let train = ltspice([5.0, 1.0, 2.0, 2.0, 12.0], None, None);
        assert_samples(
            &train,
            &[
                (3.0, -0.393467),
                (5.0, -0.776870),
                (15.0, -0.392009),
                (27.0, -0.392006),
            ],
        );
        assert!((train.first_edge() - 2.0 * US).abs() < 1e-18);
    }

    // LTspice 26.1.1: no spacing leaves one pulse, whatever else the card says.
    #[test]
    fn a_zero_period_is_one_pulse_even_with_a_burst() {
        let train = ltspice([1.0, 1.0, 5.0, 2.0, 0.0], Some(3), Some(20.0));
        assert_samples(
            &train,
            &[(6.0, 0.599795), (9.0, 0.135000), (21.0, 0.000335)],
        );
    }

    #[test]
    fn recent_edges_follow_replacement_and_superposition() {
        let q = qspice([1.0, 1.0, 5.0, 2.0, 7.0], Some(3), Some(24.0));
        assert_eq!(q.recent_edges(0.0), [None, None]);
        for train in 0..3 {
            for index in 0..3 {
                let [rise, fall] = q.pulse_edges(train, index);
                assert_eq!(q.recent_edges(rise), [Some(rise), None]);
                assert_eq!(q.recent_edges(fall), [Some(rise), Some(fall)]);
            }
        }
        // The previous train's last fall is still the newest one.
        let lt = ltspice([1.0, 1.0, 5.0, 2.0, 7.0], Some(3), Some(24.0));
        assert_eq!(
            lt.recent_edges(26.0 * US),
            [Some(lt.pulse_edges(1, 0)[0]), Some(lt.pulse_edges(0, 2)[1])]
        );
    }

    #[test]
    fn a_published_edge_lands_on_the_boundary_the_waveform_compares_against() {
        let train = qspice([1.0, 1.0, 5.0, 2.0, 7.0], None, None);
        let starts: Vec<_> = train.edges_until(30.0 * US).step_by(2).collect();
        assert_eq!(starts.len(), 5);
        for &start in &starts[2..] {
            let left = train.value_and_slope(start, true).0;
            let right = train.value_and_slope(start, false).0;
            assert!(right - left > 0.07, "{start}: {left} to {right}");
        }
    }
}
