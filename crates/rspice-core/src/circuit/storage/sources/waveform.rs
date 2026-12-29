//! Shared waveform evaluation and analytic right-hand time derivatives.

use super::*;

impl VoltageSources {
    /// Regular derivatives of order >= 2 vanish on either open side of a
    /// piecewise affine source. Value/slope jumps and their distributional
    /// derivatives remain separate; this does not certify continuity.
    pub(super) fn affine_side_higher_derivative(
        spec: &crate::netlist::SourceSpec,
        pwl: PwlSnapshot<'_>,
    ) -> Option<Value> {
        use crate::netlist::SourceSpec;
        match spec {
            SourceSpec::Dc(_)
            | SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::Pulse { .. }
            | SourceSpec::Prbs(_)
            | SourceSpec::Pwl { .. } => Some(0.0),
            SourceSpec::PwlFile { .. } => pwl.file.map(|_| 0.0),
            SourceSpec::Distortion { inner, .. } => Self::affine_side_higher_derivative(inner, pwl),
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::affine_side_higher_derivative(transient, pwl)
            }
            // An RF port can add a tone even when its inner source is affine.
            _ => None,
        }
    }

    pub(super) fn regular_periodic_derivative(
        spec: &crate::netlist::SourceSpec,
        period: Value,
        order: usize,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
    ) -> bool {
        Self::periodic_waveform(spec, period, context, pwl, true)
            && (order <= 1
                || Self::constant_waveform_over_orbit(spec, period, context, pwl)
                || Self::higher_time_derivative(spec, 0.0, order, context).is_some())
    }

    /// Higher derivatives requested by hidden algebraic charge/flux constraints.
    /// Keep complex powers scaled until the final real component is selected.
    pub(super) fn higher_time_derivative(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        order: usize,
        context: Option<TransientSourceContext>,
    ) -> Option<Value> {
        Self::higher_time_derivative_on_side(
            spec,
            time,
            order,
            context,
            PwlSnapshot::default(),
            SourceTimeSide::Published,
        )
    }

    /// Finite derivatives on the selected side. This never supplies the
    /// distributional impulses associated with a discontinuous waveform.
    pub(super) fn higher_time_derivative_on_side(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        order: usize,
        context: Option<TransientSourceContext>,
        pwl: PwlSnapshot<'_>,
        side: SourceTimeSide,
    ) -> Option<Value> {
        use crate::netlist::SourceSpec;
        use rspice_veriloga_runtime::arithmetic::ScaledValue as S;
        if Self::constant_waveform_over_orbit(spec, time, context, PwlSnapshot::default()) {
            return Some(0.0);
        }
        fn multiply(a: [S; 2], b: [S; 2]) -> Option<[S; 2]> {
            Some([
                S::sum_products_div(
                    [[a[0], b[0]], [a[1].negated(), b[1]]].into_iter(),
                    S::new(1.0),
                )
                .ok()?,
                S::sum_products_div([[a[0], b[1]], [a[1], b[0]]].into_iter(), S::new(1.0)).ok()?,
            ])
        }
        let tone = |amplitude: Value,
                    omega: Value,
                    phase: Value,
                    damping: Value,
                    elapsed: Value,
                    component: usize| {
            if amplitude == 0.0 || elapsed < 0.0 {
                return Some(0.0);
            }
            let decay = (-damping * elapsed).exp();
            if decay == 0.0 || !decay.is_finite() {
                return None;
            }
            let angle = omega * elapsed + phase;
            let mut result = [S::new(angle.cos()), S::new(angle.sin())];
            let mut factor = [S::new(-damping), S::new(omega)];
            let mut power = order;
            while power != 0 {
                if power & 1 != 0 {
                    result = multiply(result, factor)?;
                }
                power >>= 1;
                if power != 0 {
                    factor = multiply(factor, factor)?;
                }
            }
            let scaled = result[component]
                .multiply(S::new(amplitude))
                .multiply(S::new(decay));
            let value = scaled.binary64();
            (value.is_finite() && (value != 0.0 || scaled.is_zero())).then_some(value)
        };
        // Differentiate the active analytic branch only. A delayed carrier
        // has zero regular derivatives on its incoming side even at a jump.
        let modulated = |[fc, fm]: [Value; 2], timing: Option<[Value; 3]>, coefficients| {
            let [elapsed, phase_c, phase_m] = match timing {
                Some([delay, _, _])
                    if time < delay || (time == delay && side == SourceTimeSide::LeftLimit) =>
                {
                    return Some(0.0);
                }
                Some([delay, c, m]) => [time - delay, c, m],
                None => [time, 0.0, 0.0],
            };
            let clock = |frequency, phase: Value| {
                let rate = std::f64::consts::TAU * frequency;
                [rate * elapsed + phase.to_radians(), rate]
            };
            let limits = context.map(|ctx| ctx.resource_limits).unwrap_or_default();
            crate::expr::TimeDerivatives::modulated_sine_derivative(
                clock(fc, phase_c),
                clock(fm, phase_m),
                coefficients,
                order,
                limits.max_result_values,
                &crate::abort_signal::NoAbort,
            )
            .ok()
        };
        match spec {
            SourceSpec::Dc(_) | SourceSpec::Ac { .. } | SourceSpec::DcAc { .. } => Some(0.0),
            SourceSpec::Distortion { inner, .. } => {
                Self::higher_time_derivative_on_side(inner, time, order, context, pwl, side)
            }
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::higher_time_derivative_on_side(transient, time, order, context, pwl, side)
            }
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
                if time == *delay && side == SourceTimeSide::LeftLimit {
                    return Some(0.0);
                }
                let frequency = Self::resolve_sin_frequency(*frequency, context);
                let duration = Self::sin_burst_duration(*cycles, frequency, *timing_rule);
                let (elapsed, held) = Self::sin_ages(time, *delay, duration, side);
                if let Some(end) = held {
                    if *timing_rule == crate::netlist::SinTimingRule::Ltspice {
                        return Some(0.0);
                    }
                    return tone(
                        *amplitude,
                        0.0,
                        std::f64::consts::TAU * frequency * end + phase,
                        *damping,
                        elapsed,
                        1,
                    );
                }
                tone(
                    *amplitude,
                    std::f64::consts::TAU * frequency,
                    *phase,
                    *damping,
                    elapsed,
                    1,
                )
            }
            SourceSpec::MultiTone(source) => {
                if time == source.delay && side == SourceTimeSide::LeftLimit {
                    return Some(0.0);
                }
                let terms = source
                    .tones()
                    .iter()
                    .map(|tone_of| {
                        tone(
                            tone_of.amplitude,
                            std::f64::consts::TAU * tone_of.frequency,
                            tone_of.phase,
                            source.damping,
                            time - source.delay,
                            1,
                        )
                        .map(|value| (value, 1.0))
                    })
                    .collect::<Option<Vec<_>>>()?;
                rspice_veriloga_runtime::arithmetic::sum_products(terms.into_iter()).ok()
            }
            SourceSpec::RfPort { inner, port } => {
                let base =
                    Self::higher_time_derivative_on_side(inner, time, order, context, pwl, side)?;
                let drive = match port.drive_tone() {
                    Some((amplitude, frequency, phase)) => tone(
                        amplitude,
                        std::f64::consts::TAU * frequency,
                        phase,
                        0.0,
                        time,
                        0,
                    )?,
                    None => 0.0,
                };
                rspice_veriloga_runtime::arithmetic::sum_products(
                    [(base, 1.0), (drive, 1.0)].into_iter(),
                )
                .ok()
            }
            SourceSpec::Sffm {
                amplitude,
                carrier_freq,
                modulation_index,
                signal_freq,
                delay,
                phase_modulation,
                phase_carrier,
                ..
            } if side != SourceTimeSide::Published => {
                let (fc, fm, mdi) =
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context);
                modulated(
                    [fc, fm],
                    Self::sffm_reads_delay(context).then_some([
                        *delay,
                        *phase_carrier,
                        *phase_modulation,
                    ]),
                    [*amplitude, 0.0, mdi],
                )
            }
            SourceSpec::Am {
                modulation_offset,
                modulation_amplitude,
                modulating_freq,
                carrier_freq,
                delay,
                phase_modulation,
                phase_carrier,
                ..
            } if side != SourceTimeSide::Published => {
                let (fm, fc) = Self::am_frequencies(*modulating_freq, *carrier_freq, context);
                modulated(
                    [fc, fm],
                    Some([*delay, *phase_carrier, *phase_modulation]),
                    [*modulation_offset, *modulation_amplitude, 0.0],
                )
            }
            // PAT segments are affine. Validate the selected pattern and
            // segment before assigning it zero regular curvature.
            SourceSpec::Pat { .. } if side != SourceTimeSide::Published => {
                Self::source_time_component_on_side::<true>(spec, time, context, pwl, side)
                    .is_finite()
                    .then_some(0.0)
            }
            SourceSpec::Exp {
                v1,
                v2,
                timing_rule,
                ..
            } if side != SourceTimeSide::Published => {
                let (timing, sample, quartered) = Self::exp_sample_clock(spec, context, time);
                let rate = timing_rule.higher_derivative(
                    [*v1, *v2],
                    timing,
                    sample,
                    side == SourceTimeSide::LeftLimit,
                    order,
                )?;
                Some(if quartered {
                    rate * 0.25_f64.powf(order as Value)
                } else {
                    rate
                })
            }
            SourceSpec::ExpTrain(train) if side != SourceTimeSide::Published => {
                train.higher_derivative(time, side == SourceTimeSide::LeftLimit, order)
            }
            // Discontinuous derivatives cannot be replaced by zero between
            // knots; doing so would lose an impulse in a constrained state.
            _ if side != SourceTimeSide::Published => {
                Self::affine_side_higher_derivative(spec, pwl)
            }
            _ => None,
        }
    }

    fn exp_sample_clock(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
        time: Value,
    ) -> ([Value; 4], Value, bool) {
        use crate::netlist::{ExpTimingRule, SourceSpec};
        let (td1, tau1, td2, tau2) = Self::resolve_exp_timing(spec, context);
        if td2 == Value::NEG_INFINITY
            && let SourceSpec::Exp {
                td2: relative,
                timing_rule: ExpTimingRule::Qspice,
                ..
            } = spec
            && relative.is_finite()
        {
            // The absolute return clock can overflow into the past even
            // though its residual is finite. Sample in TD1's coordinates.
            let age = time - td1;
            if age.is_finite() {
                return ([0., tau1, *relative, tau2], age, false);
            }
            // Both onsets are now far behind the sample. Quarter the
            // clocks together and undo that scaling in the derivatives.
            return (
                [0., tau1 * 0.25, *relative * 0.25, tau2 * 0.25],
                time * 0.25 - td1 * 0.25,
                true,
            );
        }
        ([td1, tau1, td2, tau2], time, false)
    }

    /// Detect unresolved analysis defaults through the same parameter
    /// resolvers used by evaluation. Compare parameters, never sampled
    /// waveform values (which could alias at the chosen times).
    pub(super) fn source_needs_time_basis(
        spec: &crate::netlist::SourceSpec,
        rules: crate::netlist::SourceRules,
    ) -> bool {
        use crate::netlist::SourceSpec;
        let contexts = [(1.0, 1.0), (2.0, 3.0)].map(|(tstep, tstop)| {
            Some(TransientSourceContext {
                tstep,
                tstop,
                ltspice_exp_step: None,
                rules,
                xyce_breakpoint_tolerance: Some(0.0),
                resource_limits: crate::resource::ResourceLimits::default(),
            })
        });
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::RfPort { inner, .. }
            | SourceSpec::DcTransient {
                transient: inner, ..
            }
            | SourceSpec::AcTransient {
                transient: inner, ..
            }
            | SourceSpec::DcAcTransient {
                transient: inner, ..
            } => Self::source_needs_time_basis(inner, rules),
            SourceSpec::Pulse {
                timing_rule,
                rise,
                fall,
                width,
                ..
            } => {
                // The PW and PER caps can hide the dependence on TSTOP
                // at both probe times for a short pulse.
                if *timing_rule == crate::netlist::PulseTimingRule::Qspice
                    && !width.is_nan()
                    && (*rise == 0.0 || *fall == 0.0)
                {
                    return true;
                }
                let resolved = contexts.map(|context| Self::resolve_pulse_timing(spec, context));
                resolved[0] != resolved[1]
            }
            SourceSpec::Sin { frequency, .. } => {
                Self::resolve_sin_frequency(*frequency, contexts[0])
                    != Self::resolve_sin_frequency(*frequency, contexts[1])
            }
            SourceSpec::Exp { .. } => {
                let resolved = contexts.map(|context| Self::resolve_exp_timing(spec, context));
                resolved[0] != resolved[1]
            }
            SourceSpec::ExpTrain(_) | SourceSpec::Prbs(_) | SourceSpec::MultiTone(_) => false,
            SourceSpec::Sffm {
                carrier_freq,
                modulation_index,
                signal_freq,
                ..
            } => {
                let resolved = contexts.map(|context| {
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context)
                });
                resolved[0] != resolved[1]
            }
            SourceSpec::Am {
                modulating_freq,
                carrier_freq,
                ..
            } => {
                let resolved = contexts
                    .map(|context| Self::am_frequencies(*modulating_freq, *carrier_freq, context));
                resolved[0] != resolved[1]
            }
            SourceSpec::Dc(_)
            | SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::Pwl { .. }
            | SourceSpec::PwlFile { .. }
            | SourceSpec::Pat { .. }
            | SourceSpec::TrNoise { .. }
            | SourceSpec::TrRandom { .. } => false,
        }
    }

    /// SFFM's carrier, signal frequency and modulation index under
    /// `context`. An omitted field takes the default the rules choose
    /// ([`crate::netlist::SourceRules::default_for`]); an authored one is
    /// read by the dialect.
    pub(super) fn sffm_parameters(
        carrier_freq: Value,
        modulation_index: Value,
        signal_freq: Value,
        context: Option<TransientSourceContext>,
    ) -> (Value, Value, Value) {
        use crate::netlist::OmittedField;
        let omitted = |field| Self::omitted_default(field, context, 0.0);
        let index = if modulation_index.is_nan() {
            omitted(OmittedField::SffmIndex)
        } else {
            modulation_index
        };
        match Self::pulse_dialect(context) {
            // Xyce keeps an authored zero frequency.
            crate::config::SpiceDialect::Xyce => {
                let frequency = |authored: Value, field| {
                    if authored.is_nan() {
                        omitted(field)
                    } else {
                        authored
                    }
                };
                (
                    frequency(carrier_freq, OmittedField::SffmCarrier),
                    frequency(signal_freq, OmittedField::SffmSignal),
                    index,
                )
            }
            crate::config::SpiceDialect::BestAvailable => {
                // QSPICE reads an authored zero FC or FS as one cycle over the
                // stop time, and an authored MDI or a negative frequency as
                // written, with no limit at FC/FS.
                let one_cycle = Self::modulated_frequency_default(1.0, context);
                let frequency = |authored: Value, field| {
                    if authored.is_nan() {
                        omitted(field)
                    } else if authored != 0.0 {
                        authored
                    } else {
                        one_cycle
                    }
                };
                (
                    frequency(carrier_freq, OmittedField::SffmCarrier),
                    frequency(signal_freq, OmittedField::SffmSignal),
                    index,
                )
            }
            crate::config::SpiceDialect::Ngspice => {
                // ngspice's manual (section 4.1) gives a zero field its
                // default, FC 500/TSTOP and FM 5/TSTOP; a negative FC reads as
                // zero.
                let fc = if carrier_freq.is_nan() {
                    omitted(OmittedField::SffmCarrier)
                } else if carrier_freq > 0.0 {
                    carrier_freq
                } else {
                    Self::modulated_frequency_default(500.0, context)
                };
                let fm = if signal_freq.is_nan() {
                    omitted(OmittedField::SffmSignal)
                } else if signal_freq != 0.0 {
                    signal_freq
                } else {
                    Self::modulated_frequency_default(5.0, context)
                };
                // ngspice limits MDI with an if/else-if chain, not a symmetric
                // clamp: a negative FM makes FC/FM negative, and any MDI above
                // that ratio lands on the ratio itself. clamp(0.0, ratio) panics.
                let ratio = fc / fm;
                let mdi = if index > ratio {
                    ratio
                } else if index < 0.0 {
                    0.0
                } else {
                    index
                };
                (fc, fm, mdi)
            }
        }
    }

    /// AM's modulating and carrier frequencies under `context`: ngspice's
    /// alone, which gives an omitted or non-positive one its default.
    pub(super) fn am_frequencies(
        modulating_freq: Value,
        carrier_freq: Value,
        context: Option<TransientSourceContext>,
    ) -> (Value, Value) {
        use crate::netlist::OmittedField;
        let frequency = |authored: Value, field| {
            if authored.is_finite() && authored > 0.0 {
                authored
            } else {
                Self::omitted_default(field, context, 0.0)
            }
        };
        (
            frequency(modulating_freq, OmittedField::AmModulating),
            frequency(carrier_freq, OmittedField::AmCarrier),
        )
    }

    /// A slope `spec` never exceeds in a transient: that of a constant or of a
    /// sine, which has no jumps. None of any other source.
    pub(super) fn steepest_slope_of(
        spec: &crate::netlist::SourceSpec,
        context: Option<TransientSourceContext>,
    ) -> Option<Value> {
        use crate::netlist::SourceSpec;

        let slope = match spec {
            SourceSpec::Dc(_) | SourceSpec::Ac { .. } | SourceSpec::DcAc { .. } => 0.0,
            SourceSpec::Distortion { inner, .. } => Self::steepest_slope_of(inner, context)?,
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::steepest_slope_of(transient, context)?
            }
            SourceSpec::Sin {
                amplitude,
                frequency,
                damping,
                delay,
                cycles,
                timing_rule,
                ..
            } if *damping >= 0.0 => {
                let frequency = Self::resolve_sin_frequency(*frequency, context);
                if Self::sin_burst_duration(*cycles, frequency, *timing_rule)
                    .is_some_and(|duration| delay + duration <= *delay)
                {
                    return None;
                }
                let omega = std::f64::consts::TAU * frequency;
                amplitude.abs() * (omega.abs() + damping)
            }
            _ => return None,
        };
        slope.is_finite().then_some(slope)
    }

    #[inline]
    pub(super) fn source_time_component<const DERIVATIVE: bool>(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        context: Option<TransientSourceContext>,
        pwl_waveform: PwlSnapshot<'_>,
    ) -> Value {
        Self::source_time_component_on_side::<DERIVATIVE>(
            spec,
            time,
            context,
            pwl_waveform,
            SourceTimeSide::Published,
        )
    }

    #[inline]
    pub(super) fn source_time_component_on_side<const DERIVATIVE: bool>(
        spec: &crate::netlist::SourceSpec,
        time: Value,
        context: Option<TransientSourceContext>,
        pwl_waveform: PwlSnapshot<'_>,
        side: SourceTimeSide,
    ) -> Value {
        use crate::netlist::SourceSpec;
        use std::f64::consts::PI;

        match spec {
            SourceSpec::Distortion { inner, .. } => {
                Self::source_time_component_on_side::<DERIVATIVE>(
                    inner,
                    time,
                    context,
                    pwl_waveform,
                    side,
                )
            }
            // A port that declares a power or a frequency is a large-signal RF
            // generator, and its drive rides on whatever the source itself was
            // given. ngspice drops the source's own DC here; that would step
            // the node by the bias between the operating point and the first
            // transient sample, so the DC is kept.
            SourceSpec::RfPort { inner, port } => {
                Self::source_time_component_on_side::<DERIVATIVE>(
                    inner,
                    time,
                    context,
                    pwl_waveform,
                    side,
                ) + if DERIVATIVE {
                    port.drive_tone()
                        .map_or(0.0, |(amplitude, frequency, phase)| {
                            let omega = 2.0 * PI * frequency;
                            -amplitude * omega * (omega * time + phase).sin()
                        })
                } else {
                    port.drive_at(time).unwrap_or(0.0)
                }
            }
            SourceSpec::Dc(v) => {
                if DERIVATIVE {
                    0.0
                } else {
                    *v
                }
            }
            SourceSpec::Ac { .. } => 0.0, // AC sources are DC=0 in transient
            // TRNOISE expands into a PWL sample train before circuit
            // construction; an unexpanded spec is zero-mean by definition.
            SourceSpec::TrNoise { .. } => 0.0,
            SourceSpec::TrRandom { parameter2, .. } => {
                if DERIVATIVE {
                    0.0
                } else {
                    *parameter2
                }
            }
            SourceSpec::DcAc { dc_value, .. } => {
                if DERIVATIVE {
                    0.0
                } else {
                    *dc_value
                }
            }
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::source_time_component_on_side::<DERIVATIVE>(
                    transient,
                    time,
                    context,
                    pwl_waveform,
                    side,
                )
            }
            SourceSpec::Pulse {
                v1,
                v2,
                pulse_count,
                timing_rule,
                ..
            } => {
                let xyce_boundaries =
                    Self::pulse_dialect(context) == crate::config::SpiceDialect::Xyce;
                let (delay, rise, fall, width, period) = Self::resolve_pulse_timing(spec, context);
                if Self::pulse_holds_v2(spec)
                    && (time > delay + rise
                        || (time == delay + rise && side == SourceTimeSide::RightLimit))
                {
                    return if DERIVATIVE { 0.0 } else { *v2 };
                }
                let end = Self::pulse_train_end(
                    delay,
                    period,
                    rise + width + fall,
                    *pulse_count,
                    *timing_rule,
                    Some(time),
                );
                if DERIVATIVE
                    && let Some(rate) = Self::pulse_rate_on_side(
                        [*v1, *v2],
                        [delay, rise, fall, width, period],
                        end,
                        time,
                        side,
                    )
                {
                    return rate;
                }
                if side != SourceTimeSide::Published {
                    return Self::pulse_limit::<DERIVATIVE>(
                        [*v1, *v2],
                        [delay, rise, fall, width, period],
                        end,
                        time,
                        side,
                    );
                }
                if time < delay {
                    return if DERIVATIVE { 0.0 } else { *v1 };
                }
                // ngspice vsrcload.c: a positive eighth argument bounds the
                // waveform to that many periods, after which it holds V1 for
                // the rest of the run.
                // QSPICE publishes the outgoing value at the cutoff.
                // Every profile uses the outgoing slope there. A jump in
                // value has its own one-sided event, separate from this rate.
                if time > end
                    || (time == end
                        && (DERIVATIVE || *timing_rule == crate::netlist::PulseTimingRule::Qspice))
                {
                    return if DERIVATIVE { 0.0 } else { *v1 };
                }
                // A positive rise can round onto the same clock as
                // the start of the next cycle. That cycle does not exist
                // at a bounded train's cutoff. Keep the incoming level.
                if time == end && rise > 0.0 && time + rise == time {
                    return Self::pulse_limit::<false>(
                        [*v1, *v2],
                        [delay, rise, fall, width, period],
                        end,
                        time,
                        SourceTimeSide::LeftLimit,
                    );
                }
                let breakpoint_tolerance = || {
                    context
                        .and_then(|context| context.xyce_breakpoint_tolerance)
                        .unwrap_or_else(|| 2.0 * crate::numerics::xyce_hard_min_timestep(time))
                };
                if Self::narrow_advanced_fall(delay, fall)
                    && let Some(value) = Self::advanced_pulse_fall::<DERIVATIVE>(
                        [*v1, *v2],
                        [delay, rise, fall, width, period],
                        time,
                        side,
                        if xyce_boundaries && !DERIVATIVE {
                            breakpoint_tolerance()
                        } else {
                            0.0
                        },
                    )
                {
                    return value;
                }
                let t_rel = Self::pulse_elapsed(time, delay, period);
                let repeating_period = if xyce_boundaries {
                    period.is_finite() && period != 0.0
                } else {
                    period.is_finite() && period > 0.0
                };
                let t = if repeating_period
                    && (t_rel > period || (t_rel == period && delay < -period))
                {
                    t_rel - period * (t_rel / period).floor()
                } else {
                    t_rel
                };
                // Low-duty pulses spend most samples between the end of the
                // fall and the next reset. Check both margins in parallel,
                // leaving Xyce's accepted-step tolerance and all corners to
                // the full evaluator.
                let margin = Self::pulse_phase_margin(time);
                if !DERIVATIVE
                    && !xyce_boundaries
                    && ((t > rise + width + fall + margin) & (t < period - margin))
                {
                    return *v1;
                }
                let t = Self::published_pulse_phase::<DERIVATIVE>(
                    [delay, rise, fall, width, period],
                    time,
                    t,
                );
                if DERIVATIVE {
                    // At a corner the initializer needs the outgoing slope.
                    // An instantaneous jump has no finite derivative at the
                    // published value and cannot supply a regular flux rate.
                    let t = if repeating_period && t == period {
                        0.0
                    } else {
                        t
                    };
                    return if t < 0.0 || t > rise + width + fall {
                        0.0
                    } else if t == 0.0 && rise == 0.0 && v1 != v2 {
                        Value::NAN
                    } else if t < rise {
                        sides::pulse_slope(*v1, *v2, rise)
                    } else if t < rise + width {
                        0.0
                    } else if t < rise + width + fall {
                        sides::pulse_slope(*v2, *v1, fall)
                    } else if fall == 0.0 && v1 != v2 && xyce_boundaries {
                        Value::NAN
                    } else {
                        0.0
                    };
                }
                if xyce_boundaries {
                    // Mirror Xyce 7.10 PulseData::updateSource branch-for-
                    // branch. Its tolerance follows the transient hard
                    // minimum timestep at the current accepted time and is
                    // deliberately unrelated to the static source tstep. A
                    // real transient supplies that accepted controller state;
                    // only stateless waveform previews derive a target-time
                    // fallback because they have no accepted state.
                    let breakpoint_tolerance = breakpoint_tolerance();
                    let rise_width = rise + width;
                    let end = rise_width + fall;
                    if t <= 0.0 || (t > end && (t - end).abs() > breakpoint_tolerance) {
                        *v1
                    } else if t > rise
                        && (t - rise).abs() > breakpoint_tolerance
                        && (t < rise_width || (t - rise_width).abs() < breakpoint_tolerance)
                    {
                        *v2
                    } else if t > 0.0 && (t <= rise || (t - rise).abs() < breakpoint_tolerance) {
                        // At the origin the accepted-state tolerance is zero.
                        // An exact rise endpoint still belongs to this segment;
                        // falling through would extrapolate the falling edge
                        // backward across the entire pulse width.
                        if rise != 0.0 {
                            crate::numerics::interpolate_segment((0.0, *v1), (rise, *v2), t)
                        } else {
                            *v1
                        }
                    } else if fall != 0.0 {
                        // Subtracting a large plateau clock from its rounded
                        // end can lose most of the fall duration.
                        if t == end && end > rise_width {
                            return *v1;
                        }
                        crate::numerics::interpolate_segment(
                            (0.0, *v2),
                            (fall, *v1),
                            t - rise_width,
                        )
                    } else {
                        *v2
                    }
                } else if t <= 0.0 || t >= rise + width + fall {
                    *v1
                } else if t < rise {
                    crate::numerics::interpolate_segment((0.0, *v1), (rise, *v2), t)
                } else if t < rise + width {
                    *v2
                } else if t < rise + width + fall {
                    crate::numerics::interpolate_segment(
                        (0.0, *v2),
                        (fall, *v1),
                        t - (rise + width),
                    )
                } else {
                    *v1
                }
            }
            SourceSpec::Sin {
                offset,
                amplitude,
                frequency,
                delay,
                damping,
                phase,
                cycles,
                timing_rule,
            } => {
                if time < *delay
                    || (time == *delay
                        && (side == SourceTimeSide::LeftLimit
                            || (!DERIVATIVE && side == SourceTimeSide::Published)))
                {
                    // An instantaneous burst publishes the incoming value
                    // at TD. The outgoing limit owns its final phase.
                    return if DERIVATIVE {
                        0.0
                    } else {
                        offset + amplitude * phase.sin()
                    };
                }
                let frequency = Self::resolve_sin_frequency(*frequency, context);
                let duration = Self::sin_burst_duration(*cycles, frequency, *timing_rule);
                let (elapsed, held) = Self::sin_ages(time, *delay, duration, side);
                let omega = 2.0 * PI * frequency;
                if let Some(end) = held {
                    let frozen = *timing_rule == crate::netlist::SinTimingRule::Ltspice;
                    if DERIVATIVE && frozen {
                        return 0.0;
                    }
                    let age = if frozen { end } else { elapsed };
                    let held = amplitude * (-damping * age).exp() * (omega * end + phase).sin();
                    if DERIVATIVE {
                        -damping * held
                    } else {
                        offset + held
                    }
                } else {
                    let angle = omega * elapsed + phase;
                    if DERIVATIVE {
                        amplitude
                            * (-damping * elapsed).exp()
                            * (omega * angle.cos() - damping * angle.sin())
                    } else {
                        offset + amplitude * (-damping * elapsed).exp() * angle.sin()
                    }
                }
            }
            SourceSpec::MultiTone(source) => {
                if DERIVATIVE {
                    source.slope_at(time, side == SourceTimeSide::LeftLimit)
                } else {
                    source.value_at(time)
                }
            }
            SourceSpec::Pwl {
                points,
                delay,
                repeat_from,
            } => {
                let zero_before_delay = Self::pwl_zero_before_delay_in(context);
                if side != SourceTimeSide::Published {
                    Self::pwl_limit::<DERIVATIVE>(
                        points,
                        time,
                        *delay,
                        *repeat_from,
                        side,
                        zero_before_delay,
                    )
                } else {
                    Self::pwl_time_component::<DERIVATIVE>(
                        points,
                        time,
                        *delay,
                        *repeat_from,
                        pwl_waveform.sorted,
                        zero_before_delay,
                    )
                }
            }
            SourceSpec::PwlFile {
                path,
                time_scale,
                value_scale,
                time_offset,
                value_offset,
                delay,
                repeat_from,
                wav_channel,
                data_rule,
            } => {
                let zero_before_delay = Self::pwl_zero_before_delay_in(context);
                let play = |waveform: &crate::device::pwl_file::PwlWaveform| {
                    if side != SourceTimeSide::Published {
                        Self::pwl_file_limit::<DERIVATIVE>(
                            waveform,
                            time,
                            *delay,
                            *repeat_from,
                            side,
                            zero_before_delay,
                        )
                    } else if zero_before_delay && time < *delay {
                        0.0
                    } else {
                        waveform.published_at_repeating::<DERIVATIVE>(time, *repeat_from, *delay)
                    }
                };
                if let Some(waveform) = pwl_waveform.file {
                    return play(waveform);
                }
                let resource_limits = context
                    .map(|context| context.resource_limits)
                    .unwrap_or_default();
                match Self::load_pwl_waveform_cached_with_limits(
                    path,
                    *time_scale,
                    *value_scale,
                    *time_offset,
                    *value_offset,
                    (*wav_channel, *data_rule),
                    resource_limits,
                ) {
                    Ok(waveform) => play(&waveform),
                    Err(err) => {
                        // Built only for a failure: the key reads the file's
                        // standing, which a played table never needs again.
                        let key = PwlCacheKey::new(
                            path,
                            *time_scale,
                            *value_scale,
                            *time_offset,
                            *value_offset,
                            (*wav_channel, *data_rule),
                        );
                        let message = format!("failed to load PWL file '{path}': {err}");
                        Self::log_pwl_error_once(
                            key,
                            &message,
                            resource_limits.max_shared_cache_bytes,
                        );
                        if DERIVATIVE {
                            Value::NAN
                        } else {
                            *value_offset
                        }
                    }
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
                if side != SourceTimeSide::Published {
                    Self::pat_limit::<DERIVATIVE>(
                        [*vhi, *vlo],
                        [*delay, *rise, *fall, *sample],
                        data,
                        *repeat_count,
                        time,
                        side,
                    )
                } else {
                    Self::pat_time_component::<DERIVATIVE>(
                        *vhi,
                        *vlo,
                        *delay,
                        *rise,
                        *fall,
                        *sample,
                        data,
                        *repeat_count,
                        time,
                    )
                }
            }
            SourceSpec::Exp {
                v1,
                v2,
                timing_rule,
                ..
            } => {
                let (timing, sample, quartered) = Self::exp_sample_clock(spec, context, time);
                let value =
                    Self::exp_limit::<DERIVATIVE>([*v1, *v2], timing, *timing_rule, sample, side);
                if DERIVATIVE && quartered {
                    value * 0.25
                } else {
                    value
                }
            }
            SourceSpec::ExpTrain(train) => {
                if !DERIVATIVE && side == SourceTimeSide::Published {
                    return train.published_value(time);
                }
                let (value, slope) = train.value_and_slope(time, side == SourceTimeSide::LeftLimit);
                if DERIVATIVE { slope } else { value }
            }
            SourceSpec::Prbs(prbs) => {
                let (value, slope) = prbs.value_and_slope(time, side == SourceTimeSide::LeftLimit);
                if DERIVATIVE { slope } else { value }
            }
            SourceSpec::Sffm {
                offset,
                amplitude,
                carrier_freq,
                modulation_index,
                signal_freq,
                delay,
                phase_modulation,
                phase_carrier,
            } => {
                let (fc, fm, mdi) =
                    Self::sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, context);
                if !Self::sffm_reads_delay(context) {
                    if DERIVATIVE {
                        let carrier = 2.0 * PI * fc;
                        let modulation = 2.0 * PI * fm;
                        return amplitude
                            * (carrier * time + mdi * (modulation * time).sin()).cos()
                            * (carrier + mdi * modulation * (modulation * time).cos());
                    }
                    return *offset
                        + *amplitude
                            * ((2.0 * PI * fc * time) + mdi * (2.0 * PI * fm * time).sin()).sin();
                }

                let t = time - delay;
                if DERIVATIVE {
                    let carrier = 2.0 * PI * fc;
                    let modulation = 2.0 * PI * fm;
                    let angle_m = modulation * t + phase_modulation.to_radians();
                    let angle = carrier * t + phase_carrier.to_radians() + mdi * angle_m.sin();
                    return if t < 0.0 || (t == 0.0 && side == SourceTimeSide::LeftLimit) {
                        0.0
                    } else if t == 0.0
                        && side == SourceTimeSide::Published
                        && offset + amplitude * angle.sin() != 0.0
                    {
                        Value::NAN
                    } else {
                        amplitude * angle.cos() * (carrier + mdi * modulation * angle_m.cos())
                    };
                }
                if t < 0.0 || (t == 0.0 && side != SourceTimeSide::RightLimit) {
                    0.0
                } else {
                    let phasec = phase_carrier.to_radians();
                    let phasem = phase_modulation.to_radians();
                    offset
                        + amplitude
                            * ((2.0 * PI * fc * t + phasec)
                                + mdi * (2.0 * PI * fm * t + phasem).sin())
                            .sin()
                }
            }
            SourceSpec::Am {
                offset,
                modulation_offset,
                modulation_amplitude,
                modulating_freq,
                carrier_freq,
                delay,
                phase_modulation,
                phase_carrier,
            } => {
                let (fm, fc) = Self::am_frequencies(*modulating_freq, *carrier_freq, context);
                let t = time - delay;
                if DERIVATIVE {
                    let carrier = 2.0 * PI * fc;
                    let modulation = 2.0 * PI * fm;
                    let angle_m = modulation * t + phase_modulation.to_radians();
                    let angle_c = carrier * t + phase_carrier.to_radians();
                    let envelope = modulation_offset + modulation_amplitude * angle_m.sin();
                    return if t < 0.0 || (t == 0.0 && side == SourceTimeSide::LeftLimit) {
                        0.0
                    } else if t == 0.0
                        && side == SourceTimeSide::Published
                        && offset + envelope * angle_c.sin() != 0.0
                    {
                        Value::NAN
                    } else {
                        modulation_amplitude * modulation * angle_m.cos() * angle_c.sin()
                            + envelope * carrier * angle_c.cos()
                    };
                }
                if t < 0.0 || (t == 0.0 && side != SourceTimeSide::RightLimit) {
                    0.0
                } else {
                    let phasec = phase_carrier.to_radians();
                    let phasem = phase_modulation.to_radians();
                    offset
                        + (modulation_offset
                            + modulation_amplitude * (2.0 * PI * fm * t + phasem).sin())
                            * (2.0 * PI * fc * t + phasec).sin()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higher_source_derivatives_preserve_scaling_and_rf_quadrature() {
        let sources =
            super::super::tests::current_source_with_waveform("SIN(0 1e-300 1e200 0 0 90)");
        let second = sources.time_derivative_at(0, 0.0, 2).unwrap();
        let expected = -std::f64::consts::TAU.powi(2) * 1e100;
        assert!((second / expected - 1.0).abs() < 2e-15);
        assert!(sources.time_derivative_at(0, 0.0, 4).is_none());
        let rf = crate::netlist::SourceSpec::RfPort {
            inner: Box::new(crate::netlist::SourceSpec::Pulse {
                v1: 0.2,
                v2: 0.2,
                delay: 0.0,
                rise: 0.1,
                fall: 0.1,
                width: 0.2,
                period: 1.0,
                pulse_count: 0.0,
                width_defaults_to_zero: false,
                timing_rule: Default::default(),
            }),
            port: crate::netlist::SourceRfPort {
                portnum: 1,
                z0: 50.0,
                power: Some(1e-3),
                frequency: Some(2.0),
                phase: Some(0.0),
                reference_plane: None,
            },
        };
        assert_eq!(
            VoltageSources::higher_time_derivative(&rf, 0.0, 3, None),
            Some(0.0)
        );
        let second = VoltageSources::higher_time_derivative(&rf, 0.0, 2, None).unwrap();
        let expected = -(0.2_f64).sqrt() * (2.0 * std::f64::consts::TAU).powi(2);
        assert!((second / expected - 1.0).abs() < 2e-15);
    }

    #[test]
    fn analytic_current_slopes_match_interior_waveform_differences_in_both_dialects() {
        let specs = [
            "DC 0.7",
            "SIN(0.2 1.3 1meg 0.1u 1e4 37)",
            "PULSE(0.2 1.3 0.1u 0.2u 0.3u 0.4u 1.7u)",
            "EXP(0.2 1.3 0.1u 0.2u 0.7u 0.3u)",
            "SFFM(0.2 1.3 1meg 5 100k 0.1u 30 60)",
            "AM(0.1 0.5 2 20k 1meg 0.1u 45 90)",
            "PAT(1.3 0.2 0.1u 0.2u 0.3u 1u b1010) R=-1",
            "PWL(0 0.2 0.3u 1.3 0.7u -0.1 1u 0.2) R=0",
            // Omitted frequencies and edges exercise the analysis context.
            "SIN(0.2 1.3)",
            "PULSE(0.2 1.3)",
            "SFFM(0 1)",
        ];
        for dialect in [
            crate::config::SpiceDialect::Ngspice,
            crate::config::SpiceDialect::Xyce,
        ] {
            for spec in specs {
                let mut sources = super::super::tests::current_source_with_waveform(spec);
                sources.set_transient_context_with_dialect(1e-8, 4e-6, dialect);
                for time in [
                    0.043e-6, 0.153e-6, 0.453e-6, 0.853e-6, 1.153e-6, 2.753e-6, 4.153e-6,
                ] {
                    let h = 1e-12;
                    let numerical = (8.0
                        * (sources.value_at_time(0, time + h)
                            - sources.value_at_time(0, time - h))
                        - (sources.value_at_time(0, time + 2.0 * h)
                            - sources.value_at_time(0, time - 2.0 * h)))
                        / (12.0 * h);
                    let analytic = sources.right_derivative_at_time(0, time);
                    assert!(
                        (analytic - numerical).abs() < 1e-3 + 1e-7 * numerical.abs(),
                        "{dialect:?}, {spec}, t={time:e}: {analytic:e} versus {numerical:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn sinusoidal_higher_derivatives_preserve_exact_left_and_right_startup_limits() {
        let phase = 0.7_f64;
        let frequency = 2.0;
        let amplitude = 1.3;
        let source = crate::netlist::SourceSpec::Sin {
            offset: 0.2,
            amplitude,
            frequency,
            delay: 0.1,
            damping: 0.0,
            phase,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        let omega = std::f64::consts::TAU * frequency;
        for (order, expected) in [
            (2, -amplitude * omega.powi(2) * phase.sin()),
            (3, -amplitude * omega.powi(3) * phase.cos()),
        ] {
            assert_eq!(
                VoltageSources::higher_time_derivative_on_side(
                    &source,
                    0.1,
                    order,
                    None,
                    PwlSnapshot::default(),
                    SourceTimeSide::LeftLimit
                ),
                Some(0.0)
            );
            for side in [SourceTimeSide::Published, SourceTimeSide::RightLimit] {
                let actual = VoltageSources::higher_time_derivative_on_side(
                    &source,
                    0.1,
                    order,
                    None,
                    PwlSnapshot::default(),
                    side,
                )
                .unwrap();
                assert!((actual - expected).abs() <= 1e-14 * expected.abs());
            }
        }
    }

    #[test]
    fn outgoing_slopes_use_the_next_segment_and_preserve_sinusoidal_phase() {
        use crate::netlist::SourceSpec;
        let pulse = SourceSpec::Pulse {
            v1: 0.2,
            v2: 1.4,
            delay: 1.0,
            rise: 2.0,
            fall: 3.0,
            width: 4.0,
            period: 12.0,
            pulse_count: Value::NAN,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        };
        for (time, expected) in [
            (0.5, 0.0),
            (1.0, 0.6),
            (3.0, 0.0),
            (7.0, -0.4),
            (10.0, 0.0),
            (13.0, 0.6),
        ] {
            let actual = VoltageSources::source_time_component::<true>(
                &pulse,
                time,
                None,
                PwlSnapshot::default(),
            );
            assert!((actual - expected).abs() < 1e-15, "pulse t={time}");
        }
        let sinusoid = SourceSpec::Sin {
            offset: 0.2,
            amplitude: 1.3,
            frequency: 2.0,
            delay: 0.1,
            damping: 0.7,
            phase: 37.0_f64.to_radians(),
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        assert_eq!(
            VoltageSources::source_time_component::<true>(
                &sinusoid,
                0.05,
                None,
                PwlSnapshot::default()
            ),
            0.0
        );
        let expected = 1.3
            * (std::f64::consts::TAU * 2.0 * 37.0_f64.to_radians().cos()
                - 0.7 * 37.0_f64.to_radians().sin());
        assert!(
            (VoltageSources::source_time_component::<true>(
                &sinusoid,
                0.1,
                None,
                PwlSnapshot::default()
            ) - expected)
                .abs()
                < 1e-14
        );
        let points = [(0.0, 0.0), (1.0, 2.0), (2.0, 0.0)];
        for (time, expected) in [(0.0, 2.0), (1.0, -2.0), (2.0, 2.0), (3.0, -2.0), (4.0, 2.0)] {
            assert_eq!(
                VoltageSources::pwl_time_component::<true>(
                    &points,
                    time,
                    0.0,
                    Some(0.0),
                    true,
                    false
                ),
                expected
            );
        }
        let rf = SourceSpec::RfPort {
            inner: Box::new(SourceSpec::Dc(0.2)),
            port: crate::netlist::SourceRfPort {
                portnum: 1,
                z0: 50.0,
                power: Some(1e-3),
                frequency: Some(2.0),
                phase: Some(90.0),
                reference_plane: None,
            },
        };
        let expected = -(0.2_f64).sqrt() * 2.0 * std::f64::consts::TAU;
        assert!(
            (VoltageSources::source_time_component::<true>(&rf, 0.0, None, PwlSnapshot::default())
                - expected)
                .abs()
                < 1e-14
        );
    }

    #[test]
    fn no_sine_outruns_its_steepest_slope() {
        let sine = |delay, damping, phase, cycles| crate::netlist::SourceSpec::Sin {
            offset: 1.0,
            amplitude: -2.0,
            frequency: 50.0,
            delay,
            damping,
            phase,
            cycles,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        for spec in [
            sine(0.0, 0.0, 0.0, None),
            sine(7.3e-3, 40.0, 1.1, None),
            sine(3e-3, 15.0, 0.4, Some(1.3)),
        ] {
            let slope = VoltageSources::steepest_slope_of(&spec, None).expect("a sine has one");
            let value = |time: Value| {
                VoltageSources::source_time_component::<false>(
                    &spec,
                    time,
                    None,
                    PwlSnapshot::default(),
                )
            };
            let mut steepest: Value = 0.0;
            for step in 0..60_000 {
                let time = 1e-6 * Value::from(step);
                steepest = steepest.max((value(time + 1e-6) - value(time)).abs() / 1e-6);
            }
            assert!(
                steepest <= slope * (1.0 + 1e-6),
                "{steepest} against {slope}"
            );
            assert!(steepest > 0.5 * slope, "{steepest} against {slope}");
        }
        let constant = crate::netlist::SourceSpec::Dc(3.0);
        assert_eq!(
            VoltageSources::steepest_slope_of(&constant, None),
            Some(0.0)
        );
        let growing = sine(0.0, -1.0, 0.0, None);
        assert_eq!(VoltageSources::steepest_slope_of(&growing, None), None);
    }
}
