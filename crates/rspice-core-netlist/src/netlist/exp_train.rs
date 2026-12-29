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

mod derivatives;

/// Past this many time constants an exponential has settled to within 1e-18.
const SETTLED_TIME_CONSTANTS: Value = 41.5;

/// Whose meaning a repeating `EXP` carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ExpTrainDialect {
    #[default]
    Qspice,
    Ltspice,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SampleSide {
    Incoming,
    Outgoing,
    Published,
}

impl SampleSide {
    fn limit(left: bool) -> Self {
        if left { Self::Incoming } else { Self::Outgoing }
    }
}

struct QspicePhase {
    age: Value,
    falling: bool,
    quartered: bool,
}

/// A QSPICE replacement whose normalized level rounds to one has no
/// finite recovery time. It holds V1 until the next outer train, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettledRepeat {
    None,
    Pulse,
    Burst,
}

/// A repeating `EXP` waveform. [`ExpTrain::new`] settles what its values mean.
#[derive(Clone)]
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
    /// Only explicit input profiles use an advanced train's value at
    /// zero for DC. The repeat dialect alone also applies to native decks.
    pub(super) advanced_dc: bool,
    /// How far along the first pulse's curve a repeated pulse starts, and
    /// how much further the first pulse of a later train does (QSPICE).
    pulse_shift: Value,
    burst_shift: Value,
    settled: SettledRepeat,
    /// LTspice defaults that must be recomputed if a prepared circuit is
    /// reused with a different analysis. The parsed deck stays unmodified.
    automatic: Option<[bool; 3]>,
}

// Parsed specifications participate in checkpoint identities. Keep their
// representation unchanged unless their bias or timing differs.
impl std::fmt::Debug for ExpTrain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut fields = f.debug_struct("ExpTrain");
        fields
            .field("v1", &self.v1)
            .field("v2", &self.v2)
            .field("td1", &self.td1)
            .field("tau1", &self.tau1)
            .field("td2", &self.td2)
            .field("tau2", &self.tau2)
            .field("period", &self.period)
            .field("pulses", &self.pulses)
            .field("burst", &self.burst)
            .field("dialect", &self.dialect)
            .field("pulse_shift", &self.pulse_shift)
            .field("burst_shift", &self.burst_shift);
        if self.settled != SettledRepeat::None {
            fields.field("settled", &self.settled);
        }
        if self.advanced_dc {
            fields.field("advanced_dc", &true);
        }
        if let Some(automatic) = self.automatic {
            fields.field("automatic", &automatic);
        }
        fields.finish()
    }
}

/// Mean log decays in a group of pulses, with the more accurate
/// difference of the logs retained when their time constants are close.
enum DecayGroup {
    Both {
        logs: [Value; 2],
        delta: Value,
        relative: Option<Value>,
    },
    One {
        log: Value,
        tau: Value,
    },
}

/// A pulse at row j, column i has offset j * spacing + i * period.
/// Each train's last pulse starts strictly before the next train.
#[derive(Clone, Copy)]
struct PulseGrid {
    origin: Value,
    spacing: Value,
    rows: u64,
    period: Value,
    columns: u64,
}

impl PulseGrid {
    fn offset(self, row: u64, column: u64) -> Value {
        (self.origin + row as Value * self.spacing) + column as Value * self.period
    }

    #[inline]
    fn position(self, time: Value, td: Value, left: bool) -> (u64, u64) {
        let row = latest_offset_index(time, td, self.origin, self.spacing, left).min(self.rows - 1);
        let column = latest_offset_index(time, td, self.offset(row, 0), self.period, left)
            .min(self.columns - 1);
        (row, column)
    }

    #[inline]
    fn latest(self, time: Value, td: Value) -> Option<Value> {
        if time < td + self.origin {
            return None;
        }
        let (row, column) = self.position(time, td, false);
        Some(td + self.offset(row, column))
    }
}

// LTspice 26.1.1 repeats the newest pulse at the gap from the last
// counted start to the next train. When that gap is shorter than PERIOD,
// these extra copies disappear together at the next counted start.
#[derive(Clone, Copy)]
struct GapPulses {
    grid: PulseGrid,
    end: Value,
}

impl GapPulses {
    fn complete_cycles(self, from: Value, stop: Value, first: Value) -> Value {
        let start = from.max(self.grid.origin + first);
        let stop = stop.min(self.end);
        (stop - start).max(0.0) / self.grid.period
    }

