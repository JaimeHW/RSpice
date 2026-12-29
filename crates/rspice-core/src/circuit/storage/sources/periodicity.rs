//! Structural periodicity and continuity of authored source waveforms.
//!
//! Sampling a waveform cannot prove periodicity: a nonperiodic drive can alias
//! on every shooting point. Certify its authored periods and piecewise-linear
//! continuity instead. Uncertified startup prefixes and cancelling combinations
//! of individually nonperiodic sources require a more general constraint model.

use super::*;
use crate::numerics::is_integral_cycle_count as integral_cycles;

/// Certify an autonomous orbit from the played PWL clocks, including
/// vertical steps and the first slope leaving the end of the orbit.
/// Changes before activation matter if a repeat can bring them back.
fn constant_pwl_on_orbit(
    mut points: impl Iterator<Item = (Value, Value)>,
    project: impl Fn(Value) -> Value,
    period: Value,
    activation: Value,
    repeat_from: Option<Value>,
    increasing: bool,
) -> bool {
    let Some((first, mut level)) = points.next() else {
        return true;
    };
    if activation > period {
        return true;
    }
    let repeat_from = repeat_from.map(|start| start.max(first));
    let mut previous = project(first);
    let mut initial = (previous, level);
    for (raw, value) in points {
        if increasing && previous > period {
            break;
        }
        let clock = project(raw);
        if value != level {
            let repeating = repeat_from.is_some_and(|start| !increasing || raw > start);
            let (start, end) = (previous.min(clock), previous.max(clock));
            // A ramp ending exactly at zero has settled. A jump on
            // that same clock still has two distinct limits.
            if repeating || (start <= period && (end > activation || start == activation)) {
                return false;
            }
        }
        // At TD the held value is the last knot at or before it, or
        // the first knot if playback has not reached the table yet.
        if activation > 0.0
            && ((initial.0 > activation && clock < initial.0)
                || (initial.0 < clock && clock <= activation))
        {
            initial = (clock, value);
        }
        previous = clock;
        level = value;
    }
    // Xyce holds zero before a positive TD, even for an offset table.
    activation == 0.0 || initial.1 == 0.0
}

/// `zero_before_delay`: the dialect's PWL rule for the time before TD
/// ([`VoltageSources::pwl_is_zero_before_delay`]).
fn periodic_linear_points(
    points: &[(Value, Value)],
    period: Value,
    delay: Value,
    repeat_from: Option<Value>,
    require_continuity: bool,
    zero_before_delay: bool,
) -> bool {
    let Some(&(first_time, _)) = points.first() else {
        return true;
    };
    // A startup ramp that ended before the origin and only repeats its
    // flat suffix supplies a constant for every possible orbit period.
    if constant_pwl_on_orbit(
        points.iter().copied(),
        |time| delay + time,
        Value::INFINITY,
        if zero_before_delay {
            delay.max(0.0)
        } else {
            0.0
        },
        repeat_from,
        true,
    ) {
        return true;
    }
    let Some(start) = repeat_from else {
        return false;
    };
    let start = start.max(first_time);
    let &(last, _) = points.last().unwrap();
    let begins_at_origin = (!zero_before_delay || delay <= 0.0) && delay + start <= 0.0;
    last > start
        && integral_cycles(period / (last - start))
        && (begins_at_origin
            || matches!(
                VoltageSources::steady_pwl_drive(
                    points.iter().copied(), delay, None, repeat_from, zero_before_delay,
                ),
                SteadyDrive::Periodic { from, .. } if from <= 0.0
            ))
        && (!require_continuity || continuous_repeat(points, start))
}

/// Whether a table that repeats from `start` is continuous: it has no step,
/// and where it repeats from it holds the value it ends at.
fn continuous_repeat(points: &[(Value, Value)], start: Value) -> bool {
    let (Some(&(first_time, _)), Some(&(_, last_value))) = (points.first(), points.last()) else {
        return true;
    };
    let start = start.max(first_time);
    VoltageSources::pwl_time_component::<false>(
        points,
        start,
        0.0,
        None,
        super::sorted_pwl_times(points),
        false,
    ) == last_value
        // Only the repeat and its incoming seam recur. Keep checking
        // the whole table's order, even across a discarded startup step.
        && points
            .windows(2)
            .all(|pair| valid_linear_segment(pair[0], pair[1], pair[1].0 >= start))
}

fn valid_linear_segment(
    (t0, v0): (Value, Value),
    (t1, v1): (Value, Value),
    require_continuity: bool,
) -> bool {
    let dt = t1 - t0;
    dt >= 0.0 && (!require_continuity || v0 == v1 || (dt > 0.0 && ((v1 - v0) / dt).is_finite()))
}

/// How an independent source drives a circuit whose steady state a
/// `.TRAN ... STEADY` run looks for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SteadyDrive {
    /// One value for the whole run.
    Constant,
    /// Repeats every one of `periods` from `from` on: a source of two tones
    /// repeats each, so only their common multiple repeats the source.
    Periodic { periods: Vec<Value>, from: Value },
    /// Holds a constant from `at` on: a PWL table that does not repeat, a
    /// bounded PULSE train, a frozen SIN burst, a one-shot pulse.
    Settles { at: Value },
    /// Approaches a constant from `from` on (EXP, a damped SIN), which the
    /// run's own convergence test judges.
    Decays { from: Value },
    /// No certified period for noise, a repeating EXP train or a growing SIN.
    Aperiodic,
}

impl SteadyDrive {
    // AM and ngspice SFFM publish zero through TD. A silent carrier
    // still applies the offset on the outgoing side.
    fn delayed_offset(offset: Value, delay: Value) -> Self {
        if delay >= 0.0 && offset != 0.0 {
            Self::Settles { at: delay }
        } else {
            Self::Constant
        }
    }

    fn periodic(periods: impl IntoIterator<Item = Value>, from: Value) -> Self {
        let periods: Vec<Value> = periods
            .into_iter()
            .filter(|period| period.is_finite() && *period > 0.0)
            .collect();
        if periods.is_empty() {
            Self::Constant
        } else {
            Self::Periodic { periods, from }
        }
    }

    /// When the drive's start-up is over.
    fn hold(&self) -> Value {
        match self {
            Self::Periodic { from, .. } | Self::Decays { from } => *from,
            Self::Settles { at } => *at,
            Self::Constant | Self::Aperiodic => 0.0,
        }
    }

    /// A drive that also plays `other` on top of it.
    fn with(self, other: Self) -> Self {
        let hold = self.hold().max(other.hold());
        match (self, other) {
            (Self::Aperiodic, _) | (_, Self::Aperiodic) => Self::Aperiodic,
            (Self::Constant, drive) | (drive, Self::Constant) => drive,
            (Self::Periodic { mut periods, .. }, Self::Periodic { periods: more, .. }) => {
                periods.extend(more);
                Self::Periodic {
                    periods,
                    from: hold,
                }
            }
            (Self::Periodic { periods, .. }, _) | (_, Self::Periodic { periods, .. }) => {
                Self::Periodic {
                    periods,
                    from: hold,
                }
            }
            (Self::Settles { .. }, Self::Settles { .. }) => Self::Settles { at: hold },
            _ => Self::Decays { from: hold },
        }
    }
}

