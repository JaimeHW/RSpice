//! Structural periodicity and continuity of authored source waveforms.
//!
//! Sampling a waveform cannot prove periodicity: a nonperiodic drive can alias
//! on every shooting point. Certify its authored periods and piecewise-linear
//! continuity instead. Uncertified startup prefixes and cancelling combinations
//! of individually nonperiodic sources require a more general constraint model.

use super::*;
use crate::numerics::is_integral_cycle_count as integral_cycles;

/// `zero_before_delay`: the dialect's PWL rule for the time before TD
/// ([`VoltageSources::pwl_is_zero_before_delay`]).
fn periodic_linear_points(
    points: &[(Value, Value)],
    period: Value,
    delay: Value,
    time_offset: Value,
    repeat_from: Option<Value>,
    require_continuity: bool,
    zero_before_delay: bool,
) -> bool {
    let Some(&(first_time, first_value)) = points.first() else {
        return true;
    };
    if points.iter().all(|&(_, value)| value == first_value) {
        return !zero_before_delay || delay <= 0.0 || first_value == 0.0;
    }
    let Some(start) = repeat_from else {
        return false;
    };
    let start = start.max(first_time);
    let &(last, _) = points.last().unwrap();
    delay <= 0.0
        && delay + (time_offset + start) <= 0.0
        && last > start
        && integral_cycles(period / (last - start))
        && (!require_continuity || continuous_repeat(points, start))
}

/// Whether a table that repeats from `start` is continuous: it has no step,
/// and where it repeats from it holds the value it ends at.
fn continuous_repeat(points: &[(Value, Value)], start: Value) -> bool {
    let (Some(&(first_time, _)), Some(&(_, last_value))) = (points.first(), points.last()) else {
        return true;
    };
    VoltageSources::pwl_time_component::<false>(
        points,
        start.max(first_time),
        0.0,
        None,
        super::sorted_pwl_times(points),
        false,
    ) == last_value
        && points.windows(2).all(|pair| {
            let dt = pair[1].0 - pair[0].0;
            dt >= 0.0
                && (pair[0].1 == pair[1].1
                    || (dt > 0.0 && ((pair[1].1 - pair[0].1) / dt).is_finite()))
        })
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
    /// bounded PULSE train, a SIN limited to NCYCLES, a one-shot pulse.
    Settles { at: Value },
    /// Approaches a constant from `from` on (EXP, a damped SIN), which the
    /// run's own convergence test judges.
    Decays { from: Value },
    /// Never repeats: noise, a random source, an EXP train, a growing SIN.
    Aperiodic,
}

