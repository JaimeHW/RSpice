//! Native source step limits. A run resolves the rates once, after it knows
//! the source time basis (including the original one on resume). A limit is
//! a pure function of the accepted clock, with no cursor for a retry to undo.

use super::*;
use crate::expr::{CompiledExpr, Context, Vm};
use crate::netlist::{ExpTrain, SinTimingRule, SourceSpec};

impl VoltageSources {
    /// Signed elapsed time at which a bounded SIN stops its phase.
    /// Native SIN reverses the phase for a negative frequency. Explicit
    /// LTspice and QSPICE cards reach a negative bound immediately at TD.
    pub(crate) fn sin_burst_duration(
        cycles: Option<Value>,
        frequency: Value,
        rule: SinTimingRule,
    ) -> Option<Value> {
        let frequency = if rule == SinTimingRule::Dialect {
            frequency.abs()
        } else {
            frequency
        };
        cycles
            .filter(|cycles| *cycles > 0.0)
            .filter(|_| frequency.is_finite() && frequency != 0.0)
            .map(|cycles| cycles / frequency)
    }

    /// The envelope age and, once the carrier stops, its held phase age.
    /// Subtracting a large delay from the exact stop clock need not recover
    /// the duration, including on the incoming derivative's side.
    #[inline]
    pub(super) fn sin_ages(
        time: Value,
        delay: Value,
        duration: Option<Value>,
        side: SourceTimeSide,
    ) -> (Value, Option<Value>) {
        let mut age = time - delay;
        if let Some(end) = duration {
            let clock = delay + end.max(0.0);
            if time == clock && end > 0.0 {
                age = end;
            }
            if time > clock || (time == clock && side != SourceTimeSide::LeftLimit) {
                return (age, Some(end));
            }
        }
        (age, None)
    }
}

/// The chord error, relative to amplitude, at the peaks of a sine. This
/// resolves a 100 kHz source every 0.247 us, independent of TSTEP.
const SINE_CHORD_TOLERANCE: Value = 3e-3;

/// One decaying term. A double exponential may have two onsets at a
/// single breakpoint. Both curvatures matter, even when their values
/// cancel at that clock and again at the other end of a proposed step.
struct Decay {
    start: Value,
    tau: Value,
    stop_age: Value,
}

impl Decay {
    #[inline]
    fn limit(&self, time: Value, maximum: Value) -> Value {
        let elapsed = time - self.start;
        if elapsed < 0.0 || elapsed >= self.stop_age {
            // The breakpoint owns the approach. A finite burst can
            // finish before the usual cutoff at 38 time constants.
            return maximum;
        }
        // For a step h in units of tau the chord error is bounded by
        // exp(-x) h²/8 at age x. Grow h from 0.04 along a quadratic below
        // 0.04 exp(x/2). This bounds the error by 0.0002 of the span
        // without evaluating an exponential or spending tiny steps on a tail.
        let age = elapsed / self.tau;
        let step = self.tau * (0.04 + age * (0.02 + 0.002 * age));
        maximum.min(step.max(time.next_up() - time))
    }
}

#[derive(Default)]
pub(crate) struct SourceStepLimits {
    /// The bound from tones that are present throughout the run.
    continuous: Option<Value>,
    timed: Vec<TimedLimit>,
    decays: Vec<Decay>,
    trains: Vec<ExpTrain>,
    probes: Option<Box<Probes>>,
}

enum Waveform {
    Voltage(usize),
    Current(usize),
}

/// A private evaluator never advances a device's integration history. The
/// predictor and accept paths can request the same ceiling at the same time.
struct Probes {
    sources: Vec<Waveform>,
    vm: Vm,
    cached: Option<(Value, Value, Value)>,
}