impl VoltageSources {
    /// How `spec` drives a steady-state run: whether it repeats, and from
    /// when, under the same timing defaults the waveform plays with.
    pub(super) fn steady_drive(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
    ) -> SteadyDrive {
        use crate::netlist::SourceSpec;
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            } => Self::steady_drive(inner, context, pwl),
            SourceSpec::RfPort { inner, port } => {
                let tone = match port.drive_tone() {
                    Some((amplitude, frequency, _)) if amplitude != 0.0 && frequency != 0.0 => {
                        SteadyDrive::periodic([1.0 / frequency.abs()], 0.0)
                    }
                    _ => SteadyDrive::Constant,
                };
                Self::steady_drive(inner, context, pwl).with(tone)
            }
            SourceSpec::Dc(_) | SourceSpec::Ac { .. } | SourceSpec::DcAc { .. } => {
                SteadyDrive::Constant
            }
            SourceSpec::TrNoise { .. } | SourceSpec::TrRandom { .. } => SteadyDrive::Aperiodic,
            SourceSpec::Sin {
                amplitude,
                frequency,
                delay,
                damping,
                phase,
                cycles,
                timing_rule,
                ..
            } => {
                let frequency = Self::resolve_sin_frequency(*frequency, context);
                let delay = if delay.is_finite() { *delay } else { 0.0 };
                let stop = Self::sin_burst_duration(*cycles, frequency, *timing_rule)
                    .map(|age| delay + age.max(0.0));
                if Self::sine_is_constant(*amplitude, frequency, *damping, *phase) {
                    SteadyDrive::Constant
                } else if !frequency.is_finite() {
                    SteadyDrive::Settles { at: delay }
                } else if let Some(at) = stop
                    && (*damping == 0.0 || *timing_rule == crate::netlist::SinTimingRule::Ltspice)
                {
                    SteadyDrive::Settles { at }
                } else if *damping > 0.0 {
                    // A stopped phase can still have a decaying envelope.
                    SteadyDrive::Decays {
                        from: stop.unwrap_or(delay),
                    }
                } else if *damping < 0.0 {
                    SteadyDrive::Aperiodic
                } else {
                    SteadyDrive::periodic([1.0 / frequency.abs()], delay)
                }
            }
            SourceSpec::MultiTone(source) => {
                let periods: Vec<Value> = source
                    .sounding_tones()
                    .map(|tone| 1.0 / tone.frequency)
                    .collect();
                if periods.is_empty() {
                    SteadyDrive::Constant
                } else if source.damping > 0.0 {
                    SteadyDrive::Decays { from: source.delay }
                } else if source.damping < 0.0 {
                    SteadyDrive::Aperiodic
                } else {
                    SteadyDrive::periodic(periods, source.delay)
                }
            }
            SourceSpec::Pulse {
                v1,
                v2,
                pulse_count,
                timing_rule,
                ..
            } => {
                if v1 == v2 {
                    return SteadyDrive::Constant;
                }
                let (delay, rise, fall, width, period) = Self::resolve_pulse_timing(spec, context);
                if Self::pulse_holds_v2(spec) {
                    SteadyDrive::Settles { at: delay + rise }
                } else if !(period.is_finite() && period > 0.0) {
                    SteadyDrive::Settles {
                        at: Self::pulse_event_clocks(delay, rise, fall, width)[3],
                    }
                } else if *pulse_count > 0.0 {
                    SteadyDrive::Settles {
                        at: Self::pulse_last_change(
                            [delay, rise, fall, width, period],
                            Self::pulse_train_end(
                                delay,
                                period,
                                rise + width + fall,
                                *pulse_count,
                                *timing_rule,
                                None,
                            ),
                        ),
                    }
                } else {
                    SteadyDrive::periodic([period], delay)
                }
            }
            SourceSpec::Pwl {
                points,
                delay,
                repeat_from,
            } => Self::steady_pwl_drive(
                points.iter().copied(),
                *delay,
                None,
                *repeat_from,
                Self::pwl_zero_before_delay_in(context),
            ),
            SourceSpec::PwlFile {
                delay, repeat_from, ..
            } => match pwl.file {
                Some(file) => Self::steady_pwl_drive(
                    file.raw_time_points(),
                    *delay,
                    Some(file),
                    *repeat_from,
                    Self::pwl_zero_before_delay_in(context),
                ),
                None => SteadyDrive::Aperiodic,
            },
            SourceSpec::Pat {
                vhi,
                vlo,
                delay,
                rise,
                fall,
                sample,
                data,
                repeat_count,
            } => {
                let Some((first, last, count)) = Self::pat_data_shape(data) else {
                    return SteadyDrive::Aperiodic;
                };
                if Self::pat_is_constant(*vhi, *vlo, data, *repeat_count) {
                    return SteadyDrive::Constant;
                }
                let period = count as Value * sample;
                if *repeat_count < 0 {
                    let from =
                        Self::pat_periodic_from([*vhi, *vlo], [*delay, *rise, *fall], first, last);
                    SteadyDrive::periodic([period], from)
                } else {
                    let (_, final_start) = Self::pat_cycle_bounds(*delay, period, *repeat_count);
                    // The last pattern holds its final bit instead of
                    // traversing another seam. Ignore a trailing run of
                    // equal bits, but keep the bound for overlapping edges.
                    let plateau = 0.5 * if first == b'1' { rise } else { fall };
                    let at = if *rise > *sample || *fall > *sample {
                        (final_start + period).max(delay + plateau)
                    } else if vhi == vlo {
                        // Only the ramp out of the final seam can move.
                        final_start + plateau
                    } else {
                        let trailing = data.as_bytes()[1..]
                            .iter()
                            .rev()
                            .take_while(|&&bit| bit == last)
                            .count();
                        let edge = if last == b'1' { rise } else { fall };
                        final_start + ((count - trailing) as Value * sample + 0.5 * edge)
                    };
                    SteadyDrive::Settles { at }
                }
            }
            SourceSpec::Exp {
                v1,
                v2,
                timing_rule,
                ..
            } => {
                let (td1, tau1, td2, tau2) = Self::resolve_exp_timing(spec, context);
                // An omitted return can be infinite. With two finite
                // onsets the later one may be the rise, even when the
                // waveform suppresses the earlier fall until then.
                let last = if td2.is_finite() { td1.max(td2) } else { td1 };
                let ideal = tau1 == 0.0 && (tau2 == 0.0 || !td2.is_finite());
                if v1 == v2
                    || (td1 == td2 && tau1 == tau2)
                    || (ideal && (last < 0.0 || td2 < timing_rule.first_edge(td1, td2)))
                {
                    SteadyDrive::Constant
                } else if ideal {
                    SteadyDrive::Settles { at: last }
                } else {
                    SteadyDrive::Decays { from: last }
                }
            }
            SourceSpec::ExpTrain(train) => {
                if train.is_constant() {
                    SteadyDrive::Constant
                } else if let Some(from) = train.last_edge() {
                    SteadyDrive::Decays { from }
                } else {
                    SteadyDrive::Aperiodic
                }
            }
            // The sequence repeats, as does periodic jitter; random jitter
            // never does.
            SourceSpec::Prbs(prbs) if prbs.is_constant() => SteadyDrive::Constant,
            SourceSpec::Prbs(prbs) => match prbs.repeats() {
                Some((periods, from)) => SteadyDrive::periodic(periods, from),
                None => SteadyDrive::Aperiodic,
            },
            SourceSpec::Sffm {
                offset,
                amplitude,
                carrier_freq,
                signal_freq,
                modulation_index,
                delay,
                ..
            } => {
                if *amplitude == 0.0 {
                    return if Self::sffm_reads_delay(context) {
                        SteadyDrive::delayed_offset(*offset, *delay)
                    } else {
                        SteadyDrive::Constant
                    };
                }
                let (carrier, signal, index) =
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context);
                let from = if Self::sffm_reads_delay(context) {
                    *delay
                } else {
                    0.0
                };
                let modulated = index != 0.0 && signal != 0.0;
                SteadyDrive::periodic(
                    [
                        1.0 / carrier.abs(),
                        if modulated { 1.0 / signal.abs() } else { 0.0 },
                    ],
                    from,
                )
            }
            SourceSpec::Am {
                offset,
                modulation_offset,
                modulation_amplitude,
                modulating_freq,
                carrier_freq,
                delay,
                ..
            } => {
                if *modulation_offset == 0.0 && *modulation_amplitude == 0.0 {
                    return SteadyDrive::delayed_offset(*offset, *delay);
                }
                let (modulating, carrier) =
                    Self::am_frequencies(*modulating_freq, *carrier_freq, context);
                if *modulation_amplitude == 0.0 {
                    SteadyDrive::periodic([1.0 / carrier.abs()], *delay)
                } else {
                    SteadyDrive::periodic([1.0 / modulating.abs(), 1.0 / carrier.abs()], *delay)
                }
            }
        }
    }

    fn sine_is_constant(amplitude: Value, frequency: Value, damping: Value, phase: Value) -> bool {
        amplitude == 0.0 || (frequency == 0.0 && (damping == 0.0 || phase.sin() == 0.0))
    }

    // Until the initial plateau, PAT holds the first bit instead
    // of playing the ramp out of the repeated seam.
    fn pat_periodic_from(levels: [Value; 2], timing: [Value; 3], first: u8, last: u8) -> Value {
        let [high, low] = levels;
        let [delay, rise, fall] = timing;
        let (value, edge) = if first == b'1' {
            (high, rise)
        } else {
            (low, fall)
        };
        if Self::pat_seam_value(high, low, first, last) == value {
            delay
        } else {
            delay + 0.5 * edge
        }
    }

    /// A PAT whose bits differ at the seam uses half the difference
    /// between its levels there. Even equal nonzero levels can therefore
    /// leave a dip, unless the train ends before its first repeat.
    fn pat_is_constant(high: Value, low: Value, data: &str, repeat_count: i32) -> bool {
        let Some(bits) = data.as_bytes().get(1..) else {
            return false;
        };
        let Some((&first, &last)) = bits.first().zip(bits.last()) else {
            return false;
        };
        if high == low {
            repeat_count == 0 || Self::pat_seam_value(high, low, first, last) == high
        } else {
            bits.iter().all(|&bit| bit == first)
        }
    }

    /// A PWL drive repeats over its varying tail or settles at its last
    /// level change. Before its delay it holds its first value or zero,
    /// depending on the dialect (`zero_before_delay`).
    fn steady_pwl_drive(
        mut points: impl Iterator<Item = (Value, Value)>,
        delay: Value,
        file: Option<&crate::device::pwl_file::PwlWaveform>,
        repeat_from: Option<Value>,
        zero_before_delay: bool,
    ) -> SteadyDrive {
        let Some((first_time, first_value)) = points.next() else {
            return SteadyDrive::Constant;
        };
        let mut last = first_time;
        let reverse = file.is_some_and(|file| file.time_scale < 0.0);
        let mut previous = first_value;
        let mut first_change = None;
        let mut last_change = None;
        for (time, value) in points {
            if value != previous {
                first_change.get_or_insert((last, time));
                if reverse {
                    // In reverse the first changing segment plays last
                    // and finishes at its earlier authored knot.
                    last_change.get_or_insert((last, time));
                } else {
                    last_change = Some((time, last));
                }
                previous = value;
            }
            last = time;
        }
        let Some((last_change, change_start)) = last_change else {
            return if zero_before_delay && delay > 0.0 && first_value != 0.0 {
                SteadyDrive::Settles { at: delay }
            } else {
                SteadyDrive::Constant
            };
        };
        let project =
            |time: Value| file.map_or_else(|| delay + time, |file| file.project_time(time, delay));
        let masked = zero_before_delay && delay > 0.0;
        let final_value = if reverse { first_value } else { previous };
        let active_from = |time: Value| {
            let at = project(time);
            if masked { at.max(delay) } else { at }
        };
        // Replaying a hold adds no clock. Compare in authored time,
        // before a large shift can round adjacent knots together.
        match repeat_from.map(|start| start.max(first_time)) {
            Some(start) if last > start && (reverse || start < last_change) => {
                let period = (last - start) * file.map_or(1.0, |file| file.time_scale);
                if period.is_finite() && period > 0.0 {
                    let from = active_from(start);
                    // A delayed prefix can already be the tail of the
                    // preceding period. It must hold the final level up to
                    // the repeat mark, with the last ramp finished by one
                    // period. A vertical step on that boundary still counts.
                    let covered = from > 0.0
                        && from < period
                        && first_change
                            .is_some_and(|(left, right)| left >= start && project(right) > from)
                        && first_value == final_value
                        && (!masked || (first_value == 0.0 && project(start) >= delay))
                        && project(last_change) <= period
                        && project(change_start) < period;
                    SteadyDrive::periodic([period], if covered { 0.0 } else { from })
                } else {
                    SteadyDrive::Aperiodic
                }
            }
            // A hidden ramp ending at zero by TD never changes the
            // masked source. Keep any vertical step on TD itself.
            _ if masked
                && final_value == 0.0
                && project(last_change) <= delay
                && project(change_start) < delay =>
            {
                SteadyDrive::Constant
            }
            _ => SteadyDrive::Settles {
                at: active_from(last_change),
            },
        }
    }

    // A bounded train may finish in the low hold after its last fall.
    // Keep a conservative cutoff for truncated cycles or collapsed clocks.
    fn pulse_last_change(timing: [Value; 5], cutoff: Value) -> Value {
        let [delay, rise, fall, width, period] = timing;
        let span = rise + width + fall;
        if cutoff < 0.0 || span >= period || width < 0.0 || fall <= 0.0 || cutoff + rise <= cutoff {
            return cutoff;
        }
        let origin = Self::first_pulse_event_cycle(delay, period, span);
        let Some((cycle, mut last)) =
            Self::pulse_cycle_on_side(origin, period, cutoff, SourceTimeSide::LeftLimit)
        else {
            return cutoff;
        };
        if last < origin && origin > 0.0 && delay < 0.0 {
            // Subtracting the period back from a rounded first reset
            // can erase a small advance that put the final fall before zero.
            last = -((-delay) % period);
        }
        if last < delay {
            return cutoff;
        }
        cutoff.min(Self::repeated_pulse_clocks(timing, cycle, last)[3])
    }

    /// Only a completed, finite burst can be dropped from the PSS clocks.
    /// Reuse the played cutoff, including QSPICE one-shots and the SIN
    /// profile's rule for an envelope that can outlive its phase.
    fn burst_in_prehistory(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
    ) -> bool {
        use crate::netlist::{PulseTimingRule, SourceSpec};
        let bounded = match spec {
            SourceSpec::Sin { delay, cycles, .. } => {
                *delay < 0.0 && cycles.is_some_and(|count| count > 0.0)
            }
            SourceSpec::Pat {
                delay,
                repeat_count,
                ..
            } => *delay < 0.0 && *repeat_count >= 0,
            SourceSpec::Pulse {
                delay,
                pulse_count,
                timing_rule,
                period,
                ..
            } => {
                *delay < 0.0
                    && (*pulse_count > 0.0
                        || (*timing_rule == PulseTimingRule::Qspice && period.is_nan())
                        || (*period == 0.0
                            && Self::pulse_dialect(context) == crate::config::SpiceDialect::Xyce))
            }
            _ => false,
        };
        if !bounded {
            return false;
        }
        // A cutoff exactly on the origin can still carry a jump.
        let drive = Self::steady_drive(spec, context, PwlSnapshot::default());
        matches!(drive, SteadyDrive::Settles { at } if at < 0.0)
    }

    /// Shortest authored waveform interval after timing defaults and scaling.
    /// A fixed grid must resolve these intervals before sampled convergence
    /// can reveal a pulse that would otherwise fall between both trial meshes.
    pub(super) fn minimum_pss_interval(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
    ) -> Option<Value> {
        use crate::netlist::SourceSpec;
        if Self::burst_in_prehistory(spec, context) {
            return None;
        }
        let minimum = |intervals: &[Value]| {
            intervals
                .iter()
                .copied()
                .filter(|value| *value > 0.0 && value.is_finite())
                .reduce(Value::min)
        };
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            }
            | SourceSpec::RfPort { inner, .. } => Self::minimum_pss_interval(inner, context, pwl),
            SourceSpec::Pulse { v1, v2, .. } if v1 != v2 => {
                let (_, rise, fall, width, period) = Self::resolve_pulse_timing(spec, context);
                if Self::pulse_holds_v2(spec) {
                    return minimum(&[rise]);
                }
                if rise <= 0.0 && fall <= 0.0 && width <= 0.0 {
                    return None;
                }
                minimum(&[rise, fall, width, period - rise - width - fall])
            }
            SourceSpec::Pwl { points, .. } => {
                crate::numerics::minimum_pwl_interval(points.iter().copied())
            }
            SourceSpec::PwlFile { .. } => pwl
                .file
                .and_then(crate::device::pwl_file::PwlWaveform::minimum_segment_duration),
            SourceSpec::Pat {
                vhi,
                vlo,
                rise,
                fall,
                sample,
                data,
                repeat_count,
                ..
            } if !Self::pat_is_constant(*vhi, *vlo, data, *repeat_count) => {
                let mut previous: Option<Value> = None;
                let mut interval: Option<Value> = None;
                Self::visit_pat_points(*vhi, *vlo, *rise, *fall, *sample, data, |time, _| {
                    if let Some(last) = previous {
                        let dt = time - last;
                        if dt > 0.0 && dt.is_finite() {
                            interval = Some(interval.map_or(dt, |value| value.min(dt)));
                        }
                    }
                    previous = Some(time);
                });
                interval
            }
            _ => None,
        }
    }

    /// Fastest authored sinusoidal clock, measured in cycles per PSS period.
    /// This is a necessary sampling bound, not a bandwidth or integration-error
    /// certificate: modulation and nonlinear devices can generate more harmonics.
    pub(super) fn max_authored_tone_cycles(
        spec: &crate::netlist::SourceSpec,
        period: Value,
        context: Option<TransientSourceContext>,
    ) -> Value {
        use crate::netlist::SourceSpec;
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            } => Self::max_authored_tone_cycles(inner, period, context),
            SourceSpec::RfPort { inner, port } => {
                let tone = port.drive_tone().map_or(0.0, |(amplitude, frequency, _)| {
                    if amplitude == 0.0 {
                        0.0
                    } else {
                        frequency.abs() * period
                    }
                });
                tone.max(Self::max_authored_tone_cycles(inner, period, context))
            }
            SourceSpec::Sin {
                amplitude,
                frequency,
                ..
            } => {
                if *amplitude == 0.0 || Self::burst_in_prehistory(spec, context) {
                    0.0
                } else {
                    Self::resolve_sin_frequency(*frequency, context).abs() * period
                }
            }
            SourceSpec::MultiTone(source) => {
                source.highest_frequency().unwrap_or_default() * period
            }
            SourceSpec::Sffm {
                amplitude,
                carrier_freq,
                signal_freq,
                modulation_index,
                ..
            } => {
                if *amplitude == 0.0 {
                    return 0.0;
                }
                let (carrier, signal, modulation) =
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context);
                carrier
                    .abs()
                    .max(if modulation == 0.0 { 0.0 } else { signal.abs() })
                    * period
            }
            SourceSpec::Am {
                modulation_offset,
                modulation_amplitude,
                modulating_freq,
                carrier_freq,
                ..
            } => {
                if *modulation_offset == 0.0 && *modulation_amplitude == 0.0 {
                    return 0.0;
                }
                let (signal, carrier) =
                    Self::am_frequencies(*modulating_freq, *carrier_freq, context);
                // AM multiplies two sinusoids, so its highest authored tone
                // is the sum sideband, not merely the faster constituent.
                (carrier.abs()
                    + if *modulation_amplitude == 0.0 {
                        0.0
                    } else {
                        signal.abs()
                    })
                    * period
            }
            SourceSpec::Dc(_)
            | SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::Pulse { .. }
            | SourceSpec::Exp { .. }
            | SourceSpec::ExpTrain(_)
            | SourceSpec::Prbs(_)
            | SourceSpec::Pwl { .. }
            | SourceSpec::PwlFile { .. }
            | SourceSpec::Pat { .. }
            | SourceSpec::TrNoise { .. }
            | SourceSpec::TrRandom { .. } => 0.0,
        }
    }

    /// Autonomous shooting repeats the authored [0, T] quiet window. A
    /// startup kick later than T still acts during stabilization, and is
    /// restored at its authored time by subsequent transient continuation.
    /// Certify that window structurally, including its outgoing endpoint;
    /// an endpoint-only comparison could miss an entire pulse.
    pub(super) fn constant_waveform_over_orbit(
        spec: &crate::netlist::SourceSpec,
        period: Value,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
    ) -> bool {
        use crate::netlist::SourceSpec;
        if period >= 0.0 && Self::burst_in_prehistory(spec, context) {
            return true;
        }
        let activation = |delay: Value| {
            if Self::pwl_zero_before_delay_in(context) {
                delay.max(0.0)
            } else {
                0.0
            }
        };
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            } => Self::constant_waveform_over_orbit(inner, period, context, pwl),
            SourceSpec::RfPort { inner, port } => {
                port.drive_tone()
                    .is_none_or(|(amplitude, frequency, _)| amplitude == 0.0 || frequency == 0.0)
                    && Self::constant_waveform_over_orbit(inner, period, context, pwl)
            }
            SourceSpec::Dc(_)
            | SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::TrNoise { .. }
            | SourceSpec::TrRandom { .. } => true,
            SourceSpec::Sin {
                amplitude,
                frequency,
                delay,
                damping,
                phase,
                ..
            } => {
                *delay > period
                    || Self::sine_is_constant(
                        *amplitude,
                        Self::resolve_sin_frequency(*frequency, context),
                        *damping,
                        *phase,
                    )
            }
            SourceSpec::MultiTone(source) => {
                source.sounding_tones().next().is_none() || source.delay > period
            }
            SourceSpec::Pulse { v1, v2, delay, .. } => v1 == v2 || *delay > period,
            SourceSpec::Exp { timing_rule, .. } => {
                let (td1, _, td2, _) = Self::resolve_exp_timing(spec, context);
                timing_rule.first_edge(td1, td2) > period
                    || Self::steady_drive(spec, context, pwl) == SteadyDrive::Constant
            }
            SourceSpec::ExpTrain(train) => train.is_constant() || train.first_edge() > period,
            SourceSpec::Prbs(prbs) => prbs.first_ramp().is_none_or(|first| first > period),
            SourceSpec::Pwl {
                points,
                delay,
                repeat_from,
            } => constant_pwl_on_orbit(
                points.iter().copied(),
                |time| time + delay,
                period,
                activation(*delay),
                *repeat_from,
                pwl.sorted || sorted_pwl_times(points),
            ),
            SourceSpec::PwlFile {
                delay, repeat_from, ..
            } => pwl.file.is_some_and(|file| {
                constant_pwl_on_orbit(
                    file.raw_time_points(),
                    |time| file.project_time(time, *delay),
                    period,
                    activation(*delay),
                    *repeat_from,
                    file.time_scale > 0.0,
                )
            }),
            SourceSpec::Pat {
                vhi,
                vlo,
                delay,
                data,
                repeat_count,
                ..
            } => *delay > period || Self::pat_is_constant(*vhi, *vlo, data, *repeat_count),
            SourceSpec::Sffm {
                offset,
                amplitude,
                delay,
                carrier_freq,
                modulation_index,
                signal_freq,
                ..
            } => {
                let delayed = Self::sffm_reads_delay(context);
                let (fc, fm, index) =
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context);
                (delayed && *delay > period)
                    || (*amplitude == 0.0 && (!delayed || *delay < 0.0 || *offset == 0.0))
                    || (!delayed && fc == 0.0 && (index == 0.0 || fm == 0.0))
            }
            SourceSpec::Am {
                offset,
                modulation_offset,
                modulation_amplitude,
                delay,
                ..
            } => {
                *delay > period
                    || (*modulation_offset == 0.0
                        && *modulation_amplitude == 0.0
                        && (*delay < 0.0 || *offset == 0.0))
            }
        }
    }

    /// The drive of a source an orbit that starts at `start` and repeats
    /// every `period` cannot take, read under the timing defaults the
    /// waveform plays with: `None` when the source repeats with the period
    /// from `start` on. It does when its waveform repeats with the period
    /// from its time origin, or its drive does from `start` on: it has
    /// settled by then, or its delay is over and every period it repeats
    /// with divides the orbit's.
    pub(super) fn unrepeated_drive(
        spec: &crate::netlist::SourceSpec,
        period: Value,
        start: Value,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
    ) -> Option<SteadyDrive> {
        if Self::periodic_waveform(spec, period, context, pwl, false) {
            return None;
        }
        let drive = Self::steady_drive(spec, context, pwl);
        let repeats = match &drive {
            SteadyDrive::Constant => true,
            SteadyDrive::Settles { at } => *at <= start,
            SteadyDrive::Periodic { periods, from } => {
                *from <= start
                    && periods
                        .iter()
                        .all(|&source_period| integral_cycles(period / source_period))
            }
            SteadyDrive::Decays { .. } | SteadyDrive::Aperiodic => false,
        };
        (!repeats).then_some(drive)
    }

    /// Whether `spec`'s waveform jumps where it repeats: a pulse with an
    /// edge that takes no time, or wider than its period, or a repeating
    /// table with a step in it, or that ends at another value than the one it
    /// repeats from.
    pub(super) fn jumps_as_it_repeats(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
    ) -> bool {
        use crate::netlist::SourceSpec;
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            }
            | SourceSpec::RfPort { inner, .. } => Self::jumps_as_it_repeats(inner, context, pwl),
            SourceSpec::Pulse { v1, v2, .. } => {
                let (_, rise, fall, width, period) = Self::resolve_pulse_timing(spec, context);
                v1 != v2 && !(rise > 0.0 && fall > 0.0 && rise + width + fall <= period)
            }
            SourceSpec::Pwl {
                points,
                repeat_from: Some(start),
                ..
            } => !continuous_repeat(points, *start),
            SourceSpec::PwlFile {
                repeat_from: Some(start),
                ..
            } => pwl.file.is_some_and(|pwl| {
                !pwl.has_finite_segment_slopes_from(Some(*start))
                    || !pwl.repeat_values_match(*start)
            }),
            _ => false,
        }
    }

    /// Rise, width and fall of a pulse the transient must resolve.
    /// A bounded pulse that ended before the origin has no edges left.
    pub(super) fn pulse_span(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
    ) -> Option<Value> {
        use crate::netlist::SourceSpec;
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            }
            | SourceSpec::RfPort { inner, .. } => Self::pulse_span(inner, context),
            SourceSpec::Pulse { v1, v2, .. }
                if v1 != v2
                    && !Self::pulse_holds_v2(spec)
                    && !Self::burst_in_prehistory(spec, context) =>
            {
                let (_, rise, fall, width, _) = Self::resolve_pulse_timing(spec, context);
                Some(rise + width + fall)
            }
            _ => None,
        }
    }

    pub(super) fn periodic_waveform(
        spec: &crate::netlist::SourceSpec,
        period: Value,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
        require_continuity: bool,
    ) -> bool {
        use crate::netlist::SourceSpec;
        if Self::burst_in_prehistory(spec, context) {
            return true;
        }
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            } => Self::periodic_waveform(inner, period, context, pwl, require_continuity),
            SourceSpec::RfPort { inner, port } => {
                Self::periodic_waveform(inner, period, context, pwl, require_continuity)
                    && port.drive_tone().is_none_or(|(amplitude, frequency, _)| {
                        amplitude == 0.0
                            || frequency == 0.0
                            || integral_cycles(frequency.abs() * period)
                    })
            }
            SourceSpec::Dc(_)
            | SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::TrNoise { .. }
            | SourceSpec::TrRandom { .. } => true,
            SourceSpec::Sin {
                amplitude,
                frequency,
                delay,
                damping,
                phase,
                cycles,
                ..
            } => {
                let frequency = Self::resolve_sin_frequency(*frequency, context);
                Self::sine_is_constant(*amplitude, frequency, *damping, *phase)
                    || (*damping == 0.0
                        && cycles.is_none()
                        && *delay <= 0.0
                        && integral_cycles(frequency.abs() * period))
            }
            SourceSpec::MultiTone(source) => {
                source.sounding_tones().next().is_none()
                    || (source.damping == 0.0
                        && source.delay <= 0.0
                        && source
                            .sounding_tones()
                            .all(|tone| integral_cycles(tone.frequency * period)))
            }
            SourceSpec::Pulse {
                v1,
                v2,
                pulse_count,
                ..
            } => {
                if v1 == v2 {
                    return true;
                }
                let (delay, rise, fall, width, source_period) =
                    Self::resolve_pulse_timing(spec, context);
                // Solving backwards for TD can move the boundary by one
                // ulp. Check the first fall on the same clock as the source.
                let starts_periodically = delay <= 0.0
                    || Self::pulse_event_clocks(delay, rise, fall, width)[3] <= source_period;
                // A pulse wider than its period jumps at the wrap. A finite
                // train has a stop event and does not repeat indefinitely.
                (!require_continuity
                    || (rise > 0.0 && fall > 0.0 && rise + width + fall <= source_period))
                    && width >= 0.0
                    && starts_periodically
                    && (pulse_count.is_nan() || *pulse_count <= 0.0)
                    && integral_cycles(period / source_period)
            }
            SourceSpec::Pwl {
                points,
                delay,
                repeat_from,
            } => periodic_linear_points(
                points,
                period,
                *delay,
                *repeat_from,
                require_continuity,
                Self::pwl_zero_before_delay_in(context),
            ),
            SourceSpec::PwlFile { repeat_from, .. } => {
                let Some(file) = pwl.file else { return false };
                if file.time_scale <= 0.0 || !file.has_finite_segment_slopes_from(*repeat_from) {
                    return false;
                }
                match Self::steady_drive(spec, context, pwl) {
                    SteadyDrive::Constant => true,
                    SteadyDrive::Settles { at } => {
                        at < 0.0
                            || (at == 0.0
                                && Self::constant_waveform_over_orbit(spec, 0.0, context, pwl))
                    }
                    SteadyDrive::Periodic { periods, from } => {
                        from <= 0.0
                            && periods.iter().all(|&span| integral_cycles(period / span))
                            && (!require_continuity
                                || repeat_from.is_some_and(|start| file.repeat_values_match(start)))
                    }
                    _ => false,
                }
            }
            SourceSpec::Pat {
                vhi,
                vlo,
                delay,
                rise,
                fall,
                sample,
                data,
                repeat_count,
            } => {
                let Some((first, last, count)) = Self::pat_data_shape(data) else {
                    return false;
                };
                if Self::pat_is_constant(*vhi, *vlo, data, *repeat_count) {
                    return true;
                }
                if *repeat_count >= 0
                    || !integral_cycles(period / (count as Value * sample))
                    || Self::pat_periodic_from([*vhi, *vlo], [*delay, *rise, *fall], first, last)
                        > 0.0
                {
                    return false;
                }
                // The generated pattern starts and ends at the same
                // seam value. Check its segments without copying the table.
                let mut previous = None;
                let mut valid = true;
                Self::visit_pat_points(*vhi, *vlo, *rise, *fall, *sample, data, |time, value| {
                    let point = (time, value);
                    valid &= previous
                        .is_none_or(|prior| valid_linear_segment(prior, point, require_continuity));
                    previous = Some(point);
                });
                valid && previous.is_some()
            }
            SourceSpec::Exp { .. } => {
                Self::steady_drive(spec, context, pwl) == SteadyDrive::Constant
            }
            SourceSpec::ExpTrain(train) => train.is_constant(),
            // Periodic analyses refuse a changing bit sequence by name.
            SourceSpec::Prbs(prbs) => prbs.is_constant(),
            SourceSpec::Sffm {
                amplitude,
                carrier_freq,
                signal_freq,
                modulation_index,
                delay,
                ..
            } => {
                if *amplitude == 0.0 {
                    return Self::steady_drive(spec, context, pwl) == SteadyDrive::Constant;
                }
                let (fc, fm, mdi) =
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context);
                (!Self::sffm_reads_delay(context) || *delay <= 0.0)
                    && Self::source_time_component::<true>(spec, 0.0, context, pwl).is_finite()
                    && (fc == 0.0 || integral_cycles(fc.abs() * period))
                    && (mdi == 0.0 || fm == 0.0 || integral_cycles(fm.abs() * period))
            }
            SourceSpec::Am {
                modulation_offset,
                modulation_amplitude,
                modulating_freq,
                carrier_freq,
                delay,
                ..
            } => {
                if *modulation_offset == 0.0 && *modulation_amplitude == 0.0 {
                    return Self::steady_drive(spec, context, pwl) == SteadyDrive::Constant;
                }
                let (fm, fc) = Self::am_frequencies(*modulating_freq, *carrier_freq, context);
                *delay <= 0.0
                    && (*modulation_amplitude == 0.0 || integral_cycles(fm.abs() * period))
                    && integral_cycles(fc.abs() * period)
                    && Self::source_time_component::<true>(spec, 0.0, context, pwl).is_finite()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_pwl_time_scaling_preserves_periodicity_values_and_slopes() {
        for scale in [1e-30, 1e-18, 1e-12, 1.0, 1e12, 1e30] {
            let points = vec![(0.0, 0.0), (scale, 1.0), (2.0 * scale, 0.0)];
            assert!(
                periodic_linear_points(&points, 2.0 * scale, 0.0, Some(0.0), true, false),
                "scale={scale:e}"
            );
            let file_waveform =
                crate::device::pwl_file::PwlWaveform::new(vec![(0.0, 0.0), (1.0, 1.0), (2.0, 0.0)])
                    .unwrap()
                    .with_scaling(scale, 1.0, 0.0, 0.0);
            let file_spec = crate::netlist::SourceSpec::PwlFile {
                path: "owned-pwl-snapshot.csv".to_owned(),
                time_scale: scale,
                value_scale: 1.0,
                time_offset: 0.0,
                value_offset: 0.0,
                delay: 0.0,
                repeat_from: Some(0.0),
                wav_channel: None,
                data_rule: Default::default(),
            };
            assert!(
                VoltageSources::periodic_waveform(
                    &file_spec,
                    2.0 * scale,
                    None,
                    PwlSnapshot {
                        file: Some(&file_waveform),
                        sorted: false,
                    },
                    true,
                ),
                "scaled PWLFILE at scale={scale:e}"
            );
            for phase in [0.25_f64, 0.75, 1.25, 1.75, 4.25, 4.75, 5.25, 5.75] {
                let local = phase.rem_euclid(2.0);
                let expected = if local < 1.0 { local } else { 2.0 - local };
                let slope = if local < 1.0 { 1.0 } else { -1.0 };
                assert!(
                    (VoltageSources::pwl_time_component::<false>(
                        &points,
                        phase * scale,
                        0.0,
                        Some(0.0),
                        true,
                        false,
                    ) - expected)
                        .abs()
                        < 1e-14
                );
                assert!(
                    (VoltageSources::pwl_time_component::<true>(
                        &points,
                        phase * scale,
                        0.0,
                        Some(0.0),
                        true,
                        false,
                    ) * scale
                        - slope)
                        .abs()
                        < 1e-14
                );
            }
        }
    }

    #[test]
    fn autonomous_pwl_orbit_uses_played_levels_and_the_outgoing_endpoint() {
        use crate::config::SpiceDialect::{self, BestAvailable, Xyce};
        let table = crate::device::pwl_file::PwlWaveform::new(vec![
            (0.0, 0.0),
            (1.0, 0.5),
            (2.0, 0.5),
            (2.5, 0.0),
            (3.0, 0.5),
        ])
        .unwrap()
        .with_scaling(2.0, -2.0, -2.0, 1.0);
        let quiet = |card: &str, period, dialect: SpiceDialect| {
            let spec = crate::netlist::parse_source_spec_text(
                card,
                0,
                &crate::netlist::ParamContext::new(),
            )
            .unwrap();
            let context = VoltageSources::stateless_preview_context(0.01, period, dialect.into());
            let pwl = PwlSnapshot {
                file: Some(&table),
                sorted: true,
            };
            VoltageSources::constant_waveform_over_orbit(&spec, period, Some(context), pwl)
        };
        for card in [
            "PWL(-2 1 0 0 2 0 3 1 4 0)",
            r#"PWL FILE="kick.csv" TSCALE=2 VSCALE=-2 TOFFSET=-2 VOFFSET=1"#,
        ] {
            assert!(quiet(card, 1.0, BestAvailable));
            assert!(!quiet(card, 2.0, BestAvailable));
            assert!(!quiet(card, 5.0, BestAvailable));
            assert!(quiet(&format!("{card} TD=0.5"), 1.0, Xyce));
        }
        let held = "PWL(0 1 2 1) TD=0.5";
        assert!(quiet(held, 1.0, BestAvailable));
        assert!(!quiet(held, 1.0, Xyce));
        assert!(quiet(held, 0.25, Xyce));
        for at in [0.0, 0.5, 1.0] {
            let spike = format!("PWL(-1 0 {at} 0 {at} 1 {at} 0 2 0)");
            assert!(!quiet(&spike, 1.0, BestAvailable));
        }
    }

    #[test]
    fn delayed_pwl_prefix_must_match_the_repeated_tail() {
        let periodic = |points: &[_], delay, start, masked| {
            periodic_linear_points(points, 1.0, delay, Some(start), false, masked)
        };
        let points = [(-0.125, 0.), (0., 0.), (0.125, 1.), (0.75, 0.), (1., 0.)];
        let file = crate::device::pwl_file::PwlWaveform::new(points.to_vec())
            .unwrap()
            .with_scaling(2.0, 1.0, 0.0, 0.0);
        let late = 0.25 + f64::EPSILON;
        for (delay, covered) in [(-0.25, true), (0.125, true), (0.25, true), (late, false)] {
            for masked in [false, true] {
                assert_eq!(periodic(&points, delay, 0.0, masked), covered);
                let drive = VoltageSources::steady_pwl_drive(
                    file.raw_time_points(),
                    2.0 * delay,
                    Some(&file),
                    Some(0.0),
                    masked,
                );
                let from_zero = matches!(drive, SteadyDrive::Periodic { from, .. } if from <= 0.0);
                assert_eq!(from_zero, covered);
            }
        }
        // A nonzero prefix conflicts with a zero hold before TD.
        let shifted = points.map(|(time, value)| (time, value + 1.0));
        assert!(periodic(&shifted, 0.125, 0.0, false));
        assert!(!periodic(&shifted, 0.125, 0.0, true));
        // A jump on the mark changes the first pass.
        let jump = [(0., 0.), (0.25, 0.), (0.25, 1.), (0.75, 0.), (1.25, 0.)];
        assert!(!periodic(&jump, 0.0, 0.25, false));
    }

    #[test]
    fn steady_pwl_drive_drops_only_a_repeated_hold() {
        let points = [(0.0, 0.0), (5.0, 1.0), (100.0, 1.0)];
        let file = crate::device::pwl_file::PwlWaveform::new(points.to_vec())
            .unwrap()
            .with_scaling(2.0, 1.0, 3.0, 0.0);
        let drive = |start| {
            VoltageSources::steady_pwl_drive(
                file.raw_time_points(),
                1.0,
                Some(&file),
                Some(start),
                false,
            )
        };
        assert_eq!(drive(4.0), SteadyDrive::periodic([192.0], 12.0));
        assert_eq!(drive(5.0), SteadyDrive::Settles { at: 14.0 });
        assert_eq!(drive(7.0), SteadyDrive::Settles { at: 14.0 });
        let advanced = points.map(|(time, value)| (time - 5.0, value));
        for repeat in [None, Some(0.0), Some(2.0)] {
            assert!(periodic_linear_points(
                &advanced, 1.0, 0.0, repeat, true, false
            ));
        }
        assert!(!periodic_linear_points(
            &points,
            1.0,
            0.0,
            Some(5.0),
            true,
            false
        ));
    }

    #[test]
    fn steady_pwl_drive_settles_after_the_final_played_ramp_in_either_direction() {
        let raw = [(0., 1.), (1., 1.), (2., 2.), (3., 4.), (100., 4.)];
        for (scale, end) in [(2.0, 29.0), (-2.0, 21.0)] {
            let file = crate::device::pwl_file::PwlWaveform::new(raw.to_vec())
                .unwrap()
                .with_scaling(scale, 1.0, 20.0, 0.0);
            assert_eq!(
                VoltageSources::steady_pwl_drive(
                    file.raw_time_points(),
                    3.0,
                    Some(&file),
                    None,
                    false
                ),
                SteadyDrive::Settles { at: end },
            );
            let at = |time| file.published_at_repeating::<false>(time, None, 3.0);
            assert_ne!(at(end - 1.0), at(end));
            assert_eq!(at(end), at(end + 1.0));
        }
    }

    #[test]
    fn steady_pwl_drive_skips_only_hidden_returns_to_zero() {
        use SteadyDrive::{Constant, Settles};
        let points = [(0., 1.), (1., 0.), (3., 0.)];
        for offset in [-2.0, -1.0, -0.75] {
            let wave = crate::device::pwl_file::PwlWaveform::new(points.to_vec())
                .unwrap()
                .with_scaling(1., 1., offset, 0.);
            for repeat in [None, Some(1.25)] {
                let drive = VoltageSources::steady_pwl_drive(
                    wave.raw_time_points(),
                    5.,
                    Some(&wave),
                    repeat,
                    true,
                );
                assert_eq!(
                    drive,
                    if offset <= -1.0 {
                        Constant
                    } else {
                        Settles { at: 5.25 }
                    }
                );
            }
        }
        let spike = [(-1., 0.), (0., 1.), (0., 0.), (1., 0.)];
        assert_eq!(
            VoltageSources::steady_pwl_drive(spike.into_iter(), 5., None, None, true),
            Settles { at: 5. }
        );
    }

    #[test]
    fn steady_pwl_drive_waits_for_activation_of_an_advanced_table() {
        let points = [(0.0, 0.25), (0.5, 0.75), (1.0, 0.25)];
        let file = crate::device::pwl_file::PwlWaveform::new(points.to_vec())
            .unwrap()
            .with_scaling(1.0, 1.0, -200.0, 0.0);
        for (masked, from, end) in [(true, 100.0, 100.0), (false, -100.0, -99.0)] {
            let drive = |repeat| {
                VoltageSources::steady_pwl_drive(
                    points.into_iter(),
                    100.0,
                    Some(&file),
                    repeat,
                    masked,
                )
            };
            assert_eq!(drive(Some(0.0)), SteadyDrive::periodic([1.0], from));
            assert_eq!(drive(None), SteadyDrive::Settles { at: end });
        }
        let negative = points.map(|(time, value)| (time - 200.0, value));
        for masked in [false, true] {
            assert_eq!(
                periodic_linear_points(&negative, 1.0, 100.0, Some(-200.0), true, masked),
                !masked
            );
        }
        assert_eq!(
            VoltageSources::steady_pwl_drive(negative.into_iter(), 100.0, None, None, true),
            SteadyDrive::Settles { at: 100.0 }
        );
    }

    #[test]
    fn scaled_file_uses_raw_intervals_and_projected_repeat_activation() {
        let scale = 1e-6;
        for (first, offset, delay, skip, last) in [
            (1e12, -2e6, 0.0, 0.0, 0.25),
            (-1e12, 0.0, 1e6, 0.0, 0.25),
            (1e12, 0.0, -1e6, 0.125, 0.375),
        ] {
            let start = first + skip;
            let period = (1.0 - skip) * scale;
            let file = crate::device::pwl_file::PwlWaveform::new(vec![
                (first, 0.25),
                (first + 0.5, 0.75),
                (first + 1.0, last),
            ])
            .unwrap()
            .with_scaling(scale, 1.0, offset, 0.0);
            let spec = crate::netlist::SourceSpec::PwlFile {
                path: "clock.csv".into(),
                time_scale: scale,
                value_scale: 1.0,
                time_offset: offset,
                value_offset: 0.0,
                delay,
                repeat_from: Some(start),
                wav_channel: None,
                data_rule: Default::default(),
            };
            let snapshot = PwlSnapshot {
                file: Some(&file),
                sorted: false,
            };
            let from = (start * scale + offset) + delay;
            assert_eq!(
                VoltageSources::steady_drive(&spec, None, snapshot),
                SteadyDrive::periodic([period], from)
            );
            assert_eq!(
                VoltageSources::periodic_waveform(&spec, period, None, snapshot, true),
                from <= 0.0
            );
            assert!(!VoltageSources::jumps_as_it_repeats(&spec, None, snapshot));
            let rejected =
                |at| VoltageSources::unrepeated_drive(&spec, period, at, None, snapshot).is_some();
            assert!(!rejected(from.max(0.0)));
            if from > 0.0 {
                assert!(rejected(from.next_down()));
            }
        }
    }

    #[test]
    fn prescribed_pwl_current_checks_the_played_suffix_and_its_seam() {
        let history = [
            (-2., 1.),
            (-1., 0.),
            (-1., 1.),
            (0., 1.),
            (0.5, 0.),
            (1., 1.),
        ];
        for start in [-0.5, 0.] {
            assert!(periodic_linear_points(
                &history,
                1. - start,
                0.,
                Some(start),
                true,
                false
            ));
        }
        // A jump at the mark, inside the repeat or at the return still
        // forces a voltage impulse across a prescribed winding current.
        assert!(!continuous_repeat(&history, -1.));
        assert!(!continuous_repeat(&history, -2.));
        assert!(!continuous_repeat(&history, 0.25));
        let spec = crate::netlist::SourceSpec::Pwl {
            points: history.to_vec(),
            delay: 0.,
            repeat_from: Some(0.),
        };
        assert!(!VoltageSources::jumps_as_it_repeats(
            &spec,
            None,
            PwlSnapshot::default()
        ));

        let file = crate::device::pwl_file::PwlWaveform::new(vec![
            (-2e-309, 0.),
            (-1e-309, 1.),
            (0., 1.),
            (0.5, 0.),
            (1., 1.),
        ])
        .unwrap();
        assert!(!file.has_finite_segment_slopes());
        assert!(!file.has_finite_segment_slopes_from(Some(-1e-309)));
        assert!(file.has_finite_segment_slopes_from(Some(0.)));
    }

    #[test]
    fn tiny_raw_file_intervals_preserve_finite_physical_slopes() {
        let dt = 1e-312;
        let scale = 1e306;
        let file =
            crate::device::pwl_file::PwlWaveform::new(vec![(0.0, 0.0), (dt, 1.0), (2.0 * dt, 0.0)])
                .unwrap()
                .with_scaling(scale, 1.0, 0.0, 0.0);
        let spec = crate::netlist::SourceSpec::PwlFile {
            path: "tiny.csv".into(),
            time_scale: scale,
            value_scale: 1.0,
            time_offset: 0.0,
            value_offset: 0.0,
            delay: 0.0,
            repeat_from: Some(0.0),
            wav_channel: None,
            data_rule: Default::default(),
        };
        let snapshot = PwlSnapshot {
            file: Some(&file),
            sorted: false,
        };
        assert!(file.has_finite_segment_slopes());
        assert!(VoltageSources::periodic_waveform(
            &spec,
            (2.0 * dt) * scale,
            None,
            snapshot,
            true
        ));
        assert!(!VoltageSources::jumps_as_it_repeats(&spec, None, snapshot));
    }

    #[test]
    fn advanced_file_retains_the_authored_period_and_peak() {
        let scale = 5.0 * 2.0_f64.powi(-34);
        let offset = -1_310_720.0;
        let file = crate::device::pwl_file::PwlWaveform::new(vec![(0., 0.), (1., 1.), (2., 0.)])
            .unwrap()
            .with_scaling(scale, 1., offset, 0.);
        let spec = crate::netlist::SourceSpec::PwlFile {
            path: "advanced.csv".into(),
            time_scale: scale,
            value_scale: 1.,
            time_offset: offset,
            value_offset: 0.,
            delay: 0.,
            repeat_from: Some(0.),
            wav_channel: None,
            data_rule: Default::default(),
        };
        let snapshot = PwlSnapshot {
            file: Some(&file),
            sorted: false,
        };
        assert!(VoltageSources::periodic_waveform(
            &spec,
            2. * scale,
            None,
            snapshot,
            true
        ));
        assert!(!VoltageSources::jumps_as_it_repeats(&spec, None, snapshot));
        assert_eq!(
            VoltageSources::steady_drive(&spec, None, snapshot),
            SteadyDrive::periodic([2. * scale], offset)
        );
        for (right, slope) in [(false, 1.), (true, -1.)] {
            assert_eq!(
                file.derivative_limit_at_repeating(scale, Some(0.), right, 0.),
                slope / scale
            );
        }
    }

    #[test]
    fn pwl_interpolation_normalizes_time_before_scaling_voltage() {
        for (duration, amplitude) in [(1e-30, 1e-300), (1e30, 1e300)] {
            let points = [(0.0, 0.0), (duration, amplitude)];
            let actual = VoltageSources::pwl_time_component::<false>(
                &points,
                duration * 0.5,
                0.0,
                None,
                true,
                false,
            );
            assert!(
                (actual / amplitude - 0.5).abs() < 1e-14,
                "duration={duration:e}, amplitude={amplitude:e}, value={actual:e}"
            );
        }
    }

    #[test]
    fn inline_pwl_repeat_boundary_has_no_artificial_endpoint_hold() {
        for scale in [1e-30, 1e-18, 1e-12, 1.0, 1e12, 1e30] {
            let points = [(0.0, 1.0), (scale, 2.0)];
            assert!(periodic_linear_points(
                &points,
                scale,
                0.0,
                Some(0.0),
                false,
                false
            ));
            assert!(!periodic_linear_points(
                &points,
                scale,
                0.0,
                Some(0.0),
                true,
                false
            ));
            let seam = 2.0 * scale;
            assert_eq!(
                VoltageSources::pwl_time_component::<false>(
                    &points,
                    seam,
                    0.0,
                    Some(0.0),
                    true,
                    false
                ),
                2.0
            );
            assert!(
                VoltageSources::pwl_time_component::<true>(
                    &points,
                    seam,
                    0.0,
                    Some(0.0),
                    true,
                    false
                )
                .is_nan()
            );
            let after = VoltageSources::pwl_time_component::<false>(
                &points,
                seam.next_up(),
                0.0,
                Some(0.0),
                true,
                false,
            );
            assert!(
                (after - 1.0).abs() < 1e-14,
                "scale={scale:e}, after={after}"
            );
            assert!(
                (VoltageSources::pwl_time_component::<true>(
                    &points,
                    seam.next_up(),
                    0.0,
                    Some(0.0),
                    true,
                    false,
                ) * scale
                    - 1.0)
                    .abs()
                    < 1e-14
            );
        }
    }

    #[test]
    fn finished_bursts_drop_their_pss_clocks_only_after_the_final_change() {
        for (profile, card, quiet) in [
            ("rspice", "PULSE(0 1 -3u .1u .1u .5u 1u 1)", true),
            // The cutoff follows t=0 but its final low hold already began.
            ("rspice", "PULSE(0 1 -.75 .125 .125 .25 1 1)", true),
            ("qspice", "PULSE(0 1 -1.75 .125 .125 .25 1 2)", true),
            ("rspice", "PULSE(0 1 -1.015625 .25 .25 .5 1e15 1)", true),
            ("rspice", "PULSE(0 1 -.75 .125 .125 .25 1 1.125)", false),
            ("rspice", "PULSE(0 1 -.5 .125 .125 .25 1 1)", false),
            ("rspice", "PULSE(0 1 -.3u .1u .1u .5u 1u 1)", false),
            ("rspice", "PULSE(0 1 -.5 .1 .1 .5 1 .5)", false),
            ("ltspice", "PULSE(0 1 -3u .1u .1u .5u 1u 1)", false),
            ("qspice", "PULSE(0 1 -3u .1u)", true),
            ("qspice", "PULSE(0 1 -3u .1u .1u .5u)", true),
            ("rspice", "SIN(0 1 1G -3n 0 30 1)", true),
            ("ltspice", "SIN(0 1 1G -3n 1Meg 30 1)", true),
            ("qspice", "SIN(0 1 1G -3n 1Meg 30 1)", false),
            ("rspice", "EXP(1 2 .25u .1u .25u .1u)", true),
            ("rspice", "EXP(1 2 .25u .1u .25u .100001u)", false),
            ("rspice", "EXP(1 2 -.5u 0 -.25u 0)", true),
            ("rspice", "EXP(1 2 -.5u 0 .25u 0)", false),
            ("qspice", "EXP(1 2 .25u .1u 0 .1u)", true),
            ("qspice", "EXP(1 2 .25u .1u .25u .1u)", false),
            ("ltspice", "EXP(1 2 .25u .1u 0 .1u)", false),
            ("ltspice", "EXP(1 2 .25u .1u .25u .1u)", true),
            ("rspice", "EXP(1 2 .25u .1u 0 .1u 1u)", true),
            ("qspice", "EXP(1 2 .25u .1u 0 .100001u 1u)", false),
            ("ltspice", "EXP(1 2 .25u .1u .25u .1u 1u)", true),
            ("ltspice", "EXP(1 2 .25u .1u .25u .100001u 1u)", false),
            ("rspice", "PAT(1 0 -3u .1u .1u .5u b10) R=1", true),
            ("rspice", "PAT(1 0 -1u .1u .1u .5u b10) R=1", false),
        ] {
            let deck = crate::netlist::Netlist::parse(&format!(
                "advanced drive\n.options rspice_dialect={profile}\nI1 0 a {card}\n.end"
            ))
            .unwrap();
            let crate::netlist::ElementKind::CurrentSource(spec) = &deck.elements[0].kind else {
                panic!("unresolved waveform {card}");
            };
            let pwl = PwlSnapshot::default();
            assert_eq!(
                VoltageSources::periodic_waveform(spec, 1e-6, None, pwl, true),
                quiet,
                "{profile} {card}"
            );
            assert_eq!(
                VoltageSources::constant_waveform_over_orbit(spec, 1e-6, None, pwl),
                quiet,
                "{profile} {card}"
            );
            if quiet {
                assert_eq!(
                    VoltageSources::max_authored_tone_cycles(spec, 1e-6, None),
                    0.0
                );
                assert_eq!(VoltageSources::minimum_pss_interval(spec, None, pwl), None);
            }
        }
    }

    #[test]
    fn advanced_pat_uses_the_initial_plateau_and_last_changing_bit() {
        let source = |high, low, delay, data: &str, repeat_count| crate::netlist::SourceSpec::Pat {
            vhi: high,
            vlo: low,
            delay,
            rise: 0.25,
            fall: 0.25,
            sample: 1.0,
            data: data.into(),
            repeat_count,
        };
        let pwl = PwlSnapshot::default();
        let repeats = |spec: &crate::netlist::SourceSpec| {
            VoltageSources::periodic_waveform(spec, 2.0, None, pwl, true)
        };
        for data in ["B01", "B10"] {
            assert!(!repeats(&source(1., 0., -0.0625, data, -1)));
            assert!(repeats(&source(1., 0., -0.125, data, -1)));
            assert!(repeats(&source(1., 0., -2., data, -1)));
        }
        assert!(repeats(&source(1., -1., 0., "B10", -1)));
        for (spec, end) in [
            (source(1., 0., -11., "B1000", 2), -1.875),
            (source(1., 0., -9.0625, "B0111", 2), 0.0625),
            (source(0.5, 0.5, -8.25, "B1000", 2), -0.125),
        ] {
            assert_eq!(
                VoltageSources::steady_drive(&spec, None, pwl),
                SteadyDrive::Settles { at: end }
            );
            assert_eq!(repeats(&spec), end < 0.0);
        }
    }

    #[test]
    fn equal_pat_levels_can_have_a_nonconstant_repeat_seam() {
        let drive = |value, data: &str, repeat_count, delay| crate::netlist::SourceSpec::Pat {
            vhi: value,
            vlo: value,
            delay,
            rise: 1.0,
            fall: 2.0,
            sample: 4.0,
            data: data.into(),
            repeat_count,
        };
        let snapshot = PwlSnapshot::default();
        let pat = drive(0.5, "B10", -1, 0.0);
        assert_eq!(
            VoltageSources::steady_drive(&pat, None, snapshot),
            SteadyDrive::periodic([8.0], 0.5)
        );
        assert_eq!(
            VoltageSources::minimum_pss_interval(&pat, None, snapshot),
            Some(0.5)
        );
        assert!(!VoltageSources::constant_waveform_over_orbit(
            &pat, 8.0, None, snapshot
        ));
        let rejected = |spec: &crate::netlist::SourceSpec, period, start| {
            VoltageSources::unrepeated_drive(spec, period, start, None, snapshot).is_some()
        };
        assert!(rejected(&pat, 10.0, 100.0));
        assert!(rejected(&pat, 8.0, 0.0));
        assert!(!rejected(&pat, 8.0, 0.5));
        assert!(!rejected(&drive(0.5, "B01", -1, -1.0), 8.0, 0.0));
        assert!(rejected(&drive(0.5, "B10", 50, 0.0), 8.0, 24.0));
        for constant in [
            drive(0.0, "B10", -1, 0.0),
            drive(0.5, "B10", 0, 0.0),
            drive(0.5, "B101", -1, 0.0),
        ] {
            assert_eq!(
                VoltageSources::steady_drive(&constant, None, snapshot),
                SteadyDrive::Constant
            );
            assert!(!rejected(&constant, 10.0, 0.0));
        }
    }

    #[test]
    fn silent_tones_drop_their_clocks_but_keep_delayed_offsets() {
        use crate::config::SpiceDialect::{BestAvailable, Ngspice, Xyce};
        use SteadyDrive::{Constant, Decays, Settles};

        let step = Settles { at: 4.0 };
        let one = SteadyDrive::periodic([1.0], 0.0);
        let both = SteadyDrive::periodic([0.8, 1.0], 0.0);
        for (dialect, card, drive, regular) in [
            (BestAvailable, "SIN(0.5 0 1 4)", Constant, true),
            (BestAvailable, "SIN(0.5 0 1 4) TONE(0 2)", Constant, true),
            (BestAvailable, "SIN(0.5 1 0 4 0 90)", Constant, true),
            (
                BestAvailable,
                "SIN(0.5 1 0 4 1 90)",
                Decays { from: 4.0 },
                false,
            ),
            (Ngspice, "SFFM(0.5 0 1 0.3 1 4)", step.clone(), false),
            (Ngspice, "SFFM(0 0 1 0.3 1 4)", Constant, true),
            (BestAvailable, "SFFM(0.5 0 1 0.3 1 4)", Constant, true),
            (Xyce, "SFFM(0 1 0 0 1 4 30 60)", Constant, true),
            (Xyce, "SFFM(0 1 0 0.3 1 4 30 60)", one.clone(), true),
            (BestAvailable, "AM(0.5 0 0 1.25 1 4)", step, false),
            (BestAvailable, "AM(0 0 0 1.25 1 4)", Constant, true),
            (BestAvailable, "AM(0 1 0 1.25 1 0 90)", one, true),
            (BestAvailable, "AM(0 1 1 1.25 1)", both, false),
        ] {
            let mut sources = super::super::tests::current_source_with_waveform(card);
            sources.set_transient_context_with_dialect(0.01, 10.0, dialect);
            let spec = sources.source_specs[0].as_ref().unwrap();
            let context = sources.transient_context;
            let pwl = PwlSnapshot::default();
            assert_eq!(
                VoltageSources::steady_drive(spec, context, pwl),
                drive,
                "{card}"
            );
            assert_eq!(
                sources.has_regular_periodic_waveform(0, 1.0),
                regular,
                "{card}"
            );
            assert_eq!(
                VoltageSources::constant_waveform_over_orbit(spec, 6.0, context, pwl),
                drive == Constant,
                "{card}"
            );
            let initial = sources.value_at_time(0, 0.0);
            let moves = [0.25, 4.25, 5.0]
                .into_iter()
                .any(|time| (sources.value_at_time(0, time) - initial).abs() > 1e-12);
            assert_eq!(moves, drive != Constant, "{card}");
        }
    }

    #[test]
    fn regular_waveform_admission_covers_phase_corners_modulation_and_startup_prefixes() {
        let period = 1e-6;
        for (spec, regular) in [
            ("SIN(0.2m 1m 1meg 0 0 37)", true),
            ("SIN(0.2m 1m 1meg 0.1u 0 37)", false),
            ("SIN(0.2m 1m 1.00000001meg)", false),
            ("PULSE(0.2m 1m 0.1u 0.1u 0.1u 0.3u 1u)", true),
            ("PULSE(0.2m 1m 0.7u 0.1u 0.1u 0.3u 1u)", false),
            ("PULSE(0 1m 2n 1n 1n 6n 10n)", true),
            ("PULSE(0 1m 2.0001n 1n 1n 6n 10n)", false),
            ("PWL(0 0.2m 0.5u 1.2m 0.5u 1.2m 1u 0.2m) R=0", true),
            (
                "PAT(1m 0.2m 0 0.1u 0.1u 0.333333333333333333u b101) R=-1",
                true,
            ),
            ("PAT(1m 0.2m 0 0.1u 0.1u 0.5u b10) R=-1", false),
            ("SFFM(0 1m 2meg 0.3 1meg)", true),
            ("SFFM(0.2m 1m 2meg 0.3 1meg 0.3u 30 60)", true),
            ("SFFM(0.2m 1m 2meg 0.3 1.25meg)", false),
            ("AM(0 1m 1m 1meg 2meg)", true),
            ("AM(0 1m 1m 1.25meg 2meg)", false),
        ] {
            let sources = super::super::tests::current_source_with_waveform(spec);
            assert_eq!(
                sources.has_regular_periodic_waveform(0, period),
                regular,
                "{spec}"
            );
            if regular {
                for fraction in [0.0, 0.03459, 0.31233, 0.52347, 0.81234, 1.0] {
                    let time = period * fraction;
                    assert!(
                        (sources.value_at_time(0, time) - sources.value_at_time(0, time + period))
                            .abs()
                            < 1e-15,
                        "{spec}, t={time:e}"
                    );
                    assert!(
                        (sources.right_derivative_at_time(0, time)
                            - sources.right_derivative_at_time(0, time + period))
                        .abs()
                            < 1e-7,
                        "{spec}, derivative at {time:e}"
                    );
                }
            }
        }
    }
}