    fn edges(self, clocks: [Value; 2], from: Value, stop: Value) -> impl Iterator<Item = Value> {
        let [rise, fall] = clocks;
        let origins = [rise.max(fall), rise.min(fall)].map(|td| self.grid.origin + td);
        let last = self.end.next_down().min(stop);
        window_indices(
            origins,
            self.grid.period,
            0.0,
            self.grid.columns,
            from,
            last,
        )
        .flat_map(move |index| {
            let offset = self.grid.offset(0, index);
            [Some(rise + offset), (rise != fall).then_some(fall + offset)]
                .into_iter()
                .flatten()
        })
        .filter(move |&time| time <= last)
        .chain((rise.min(fall) > 0.0).then_some(self.end))
    }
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
            burst,
            dialect,
            advanced_dc: false,
            pulse_shift: 0.0,
            burst_shift: 0.0,
            settled: SettledRepeat::None,
            automatic: None,
        };
        match dialect {
            ExpTrainDialect::Qspice => train.settle_qspice()?,
            ExpTrainDialect::Ltspice => train.settle_ltspice(),
        }
        Ok(train)
    }

    /// Whether the LTspice card uses the analysis's initial step.
    #[doc(hidden)]
    pub fn needs_initial_step(&self) -> bool {
        self.dialect == ExpTrainDialect::Ltspice
            && (self.automatic.is_some() || self.tau1 == 0.0 || self.td2 == 0.0 || self.tau2 == 0.0)
    }

    /// Resolve the automatic time constants and fall delay once on the
    /// device's copy. A zero TD2 means one initial step after TD1.
    #[doc(hidden)]
    pub fn prepare_initial_step(&mut self, step: Value) {
        if !self.needs_initial_step() {
            return;
        }
        let [rise, gap, fall] =
            *self
                .automatic
                .get_or_insert([self.tau1 == 0.0, self.td2 == 0.0, self.tau2 == 0.0]);
        if rise {
            self.tau1 = step;
        }
        if gap {
            self.td2 = self.td1 + step;
        }
        if fall {
            self.tau2 = step;
        }
    }

    fn settle_ltspice(&mut self) {
        // LTspice 26.1.1 plays only the first pulse if the next train
        // would begin at or before this one's final pulse. An explicit
        // zero burst is different from a count with no burst argument.
        let invalid_burst = self.burst.is_some_and(|burst| {
            self.pulses
                .is_none_or(|n| burst <= n.saturating_sub(1) as Value * self.period)
        });
        if self.period <= 0.0 || self.pulses == Some(0) || invalid_burst {
            self.period = 0.0;
            self.pulses = Some(1);
            self.burst = None;
        }
    }

    fn settle_qspice(&mut self) -> Result<(), String> {
        self.burst = self.burst.filter(|burst| *burst > 0.0);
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
        let Some(shift) = self.shift_to_level(self.period, 0.0)? else {
            // The first replacement returns to V1. Subsequent pulses
            // cannot change it. A later burst starts fresh.
            self.settled = SettledRepeat::Pulse;
            self.pulses = Some(self.pulses.unwrap_or(2).min(2));
            return Ok(());
        };
        self.pulse_shift = shift;
        if let (Some(burst), Some(pulses)) = (self.burst, self.pulses) {
            let elapsed = burst - (pulses - 1) as Value * self.period;
            if let Some(shift) = self.shift_to_level(elapsed, self.pulse_shift)? {
                self.burst_shift = shift;
            } else {
                self.settled = SettledRepeat::Burst;
            }
        }
        Ok(())
    }

    /// Where on the rise a pulse reaches the first curve's level at
    /// `elapsed + advance`. QSPICE includes the fall term in this
    /// calculation even ahead of `TD2`.
    fn shift_to_level(&self, elapsed: Value, advance: Value) -> Result<Option<Value>, String> {
        let s = elapsed + advance;
        let (rise_age, fall_age, scale) = if s.is_infinite() || (s - self.td2).is_infinite() {
            let quarter = elapsed * 0.25 + advance * 0.25;
            (quarter, quarter - self.td2 * 0.25, 4.0)
        } else {
            (s, s - self.td2, 1.0)
        };
        let rise = -(-rise_age / self.tau1 * scale).exp_m1();
        let fall = -(-fall_age / self.tau2 * scale).exp_m1();
        // QSPICE tests the rounded unit response, independently of V1
        // and V2. Passing the plateau still gives an invalid logarithm.
        let remaining = 1.0 - (rise - fall);
        if remaining == 0.0 {
            return Ok(None);
        }
        let shift = -self.tau1 * remaining.ln();
        if !shift.is_finite() {
            return Err(
                "EXP: the pulse reaches V2 where a repeat begins, leaving it \
                        no level to resume from"
                    .to_owned(),
            );
        }
        Ok(Some(shift))
    }

    /// Equal exponential responses cancel at every repeat. QSPICE
    /// measures the fall delay relative to the rise.
    #[doc(hidden)]
    pub fn is_constant(&self) -> bool {
        self.v1 == self.v2
            || (self.tau1 == self.tau2
                && match self.dialect {
                    ExpTrainDialect::Qspice => self.td2 == 0.0,
                    ExpTrainDialect::Ltspice => self.td2 == self.td1,
                })
    }

    /// Last uncanceled onset, if any. Only decaying tails remain after
    /// this clock, even for a repeated train whose interior steps cancel.
    #[doc(hidden)]
    pub fn last_edge(&self) -> Option<Value> {
        if self.settled == SettledRepeat::Burst {
            return Some(self.td1 + self.burst?);
        }
        if self.burst.is_some() || self.pulses.is_none() {
            return self.joins_ltspice_steps().then(|| self.first_edge());
        }
        let active = self.advanced_playback(0.0);
        let train = active.as_ref().unwrap_or(self);
        let [rise, fall] = train.pulse_edges(0, train.pulses? - 1);
        Some(rise.max(fall))
    }

    /// The earliest time this source can differ from `V1`.
    #[doc(hidden)]
    pub fn first_edge(&self) -> Value {
        match self.dialect {
            ExpTrainDialect::Qspice => self.td1,
            ExpTrainDialect::Ltspice => {
                let [rise, fall] = self.ltspice_clocks();
                rise.min(fall)
            }
        }
    }

    // LTspice 26.1.1 applies the delays to each pulse after its period
    // begins. Negative TD1 precharges the pulse, and a negative TD2 is
    // already decaying when TD1 opens it. Keep the signed delays for age.
    fn ltspice_clocks(&self) -> [Value; 2] {
        let rise = self.td1.max(0.0);
        [rise, if self.td2 < 0.0 { rise } else { self.td2 }]
    }

    // A negative delay can be much shorter than a tick at a late
    // repeat. Subtract the start clock before applying that precharge.
    #[inline]
    fn age(time: Value, offset: Value, delay: Value) -> Value {
        if delay < 0.0 {
            (time - offset) - delay
        } else {
            time - (delay + offset)
        }
    }

    /// LTspice publishes the incoming value at a jump. Only a rise
    /// already in progress before startup contributes at zero.
    #[doc(hidden)]
    pub fn published_value(&self, time: Value) -> Value {
        self.sample(time, SampleSide::Published).0
    }

    /// At a possible jump, the adjacent instant on the side a published
    /// sample omits. A preview can capture both limits without scanning.
    #[doc(hidden)]
    pub fn adjacent_jump_sample(&self, time: Value) -> Option<Value> {
        if time < 0.0 || !time.is_finite() {
            return None;
        }
        match self.dialect {
            ExpTrainDialect::Qspice => {
                let active = self.advanced_playback(time);
                let train = active.as_ref().unwrap_or(self);
                let (row, index, start) = train.qspice_pulse(time, SampleSide::Outgoing);
                let trigger = train.qspice_row(row).0;
                if (row == 1 && time == trigger) || (index == 1 && time == start) {
                    return Some(time.next_up());
                }
                (time > 0.0
                    && ((time == train.td1 && train.td2 < 0.0)
                        || (time > train.td1 && start.max(trigger) == time)))
                    .then(|| time.next_down())
            }
            ExpTrainDialect::Ltspice => {
                if time == 0.0 {
                    return (self.td1 == 0.0 && self.td2 < 0.0).then(|| time.next_up());
                }
                let charged = self.td1 < 0.0 || self.td2 < 0.0;
                let start = |grid: PulseGrid| {
                    charged && grid.latest(time, self.ltspice_clocks()[0]) == Some(time)
                };
                let jumps = start(self.grid())
                    || self
                        .short_gap()
                        .and_then(|gap| self.active_gap(time, true, gap))
                        .is_some_and(|copies| copies.end == time || start(copies.grid));
                jumps.then(|| time.next_up())
            }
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
        self.sample(time, SampleSide::limit(left))
    }

    fn sample(&self, time: Value, side: SampleSide) -> (Value, Value) {
        let active = self.effective_playback(time);
        active
            .as_ref()
            .unwrap_or(self)
            .playback_value_and_slope(time, side)
    }

    fn playback_value_and_slope(&self, time: Value, side: SampleSide) -> (Value, Value) {
        let left = side == SampleSide::Incoming
            || (side == SampleSide::Published
                && self.dialect == ExpTrainDialect::Ltspice
                && (time > 0.0 || self.td1 == time));
        let (base, shape, slope) = match self.dialect {
            ExpTrainDialect::Qspice => self.qspice_shape(time, side),
            ExpTrainDialect::Ltspice => {
                let (shape, slope) = self.ltspice_shape(time, left);
                if self.near_plateau(shape) && time.is_finite() {
                    (self.v2, self.ltspice_plateau_delta(time, left), slope)
                } else {
                    (self.v1, shape, slope)
                }
            }
        };
        let span = self.v2 - self.v1;
        let value = base + span * shape;
        let rate = span * slope;
        if value.is_finite() & slope.is_finite() {
            return (value, rate);
        }
        self.rescale_response(time, left, base, shape, value, rate)
    }

    #[inline]
    fn near_plateau(&self, shape: Value) -> bool {
        (shape - 1.0).abs() <= Value::EPSILON.sqrt() && self.v1.abs() > self.v2.abs()
    }

    // At the plateau the unit response can round to one while its
    // residual, multiplied by V1, is still appreciable relative to V2.
    #[cold]
    fn ltspice_plateau_delta(&self, time: Value, left: bool) -> Value {
        if self.large_ltspice_clock(time) {
            return self
                .quarter_clock()
                .ltspice_plateau_delta(time * 0.25, left);
        }
        // Sum 1 - response without rounding individual steps
        // to one first, including tails from earlier pulses.
        let (mut total, mut correction) = (1.0, 0.0);
        let mut subtract = |grid| {
            let mut add = |v| crate::numerics::compensated_add(&mut total, &mut correction, v);
            if self.long_ltspice_history(grid, time) {
                add(-self.summed_ltspice_shape(grid, time, left).0);
                return;
            }
            self.visit_ltspice_pulses(grid, time, left, |start| {
                let x = Self::age(time, start, self.td1);
                let y = Self::age(time, start, self.td2);
                let mut settled = true;
                for (age, tau, sign) in [(x, self.tau1, -1.0), (y, self.tau2, 1.0)] {
                    if tau > 0.0 && age > tau {
                        add(sign);
                        let remaining = (-age / tau).exp();
                        add(-sign * remaining);
                        settled &= remaining == 0.0;
                    } else {
                        let (level, _, done) = onset(age, tau, left);
                        add(sign * level);
                        settled &= done;
                    }
                }
                settled
            });
        };
        subtract(self.grid());
        if let Some(spacing) = self.short_gap()
            && let Some(gap) = self.active_gap(time, left, spacing)
        {
            subtract(gap.grid);
        }

        -(total + correction)
    }

    // The span or the unit response's slope can overflow even when
    // both the physical level and its derivative fit.
    #[cold]
    fn rescale_response(
        &self,
        time: Value,
        left: bool,
        base: Value,
        shape: Value,
        mut value: Value,
        mut rate: Value,
    ) -> (Value, Value) {
        if self.v1 == self.v2 {
            return (self.v1, 0.0);
        }
        if !value.is_finite() {
            value = rspice_veriloga_runtime::arithmetic::sum_products(
                [(base, 1.0), (self.v2, shape), (-self.v1, shape)].into_iter(),
            )
            .unwrap_or(value);
        }
        if !rate.is_finite() {
            rate = self.scaled_derivative(time, left, 1).unwrap_or(rate);
        }
        (value, rate)
    }

    fn settled_repeat(&self, train: u64, index: u64) -> bool {
        match self.settled {
            SettledRepeat::None => false,
            SettledRepeat::Pulse => index != 0,
            SettledRepeat::Burst => train != 0,
        }
    }

    // QSPICE advances the burst's local clock before selecting a
    // pulse. Only the first pulse starts at the burst boundary. Later
    // replacements are on the shifted clock and carry their own shift.
    fn qspice_row(&self, train: u64) -> (Value, Value) {
        let start = repeated_clock(self.td1, train as Value, self.burst.unwrap_or(0.0));
        let shift = if train == 0 { 0.0 } else { self.burst_shift };
        (start, start - shift)
    }

    fn repeat_shift(&self, train: u64, index: u64) -> Value {
        if index != 0 {
            self.pulse_shift
        } else if train != 0 {
            self.burst_shift
        } else {
            0.0
        }
    }

    // Equal and opposite LTspice steps one period apart cancel at
    // every interior seam. Only merge exact timings. A negative delay
    // starts with a precharged tail and short bursts add extra copies.
    fn joins_ltspice_steps(&self) -> bool {
        if self.dialect != ExpTrainDialect::Ltspice
            || self.tau1 != self.tau2
            || self.tau1 <= 0.0
            || self.period <= 0.0
            || self.td1 < 0.0
            || self.td2 <= 0.0
        {
            return false;
        }
        let first = self.td1.min(self.td2);
        let last = self.td1.max(self.td2);
        // Check both subtractions. Rounding can make just one of them
        // agree for onsets that are one representable time apart.
        if last - first != self.period || last - self.period != first {
            return false;
        }
        match (self.pulses, self.burst) {
            (count, None) => count != Some(1),
            (Some(count), Some(spacing)) => {
                count <= 1 << 53
                    && (count as Value).mul_add(self.period, -spacing) == 0.0
                    && self.short_gap().is_none()
            }
            _ => false,
        }
    }

    fn effective_playback(&self, from: Value) -> Option<Self> {
        if self.dialect == ExpTrainDialect::Qspice {
            return self.advanced_playback(from);
        }
        if !self.joins_ltspice_steps() {
            return None;
        }
        let mut run = self.clone();
        // An unbounded train has no return, just like a held EXP step.
        let end = if self.burst.is_some() {
            Value::INFINITY
        } else {
            self.pulses.map_or(Value::INFINITY, |count| {
                let [rise, fall] = self.pulse_edges(0, count - 1);
                rise.max(fall)
            })
        };
        if self.td1 < self.td2 {
            run.td2 = end;
        } else {
            run.td1 = end;
        }
        run.period = 0.0;
        run.pulses = Some(1);
        run.burst = None;
        Some(run)
    }

    // Only QSPICE can start a repeat before t=0. Keep two earlier
    // cycles for its first-pulse distinction and incoming limit.
    fn advanced_playback(&self, from: Value) -> Option<Self> {
        let spacing = self.burst.unwrap_or(self.period);
        let origin = self.td1;
        if self.dialect != ExpTrainDialect::Qspice
            || self.settled == SettledRepeat::Burst
            || spacing <= 0.0
            || origin >= -2.0 * spacing
            || from < -spacing
        {
            return None;
        }
        // Keep the zero seam exact when an authored absolute delay is an
        // integral number of periods. At enormous indices the rounded
        // product ceases to distinguish a true seam from a partial cycle.
        let cycles = -origin / spacing;
        let aligned = cycles < 0.125 / Value::EPSILON && spacing * cycles.round() == -origin;
        let skip = if aligned {
            cycles.round()
        } else {
            cycles.floor()
        } - 2.0;
        if skip < 1.0 {
            return None;
        }
        let mut local = self.clone();
        let mut history = 2.0;
        if self.burst.is_none()
            && let Some(count) = self.pulses
        {
            if skip as u64 >= count {
                return None;
            }
            // A lone surviving replacement still uses the repeat shift.
            // Keep its predecessor so it cannot become the first pulse.
            let remaining = count - skip as u64;
            if remaining == 1 {
                history += 1.0;
            }
            local.pulses = Some(remaining.max(2));
        }
        local.td1 = -history * spacing + if aligned { 0.0 } else { origin % spacing };
        Some(local)
    }

    fn qspice_shape(&self, time: Value, side: SampleSide) -> (Value, Value, Value) {
        let Some(phase) = self.qspice_elapsed(time, side) else {
            return (self.v1, 0.0, 0.0);
        };
        if phase.quartered {
            let (base, shape, slope) = self
                .quarter_clock()
                .qspice_response(phase.age, phase.falling);
            return (base, shape, slope * 0.25);
        }
        self.qspice_response(phase.age, phase.falling)
    }

    fn qspice_response(&self, s: Value, falling: bool) -> (Value, Value, Value) {
        if falling {
            let fall_age = (s - self.td2).max(0.0);
            let (weight, slope, tau) =
                Self::exp_tail([s, self.tau1, fall_age, self.tau2], self.td2);
            if self.near_plateau(weight) {
                let delta = (-fall_age / self.tau2).exp_m1() - (-s / self.tau1).exp();
                return (self.v2, delta, slope / tau);
            }
            return (self.v1, weight, slope / tau);
        }
        let decay = -s / self.tau1;
        if decay < -0.5 && self.v1.abs() > self.v2.abs() {
            let remaining = decay.exp();
            return (self.v2, -remaining, remaining / self.tau1);
        }
        (self.v1, -decay.exp_m1(), decay.exp() / self.tau1)
    }

    fn qspice_pulse(&self, time: Value, side: SampleSide) -> (u64, u64, Value) {
        // QSPICE tests the first replacement with a strict comparison
        // before taking a remainder for subsequent repetitions.
        let latest = |origin, period| {
            latest_index(
                time,
                origin,
                period,
                side == SampleSide::Incoming
                    || (side == SampleSide::Published && time == origin + period),
            )
        };
        let train = self.burst.map_or(0, |burst| latest(self.td1, burst));
        if train != 0 && self.settled == SettledRepeat::Burst {
            return (1, 0, self.td1 + self.burst.unwrap_or_default());
        }
        let (start, origin) = self.qspice_row(train);
        let mut index = latest(origin, self.period);
        if let Some(n) = self.pulses {
            index = index.min(n - 1);
        }
        (
            train,
            index,
            if index == 0 {
                start
            } else {
                repeated_clock(origin, index as Value, self.period)
            },
        )
    }

    fn qspice_onsets(&self, start: Value, shift: Value) -> [Value; 2] {
        let fall = start + self.td2;
        let shifted = if fall.is_infinite() && shift != 0.0 {
            (start * 0.25 + self.td2 * 0.25 - shift * 0.25) * 4.0
        } else {
            fall - shift
        };
        [start - shift, shifted]
    }

    /// The first pulse's curve. A repeat that picks up below `V1`, on a tail
    /// that undershot, holds `V1` until its shifted time reaches zero.
    fn qspice_elapsed(&self, time: Value, side: SampleSide) -> Option<QspicePhase> {
        let left = side == SampleSide::Incoming;
        if time < self.td1 || (left && time == self.td1) {
            return None;
        }
        let (train, index, start) = self.qspice_pulse(time, side);
        if self.settled_repeat(train, index) {
            return None;
        }
        let shift = self.repeat_shift(train, index);
        let [rise, fall] = self.qspice_onsets(start, shift);
        if time < rise || (left && time == rise) {
            return None;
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
        let falling = time > fall || (!left && time == fall);
        if (s - self.td2).is_infinite() {
            // The local age includes both the elapsed clock and the
            // recovery shift. Reduce both before projecting that sum.
            let quarter = (time * 0.25 - start * 0.25 + shift * 0.25).max(0.0);
            return Some(QspicePhase {
                age: quarter,
                falling,
                quartered: true,
            });
        }
        Some(QspicePhase {
            age: s,
            falling,
            quartered: false,
        })
    }

    /// Unit response after both EXP onsets. Leave the derivative as a
    /// numerator and divisor so a caller can scale by the source amplitude
    /// before dividing by an arbitrarily small time constant.
    #[doc(hidden)]
    #[inline]
    pub fn exp_tail(ages: [Value; 4], onset_gap: Value) -> (Value, Value, Value) {
        Self::scaled_exp_tail(ages, onset_gap, 1.0)
    }

    /// Unit response on absolute clocks, including opposite-signed
    /// finite clocks farther apart than the largest representable age.
    #[doc(hidden)]
    #[inline]
    pub fn exp_tail_at([td1, tau1, td2, tau2]: [Value; 4], time: Value) -> (Value, Value, Value) {
        let rise_age = time - td1;
        let fall_age = time - td2;
        if rise_age.is_infinite() || fall_age.is_infinite() {
            // Scale the ages only. Keeping the original time constants
            // preserves the slope at a concurrent, arbitrarily fast edge.
            return Self::scaled_exp_tail(
                [
                    time * 0.25 - td1 * 0.25,
                    tau1,
                    time * 0.25 - td2 * 0.25,
                    tau2,
                ],
                td2 * 0.25 - td1 * 0.25,
                4.0,
            );
        }
        Self::exp_tail([rise_age, tau1, fall_age, tau2], td2 - td1)
    }

    #[inline]
    fn scaled_exp_tail(
        [rise_age, tau1, fall_age, tau2]: [Value; 4],
        onset_gap: Value,
        age_scale: Value,
    ) -> (Value, Value, Value) {
        if tau1 == 0.0 && tau2 == 0.0 {
            return (0.0, 0.0, 1.0);
        }
        if tau1 == 0.0 {
            let fall = (-fall_age / tau2 * age_scale).exp();
            return (fall, -fall, tau2);
        }
        if tau2 == 0.0 {
            let rise = (-rise_age / tau1 * age_scale).exp();
            return (-rise, rise, tau1);
        }
        let a = -rise_age / tau1 * age_scale;
        let b = -fall_age / tau2 * age_scale;
        // The two step responses can both round to one. Subtract the
        // decays instead, preserving a small onset gap even when the ages
        // themselves round to the same number.
        if tau1 == tau2 {
            let delta = -onset_gap / tau1 * age_scale;
            let weight = if delta > 0.0 {
                a.exp() * (-delta).exp_m1()
            } else {
                -b.exp() * delta.exp_m1()
            };
            return (weight, -weight, tau1);
        }
        let rise = a.exp();
        let fall = b.exp();
        let close = (tau2 - tau1).abs() <= 0.25 * tau1 && a.is_finite() && b.is_finite();
        let delta = if close {
            (-onset_gap - ((tau2 - tau1) / tau2) * fall_age) / tau1 * age_scale
        } else {
            a - b
        };
        let weight = if delta.abs() > 0.5 || !delta.is_finite() {
            fall - rise
        } else if delta > 0.0 {
            rise * (-delta).exp_m1()
        } else {
            -fall * delta.exp_m1()
        };
        if fall == 0.0 {
            (weight, rise, tau1)
        } else if rise == 0.0 {
            (weight, -fall, tau2)
        } else if close {
            (weight, ((tau2 - tau1) / tau2) * fall - weight, tau1)
        } else if tau1.abs() <= tau2.abs() {
            (weight, rise - fall * (tau1 / tau2), tau1)
        } else {
            (weight, rise * (tau2 / tau1) - fall, tau2)
        }
    }

    fn grid(&self) -> PulseGrid {
        let spacing = self.burst.unwrap_or(0.0);
        let count = self.pulses.unwrap_or(u64::MAX);
        PulseGrid {
            origin: 0.0,
            spacing,
            rows: if spacing > 0.0 { u64::MAX } else { 1 },
            period: self.period,
            columns: count,
        }
    }

    #[inline]
    fn short_gap(&self) -> Option<Value> {
        let burst = self.burst?;
        let count = self.pulses?;
        let gap = burst - (count - 1) as Value * self.period;
        (self.dialect == ExpTrainDialect::Ltspice
            && count > 1
            && gap > 0.0
            && gap < self.period
            && gap + self.first_edge() < self.period)
            .then_some(gap)
    }

    fn gap_after(&self, row: u64, column: u64, gap: Value) -> Option<GapPulses> {
        let train = self.grid();
        if column >= train.columns - 1 {
            return None;
        }
        let origin = train.offset(row, column) + gap;
        let end = train.offset(row, column + 1);
        (origin + self.first_edge() < end).then_some(GapPulses {
            grid: PulseGrid {
                origin,
                spacing: 0.0,
                rows: 1,
                period: gap,
                columns: u64::MAX,
            },
            end,
        })
    }

    fn active_gap(&self, time: Value, left: bool, gap: Value) -> Option<GapPulses> {
        let (row, column) = self.grid().position(time, 0.0, left);
        self.gap_after(row, column, gap)
    }

    // Only the first and last nominal intervals may be partial. Count
    // complete intervals between them without visiting rows or pulses.
    fn gap_cycles_between(&self, from: Value, stop: Value) -> Value {
        let Some(gap) = self.short_gap() else {
            return 0.0;
        };
        let grid = self.grid();
        let (first_row, first_col) = grid.position(from, 0.0, false);
        let (last_row, last_col) = grid.position(stop, 0.0, false);
        let partial = |row, column| {
            self.gap_after(row, column, gap).map_or(0.0, |extra| {
                extra.complete_cycles(from, stop, self.first_edge()).floor()
            })
        };
        if first_row == last_row && first_col == last_col {
            return partial(first_row, first_col);
        }
        let intervals = if first_row == last_row {
            last_col.saturating_sub(first_col + 1) as Value
        } else {
            let per_row = grid.columns - 1;
            let middle = last_row.saturating_sub(first_row + 1);
            per_row.saturating_sub(first_col + 1) as Value
                + middle as Value * per_row as Value
                + last_col as Value
        };
        let per_interval = ((self.period - self.first_edge()) / gap - 1.0)
            .max(0.0)
            .floor();
        partial(first_row, first_col) + intervals * per_interval + partial(last_row, last_col)
    }

    // Keep ordinary short tails on the direct path. Widely separated absolute
    // onsets and long time constants can keep many pulses
    // in flight even before the first requested sample.
    fn long_ltspice_history(&self, grid: PulseGrid, time: Value) -> bool {
        const DIRECT: Value = 128.0;
        let age = time - (grid.origin + self.first_edge());
        if grid.period <= 0.0 || age <= 0.0 {
            return false;
        }
        let count = grid.columns as Value;
        let [rise, fall] = self.ltspice_clocks();
        let span = (rise - fall).abs() + SETTLED_TIME_CONSTANTS * self.tau1.max(self.tau2).max(0.0);
        // At a late clock many starts can round to this same time, even
        // when each pulse would settle inside its own period.
        let active = age.min(span.max(time * Value::EPSILON));
        if grid.spacing > 0.0 {
            return (1.0 + active / grid.spacing) * count.min(1.0 + active / grid.period) > DIRECT;
        }
        count > DIRECT && active > DIRECT * grid.period
    }

    /// Group complete trains into rectangles. Only rows crossed by an onset
    /// need separate treatment. Each rectangle's decay separates into two
    /// geometric sums, one over pulses and one over bursts.
    fn visit_ltspice_groups(
        &self,
        grid: PulseGrid,
        time: Value,
        left: bool,
        mut emit: impl FnMut(Value, DecayGroup),
    ) {
        let tail = grid.offset(0, grid.columns - 1);
        let onsets = self.ltspice_clocks().map(|td| {
            let end = |offset| {
                let first = td + offset;
                if time < first || (left && time == first) {
                    0
                } else {
                    latest_offset_index(time, td, offset, grid.spacing, left)
                        .saturating_add(1)
                        .min(grid.rows)
                }
            };
            (td, end(tail), end(grid.origin))
        });
        let trains = onsets[0].2.max(onsets[1].2);
        let mut row = 0;
        while row < trains {
            let mut end = trains;
            let [rises, falls] = onsets.map(|(td, complete, reached)| {
                if row >= reached {
                    return 0;
                }
                if row < complete {
                    end = end.min(complete);
                    return grid.columns;
                }
                end = row + 1;
                let offset = grid.offset(row, 0);
                latest_offset_index(time, td, offset, grid.period, left)
                    .saturating_add(1)
                    .min(grid.columns)
            });
            let rows = (end - row) as Value;
            let common = rises.min(falls);
            let extra = rises.max(falls) - common;
            let log_decay = |age: Value, tau: Value, columns: u64| {
                if tau <= 0.0 {
                    return Value::NEG_INFINITY;
                }
                -age / tau
                    + log_mean_decay(grid.period / tau, columns as Value)
                    + log_mean_decay(grid.spacing / tau, rows)
            };
            if common != 0 {
                let offset = grid.offset(end - 1, common - 1);
                let r = Self::age(time, offset, self.td1);
                let f = Self::age(time, offset, self.td2);
                let size = rows * common as Value;
                let a = log_decay(r, self.tau1, common);
                let b = log_decay(f, self.tau2, common);
                // A paired pulse has no constant term. Resolve close time
                // constants before subtracting two potentially huge tails.
                let close = self.tau1 > 0.0
                    && (self.tau2 - self.tau1).abs() <= 0.25 * self.tau1
                    && a.is_finite()
                    && b.is_finite();
                let relative = if close {
                    (self.tau2 - self.tau1) / self.tau2
                } else {
                    0.0
                };
                let gap = self.td1 - self.td2 - relative * f;
                let delta = if close && gap.is_finite() {
                    gap / self.tau1
                        + log_mean_ratio(grid.period, common as Value, self.tau1, self.tau2)
                        + log_mean_ratio(grid.spacing, rows, self.tau1, self.tau2)
                } else if a == b {
                    0.0
                } else {
                    a - b
                };
                emit(
                    size,
                    DecayGroup::Both {
                        logs: [a, b],
                        delta,
                        relative: close.then_some(relative),
                    },
                );
            }
            if extra != 0 {
                let offset = grid.offset(end - 1, rises.max(falls) - 1);
                let (td, tau, sign) = if rises > falls {
                    (self.td1, self.tau1, 1.0)
                } else {
                    (self.td2, self.tau2, -1.0)
                };
                let scale = sign * rows * extra as Value;
                let decay = log_decay(Self::age(time, offset, td), tau, extra);
                emit(scale, DecayGroup::One { log: decay, tau });
            }
            row = end;
        }
    }

    fn summed_ltspice_shape(&self, grid: PulseGrid, time: Value, left: bool) -> (Value, Value) {
        let (mut shape, mut slope) = (0.0, 0.0);
        self.visit_ltspice_groups(grid, time, left, |scale, group| match group {
            DecayGroup::Both {
                logs: [a, b],
                delta,
                relative,
            } => {
                let rise = scale * a.exp();
                let fall = scale * b.exp();
                let value = if delta > 0.0 {
                    rise * (-delta).exp_m1()
                } else {
                    -fall * delta.exp_m1()
                };
                shape += value;
                if let Some(relative) = relative {
                    slope += (relative * fall - value) / self.tau1;
                } else {
                    if self.tau1 > 0.0 {
                        slope += rise / self.tau1;
                    }
                    if self.tau2 > 0.0 {
                        slope -= fall / self.tau2;
                    }
                }
            }
            DecayGroup::One { log, tau } => {
                shape -= scale * log.exp_m1();
                if tau > 0.0 {
                    slope += scale * log.exp() / tau;
                }
            }
        });
        (shape, slope)
    }

    fn large_ltspice_clock(&self, time: Value) -> bool {
        // An age, or the difference of the two ages, can overflow even
        // when each ratio to its time constant is small. Keep headroom
        // for those differences by changing the time unit exactly.
        time > Value::MAX / 4.0
            // A held step's absent return has age negative infinity.
            || time - self.td1 == Value::INFINITY
            || time - self.td2 == Value::INFINITY
    }

    fn ltspice_shape(&self, time: Value, left: bool) -> (Value, Value) {
        if self.large_ltspice_clock(time) {
            let (value, slope) = self.quarter_clock().ltspice_response(time * 0.25, left);
            return (value, slope * 0.25);
        }
        self.ltspice_response(time, left)
    }

    #[cold]
    fn quarter_clock(&self) -> Self {
        let mut scaled = self.clone();
        // Preserve positive time constants at an exact onset, even at
        // the opposite end of the exponent range from the clock.
        let quarter = |x: Value| {
            if x > 0.0 {
                (x * 0.25).max(Value::from_bits(1))
            } else {
                x * 0.25
            }
        };
        scaled.td1 *= 0.25;
        scaled.td2 *= 0.25;
        scaled.tau1 = quarter(self.tau1);
        scaled.tau2 = quarter(self.tau2);
        scaled.period = quarter(self.period);
        scaled.burst = self.burst.map(quarter);
        scaled
    }

    fn ltspice_response(&self, time: Value, left: bool) -> (Value, Value) {
        let (mut value, mut slope) = self.grid_response(self.grid(), time, left);
        if let Some(spacing) = self.short_gap()
            && let Some(gap) = self.active_gap(time, left, spacing)
        {
            let extra = self.grid_response(gap.grid, time, left);
            value += extra.0;
            slope += extra.1;
        }
        (value, slope)
    }

    fn grid_response(&self, grid: PulseGrid, time: Value, left: bool) -> (Value, Value) {
        let first = self.first_edge() + grid.origin;
        if time < first || (left && time == first) {
            return (0.0, 0.0);
        }
        if self.long_ltspice_history(grid, time) {
            return self.summed_ltspice_shape(grid, time, left);
        }
        let (mut shape, mut slope) = (0.0, 0.0);
        self.visit_ltspice_pulses(grid, time, left, |start| {
            let x = Self::age(time, start, self.td1);
            let y = Self::age(time, start, self.td2);
            if x.min(y) > 0.0 || (!left && x.min(y) == 0.0) {
                let (weight, numerator, divisor) = Self::exp_tail(
                    [x, self.tau1.max(0.0), y, self.tau2.max(0.0)],
                    self.td2 - self.td1,
                );
                shape += weight;
                slope += numerator / divisor;
                return x > SETTLED_TIME_CONSTANTS * self.tau1
                    && y > SETTLED_TIME_CONSTANTS * self.tau2;
            }
            let (rise, rise_slope, rise_settled) = onset(x, self.tau1, left);
            let (fall, fall_slope, fall_settled) = onset(y, self.tau2, left);
            shape += rise - fall;
            slope += rise_slope - fall_slope;
            rise_settled && fall_settled
        });
        (shape, slope)
    }

    /// Newest first within each train. A true result means that no
    /// older pulse can change the answer.
    fn visit_ltspice_pulses(
        &self,
        grid: PulseGrid,
        time: Value,
        left: bool,
        mut done: impl FnMut(Value) -> bool,
    ) {
        let first = self.first_edge();
        let latest_train = latest_offset_index(time, first, grid.origin, grid.spacing, left);
        for train in (0..=latest_train).rev() {
            let train_start = grid.offset(train, 0);
            let latest = latest_offset_index(time, first, train_start, grid.period, left)
                .min(grid.columns - 1);
            for index in (0..=latest).rev() {
                let start = train_start + index as Value * grid.period;
                if done(start) {
                    return;
                }
            }
        }
    }

    /// Most recent rise and fall clocks controlling the active tails.
    /// A QSPICE repeat replaces the old curve. LTspice superposes the
    /// tails, so the newest rise and fall can belong to different pulses.
    #[doc(hidden)]
    pub fn recent_edges(&self, time: Value) -> [Option<Value>; 2] {
        if let Some(active) = self.effective_playback(time) {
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
                let (train, index, start) = self.qspice_pulse(time, SampleSide::Outgoing);
                if self.settled_repeat(train, index) {
                    return [Some(start), None];
                }
                let [rise, fall] = self.qspice_onsets(start, self.repeat_shift(train, index));
                let start = start.max(self.qspice_row(train).0);
                [rise.max(start), fall.max(start).max(rise)].map(|t| (t <= time).then_some(t))
            }
            ExpTrainDialect::Ltspice => {
                let grid = self.grid();
                let clocks = self.ltspice_clocks();
                if let Some(spacing) = self.short_gap()
                    && let Some(gap) = self.active_gap(time, false, spacing)
                {
                    return clocks
                        .map(|td| gap.grid.latest(time, td).or_else(|| grid.latest(time, td)));
                }
                clocks.map(|td| grid.latest(time, td))
            }
        }
    }

    /// Every rise and fall edge up to `stop`, in pulse order.
    pub fn edges_until(&self, stop: Value) -> impl Iterator<Item = Value> + '_ {
        self.edges_between(self.first_edge(), stop)
    }

    /// Lower bound for budgeting clocks before iterating a large schedule.
    /// Count either the burst starts or one pulse sequence, never both.
    #[doc(hidden)]
    pub fn complete_cycles_between(&self, from: Value, stop: Value) -> Value {
        let stop = if self.settled == SettledRepeat::Burst {
            stop.min(self.td1 + self.burst.unwrap_or_default())
        } else {
            stop
        };
        if self.period <= 0.0 || stop <= from || self.joins_ltspice_steps() {
            return 0.0;
        }
        let starts = |origin: Value| {
            let pulses = |trigger: Value, shift: Value| {
                let start = trigger - shift;
                let end = self.pulses.map_or(stop, |count| {
                    stop.min(repeated_clock(start, (count - 1) as Value, self.period))
                });
                let end = self.burst.map_or(end, |spacing| end.min(trigger + spacing));
                elapsed_periods(trigger.max(start).max(from), end, self.period)
            };
            let Some(burst) = self.burst else {
                return pulses(origin, 0.0);
            };
            let row = elapsed_periods(origin, from, burst).floor();
            let current = repeated_clock(origin, row, burst);
            let trains = elapsed_periods(origin.max(from), stop, burst);
            trains
                .max(pulses(
                    current,
                    if row == 0.0 { 0.0 } else { self.burst_shift },
                ))
                .max(pulses(
                    repeated_clock(origin, row + 1.0, burst),
                    self.burst_shift,
                ))
        };
        match self.dialect {
            ExpTrainDialect::Qspice => starts(self.td1),
            ExpTrainDialect::Ltspice => {
                let [rise, fall] = self.ltspice_clocks();
                starts(rise)
                    .max(starts(fall))
                    .max(self.gap_cycles_between(from, stop))
            }
        }
    }

    /// Physical events in an inclusive window, without visiting expired
    /// trains or scanning between widely separated rising and falling edges.
    pub fn edges_between(&self, from: Value, stop: Value) -> impl Iterator<Item = Value> + '_ {
        let advanced = self.effective_playback(from);
        let active = advanced.as_ref().unwrap_or(self);
        let grid = active.grid();
        let gap = active.short_gap();
        let (origins, tail) = if active.dialect == ExpTrainDialect::Ltspice {
            let [rise, fall] = active.ltspice_clocks();
            (
                [rise.max(fall), rise.min(fall)],
                grid.offset(0, grid.columns - 1),
            )
        } else {
            ([active.td1; 2], 0.0)
        };
        let burst_shift = active.burst_shift;
        let terminal_burst = active.settled == SettledRepeat::Burst;
        let rows = if terminal_burst { 2 } else { grid.rows };
        window_indices(origins, grid.spacing, tail, rows, from, stop)
            .flat_map(move |train| {
                let starts = origins.map(|edge| repeated_clock(edge, train as Value, grid.spacing));
                let indices = if train != 0 && burst_shift != 0.0 {
                    let trigger = starts[0];
                    let next = repeated_clock(origins[0], train as Value + 1.0, grid.spacing);
                    let origin = trigger - burst_shift;
                    let lo = from.max(trigger);
                    let hi = stop.min(next);
                    // The active pulse at the burst trigger can be past
                    // the first pulse, or still waiting to rise.
                    let visible = if lo > hi || lo >= next {
                        0..0
                    } else {
                        let first =
                            latest_index(lo, origin, grid.period, false).min(grid.columns - 1);
                        let last =
                            latest_index(hi, origin, grid.period, hi == next).min(grid.columns - 1);
                        first..last + 1
                    };
                    visible.chain(0..0)
                } else {
                    let columns = if terminal_burst && train != 0 {
                        1
                    } else {
                        grid.columns
                    };
                    window_indices(starts, grid.period, 0.0, columns, from, stop)
                };
                indices.map(move |index| (train, index))
            })
            .flat_map(move |(train, index)| {
                let active = advanced.as_ref().unwrap_or(self);
                let clocks = active.ltspice_clocks();
                let extra = gap
                    .and_then(|spacing| active.gap_after(train, index, spacing))
                    .into_iter()
                    .flat_map(move |extra| extra.edges(clocks, from, stop));
                active
                    .pulse_corners(train, index)
                    .into_iter()
                    .flatten()
                    .chain(extra)
            })
            .filter(move |&edge| edge >= from && edge <= stop)
    }

    fn pulse_corners(&self, train: u64, index: u64) -> [Option<Value>; 3] {
        let [start, fall] = self.pulse_edges(train, index);
        if self.dialect == ExpTrainDialect::Ltspice {
            return [Some(start), None, (fall != start).then_some(fall)];
        }
        let shift = self.repeat_shift(train, index);
        let [rise, _] = self.qspice_onsets(start, shift);
        // A replacement supersedes any remaining edges of the old pulse.
        let (trigger, origin) = self.qspice_row(train);
        let start = start.max(trigger);
        let mut next = self.burst.map_or(Value::INFINITY, |spacing| {
            repeated_clock(self.td1, train as Value + 1.0, spacing)
        });
        if self.pulses.is_none_or(|count| index < count - 1) {
            next = next.min(repeated_clock(origin, index as Value + 1.0, self.period));
        }
        [
            Some(start),
            (rise > start && rise < fall && rise < next).then_some(rise),
            (fall > start && fall < next).then_some(fall),
        ]
    }

    fn pulse_edges(&self, train: u64, index: u64) -> [Value; 2] {
        let train_offset = train as Value * self.burst.unwrap_or(0.0);
        match self.dialect {
            ExpTrainDialect::Qspice => {
                let (trigger, origin) = self.qspice_row(train);
                let start = if index == 0 {
                    trigger
                } else {
                    repeated_clock(origin, index as Value, self.period)
                };
                if self.settled_repeat(train, index) {
                    return [start, start];
                }
                let [rise, fall] = self.qspice_onsets(start, self.repeat_shift(train, index));
                [start, fall.max(start).max(rise)]
            }
            ExpTrainDialect::Ltspice => {
                let offset = train_offset + index as Value * self.period;
                self.ltspice_clocks().map(|td| td + offset)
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
) -> std::iter::Chain<std::ops::Range<u64>, std::ops::Range<u64>> {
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

/// For small x and y, log(phi(x)) - log(phi(y)) with phi(x) = (1-exp(-x))/x.
/// Factor out x-y to retain small differences between nearly equal decays.
fn log_phi_difference(x: Value, y: Value, delta: Value) -> Value {
    let (xx, yy) = (x * x, y * y);
    delta
        * (-0.5
            + (x + y)
                * (1.0 / 24.0 - (xx + yy) / 2880.0 + (xx * xx + xx * yy + yy * yy) / 181440.0))
}

/// Log of the mean of 1, exp(-step), ..., exp(-(n-1)*step).
fn log_mean_decay(step: Value, n: Value) -> Value {
    if n <= 1.0 || step == 0.0 {
        return 0.0;
    }
    let span = n * step;
    if span < 0.05 {
        log_phi_difference(span, step, (n - 1.0) * step)
    } else {
        ((-span).exp_m1() / (-step).exp_m1() / n).ln()
    }
}

/// Log of the ratio of two mean decays for nearby time constants.
fn log_mean_ratio(spacing: Value, count: Value, t1: Value, t2: Value) -> Value {
    if t1 == t2 || count <= 1.0 || spacing == 0.0 {
        return 0.0;
    }
    let step = spacing / t1.min(t2);
    let relative = (t2 - t1) / t1.max(t2);
    let small = count * step < 0.05;
    let ratio = |x: Value| {
        let y = x * (1.0 - relative.abs());
        let d = x * relative;
        if small {
            return log_phi_difference(x, y, d);
        }
        (-(-d.abs()).exp_m1() / y.exp_m1())
            .ln_1p()
            .copysign(relative)
    };
    ratio(count * step) - ratio(step)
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

// Project an advanced clock with one rounding. For example, starting
// at -PER and adding 3*PER must hit 2*PER even if 3*PER rounds up.
#[inline]
fn repeated_clock(origin: Value, index: Value, period: Value) -> Value {
    if origin < 0.0 {
        index.mul_add(period, origin)
    } else {
        origin + index * period
    }
}

#[inline]
fn elapsed_periods(from: Value, stop: Value, period: Value) -> Value {
    let age = (stop - from).max(0.0);
    if age == Value::INFINITY && from < 0.0 {
        (stop * 0.25 - from * 0.25) / (period * 0.25)
    } else {
        age / period
    }
}

/// The last index whose start `base + index * period` has been reached at
/// `time`. The division can round across a boundary, so the answer is settled
/// on the same sum the breakpoints land on.
fn latest_index(time: Value, base: Value, period: Value, left: bool) -> u64 {
    if base < 0.0 && time - base == Value::INFINITY && period > 0.0 {
        return latest_offset_index(
            time * 0.25,
            base * 0.25,
            0.0,
            (period * 0.25).max(Value::from_bits(1)),
            left,
        );
    }
    latest_offset_index(time, base, 0.0, period, left)
}

// LTspice adds both offsets before applying the absolute TD1 or TD2.
// Regrouping the sum can delay a published corner by one clock tick.
#[inline]
fn latest_offset_index(time: Value, base: Value, offset: Value, period: Value, left: bool) -> u64 {
    if period <= 0.0 || time <= base + offset {
        return 0;
    }
    let reached = |index: u64| {
        let boundary = if base < 0.0 && offset == 0.0 {
            repeated_clock(base, index as Value, period)
        } else {
            base + (offset + index as Value * period)
        };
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
    fn ltspice_coincident_opposite_steps_cancel_throughout_the_train() {
        let train = |timing, count, burst| {
            ExpTrain::new(ExpTrainDialect::Ltspice, [1e16, 1.], timing, count, burst).unwrap()
        };
        let joined = [1., 5., 2., 5., 1.];
        for t in [
            train(joined, None, None),
            train(joined, Some(10), Some(10.)),
        ] {
            assert_eq!(t.last_edge(), Some(1.));
            assert_eq!(t.complete_cycles_between(0., 1e30), 0.);
            assert_eq!(t.edges_until(1e30).take(3).collect::<Vec<_>>(), [1.]);
            for time in [201_f64.next_down(), 201., 201_f64.next_up(), 201.4] {
                let tail = 1e16 * (-(time - 1.) / 5.).exp();
                for left in [true, false] {
                    let (value, rate) = t.value_and_slope(time, left);
                    assert!((value - (1. + tail)).abs() < 1e-14);
                    assert!((rate + tail / 5.).abs() < 1e-15);
                    assert!(
                        (t.higher_derivative(time, left, 2).unwrap() - tail / 25.).abs() < 1e-15
                    );
                }
            }
        }
        // Nearby clocks and a non-contiguous burst still have interior edges.
        for t in [
            train([1_f64.next_down(), 5., 2., 5., 1.], None, None),
            train([1., 5., 2., 5_f64.next_up(), 1.], None, None),
            train(joined, Some(10), Some(10_f64.next_up())),
        ] {
            assert_eq!(t.last_edge(), None);
            assert!(t.edges_until(20.).count() > 1);
        }
    }

    #[test]
    fn ltspice_joined_train_keeps_the_last_played_onset() {
        let p = 1e-9;
        let end = 2. * p + 1023. * p;
        assert_ne!(end, p + 1024. * p);
        for (td1, td2, sign) in [(p, 2. * p, 1.), (2. * p, p, -1.)] {
            let t = ExpTrain::new(
                ExpTrainDialect::Ltspice,
                [0., 1.],
                [td1, 5. * p, td2, 5. * p, p],
                Some(1024),
                None,
            )
            .unwrap();
            assert_eq!(t.last_edge(), Some(end));
            assert!(!t.recent_edges(end.next_down()).contains(&Some(end)));
            assert!(t.recent_edges(end).contains(&Some(end)));
            assert_eq!(
                t.edges_between(end.next_down(), end.next_up())
                    .collect::<Vec<_>>(),
                [end]
            );
            assert!(sign * t.value_and_slope(end, true).1 > 0.);
            assert!(sign * t.value_and_slope(end, false).1 < 0.);
        }
    }

    #[test]
    fn exp_train_keeps_the_small_difference_from_the_second_level() {
        for dialect in [ExpTrainDialect::Qspice, ExpTrainDialect::Ltspice] {
            let train = ExpTrain::new(dialect, [1e16, 1.], [1., 2., 100., 4., 200.], Some(2), None)
                .unwrap();
            let expected = 1. + 1e16 * (-40_f64).exp();
            assert!((train.published_value(81.) - expected).abs() < 1e-14);
        }

        // The next rise starts before the first fall. Both tails matter
        // even at adjacent representable clocks.
        let overlapping = ExpTrain::new(
            ExpTrainDialect::Ltspice,
            [1e16, 1.],
            [1., 2., 100., 4., 80.],
            Some(2),
            None,
        )
        .unwrap();
        for at in [81_f64.next_down(), 81., 81_f64.next_up()] {
            let previous = (-(at - 1.) / 2.).exp();
            let next = (-((at - 81.).max(0.)) / 2.).exp_m1();
            let expected = 1. + 1e16 * (previous + next);
            assert!((overlapping.published_value(at) - expected).abs() < 1e-12);
        }
    }

    #[test]
    fn finite_train_levels_and_rates_survive_overflow_of_intermediate_values() {
        for dialect in [ExpTrainDialect::Qspice, ExpTrainDialect::Ltspice] {
            let train = |levels, tau| {
                ExpTrain::new(dialect, levels, [1., tau, 100., 4., 200.], Some(2), None).unwrap()
            };
            let big = 1e308;
            let full = train([-big, big], 2.);
            assert_eq!(full.value_and_slope(0.5, false), (-big, 0.));
            assert_eq!(full.value_and_slope(1., false), (-big, big));
            let (level, rate) = full.value_and_slope(3., false);
            let decay = (-1f64).exp();
            assert!((level / big - (1. - 2. * decay)).abs() < 1e-15);
            assert!((rate / big - decay).abs() < 1e-15);

            let tiny = train([0., 1e-100], 1e-310);
            assert!((tiny.value_and_slope(1., false).1 / 1e210 - 1.).abs() < 1e-14);
            assert_eq!(train([1., 1.], 1e-310).value_and_slope(1., false), (1., 0.));
        }
    }

    #[test]
    fn finite_train_ends_on_the_last_played_edge() {
        for train in [
            qspice([0., 1., 0.5, 2., 2.], Some(3), None),
            qspice([-4.75, 0.25, 0.25, 0.75, 1.], Some(8), None),
            ltspice([1., 0.25, 0.75, 0.5, 1.], Some(3), None),
            ltspice([1., 0.25, 1.5, 0.5, 1.], Some(3), None),
        ] {
            let last = train.last_edge().unwrap();
            assert_eq!(
                train.edges_between(0., 100. * US).reduce(Value::max),
                Some(last)
            );
            for time in [last.next_down(), last, last.next_up()] {
                assert_eq!(train.recent_edges(time).contains(&Some(last)), time >= last);
            }
        }
        let timing = [0., 1., 0.5, 2., 2.];
        assert_eq!(ltspice(timing, None, None).last_edge(), None);
        assert_eq!(qspice(timing, Some(3), Some(10.)).last_edge(), None);
    }

    #[test]
    fn qspice_regular_derivatives_use_the_shifted_pulse_at_a_repeat() {
        let train = ExpTrain::new(
            ExpTrainDialect::Qspice,
            [0.0, 1.0],
            [1.0, 1.0, 0.5, 2.0, 2.0],
            None,
            None,
        )
        .unwrap();
        let at = |t, left| train.higher_derivative(t, left, 2).unwrap();
        let rise = (-2.0_f64).exp();
        let fall = (-0.75_f64).exp();
        let remaining = 1.0 - (fall - rise);
        assert!((at(3.0, true) - (fall / 4.0 - rise)).abs() < 1e-14);
        assert!((at(3.0, false) + remaining).abs() < 1e-14);
        let corner = train.qspice_onsets(3.0, train.pulse_shift)[1];
        assert!(corner > 3.0 && corner < 3.5);
        assert!((at(corner, true) + (-0.5_f64).exp()).abs() < 1e-14);
        assert!((at(corner, false) - at(corner, true) - 0.25).abs() < 1e-14);
        let mut advanced = train.clone();
        advanced.td1 = -24.0;
        assert_eq!(
            advanced.higher_derivative(0.0, false, 2),
            Some(at(3.0, false))
        );
    }

    #[test]
    fn ltspice_regular_derivatives_sum_full_trains_and_discard_gap_copies() {
        let period = 2.0_f64.powi(-30);
        let dense = ExpTrain::new(
            ExpTrainDialect::Ltspice,
            [0.0, 1.0],
            [0.0, 1.0, 2.0, 1.0, period],
            None,
            None,
        )
        .unwrap();
        // The first 2^30 rises have started just before 1 s. No falls yet.
        let sum = (-1.0_f64).exp_m1() / (-period).exp_m1() * (-period).exp();
        for (left, expected) in [(true, sum), (false, sum + 1.0)] {
            let actual = dense.higher_derivative(1.0, left, 3).unwrap();
            assert!((actual - expected).abs() < 1e-14 * expected);
        }
        let burst = ExpTrain::new(
            ExpTrainDialect::Ltspice,
            [0.0, 1.0],
            [0.0, 1.0, 10.0, 1.0, 2.0],
            Some(3),
            Some(4.5),
        )
        .unwrap();
        // At 2 s the counted rise replaces the three short-gap copies.
        let left = (1..=4)
            .map(|i| (-0.5 * Value::from(i)).exp())
            .sum::<Value>();
        let right = 1.0 + (-2.0_f64).exp();
        assert!((burst.higher_derivative(2.0, true, 2).unwrap() + left).abs() < 1e-14);
        assert!((burst.higher_derivative(2.0, false, 2).unwrap() + right).abs() < 1e-14);
    }

    #[test]
    fn exp_train_tails_survive_when_both_steps_round_to_one() {
        let residual = (-39.0_f64).exp() - (-40.0_f64).exp();
        for dialect in [ExpTrainDialect::Qspice, ExpTrainDialect::Ltspice] {
            let train = ExpTrain::new(
                dialect,
                [0.0, 1e18],
                [0.0, 1.0, 1.0, 1.0, 100.0],
                None,
                None,
            )
            .unwrap();
            let (v, s) = train.value_and_slope(40.0, false);
            assert!((v - 1e18 * residual).abs() < 1e-13);
            assert_eq!(s, -v);
        }
    }

    #[test]
    fn long_ltspice_tails_preserve_small_differences() {
        // Independent 90-digit sums by doubling the number of pulses.
        // The first pair has nearly equal rates. On the second, even the
        // oldest pulse has barely moved from its initial value.
        for (n, t1, t2, voltage, slope) in [
            (
                1e12,
                1e12,
                1e12 + 1.0,
                0.3432561875106045,
                1.2888643713173482e-12,
            ),
            (1e6, 1e19, 5e19, 4.00000424999984e-8, 8.000009999999521e-14),
        ] {
            let train = ExpTrain::new(
                ExpTrainDialect::Ltspice,
                [0.0, 1.0],
                [0.0, t1, 0.125, t2, 1.0],
                None,
                None,
            )
            .unwrap();
            let (v, s) = train.value_and_slope(n, false);
            assert!((v / voltage - 1.0).abs() < 1e-10, "{v} vs {voltage}");
            assert!((s / slope - 1.0).abs() < 1e-10, "{s} vs {slope}");
        }
    }

    #[test]
    fn ltspice_finite_delays_need_not_have_a_representable_difference() {
        let scale = 2.0_f64.powi(1023);
        for (timing, at) in [
            ([-1.75, 0.5, -0.5, 0.75, 1.875], 1.0),
            ([-1.5, 1.75, 1.5, 1.5, 1.0 / 1024.0], 1.875),
            ([1.875, 1.5, 0.125, 1.25, 1.0 / 1024.0], 1.9375),
        ] {
            let sample = |unit| {
                ExpTrain::new(
                    ExpTrainDialect::Ltspice,
                    [0.0, 1.0],
                    timing.map(|t| t * unit),
                    None,
                    None,
                )
                .unwrap()
                .value_and_slope(at * unit, false)
            };
            let (v, d) = sample(1.0);
            let (scaled, slope) = sample(scale);
            assert_eq!(v, scaled);
            assert!((d - slope * scale).abs() < 1e-11);
        }
        let tiny = Value::from_bits(1);
        let enormous = Value::MAX;
        let train = ExpTrain::new(
            ExpTrainDialect::Ltspice,
            [0., 1.],
            [enormous, tiny, enormous, enormous, enormous],
            None,
            None,
        )
        .unwrap();
        assert_eq!(train.value_and_slope(enormous, false).0, 0.0);
    }

    #[test]
    fn ltspice_burst_must_start_after_the_last_counted_onset() {
        let timing = [0.1, 0.2, 0.8, 0.7, 5.0];
        let ordinary = ltspice(timing, Some(2), None);
        assert_eq!(ordinary.edges_until(12.0 * US).count(), 4);
        let single = ltspice(timing, Some(1), None);
        for (n, spacing) in [
            (2, -1.0),
            (2, 0.0),
            (2, 3.0),
            (2, 5.0),
            (3, 10.0),
            (u64::MAX, 1.0),
        ] {
            let train = ltspice(timing, Some(n), Some(spacing));
            assert_eq!(
                train.edges_until(1e9).take(3).collect::<Vec<_>>(),
                [train.td1, train.td2]
            );
            for t in [0.375, 5.375, 10.375, 15.375] {
                let t = t * US;
                assert_eq!(
                    train.value_and_slope(t, false),
                    single.value_and_slope(t, false)
                );
                assert_eq!(train.recent_edges(t), single.recent_edges(t));
            }
        }
        // A one-pulse train can repeat more quickly than its unused period.
        let rapid = ltspice(timing, Some(1), Some(2.0));
        assert_eq!(rapid.edges_until(6.0 * US).count(), 6);
        assert!((rapid.value_and_slope(3.375 * US, false).0 - 0.46336).abs() < 1e-5);
    }

    #[test]
    fn ltspice_short_gap_copies_end_at_the_next_counted_start() {
        // LTspice 26.1.1, PERIOD 5 ns, N 2, BURST 8 ns. A copy starts
        // after 3 ns, with its first transition one nanosecond later.
        let train = ExpTrain::new(
            ExpTrainDialect::Ltspice,
            [0.0, 1.0],
            [1.0, 0.5, 2.0, 0.5, 5.0],
            Some(2),
            Some(8.0),
        )
        .unwrap();
        assert_eq!(
            train.edges_between(3.5, 6.25).collect::<Vec<_>>(),
            [4.0, 5.0, 6.0]
        );
        assert_eq!(
            train.edges_between(11.5, 14.25).collect::<Vec<_>>(),
            [12.0, 13.0, 14.0]
        );
        assert_eq!(train.recent_edges(4.5), [Some(4.0), Some(2.0)]);
        assert_eq!(train.recent_edges(5.0), [Some(1.0), Some(2.0)]);
        for (time, expected) in [
            (4.5, 0.63795),
            (5.1, 0.0017548),
            (12.5, 0.63796),
            (13.1, 0.0017591),
        ] {
            assert!((train.published_value(time) - expected).abs() < 1e-5);
        }
        let incoming = train.value_and_slope(5.0, true);
        let outgoing = train.value_and_slope(5.0, false);
        assert_eq!(train.published_value(5.0), incoming.0);
        assert!((outgoing.0 - incoming.0 - (-2.0_f64).exp_m1()).abs() < 1e-14);
        assert!((incoming.1 - outgoing.1 - 2.0 * (-2.0_f64).exp()).abs() < 1e-14);
    }

    #[test]
    fn ltspice_short_gap_windows_skip_prior_copies_and_budget_the_active_ones() {
        let gap = 2.0_f64.powi(-40);
        let make = |period, count, burst| {
            ExpTrain::new(
                ExpTrainDialect::Ltspice,
                [0.0, 1.0],
                [0.0, 0.25, 0.5, 0.125, period],
                count,
                burst,
            )
            .unwrap()
        };
        let train = make(1.0, Some(2), Some(1.0 + gap));
        let reference = make(gap, None, None);
        assert_eq!(train.complete_cycles_between(0.0, 1.0), 1.0 / gap - 1.0);
        let multiple = make(1.0, Some(4), Some(3.125));
        // Four trains with three short intervals and seven extra starts each.
        assert_eq!(multiple.complete_cycles_between(0.0, 12.5), 84.0);
        assert_eq!(multiple.complete_cycles_between(0.375, 7.125), 46.0);
        let from = 0.75;
        let until = from + 2.0 * gap;
        let clocks = |tr: &ExpTrain| {
            let mut edges = tr.edges_between(from, until).take(8).collect::<Vec<_>>();
            edges.sort_by(f64::total_cmp);
            edges
        };
        assert_eq!(clocks(&train), clocks(&reference));
        assert_eq!(train.recent_edges(from), reference.recent_edges(from));
        for left in [true, false] {
            let (v, d) = train.value_and_slope(from, left);
            let (other, slope) = reference.value_and_slope(from, left);
            assert!((v / other - 1.0).abs() < 1e-12);
            assert!((d / slope - 1.0).abs() < 1e-12);
        }

        // At this late clock many short-lived copies round to one instant.
        // Their individual settling times no longer bound direct traversal.
        let mut tiny = train;
        tiny.tau1 = 1e-18;
        tiny.td2 = 1e-18;
        tiny.tau2 = 1e-18;
        let at = 1.0 / gap + 0.5;
        let copies = tiny.active_gap(at, false, gap).unwrap();
        assert!(tiny.long_ltspice_history(copies.grid, at));
        assert!(tiny.value_and_slope(at, false).0.is_finite());
    }

    #[test]
    fn qspice_exp_keeps_the_level_and_regular_derivatives_for_large_ages() {
        let t = ExpTrain::new(
            ExpTrainDialect::Qspice,
            [0., 1e308],
            [-1e308, 1e308, 5e307, 1.25e308, 1.25e308],
            Some(1),
            None,
        )
        .unwrap();
        let rise = (-2_f64).exp();
        let fall = (-1.2_f64).exp();
        let (level, slope) = t.value_and_slope(1e308, false);
        assert!((level / 1e308 - (fall - rise)).abs() < 1e-14);
        assert!((slope - (rise - fall / 1.25)).abs() < 1e-14);
        let curvature = t.higher_derivative(1e308, false, 2).unwrap();
        assert!((curvature * 1e308 - (fall / (1.25 * 1.25) - rise)).abs() < 1e-14);
    }

    #[test]
    fn qspice_exp_clock_windows_survive_overflow_before_cancellation() {
        // Power-of-two rescaling preserves the exact represented seams.
        // Both the elapsed time and the offset of the second replacement
        // can overflow before the negative delay cancels.
        let scale = 2_f64.powi(1023);
        for (delay, fall, burst) in [(-0.75, 0.9, false), (-1.25, 1., true)] {
            let make = |unit| {
                ExpTrain::new(
                    ExpTrainDialect::Qspice,
                    [0., 1.],
                    [delay * unit, 0.75 * unit, fall * unit, 0.875 * unit, unit],
                    burst.then_some(1),
                    burst.then_some(unit),
                )
                .unwrap()
            };
            let regular = make(1.);
            let huge = make(scale);
            let stop = 1.875;
            let index = latest_index(stop * scale, huge.td1, scale, false);
            assert_eq!(index, latest_index(stop, delay, 1., false));
            assert_eq!(
                huge.complete_cycles_between(huge.td1, stop * scale),
                regular.complete_cycles_between(delay, stop)
            );
            let clocks = huge
                .edges_between(0., stop * scale)
                .map(|t| t / scale)
                .collect::<Vec<_>>();
            assert_eq!(clocks, regular.edges_between(0., stop).collect::<Vec<_>>());
            for time in clocks {
                assert_eq!(
                    huge.recent_edges(time * scale)
                        .map(|edge| edge.map(|t| t / scale)),
                    regular.recent_edges(time)
                );
            }
        }
    }

    #[test]
    fn finite_advanced_qspice_train_keeps_the_final_replacement_shift() {
        let make = |start, count| {
            ExpTrain::new(
                ExpTrainDialect::Qspice,
                [0., 1.],
                [start, 1., 5., 2., 7.],
                Some(count),
                None,
            )
            .unwrap()
        };
        for count in [2, 3, 4, 1_000_000] {
            let t = make(-7. * (count + 1) as Value, count);
            let unshifted = make(0., 2);
            assert!((t.published_value(0.) - 0.008838161838091607).abs() < 1e-15);
            for time in [0., 0.5, 2.] {
                assert_eq!(
                    t.value_and_slope(time, false),
                    unshifted.value_and_slope(21. + time, false)
                );
                assert_eq!(
                    t.higher_derivative(time, false, 2),
                    unshifted.higher_derivative(21. + time, false, 2)
                );
            }
        }
    }

    #[test]
    fn qspice_advanced_replacements_stay_on_the_period_clock() {
        // QSPICE64 and QSPICE80 publish 0.3678340412416802 at 20 ns
        // for EXP(0 1 -10n 1n 9n 1n 10n). Rounding 3*PER before adding
        // the delay would put the replacement one clock tick later.
        let period = 10e-9;
        let outgoing = (-1_f64).exp() - (-10_f64).exp();
        let incoming = outgoing * (1. - outgoing);
        for advance in [1., 2., 100_000.] {
            let t = ExpTrain::new(
                ExpTrainDialect::Qspice,
                [0., 1.],
                [-advance * period, 1e-9, 9e-9, 1e-9, period],
                None,
                None,
            )
            .unwrap();
            for time in [period, 2. * period, 5. * period] {
                assert_eq!(t.edges_between(time, time).next(), Some(time));
                assert_eq!(t.recent_edges(time), [Some(time), None]);
                assert!((t.published_value(time.next_down()) - incoming).abs() < 1e-14);
                assert!((t.published_value(time) - outgoing).abs() < 1e-14);
                assert!((t.published_value(time.next_up()) - outgoing).abs() < 1e-14);
                for (left, slope) in [(true, -incoming), (false, 1. - outgoing)] {
                    let (_, rate) = t.value_and_slope(time, left);
                    assert!((rate * 1e-9 - slope).abs() < 1e-14);
                    let curvature = t.higher_derivative(time, left, 2).unwrap();
                    assert!((curvature * 1e-18 + slope).abs() < 1e-14);
                }
            }
        }
    }

    #[test]
    fn advanced_exp_trains_preserve_qspice_waveforms_and_clocks() {
        let unit = 2.0_f64.powi(-34);
        let width = 5.0 * unit;
        for burst in [None, Some(8.0 * width)] {
            let make = |td1: Value| {
                ExpTrain::new(
                    ExpTrainDialect::Qspice,
                    [0.0, 1.0],
                    [td1, width / 4.0, width, width / 4.0, 2.0 * width],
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

    #[test]
    fn ltspice_signed_delays_apply_inside_each_repeat() {
        // LTspice 26.1.1: a pulse with a negative delay is already
        // evolving at the start of its own period, never in an earlier one.
        let make = |rise, fall| {
            ExpTrain::new(
                ExpTrainDialect::Ltspice,
                [0.0, 1.0],
                [rise, 1.0, fall, 1.0, 5.0],
                None,
                None,
            )
            .unwrap()
        };
        let advanced = make(-1.0, 1.0);
        let held = make(1.0, -1.0);
        assert_eq!(
            advanced.edges_until(11.0).collect::<Vec<_>>(),
            [0., 1., 5., 6., 10., 11.]
        );
        assert_eq!(held.edges_until(11.0).collect::<Vec<_>>(), [1., 6., 11.]);
        assert_eq!(held.published_value(1.0), 0.0);
        assert_eq!(advanced.published_value(0.0), -(-1.0_f64).exp_m1());
        let at_zero = make(-0.0, -1.0);
        assert_eq!(at_zero.published_value(0.0), 0.0);
        assert_eq!(at_zero.value_and_slope(0.0, false).0, (-1.0_f64).exp_m1());
        let mut tiny = make(-1e-20, 1.0);
        tiny.tau1 = 1e-20;
        tiny.tau2 = 1e-20;
        assert_eq!(tiny.value_and_slope(5.0, false).0, -(-1.0_f64).exp_m1());
        for (train, at, jump) in [
            (advanced, 5.0, -(-1.0_f64).exp_m1()),
            (held, 6.0, (-2.0_f64).exp_m1()),
            (make(-6.0, -4.0), 5.0, (-4.0_f64).exp() - (-6.0_f64).exp()),
        ] {
            let incoming = train.value_and_slope(at, true).0;
            let outgoing = train.value_and_slope(at, false).0;
            assert_eq!(train.published_value(at), incoming);
            assert!((outgoing - incoming - jump).abs() < 1e-14);
            assert!((train.published_value(at.next_down()) - incoming).abs() < 1e-14);
            assert!((train.published_value(at.next_up()) - outgoing).abs() < 1e-14);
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

    #[test]
    fn qspice_selects_the_pulse_after_shifting_the_burst_clock() {
        let make = |timing, n, burst| {
            ExpTrain::new(
                ExpTrainDialect::Qspice,
                [0., 1.],
                timing,
                Some(n),
                Some(burst),
            )
            .unwrap()
        };
        let t = make([1., 1., 3., 20., 7.], 2, 8.);
        // QSPICE64 at 14 s. The second pulse already started near
        // 13.0444 s, well before the unshifted clock at 16 s.
        assert!((t.published_value(14.) - 0.9299365808072125).abs() < 1e-14);
        let e = 9. - t.burst_shift + 7.;
        assert_eq!(t.edges_between(13., 14.).collect::<Vec<_>>(), [e]);
        assert_eq!(t.edges_between(e, e).collect::<Vec<_>>(), [e]);
        assert!(t.edges_between(15., 16.5).next().is_none());
        assert_eq!(t.recent_edges(e), [Some(e), None]);
        assert!(t.value_and_slope(e, true).1 < 0.);
        assert!(t.value_and_slope(e, false).1 > 0.);
        assert!(t.higher_derivative(e, false, 2).unwrap() < 0.);

        // A negative shift defers the replacement. A large positive
        // shift can skip one or more whole pulses at the burst trigger.
        let late = make([1., 10., 5., 1., 20.], 3, 54.);
        let e = 55. - late.burst_shift + 20.;
        assert!(e > 77.);
        assert_eq!(late.edges_between(74., 78.).collect::<Vec<_>>(), [e]);
        assert_eq!(late.value_and_slope(e, false), (0., 0.));
        let early = make([1., 1., 3., 1000., 4.], 2, 8.);
        assert_eq!(early.edges_between(9., 17.).collect::<Vec<_>>(), [9., 17.]);
        assert_eq!(early.edges_between(9., 9.).collect::<Vec<_>>(), [9.]);
        assert_eq!(early.recent_edges(9.), [Some(9.), Some(9.)]);
    }

    #[test]
    fn qspice_publishes_the_incoming_level_at_the_first_replacement() {
        for (timing, n, burst) in [
            ([1., 10., 5., 1., 20.], None, None),
            ([1., 1., 5., 20., 7.], Some(1), Some(20.)),
        ] {
            let t = ExpTrain::new(ExpTrainDialect::Qspice, [0., 1.], timing, n, burst).unwrap();
            for (time, left) in [(21_f64, true), (41_f64, false)] {
                let other = if left {
                    time.next_up()
                } else {
                    time.next_down()
                };
                assert_eq!(t.published_value(time), t.value_and_slope(time, left).0);
                assert_eq!(t.adjacent_jump_sample(time), Some(other));
                assert!((t.published_value(time) - t.published_value(other)).abs() > 0.01);
            }
        }
    }

    #[test]
    fn qspice_rounded_plateau_returns_to_v1_on_replacement() {
        let make = |td1, td2, tau2, p, count, burst| {
            ExpTrain::new(
                ExpTrainDialect::Qspice,
                [0., 1.],
                [td1, 2., td2, tau2, p],
                count,
                burst,
            )
            .unwrap()
        };
        // QSPICE64 and QSPICE80 round the normalized level to one
        // between TD2 = PER = 74.8 and 74.9, independently of the levels.
        assert!(make(1., 74.8, 4., 74.8, None, None).published_value(78.) > 0.8);
        assert_eq!(
            make(1., 74.9, 4., 74.9, None, None).published_value(78.),
            0.
        );
        for t in [
            make(1., 80., 4., 80., None, None),
            make(1., 79., 1e18, 80., Some(3), None),
        ] {
            assert_eq!(t.last_edge(), Some(81.));
            assert_eq!(t.published_value(81.), 1.);
            assert_eq!(t.adjacent_jump_sample(81.), Some(81_f64.next_up()));
            assert_eq!(t.value_and_slope(81., false), (0., 0.));
            assert_eq!(t.higher_derivative(81., false, 2), Some(0.));
            assert_eq!(t.recent_edges(1e30), [Some(81.), None]);
            assert_eq!(
                t.edges_between(81., 1e30).take(3).collect::<Vec<_>>(),
                [81.]
            );
        }
        let advanced = make(-80., 80., 4., 80., None, None);
        assert_eq!(advanced.published_value(0.), 1.);
        assert_eq!(advanced.published_value(0_f64.next_up()), 0.);
        let once = make(1., 80., 4., 80., Some(1), None);
        assert!((once.published_value(85.) - (-1_f64).exp()).abs() < 1e-14);
    }

    #[test]
    fn qspice_settled_pulse_restarts_on_a_new_burst_only() {
        let make = |period, burst| {
            ExpTrain::new(
                ExpTrainDialect::Qspice,
                [3., 7.],
                [1., 2., 80., 4., period],
                Some(2),
                Some(burst),
            )
            .unwrap()
        };
        let t = make(80., 165.);
        assert_eq!(
            t.edges_until(280.).collect::<Vec<_>>(),
            [1., 81., 166., 246.]
        );
        assert_eq!(t.published_value(82.), 3.);
        assert!(t.published_value(170.) > 6.);
        assert_eq!(t.published_value(246.), 7.);
        assert_eq!(t.published_value(247.), 3.);
        let single = ExpTrain::new(
            ExpTrainDialect::Qspice,
            [0., 1.],
            [1., 2., 80., 4., 80.],
            Some(1),
            Some(165.),
        )
        .unwrap();
        assert_eq!(
            single.published_value(166.),
            single.value_and_slope(166., true).0
        );
        assert_eq!(single.value_and_slope(166., false).0, 0.);
        let t = make(480., 560.);
        assert_eq!(t.last_edge(), Some(561.));
        assert_eq!(
            t.edges_until(1e30).take(6).collect::<Vec<_>>(),
            [1., 81., 481., 561.]
        );
        assert_eq!(t.published_value(561.), 7.);
        assert_eq!(t.published_value(562.), 3.);
        assert_eq!(t.published_value(1100.), 3.);
        assert_eq!(t.recent_edges(1100.), [Some(561.), None]);
        assert!(t.complete_cycles_between(0., 1e30) < 3.);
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