fn interpolation_limit(
    vm: &mut Vm,
    (program, mut context): (&CompiledExpr, Context<'_>),
    time: Value,
    mut width: Value,
) -> Value {
    let mut sample = |t| {
        context.time = t;
        vm.execute(program, &context)
    };
    let first = sample(time);
    for _ in 0..16 {
        let end = time + width;
        if end <= time.next_up() {
            break;
        }
        let last = sample(end);
        let mut scale = first.abs().max(last.abs());
        let mut error = 0.0_f64;
        // The midpoint and both endpoints of an even number of periods
        // can agree exactly. Include a non-dyadic point on either side.
        for fraction in [0.21132486540518713, 0.5, 0.7886751345948129] {
            let value = sample(time + fraction * width);
            let line = first + fraction * (last - first);
            scale = scale.max(value.abs());
            error = error.max((value - line).abs());
        }
        let tolerance = 1e-12 + SINE_CHORD_TOLERANCE * scale;
        if !error.is_finite() || error <= tolerance {
            break;
        }
        width *= (tolerance / error).sqrt().clamp(0.125, 0.8);
    }
    width.max(time.next_up() - time)
}

struct TimedLimit {
    start: Value,
    end: Value,
    step: Value,
}

impl SourceStepLimits {
    pub(crate) fn new(circuit: &crate::circuit::CircuitData) -> Self {
        let mut limits = Self::default();
        let voltage = &circuit.voltage_sources;
        let current = &circuit.current_sources;
        for (specs, context) in [
            (&voltage.source_specs, voltage.transient_context),
            (&current.source_specs, current.transient_context),
        ] {
            for spec in specs.iter().flatten() {
                limits.include(spec, context);
            }
        }
        let mut sources = Vec::new();
        let mut tone = |start, end, hz: Value| {
            if hz.is_finite() && hz > 0.0 {
                limits.bound(start, end, Self::tone_step(hz));
            }
        };
        for (n, source) in circuit
            .behavioral_sources
            .voltage_sources
            .iter()
            .enumerate()
        {
            if source.transient_tones(&mut tone) {
                sources.push(Waveform::Voltage(n));
            }
        }
        for (n, source) in circuit
            .behavioral_sources
            .current_sources
            .iter()
            .enumerate()
        {
            if source.transient_tones(&mut tone) {
                sources.push(Waveform::Current(n));
            }
        }
        if !sources.is_empty() {
            limits.probes = Some(Box::new(Probes {
                sources,
                vm: Vm::new(),
                cached: None,
            }));
        }
        limits
    }

    fn include(&mut self, spec: &SourceSpec, context: Option<TransientSourceContext>) {
        match spec {
            SourceSpec::Distortion { inner, .. } => self.include(inner, context),
            SourceSpec::RfPort { inner, port } => {
                self.include(inner, context);
                if let Some((amplitude, frequency, _)) = port.drive_tone() {
                    self.tone(amplitude, frequency.abs(), 0.0);
                }
            }
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => self.include(transient, context),
            SourceSpec::Sin {
                amplitude,
                frequency,
                delay,
                damping,
                cycles,
                timing_rule,
                ..
            } => {
                let frequency = VoltageSources::resolve_sin_frequency(*frequency, context);
                let duration = VoltageSources::sin_burst_duration(*cycles, frequency, *timing_rule);
                self.tone_until(*amplitude, frequency, *delay, duration);
                if *amplitude != 0.0 {
                    let end = duration
                        .filter(|_| *timing_rule == SinTimingRule::Ltspice)
                        .map_or(Value::INFINITY, |end| delay + end.max(0.0));
                    self.envelope(*delay, *damping, end);
                }
            }
            SourceSpec::MultiTone(source) => {
                if let Some(highest) = source.highest_frequency() {
                    self.tone(1.0, highest, source.delay);
                    self.envelope(source.delay, source.damping, Value::INFINITY);
                }
            }
            SourceSpec::Exp { v1, v2, .. } if v1 != v2 => {
                let (rise, rise_tau, fall, fall_tau) =
                    VoltageSources::resolve_exp_timing(spec, context);
                if rise != fall || rise_tau != fall_tau {
                    self.decay(rise, rise_tau, Value::INFINITY);
                    self.decay(fall, fall_tau, Value::INFINITY);
                }
            }
            SourceSpec::ExpTrain(train) if train.v1 != train.v2 => self.trains.push(train.clone()),
            SourceSpec::Sffm {
                amplitude,
                carrier_freq,
                modulation_index,
                signal_freq,
                delay,
                ..
            } => {
                let (carrier, signal, index) = VoltageSources::sffm_parameters(
                    *carrier_freq,
                    *modulation_index,
                    *signal_freq,
                    context,
                );
                // Resolve both the instantaneous deviation and the rate at
                // which it changes. A small index can still modulate a slow
                // carrier much faster than its own frequency.
                let rate = if index == 0.0 {
                    carrier.abs()
                } else {
                    (carrier.abs() + (index * signal).abs()).max(signal.abs())
                };
                let start = if VoltageSources::sffm_reads_delay(context) {
                    *delay
                } else {
                    0.0
                };
                self.tone(*amplitude, rate, start);
            }
            SourceSpec::Am {
                modulation_offset,
                modulation_amplitude,
                modulating_freq,
                carrier_freq,
                delay,
                ..
            } => {
                let (signal, carrier) =
                    VoltageSources::am_frequencies(*modulating_freq, *carrier_freq, context);
                // The product introduces both sidebands. Their greater
                // absolute frequency is |fc| + |fm|, and exceeds that of
                // any unsuppressed carrier.
                if *modulation_amplitude != 0.0 {
                    self.tone(*modulation_amplitude, carrier.abs() + signal.abs(), *delay);
                } else {
                    self.tone(*modulation_offset, carrier.abs(), *delay);
                }
            }
            _ => {}
        }
    }

    fn decay(&mut self, start: Value, tau: Value, end: Value) {
        // An ideal edge needs its breakpoint alone. Infinite fields mean
        // that the source never makes that transition.
        if start.is_finite() && tau.is_finite() && tau > 0.0 {
            self.decays.push(Decay {
                start,
                tau,
                stop_age: (end - start).min(38.0 * tau),
            });
        }
    }

    fn tone(&mut self, amplitude: Value, frequency: Value, delay: Value) {
        self.tone_until(amplitude, frequency, delay, None);
    }

    fn tone_until(
        &mut self,
        amplitude: Value,
        frequency: Value,
        delay: Value,
        duration: Option<Value>,
    ) {
        let frequency = frequency.abs();
        if amplitude == 0.0 || !frequency.is_finite() || frequency <= 0.0 {
            return;
        }
        let step = Self::tone_step(frequency);
        self.bound(delay, duration.map_or(Value::INFINITY, |d| delay + d), step);
    }

    fn tone_step(frequency: Value) -> Value {
        (8.0 * SINE_CHORD_TOLERANCE).sqrt() / (std::f64::consts::TAU * frequency)
    }

    fn envelope(&mut self, delay: Value, damping: Value, end: Value) {
        if damping > 0.0 {
            self.decay(delay, damping.recip(), end);
        } else if damping < 0.0 {
            self.bound(delay, end, 0.04 / -damping);
        }
    }

    fn bound(&mut self, start: Value, end: Value, step: Value) {
        if start <= 0.0 && end.is_infinite() {
            self.continuous = Some(self.continuous.map_or(step, |old| old.min(step)));
        } else if end > 0.0 {
            self.timed.push(TimedLimit { start, end, step });
        }
    }

    #[inline]
    pub(crate) fn for_step(
        &mut self,
        circuit: &crate::circuit::CircuitData,
        time: Value,
        maximum: Value,
    ) -> Value {
        let maximum = self.limit(time, maximum);
        let Some(probes) = self.probes.as_deref_mut() else {
            return maximum;
        };
        let Probes {
            sources,
            vm,
            cached,
        } = probes;
        if let Some((t, width, bound)) = *cached
            && t == time
            && width == maximum
        {
            return bound;
        }
        let behavioral = &circuit.behavioral_sources;
        let mut bound = maximum;
        for source in sources {
            let waveform = match *source {
                Waveform::Voltage(n) => behavioral.voltage_sources[n].prescribed_time_program(),
                Waveform::Current(n) => behavioral.current_sources[n].prescribed_time_program(),
            };
            if let Some(waveform) = waveform {
                bound = bound.min(interpolation_limit(vm, waveform, time, bound));
            }
        }
        *cached = Some((time, maximum, bound));
        bound
    }

    #[inline]
    pub(crate) fn limit(&self, time: Value, maximum: Value) -> Value {
        let start = self.continuous.map_or(maximum, |bound| maximum.min(bound));
        let bound = self.timed.iter().fold(start, |bound, tone| {
            if time >= tone.start && time < tone.end {
                bound.min(tone.step)
            } else {
                bound
            }
        });
        let mut bound = self
            .decays
            .iter()
            .fold(bound, |bound, decay| decay.limit(time, bound));
        for train in &self.trains {
            let edges = train.recent_edges(time);
            for (edge, tau) in edges.into_iter().zip([train.tau1, train.tau2]) {
                if let Some(start) = edge
                    && tau > 0.0
                    && tau.is_finite()
                {
                    bound = Decay {
                        start,
                        tau,
                        stop_age: 38.0 * tau,
                    }
                    .limit(time, bound);
                }
            }
        }
        bound
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SpiceDialect;

    #[test]
    fn a_burst_only_releases_its_own_carrier_at_the_resolved_clock() {
        let mut limits = SourceStepLimits::default();
        let end = 0.1 + 1.25 / 1e6;
        let burst = SourceSpec::Sin {
            amplitude: 1.0,
            frequency: -1e6,
            phase: 0.0,
            offset: 0.0,
            delay: 0.1,
            damping: 1e3,
            cycles: Some(1.25),
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        limits.include(&burst, None);
        let active = limits.limit(0.1, 1.0);
        assert!(active < 3e-8);
        let held = limits.limit(end, 1.0);
        assert!((4e-5..5e-5).contains(&held));
        assert_eq!(limits.limit(0.2, 1.0), 1.0);
        limits.tone(1.0, 1e3, 0.0);
        let other = limits.limit(0.0, 1.0);
        assert_eq!(limits.limit(end, 1.0), other);
        assert_eq!(limits.limit(end.next_down(), 1.0), active);
        assert_eq!(limits.limit(end, 1e-6), 1e-6);
    }

    #[test]
    fn only_the_ltspice_burst_releases_its_envelope_at_the_stop_clock() {
        for damping in [1e3, -1e3] {
            for timing_rule in [
                SinTimingRule::Dialect,
                SinTimingRule::Ltspice,
                SinTimingRule::Qspice,
            ] {
                let mut limits = SourceStepLimits::default();
                let burst = SourceSpec::Sin {
                    offset: 0.0,
                    amplitude: 1.0,
                    frequency: 1e6,
                    delay: 0.1,
                    damping,
                    phase: 0.0,
                    cycles: Some(1.25),
                    timing_rule,
                };
                limits.include(&burst, None);
                let end: Value = 0.1 + 1.25 / 1e6;
                assert!(limits.limit(end.next_down(), 1.0) < 3e-8);
                let held = limits.limit(end, 1.0);
                if timing_rule == SinTimingRule::Ltspice {
                    assert_eq!(held, 1.0);
                } else {
                    assert!((4e-5..5e-5).contains(&held));
                }
            }
        }
    }

    #[test]
    fn a_signed_burst_reverses_phase_but_keeps_the_same_clock() {
        let sine = |frequency, phase, amplitude| SourceSpec::Sin {
            amplitude,
            frequency,
            phase,
            offset: 0.0,
            delay: 0.1,
            damping: 0.0,
            cycles: Some(1.25),
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        let reverse = sine(-10.0, 0.37, 1.0);
        let forward = sine(10.0, -0.37, -1.0);
        let mut limits = SourceStepLimits::default();
        limits.include(&reverse, None);
        assert!((0.0024..0.0025).contains(&limits.limit(0.1, 1.0)));
        let end = 0.1 + 1.25 / 10.0;
        let value =
            |spec, time| VoltageSources::evaluate_source_at_time_with_context(spec, time, None);
        for time in [0.05, 0.1, 0.137, end, 0.27] {
            assert_eq!(value(&reverse, time), value(&forward, time));
        }
        assert_eq!(value(&reverse, 0.27), value(&reverse, end));
        let slope = |side| {
            VoltageSources::source_time_component_on_side::<true>(
                &reverse,
                end,
                None,
                PwlSnapshot::default(),
                side,
            )
        };
        assert!(slope(SourceTimeSide::LeftLimit).abs() > 1.0);
        assert_eq!(slope(SourceTimeSide::RightLimit), 0.0);
    }

    #[test]
    fn modulation_limits_follow_the_active_spectrum_and_the_dialects_delay() {
        let limit = |spec, dialect, time| {
            let mut limits = SourceStepLimits::default();
            limits.include(
                &spec,
                Some(VoltageSources::stateless_preview_context(
                    0.01,
                    1.0,
                    crate::netlist::SourceRules::from(dialect),
                )),
            );
            limits.limit(time, 1.0)
        };
        let am = |modulation_amplitude| SourceSpec::Am {
            offset: 0.0,
            modulation_offset: 1.0,
            modulation_amplitude,
            modulating_freq: 900.0,
            carrier_freq: 100.0,
            delay: 0.1,
            phase_modulation: 0.0,
            phase_carrier: 0.0,
        };
        let fm = |modulation_index| SourceSpec::Sffm {
            offset: 0.0,
            amplitude: 1.0,
            modulation_index,
            signal_freq: 1000.0,
            carrier_freq: 100.0,
            delay: 0.1,
            phase_modulation: 0.0,
            phase_carrier: 0.0,
        };
        let native = SpiceDialect::BestAvailable;
        let carrier = limit(am(0.0), native, 0.1);
        let sideband = limit(am(0.5), native, 0.1);
        assert!((carrier / sideband - 10.0).abs() < 1e-12);
        assert_eq!(limit(am(0.5), native, 0.05), 1.0);
        assert_eq!(limit(fm(0.0), native, 0.05), carrier);
        assert_eq!(limit(fm(0.01), native, 0.05), sideband);
        assert!(limit(fm(10.0), native, 0.05) < sideband / 10.0);
        assert_eq!(limit(fm(0.01), SpiceDialect::Ngspice, 0.05), 1.0);
        assert_eq!(limit(fm(0.01), SpiceDialect::Ngspice, 0.1), sideband);
    }

    #[test]
    fn exponential_limits_start_at_each_resolved_edge_and_expire_locally() {
        let context = |dialect| {
            Some(VoltageSources::stateless_preview_context(
                0.1,
                100.0,
                crate::netlist::SourceRules::from(dialect),
            ))
        };
        let spec = SourceSpec::Exp {
            v1: 1.0,
            v2: -1.0,
            td1: 1.0,
            tau1: 0.0,
            td2: 10.0,
            tau2: 0.01,
            timing_rule: Default::default(),
        };
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            let mut limits = SourceStepLimits::default();
            limits.include(&spec, context(dialect));
            assert_eq!(limits.limit(0.0, 1.0), 1.0);
            let expected = if dialect == SpiceDialect::Ngspice {
                0.004
            } else {
                1.0
            };
            assert_eq!(limits.limit(1.0, 1.0), expected);
            assert_eq!(limits.limit(10.0, 1.0), 0.0004);
            assert_eq!(limits.limit(11.0, 1.0), 1.0);
            assert_eq!(limits.limit(10.0, 1.0), 0.0004);
        }
    }

    #[test]
    fn coincident_exponential_edges_keep_both_rates_and_preserve_pulse_area() {
        let mut limits = SourceStepLimits::default();
        let spec = SourceSpec::Exp {
            v1: 0.0,
            v2: 1.0,
            td1: 3.0,
            tau1: 0.001,
            td2: 3.0,
            tau2: 1.0,
            timing_rule: Default::default(),
        };
        limits.include(&spec, None);
        let mut t = 3.0;
        let mut area = 0.0;
        let mut count = 0;
        let value = |t| VoltageSources::evaluate_source_at_time_with_context(&spec, t, None);
        while t < 41.0 {
            let step = limits.limit(t, 1e3);
            area += 0.5 * (value(t) + value(t + step)) * step;
            t += step;
            count += 1;
            assert!(count < 400);
        }
        assert!((area - 0.999).abs() < 0.001, "area {area}");
        assert_eq!(limits.limit(t, 1e3), 1e3);
    }

    #[test]
    fn source_limits_follow_wrapped_current_and_voltage_on_retries() {
        let mut circuit = crate::circuit::CircuitData::new();
        let excitation = |frequency, delay| SourceExcitation {
            dc_value: 0.0,
            ac_magnitude: 1.0,
            ac_phase: 0.0,
            source_spec: Some(SourceSpec::DcAcTransient {
                dc_value: 0.0,
                ac_magnitude: 1.0,
                ac_phase: 0.0,
                transient: Box::new(SourceSpec::Sin {
                    offset: 0.0,
                    amplitude: 1.0,
                    frequency,
                    delay,
                    damping: 0.0,
                    phase: 0.0,
                    cycles: None,
                    timing_rule: crate::netlist::SinTimingRule::Dialect,
                }),
            }),
        };
        circuit
            .voltage_sources
            .add_with_ac_and_spec("V1".into(), 1, 0, 1, excitation(1.0, 0.0));
        circuit
            .current_sources
            .add_with_ac_and_spec("I1".into(), 2, 0, excitation(0.0, 0.1));
        // Only the ngspice reading turns the second source's zero into 1/TSTOP.
        for dialect in [SpiceDialect::Ngspice, SpiceDialect::BestAvailable] {
            circuit
                .current_sources
                .set_transient_context_with_dialect(0.01, 0.25, dialect);
            let limits = SourceStepLimits::new(&circuit);
            let step = limits.limit(0.0, 1.0);
            assert!((0.024..0.025).contains(&step));
            assert_eq!(
                limits.limit(0.1, 1.0),
                if dialect == SpiceDialect::Ngspice {
                    step / 4.0
                } else {
                    step
                }
            );
            assert_eq!(limits.limit(0.09, 1.0), step);
            assert_eq!(limits.limit(0.1, 0.001), 0.001);
        }
    }
}