impl SteadyDrive {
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
                cycles,
                ..
            } => {
                let frequency = Self::resolve_sin_frequency(*frequency, context).abs();
                let delay = if delay.is_finite() { *delay } else { 0.0 };
                if *amplitude == 0.0 || frequency == 0.0 || !frequency.is_finite() {
                    SteadyDrive::Settles { at: delay }
                } else if let Some(cycles) = cycles.filter(|cycles| *cycles > 0.0) {
                    SteadyDrive::Settles {
                        at: delay + cycles / frequency,
                    }
                } else if *damping > 0.0 {
                    SteadyDrive::Decays { from: delay }
                } else if *damping < 0.0 {
                    SteadyDrive::Aperiodic
                } else {
                    SteadyDrive::periodic([1.0 / frequency], delay)
                }
            }
            SourceSpec::MultiTone(source) => {
                let periods: Vec<Value> = source
                    .sounding_tones()
                    .map(|tone| 1.0 / tone.frequency)
                    .collect();
                if periods.is_empty() {
                    SteadyDrive::Settles { at: source.delay }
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
                delay,
                rise,
                fall,
                width,
                period,
                pulse_count,
                ..
            } => {
                if v1 == v2 {
                    return SteadyDrive::Constant;
                }
                let (delay, rise, fall, width, period) =
                    Self::resolve_pulse_timing(*delay, *rise, *fall, *width, *period, context);
                if !(period.is_finite() && period > 0.0) {
                    SteadyDrive::Settles {
                        at: delay + rise + width + fall,
                    }
                } else if *pulse_count > 0.0 {
                    SteadyDrive::Settles {
                        at: Self::pulse_train_end(delay, period, *pulse_count),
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
                0.0,
                *repeat_from,
                Self::pwl_zero_before_delay_in(context),
            ),
            SourceSpec::PwlFile {
                time_scale,
                time_offset,
                delay,
                repeat_from,
                ..
            } => match pwl.file {
                Some(file) => Self::steady_pwl_drive(
                    file.unshifted_points(),
                    *delay,
                    *time_offset,
                    repeat_from.map(|start| time_scale * start),
                    Self::pwl_zero_before_delay_in(context),
                ),
                None => SteadyDrive::Aperiodic,
            },
            SourceSpec::Pat {
                vhi,
                vlo,
                delay,
                sample,
                data,
                repeat_count,
                ..
            } => {
                let Some((_, _, count)) = Self::pat_data_shape(data) else {
                    return SteadyDrive::Aperiodic;
                };
                let bits = data.as_bytes().get(1..).unwrap_or_default();
                if vhi == vlo || bits.iter().all(|&bit| Some(&bit) == bits.first()) {
                    return SteadyDrive::Constant;
                }
                let period = count as Value * sample;
                if *repeat_count < 0 {
                    SteadyDrive::periodic([period], *delay)
                } else {
                    SteadyDrive::Settles {
                        at: delay + (Value::from(*repeat_count) + 1.0) * period,
                    }
                }
            }
            SourceSpec::Exp {
                v1,
                v2,
                td1,
                tau1,
                td2,
                tau2,
            } => {
                if v1 == v2 {
                    return SteadyDrive::Constant;
                }
                let (_, _, td2, _) = Self::resolve_exp_timing(*td1, *tau1, *td2, *tau2, context);
                SteadyDrive::Decays { from: td2 }
            }
            SourceSpec::ExpTrain(train) => {
                if train.v1 == train.v2 {
                    SteadyDrive::Constant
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
                amplitude,
                carrier_freq,
                signal_freq,
                modulation_index,
                delay,
                ..
            } => {
                if *amplitude == 0.0 {
                    return SteadyDrive::Constant;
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
                modulating_freq,
                carrier_freq,
                delay,
                ..
            } => {
                let (modulating, carrier) =
                    Self::am_frequencies(*modulating_freq, *carrier_freq, context);
                SteadyDrive::periodic([1.0 / modulating.abs(), 1.0 / carrier.abs()], *delay)
            }
        }
    }

    /// A PWL table's drive: periodic over its repeated span when it repeats,
    /// else settled at its last knot. Before its delay it holds its first
    /// value, or is 0 where the dialect says so (`zero_before_delay`).
    fn steady_pwl_drive(
        points: impl Iterator<Item = (Value, Value)>,
        delay: Value,
        time_offset: Value,
        repeat_from: Option<Value>,
        zero_before_delay: bool,
    ) -> SteadyDrive {
        let points: Vec<(Value, Value)> = points.collect();
        let Some(&(first_time, first_value)) = points.first() else {
            return SteadyDrive::Constant;
        };
        let &(last, _) = points.last().unwrap_or(&(first_time, first_value));
        if points.iter().all(|&(_, value)| value == first_value) {
            return if zero_before_delay && delay > 0.0 && first_value != 0.0 {
                SteadyDrive::Settles { at: delay }
            } else {
                SteadyDrive::Constant
            };
        }
        match repeat_from {
            Some(start) if last > start.max(first_time) => {
                let start = start.max(first_time);
                SteadyDrive::periodic([last - start], delay + (time_offset + start))
            }
            _ => SteadyDrive::Settles {
                at: delay + (time_offset + last),
            },
        }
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
            SourceSpec::Pulse {
                v1,
                v2,
                delay,
                rise,
                fall,
                width,
                period,
                ..
            } if v1 != v2 => {
                let (_, rise, fall, width, period) =
                    Self::resolve_pulse_timing(*delay, *rise, *fall, *width, *period, context);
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
                ..
            } if vhi != vlo => {
                let (first, _, _) = Self::pat_data_shape(data)?;
                if data.as_bytes()[1..].iter().all(|&bit| bit == first) {
                    return None;
                }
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
                if *amplitude == 0.0 {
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
                ..
            } => {
                *amplitude == 0.0
                    || *delay > period
                    || (*damping == 0.0 && Self::resolve_sin_frequency(*frequency, context) == 0.0)
            }
            SourceSpec::MultiTone(source) => {
                source.sounding_tones().next().is_none() || source.delay > period
            }
            SourceSpec::Pulse { v1, v2, delay, .. } => v1 == v2 || *delay > period,
            SourceSpec::Exp {
                v1,
                v2,
                td1,
                tau1,
                td2,
                tau2,
            } => {
                let (td1, _, td2, _) = Self::resolve_exp_timing(*td1, *tau1, *td2, *tau2, context);
                v1 == v2 || (td1 > period && td2 > period)
            }
            SourceSpec::ExpTrain(train) => train.v1 == train.v2 || train.first_edge() > period,
            SourceSpec::Prbs(prbs) => prbs.first_ramp().is_none_or(|first| first > period),
            SourceSpec::Pwl {
                points,
                delay,
                repeat_from,
            } => {
                // Quiet until TD where the dialect zeroes the table there;
                // otherwise it holds its first value until its first knot.
                let zero_before_delay = Self::pwl_zero_before_delay_in(context);
                let quiet_until = match points.first() {
                    Some(_) if zero_before_delay => *delay,
                    Some(&(first_time, _)) => delay + first_time,
                    None => Value::INFINITY,
                };
                // A repeating profile can wrap before the first changed
                // knot; qualify only the non-repeating prefix here.
                quiet_until > period
                    || points.first().is_none_or(|&(_, first)| {
                        (!zero_before_delay || *delay <= 0.0 || first == 0.0)
                            && (points.iter().all(|&(_, value)| value == first)
                                || (repeat_from.is_none()
                                    && points.windows(2).all(|pair| {
                                        pair[0].0 + delay > period || pair[0].1 == pair[1].1
                                    })))
                    })
            }
            SourceSpec::PwlFile { delay, .. } => pwl.file.is_some_and(|file| {
                let quiet_until = if Self::pwl_zero_before_delay_in(context) {
                    *delay
                } else {
                    let (start, end) = file.time_range();
                    delay + start.min(end)
                };
                quiet_until > period
            }),
            SourceSpec::Pat {
                vhi, vlo, delay, ..
            } => vhi == vlo || *delay > period,
            SourceSpec::Sffm {
                offset,
                amplitude,
                delay,
                ..
            } => {
                let delayed = Self::sffm_reads_delay(context);
                (delayed && *delay > period)
                    || (*amplitude == 0.0 && (!delayed || *delay < 0.0 || *offset == 0.0))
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
            SourceSpec::Pulse {
                v1,
                v2,
                delay,
                rise,
                fall,
                width,
                period,
                ..
            } => {
                let (_, rise, fall, width, period) =
                    Self::resolve_pulse_timing(*delay, *rise, *fall, *width, *period, context);
                v1 != v2 && !(rise > 0.0 && fall > 0.0 && rise + width + fall <= period)
            }
            SourceSpec::Pwl {
                points,
                repeat_from: Some(start),
                ..
            } => !continuous_repeat(points, *start),
            SourceSpec::PwlFile {
                time_scale,
                repeat_from: Some(start),
                ..
            } => pwl.file.is_some_and(|pwl| {
                !pwl.has_finite_segment_slopes() || {
                    let points: Vec<_> = pwl.unshifted_points().collect();
                    !continuous_repeat(&points, time_scale * start)
                }
            }),
            _ => false,
        }
    }

    /// How long `spec`'s pulse takes to leave its initial value and come
    /// back: its rise, width and fall. `None` for any other waveform.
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
            SourceSpec::Pulse {
                v1,
                v2,
                delay,
                rise,
                fall,
                width,
                period,
                ..
            } if v1 != v2 => {
                let (_, rise, fall, width, _) =
                    Self::resolve_pulse_timing(*delay, *rise, *fall, *width, *period, context);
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
                cycles,
                ..
            } => {
                let frequency = Self::resolve_sin_frequency(*frequency, context);
                *amplitude == 0.0
                    || (*damping == 0.0
                        && cycles.is_none()
                        && (frequency == 0.0
                            || (*delay <= 0.0 && integral_cycles(frequency.abs() * period))))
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
                delay,
                rise,
                fall,
                width,
                period: source_period,
                pulse_count,
                ..
            } => {
                if v1 == v2 {
                    return true;
                }
                let (delay, rise, fall, width, source_period) = Self::resolve_pulse_timing(
                    *delay,
                    *rise,
                    *fall,
                    *width,
                    *source_period,
                    context,
                );
                // A pulse wider than its period jumps at the wrap. A finite
                // train has a stop event and does not repeat indefinitely.
                (!require_continuity
                    || (rise > 0.0 && fall > 0.0 && rise + width + fall <= source_period))
                    && width >= 0.0
                    && (delay <= 0.0 || delay <= source_period - (rise + width + fall))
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
                0.0,
                *repeat_from,
                require_continuity,
                Self::pwl_zero_before_delay_in(context),
            ),
            SourceSpec::PwlFile {
                time_scale,
                time_offset,
                delay,
                repeat_from,
                ..
            } => {
                let Some(pwl) = pwl.file else { return false };
                if *time_scale <= 0.0 || !pwl.has_finite_segment_slopes() {
                    return false;
                }
                let points: Vec<_> = pwl.unshifted_points().collect();
                periodic_linear_points(
                    &points,
                    period,
                    *delay,
                    *time_offset,
                    repeat_from.map(|start| time_scale * start),
                    require_continuity,
                    Self::pwl_zero_before_delay_in(context),
                )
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
                if vhi == vlo {
                    return true;
                }
                let Some((first, last, count)) = Self::pat_data_shape(data) else {
                    return false;
                };
                if data.as_bytes()[1..].iter().all(|&bit| bit == first) {
                    return true;
                }
                let mut points = Vec::new();
                Self::visit_pat_points(*vhi, *vlo, *rise, *fall, *sample, data, |time, value| {
                    points.push((time, value))
                });
                // The initial half-symbol is a hold; it equals the repeated
                // profile when the end bits agree. Other startup prefixes
                // need an explicit settled source-time origin.
                first == last
                    && *repeat_count < 0
                    && *delay <= 0.0
                    && integral_cycles(period / (count as Value * sample))
                    && periodic_linear_points(
                        &points,
                        period,
                        *delay,
                        0.0,
                        Some(0.0),
                        require_continuity,
                        false,
                    )
            }
            SourceSpec::Exp { v1, v2, .. } => v1 == v2,
            SourceSpec::ExpTrain(train) => train.v1 == train.v2,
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
                let (fc, fm, mdi) =
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context);
                (!Self::sffm_reads_delay(context) || *delay <= 0.0)
                    && Self::source_time_component::<true>(spec, 0.0, context, pwl).is_finite()
                    && (*amplitude == 0.0
                        || ((fc == 0.0 || integral_cycles(fc.abs() * period))
                            && (mdi == 0.0 || fm == 0.0 || integral_cycles(fm.abs() * period))))
            }
            SourceSpec::Am {
                modulating_freq,
                carrier_freq,
                delay,
                ..
            } => {
                let (fm, fc) = Self::am_frequencies(*modulating_freq, *carrier_freq, context);
                *delay <= 0.0
                    && integral_cycles(fm.abs() * period)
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
                periodic_linear_points(&points, 2.0 * scale, 0.0, 0.0, Some(0.0), true, false),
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
                0.0,
                Some(0.0),
                false,
                false
            ));
            assert!(!periodic_linear_points(
                &points,
                scale,
                0.0,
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
    fn regular_waveform_admission_covers_phase_corners_modulation_and_startup_prefixes() {
        let period = 1e-6;
        for (spec, regular) in [
            ("SIN(0.2m 1m 1meg 0 0 37)", true),
            ("SIN(0.2m 1m 1meg 0.1u 0 37)", false),
            ("SIN(0.2m 1m 1.00000001meg)", false),
            ("PULSE(0.2m 1m 0.1u 0.1u 0.1u 0.3u 1u)", true),
            ("PULSE(0.2m 1m 0.7u 0.1u 0.1u 0.3u 1u)", false),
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
