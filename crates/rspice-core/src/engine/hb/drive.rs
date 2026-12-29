use super::*;
use crate::analysis::whole_turns::hertz;
use faer::Mat;
use faer::linalg::solvers::Solve;

impl Engine {
    /// HB and QPSS need the waveform period. Explicit QSPICE cards keep
    /// the original PER for the independent source's standalone bias.
    pub(super) fn hb_pulse_period(spec: &SourceSpec) -> Value {
        let SourceSpec::Pulse {
            timing_rule,
            period,
            ..
        } = spec
        else {
            unreachable!("PULSE source");
        };
        if *timing_rule == crate::netlist::PulseTimingRule::Qspice && *period > 0.0 {
            crate::circuit::VoltageSources::resolve_source_pulse_timing_with_defaults(
                spec,
                0.0,
                0.0,
                crate::engine::SpiceDialect::BestAvailable,
            )
            .expect("PULSE source")
            .4
        } else {
            *period
        }
    }

    /// Minimum basis for the authored clocks supported by the HB source
    /// stamper. This is a lower bound, not a nonlinear spectral-error estimate.
    fn hb_source_required_harmonic(
        spec: &SourceSpec,
        fundamental: Value,
    ) -> Result<usize, SimulationError> {
        let harmonic = |frequency, kind| {
            Self::hb_periodic_source_harmonic(frequency, fundamental, usize::MAX, kind)
        };
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::AcTransient { transient: inner, .. }
            | SourceSpec::DcTransient { transient: inner, .. }
            | SourceSpec::DcAcTransient { transient: inner, .. } => {
                Self::hb_source_required_harmonic(inner, fundamental)
            }
            SourceSpec::RfPort { inner, port } => {
                let inner = Self::hb_source_required_harmonic(inner, fundamental)?;
                let drive = match port.drive_tone() {
                    Some((amplitude, frequency, _)) if amplitude != 0.0 => {
                        harmonic(frequency, "RF port")?
                    }
                    _ => 0,
                };
                Ok(inner.max(drive))
            }
            SourceSpec::Sin { amplitude, frequency, .. } if *amplitude != 0.0 => {
                harmonic(*frequency, "SIN")
            }
            SourceSpec::MultiTone(source) => {
                Self::hb_multi_tone_required_harmonic(source, fundamental)
            }
            SourceSpec::Pulse { v1, v2, .. } if v1 != v2 => {
                harmonic(Self::hb_pulse_period(spec).recip(), "PULSE")
            }
            SourceSpec::Dc(_)
            | SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::Sin { .. }
            | SourceSpec::Pulse { .. }
            // Unsupported waveforms retain the source stamper's diagnostic.
            | SourceSpec::Pwl { .. }
            | SourceSpec::PwlFile { .. }
            | SourceSpec::Pat { .. }
            | SourceSpec::Exp { .. }
            | SourceSpec::ExpTrain(_)
            | SourceSpec::Prbs(_)
            | SourceSpec::Sffm { .. }
            | SourceSpec::Am { .. }
            | SourceSpec::TrNoise { .. }
            | SourceSpec::TrRandom { .. } => Ok(0),
        }
    }

    /// A fresh or shooting-derived periodic basis must include the actual
    /// carrier even when the requested conversion window is narrow. A retained
    /// HB basis is authenticated separately and must never enter this path.
    pub(in crate::engine::hb) fn hb_config_for_dependent_sources(
        &self,
        circuit: &CircuitData,
        mut config: HbConfig,
        retained_capacity: Option<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<HbConfig, SimulationError> {
        Self::hb_validate_multi_tone_harmonics(circuit, config.fundamental_freq)?;
        let sources = circuit
            .voltage_sources
            .source_specs
            .iter()
            .chain(&circuit.current_sources.source_specs);
        for (index, spec) in sources.enumerate() {
            if index.is_multiple_of(32) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Some(spec) = spec {
                config.num_harmonics = config.num_harmonics.max(Self::hb_source_required_harmonic(
                    spec,
                    config.fundamental_freq,
                )?);
            }
        }
        let period = config.fundamental_freq.recip();
        let mut behavioral_points: Value = 0.0;
        let behavioral = circuit
            .behavioral_sources
            .voltage_sources
            .iter()
            .map(|source| {
                (
                    source.name.as_str(),
                    source.is_frequency_dependent(),
                    source.has_periodic_shooting_equation(period, false),
                    source.max_authored_tone_cycles(period),
                    source.minimum_pss_interval(false),
                )
            })
            .chain(
                circuit
                    .behavioral_sources
                    .current_sources
                    .iter()
                    .map(|source| {
                        (
                            source.name.as_str(),
                            source.is_frequency_dependent(),
                            source.has_periodic_shooting_equation(period, false),
                            source.max_authored_tone_cycles(period),
                            source.minimum_pss_interval(false),
                        )
                    }),
            );
        for (index, (name, live_frequency, periodic, cycles, interval)) in behavioral.enumerate() {
            if index.is_multiple_of(32) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if live_frequency {
                continue;
            } // The device-capability gate names the frequency-dependent equation.
            if !periodic {
                return Err(SimulationError::Circuit(format!(
                    "behavioral source '{name}' is not certified periodic over {period:e} s"
                )));
            }
            let points = (2.0 * cycles.round() + 1.0)
                .max(interval.map_or(0.0, |interval| (2.0 * period / interval).ceil()));
            if !cycles.is_finite()
                || !points.is_finite()
                || points >= usize::MAX as Value
                || interval.is_some_and(|value| !value.is_finite() || value <= 0.0)
            {
                return Err(SimulationError::Circuit(format!(
                    "behavioral source '{name}' requires an unrepresentable periodic sampling grid"
                )));
            }
            config.num_harmonics = config.num_harmonics.max(cycles.round() as usize);
            behavioral_points = behavioral_points.max(points);
        }
        // These dependent-analysis grids are derived from the carrier, rather
        // than a user's explicit HB collocation choice. Keep an authored exact
        // grid unchanged; its registration check will diagnose underresolution.
        if config.collocation_points.is_none() {
            config.oversample_factor = config
                .oversample_factor
                .max((behavioral_points / (config.num_harmonics as Value + 1.0)).ceil() as usize);
        }
        if let Some(capacity) = retained_capacity
            && config.num_harmonics > capacity
        {
            return Err(SimulationError::Circuit(format!(
                "dependent periodic source basis requires {} harmonics, but the retained orbit has sampling capacity {capacity}",
                config.num_harmonics
            )));
        }
        self.hb_validate_config(&config)?;
        Ok(config)
    }

    /// A source's large-signal drive: its bias and the harmonics of its
    /// transient waveform. An `AC` value is the small-signal excitation that
    /// `.AC`, PAC and the S-parameter sweeps read, so it adds nothing here;
    /// transient ignores it too, and the two steady states have to agree.
    pub(in crate::engine::hb) fn hb_source_spectrum(
        fallback_dc: Value,
        spec: Option<&SourceSpec>,
        config: &HbConfig,
        drive_harmonics: &[usize],
        spice_dialect: crate::engine::SpiceDialect,
    ) -> Result<HbSourceSpectrum, SimulationError> {
        let Some(spec) = spec else {
            return Ok(HbSourceSpectrum {
                dc: fallback_dc,
                harmonics: Vec::new(),
            });
        };
        match spec {
            SourceSpec::Distortion { inner, .. } => Self::hb_source_spectrum(
                fallback_dc,
                Some(inner),
                config,
                drive_harmonics,
                spice_dialect,
            ),
            SourceSpec::RfPort { inner, port } => {
                // The port's bias and any waveform of its own, then its
                // declared drive. Its `AC` value is the S-parameter
                // excitation and, as for every source, no tone.
                let mut spectrum = Self::hb_source_spectrum(
                    fallback_dc,
                    Some(inner),
                    config,
                    drive_harmonics,
                    spice_dialect,
                )?;
                let Some((amplitude, frequency, phase)) = port.drive_tone() else {
                    return Ok(spectrum);
                };
                if amplitude != 0.0 {
                    let harmonic = Self::hb_periodic_source_harmonic(
                        frequency,
                        config.fundamental_freq,
                        config.num_harmonics,
                        "RF port",
                    )?;
                    // Summed rather than replacing, so a port carrying both a
                    // drive and its own waveform excites the circuit with the
                    // same total that transient integrates.
                    spectrum.harmonics.push((harmonic, amplitude, phase));
                    Self::hb_merge_source_harmonics(&mut spectrum.harmonics);
                }
                Ok(spectrum)
            }
            SourceSpec::Dc(value) => Ok(HbSourceSpectrum {
                dc: *value,
                harmonics: Vec::new(),
            }),
            SourceSpec::Ac { .. } => Ok(HbSourceSpectrum {
                dc: 0.0,
                harmonics: Vec::new(),
            }),
            SourceSpec::DcAc { dc_value, .. } => Ok(HbSourceSpectrum {
                dc: *dc_value,
                harmonics: Vec::new(),
            }),
            SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcTransient {
                dc_value: _,
                transient,
            }
            | SourceSpec::DcAcTransient {
                transient,
                dc_value: _,
                ac_magnitude: _,
                ac_phase: _,
            } => Self::hb_source_spectrum(
                fallback_dc,
                Some(transient),
                config,
                drive_harmonics,
                spice_dialect,
            ),
            SourceSpec::Sin {
                offset,
                amplitude,
                frequency,
                delay,
                damping,
                phase,
                cycles,
                ..
            } => {
                for (name, value) in [
                    ("offset", *offset),
                    ("amplitude", *amplitude),
                    ("delay", *delay),
                    ("damping", *damping),
                    ("phase", *phase),
                ] {
                    if !value.is_finite() {
                        return Err(HbError::InvalidConfig(format!(
                            "HB SIN source {name} must be finite"
                        ))
                        .into());
                    }
                }
                if *amplitude == 0.0 || drive_harmonics.is_empty() {
                    return Ok(HbSourceSpectrum {
                        dc: *offset,
                        harmonics: Vec::new(),
                    });
                }
                if *damping != 0.0 {
                    return Err(HbError::InvalidConfig(
                        "HB requires periodic sources; a damped SIN waveform is not periodic"
                            .to_string(),
                    )
                    .into());
                }
                if cycles.is_some() {
                    return Err(HbError::InvalidConfig(
                        "HB requires periodic sources; a SIN that stops after NCYCLES is not \
                         periodic"
                            .to_string(),
                    )
                    .into());
                }
                if !frequency.is_finite() || *frequency <= 0.0 {
                    return Err(HbError::InvalidConfig(
                        "HB SIN source frequency must be finite and positive".to_string(),
                    )
                    .into());
                }
                let harmonic = Self::hb_periodic_source_harmonic(
                    *frequency,
                    config.fundamental_freq,
                    config.num_harmonics,
                    "SIN",
                )?;
                // HB coefficients use cosine-reference phasors, whereas the
                // netlist SIN waveform is defined with a sine reference.
                let phase = *phase
                    - std::f64::consts::FRAC_PI_2
                    - std::f64::consts::TAU * frequency * delay;
                Ok(HbSourceSpectrum {
                    dc: *offset,
                    harmonics: vec![(harmonic, *amplitude, phase)],
                })
            }
            SourceSpec::MultiTone(source) => {
                Self::hb_multi_tone_spectrum(source, config, !drive_harmonics.is_empty())
            }
            SourceSpec::Pulse {
                v1,
                v2,
                delay,
                rise,
                fall,
                width,
                pulse_count,
                ..
            } => {
                let mut spectrum = Self::hb_pulse_source_spectrum(
                    *v1,
                    *v2,
                    *delay,
                    *rise,
                    *fall,
                    *width,
                    Self::hb_pulse_period(spec),
                    *pulse_count,
                    spec,
                    config,
                    spice_dialect,
                )?;
                if drive_harmonics.is_empty() {
                    spectrum.harmonics.clear();
                }
                Ok(spectrum)
            }
            SourceSpec::Pwl { .. } => Err(HbError::InvalidConfig(
                "HB does not yet implement exact periodic PWL source coefficients".to_string(),
            )
            .into()),
            SourceSpec::PwlFile { .. } => Err(HbError::InvalidConfig(
                "HB cannot authenticate or derive exact periodic coefficients from a PWL FILE source"
                    .to_string(),
            )
            .into()),
            SourceSpec::Pat { .. } => Err(HbError::InvalidConfig(
                "HB does not yet implement exact periodic PAT source coefficients".to_string(),
            )
            .into()),
            SourceSpec::Exp { .. } | SourceSpec::ExpTrain(_) => Err(HbError::InvalidConfig(
                "HB requires periodic sources; EXP is not periodic".to_string(),
            )
            .into()),
            SourceSpec::Sffm { .. } => Err(HbError::InvalidConfig(
                "HB does not yet implement exact periodic SFFM source coefficients".to_string(),
            )
            .into()),
            SourceSpec::Am { .. } => Err(HbError::InvalidConfig(
                "HB does not yet implement exact periodic AM source coefficients".to_string(),
            )
            .into()),
            SourceSpec::TrNoise { .. } => Err(HbError::InvalidConfig(
                "HB requires deterministic periodic sources; TRNOISE is stochastic".to_string(),
            )
            .into()),
            SourceSpec::TrRandom { .. } => Err(HbError::InvalidConfig(
                "HB requires deterministic periodic sources; TRRANDOM is stochastic".to_string(),
            )
            .into()),
            // The capability gate refuses a changing sequence by name.
            SourceSpec::Prbs(prbs) if prbs.is_constant() => Ok(HbSourceSpectrum {
                dc: prbs.value_and_slope(0.0, false).0,
                harmonics: Vec::new(),
            }),
            SourceSpec::Prbs(_) => Err(HbError::InvalidConfig(
                "HB requires periodic sources; a pseudo-random bit sequence has no tone"
                    .to_string(),
            )
            .into()),
        }
    }

    pub(in crate::engine::hb) fn hb_merge_source_harmonics(
        harmonics: &mut Vec<(usize, Value, Value)>,
    ) {
        let mut merged = std::collections::BTreeMap::<usize, Complex64>::new();
        for (harmonic, amplitude, phase) in harmonics.drain(..) {
            *merged.entry(harmonic).or_default() += Complex64::from_polar(amplitude, phase);
        }
        harmonics.extend(merged.into_iter().filter_map(|(harmonic, phasor)| {
            let amplitude = phasor.norm();
            (amplitude != 0.0).then_some((harmonic, amplitude, phasor.arg()))
        }));
    }

    fn hb_periodic_source_harmonic(
        source_frequency: Value,
        fundamental_frequency: Value,
        num_harmonics: usize,
        source_kind: &str,
    ) -> Result<usize, SimulationError> {
        let ratio = source_frequency / fundamental_frequency;
        let rounded = ratio.round();
        let relative_error = (ratio - rounded).abs() / rounded.abs().max(1.0);
        if !ratio.is_finite() || rounded < 1.0 || relative_error > 1.0e-9 {
            return Err(HbError::InvalidConfig(format!(
                "HB {source_kind} source frequency {source_frequency:.12e} Hz is not a positive integer harmonic of the configured fundamental {fundamental_frequency:.12e} Hz"
            ))
            .into());
        }
        let harmonic = rounded as usize;
        if harmonic > num_harmonics {
            return Err(HbError::InvalidConfig(format!(
                "HB {source_kind} source maps to harmonic {harmonic}, beyond the configured {num_harmonics} harmonics"
            ))
            .into());
        }
        Ok(harmonic)
    }

    #[allow(clippy::too_many_arguments)]
    fn hb_pulse_source_spectrum(
        v1: Value,
        v2: Value,
        delay: Value,
        rise: Value,
        fall: Value,
        width: Value,
        period: Value,
        pulse_count: Value,
        pulse_spec: &SourceSpec,
        config: &HbConfig,
        spice_dialect: crate::engine::SpiceDialect,
    ) -> Result<HbSourceSpectrum, SimulationError> {
        // Harmonic balance solves for a steady state, so the drive has to be
        // periodic for the whole run. A PULSE bounded by `NP` stops after
        // that many periods and holds V1, which has no steady state to find.
        if pulse_count > 0.0 {
            return Err(HbError::InvalidConfig(
                "HB PULSE source must be periodic; its eighth argument bounds the pulse train"
                    .to_string(),
            )
            .into());
        }
        for (name, value) in [
            ("initial value", v1),
            ("pulsed value", v2),
            ("delay", delay),
            ("pulse count", pulse_count),
        ] {
            if !value.is_finite() {
                return Err(HbError::InvalidConfig(format!(
                    "HB PULSE source {name} must be finite"
                ))
                .into());
            }
        }
        if !period.is_finite() || period <= 0.0 {
            return Err(HbError::InvalidConfig(
                "HB PULSE source period must be finite and positive".to_string(),
            )
            .into());
        }
        for (name, value) in [("rise", rise), ("fall", fall), ("width", width)] {
            if !value.is_finite() || value < 0.0 {
                return Err(HbError::InvalidConfig(format!(
                    "HB PULSE source {name} time must be finite and non-negative"
                ))
                .into());
            }
        }
        let occupied = rise + width + fall;
        if !occupied.is_finite() {
            return Err(HbError::InvalidConfig(
                "HB PULSE source rise + width + fall must be finite".to_string(),
            )
            .into());
        }
        let time_tolerance = 1.0e-12 * period.abs().max(occupied.abs()).max(1.0e-30);
        if occupied > period + time_tolerance {
            return Err(HbError::InvalidConfig(format!(
                "HB PULSE source rise + width + fall ({occupied:.12e} s) exceeds its period ({period:.12e} s)"
            ))
            .into());
        }

        let delta = v2 - v1;
        let dc = v1 + delta * (width + 0.5 * rise + 0.5 * fall) / period;
        if v2 == v1 {
            return Ok(HbSourceSpectrum {
                dc,
                harmonics: Vec::new(),
            });
        }
        let source_harmonic = Self::hb_periodic_source_harmonic(
            period.recip(),
            config.fundamental_freq,
            config.num_harmonics,
            "PULSE",
        )?;

        if spice_dialect == crate::engine::SpiceDialect::Xyce {
            if config.tones.len() > 1 {
                return Self::hb_xyce_apft_pulse_source_spectrum(pulse_spec, config);
            }
            return Self::hb_xyce_collocated_pulse_source_spectrum(pulse_spec, config);
        }

        // Integrate the authored continuous, piecewise-linear waveform.  The
        // Fourier coefficient of a ramp is evaluated through its rectangular
        // derivative using sinc, which remains well-conditioned as a rise or
        // fall time approaches zero.  A zero-duration edge is its exact jump.
        // If the source repeats `source_harmonic` times per HB period, only
        // integer multiples of that HB harmonic can be non-zero.
        let delay = delay.rem_euclid(period);
        let mut harmonics = Vec::new();
        for harmonic in (source_harmonic..=config.num_harmonics).step_by(source_harmonic) {
            let source_order = harmonic / source_harmonic;
            let angular_frequency = std::f64::consts::TAU * source_order as Value / period;
            let mut derivative_integral = Complex64::new(0.0, 0.0);
            for (start, duration, change) in [(0.0, rise, 1.0), (rise + width, fall, -1.0)] {
                if duration == 0.0 {
                    derivative_integral +=
                        Complex64::from_polar(change, -angular_frequency * start);
                } else {
                    let half_angle = 0.5 * angular_frequency * duration;
                    let sinc = if half_angle == 0.0 {
                        1.0
                    } else {
                        half_angle.sin() / half_angle
                    };
                    derivative_integral += Complex64::from_polar(
                        change * sinc,
                        -angular_frequency * (start + 0.5 * duration),
                    );
                }
            }
            let coefficient = delta * derivative_integral
                / Complex64::new(0.0, std::f64::consts::TAU * source_order as Value)
                * Complex64::from_polar(1.0, -angular_frequency * delay);
            let phasor = 2.0 * coefficient;
            let amplitude = phasor.norm();
            if amplitude != 0.0 {
                harmonics.push((harmonic, amplitude, phasor.arg()));
            }
        }
        Ok(HbSourceSpectrum { dc, harmonics })
    }

    /// Project a real multi-tone source through a deterministic APFT
    /// collocation system.
    ///
    /// RSpice's current multi-tone nonlinear kernel stores its spectrum on a
    /// common-frequency basis.  Consequently its exact bilateral APFT grid is
    /// `[-H, ..., 0, ..., H] * fundamental_freq`.  We still construct and
    /// solve the real APFT system explicitly instead of applying a uniform
    /// FFT: the nonuniform time points make the source projection agree with
    /// the finite multi-tone collocation representation, including authored
    /// PULSE delay and edge phase.  Frequencies are retained as signed values
    /// until the real conjugate pair is converted to the solver's one-sided
    /// cosine-reference phasor.
    fn hb_xyce_apft_pulse_source_spectrum(
        pulse_spec: &SourceSpec,
        config: &HbConfig,
    ) -> Result<HbSourceSpectrum, SimulationError> {
        config
            .validate()
            .map_err(|error| HbError::InvalidConfig(error.to_string()))?;
        if config.tones.len() < 2 {
            return Err(HbError::InvalidConfig(
                "multi-tone APFT projection requires at least two authored tones".to_string(),
            )
            .into());
        }

        // Prove that the authored tones really alias the common solver grid.
        // HbConfig accepts a small frequency tolerance for interoperability;
        // an APFT projection cannot silently round two physically distinct
        // tones onto one signed frequency, because that changes phase over
        // time.  Exact duplicates are also ambiguous (two authored axes with
        // one physical frequency) and are rejected explicitly.
        let mut authored_harmonics = std::collections::BTreeMap::<usize, Value>::new();
        let mut authored_axes = Vec::new();
        authored_axes
            .try_reserve_exact(config.tones.len())
            .map_err(|error| {
                HbError::InvalidConfig(format!(
                    "Xyce APFT authored-axis allocation failed: {error}"
                ))
            })?;
        for (tone_index, tone) in config.tones.iter().enumerate() {
            let ratio = tone.frequency / config.fundamental_freq;
            let rounded = ratio.round();
            let harmonic = rounded as usize;
            let represented = harmonic as Value * config.fundamental_freq;
            let scale = tone.frequency.abs().max(represented.abs()).max(1.0);
            let exact_tolerance = 128.0 * Value::EPSILON * scale;
            if !ratio.is_finite()
                || rounded < 1.0
                || harmonic > config.num_harmonics
                || (tone.frequency - represented).abs() > exact_tolerance
            {
                return Err(HbError::InvalidConfig(format!(
                    "Xyce APFT tone {tone_index} at {:.16e} Hz cannot be represented exactly on the authored common grid {:.16e} Hz",
                    tone.frequency, config.fundamental_freq
                ))
                .into());
            }
            if let Some(previous) = authored_harmonics.insert(harmonic, tone.frequency) {
                return Err(HbError::InvalidConfig(format!(
                    "Xyce APFT tones alias common-grid harmonic {harmonic} ({previous:.16e} Hz and {:.16e} Hz)",
                    tone.frequency
                ))
                .into());
            }
            authored_axes.push((harmonic, tone.num_harmonics));
        }

        // Reconstruct Xyce's authored hybrid APFT lattice in integer common-
        // basis coordinates.  RSpice's nonlinear kernel is presently a dense
        // one-dimensional common-frequency basis, so it can preserve the
        // authored APFT identity only when the hybrid lattice contains every
        // positive common harmonic through `num_harmonics`, with no holes or
        // out-of-band combinations.  A sparse (or wider) authored lattice is
        // rejected instead of being silently densified into a different HB
        // problem.
        let largest_axis_order = authored_axes
            .iter()
            .map(|(_, order)| *order)
            .max()
            .unwrap_or(1);
        let mixing_order = config.max_mixing_order.min(largest_axis_order);
        // The solve holds one dense real matrix with a row and a column for
        // every signed frequency, and its factorization beside it. Confirm the
        // machine can hold both before anything is built: the size follows from
        // the authored harmonic count alone, as Xyce's dense interpolation
        // matrix does (N_ANP_HB.C, `idftMatrix_.reshape(size_, size_)`).
        let basis_size = config
            .num_harmonics
            .checked_mul(2)
            .and_then(|count| count.checked_add(1))
            .ok_or_else(|| {
                HbError::InvalidConfig(
                    "Xyce APFT signed-frequency cardinality exceeds this platform".to_string(),
                )
            })?;
        crate::analysis::confirm_working_values(
            "Xyce APFT interpolation matrix and its factorization",
            basis_size.saturating_mul(basis_size).saturating_mul(2),
        )?;
        // Every entry a tone adds survives every later tone's expansion (its
        // zero coefficient), so an entry outside the authored band refuses the
        // lattice as soon as it appears. The lattice therefore never holds more
        // than the `2 * num_harmonics + 1` signed frequencies of the band, and a
        // tone reaches only the coefficients its remaining mixing order allows.
        let out_of_band = |frequency: i64| {
            HbError::InvalidConfig(format!(
                "Xyce APFT cannot preserve the authored signed-frequency grid in the dense common-frequency HB kernel: contains out-of-band common harmonic {}",
                frequency.unsigned_abs()
            ))
        };
        let mut lattice = std::collections::BTreeMap::<i64, usize>::from([(0, 0)]);
        for (axis_harmonic, authored_order) in &authored_axes {
            let retained_axis_order = (*authored_order).min(mixing_order);
            let axis_harmonic = i64::try_from(*axis_harmonic).map_err(|_| {
                HbError::InvalidConfig(
                    "Xyce APFT authored harmonic exceeds signed lattice coordinates".to_string(),
                )
            })?;
            let mut expanded = std::collections::BTreeMap::<i64, usize>::new();
            for (frequency, accumulated_order) in &lattice {
                // An entry's order never exceeds the mixing order, so the
                // coefficients this tone may add are those within what remains.
                let reach =
                    i64::try_from(retained_axis_order.min(mixing_order - accumulated_order))
                        .map_err(|_| {
                            HbError::InvalidConfig(
                            "Xyce APFT intermodulation order exceeds signed lattice coordinates"
                                .to_string(),
                        )
                        })?;
                for coefficient in -reach..=reach {
                    let order = accumulated_order + coefficient.unsigned_abs() as usize;
                    let frequency = frequency
                        .checked_add(coefficient.checked_mul(axis_harmonic).ok_or_else(|| {
                            HbError::InvalidConfig(
                                "Xyce APFT signed-frequency coordinate overflows".to_string(),
                            )
                        })?)
                        .ok_or_else(|| {
                            HbError::InvalidConfig(
                                "Xyce APFT signed-frequency coordinate overflows".to_string(),
                            )
                        })?;
                    if frequency.unsigned_abs() > config.num_harmonics as u64 {
                        return Err(out_of_band(frequency).into());
                    }
                    expanded
                        .entry(frequency)
                        .and_modify(|known_order| *known_order = (*known_order).min(order))
                        .or_insert(order);
                }
            }
            lattice = expanded;
        }
        let mut authored_positive_harmonics = std::collections::BTreeSet::<usize>::new();
        for frequency in lattice.keys().copied().filter(|frequency| *frequency != 0) {
            authored_positive_harmonics.insert(frequency.unsigned_abs() as usize);
        }
        // Xyce's HYBRID truncation retains higher-order single-tone axes even
        // when INTMODMAX is below an authored per-tone order.
        for (axis_harmonic, authored_order) in &authored_axes {
            for order in mixing_order.saturating_add(1)..=*authored_order {
                let harmonic = axis_harmonic.checked_mul(order).ok_or_else(|| {
                    HbError::InvalidConfig(
                        "Xyce APFT retained-axis harmonic exceeds this platform".to_string(),
                    )
                })?;
                authored_positive_harmonics.insert(harmonic);
            }
        }
        let first_grid_mismatch = (1..=config.num_harmonics)
            .find(|harmonic| !authored_positive_harmonics.contains(harmonic))
            .map(|harmonic| format!("missing common harmonic {harmonic}"))
            .or_else(|| {
                authored_positive_harmonics
                    .iter()
                    .copied()
                    .find(|harmonic| *harmonic > config.num_harmonics)
                    .map(|harmonic| format!("contains out-of-band common harmonic {harmonic}"))
            });
        if authored_positive_harmonics.len() != config.num_harmonics
            || first_grid_mismatch.is_some()
        {
            let detail = first_grid_mismatch.unwrap_or_else(|| {
                format!(
                    "contains {} positive coordinates instead of {}",
                    authored_positive_harmonics.len(),
                    config.num_harmonics
                )
            });
            return Err(HbError::InvalidConfig(format!(
                "Xyce APFT cannot preserve the authored signed-frequency grid in the dense common-frequency HB kernel: {detail}"
            ))
            .into());
        }

        if let Some(points) = config.collocation_points
            && points != basis_size
        {
            return Err(HbError::InvalidConfig(format!(
                "Xyce APFT requires one collocation point for each of its {basis_size} signed frequency coordinates; the authored grid requests {points}"
            ))
            .into());
        }
        let signed_frequencies = (-(config.num_harmonics as i64)..=(config.num_harmonics as i64))
            .map(|harmonic| harmonic as Value * config.fundamental_freq)
            .collect::<Vec<_>>();
        if signed_frequencies.len() != basis_size
            || signed_frequencies[config.num_harmonics] != 0.0
            || signed_frequencies
                .windows(2)
                .any(|pair| !pair[0].is_finite() || pair[0] >= pair[1])
            || !signed_frequencies
                .last()
                .copied()
                .unwrap_or(Value::NAN)
                .is_finite()
        {
            return Err(HbError::InvalidConfig(
                "Xyce APFT signed-frequency grid is malformed or aliased".to_string(),
            )
            .into());
        }

        let period = config.fundamental_freq.recip();
        // An irrational rotation gives a deterministic, nonuniform set of
        // distinct points.  Sorting keeps transient/source evaluation order
        // stable, while the half-step offset avoids sampling every edge at
        // time zero.  This replaces Xyce's process-random candidate selection
        // with a reproducible commercial-result contract.
        let rotation = 0.5 * (5.0_f64.sqrt() - 1.0);
        let mut time_points = (0..basis_size)
            .map(|index| (((index as Value + 0.5) * rotation).fract()) * period)
            .collect::<Vec<_>>();
        time_points.sort_by(Value::total_cmp);
        if time_points
            .windows(2)
            .any(|pair| pair[0] < 0.0 || pair[0] >= pair[1])
            || time_points.last().is_none_or(|time| *time >= period)
        {
            return Err(HbError::InvalidConfig(
                "Xyce APFT could not construct a distinct nonuniform collocation grid".to_string(),
            )
            .into());
        }

        let nominal_step = period / basis_size as Value;
        let samples = Mat::from_fn(basis_size, 1, |row, _| {
            crate::circuit::VoltageSources::evaluate_source_spec_at_time_with_dialect(
                pulse_spec,
                time_points[row],
                nominal_step,
                period,
                crate::engine::SpiceDialect::Xyce,
            )
        });
        if (0..basis_size).any(|row| !samples[(row, 0)].is_finite()) {
            return Err(HbError::InvalidConfig(
                "Xyce APFT PULSE evaluation produced a non-finite sample".to_string(),
            )
            .into());
        }

        // Real APFT coordinates are [DC, cos(f1), sin(f1), ...].  The
        // bilateral signed-frequency vector above authenticates ordering and
        // conjugate symmetry; positive frequencies form the independent real
        // coordinates solved here.
        let inverse_transform = Mat::from_fn(basis_size, basis_size, |row, column| {
            if column == 0 {
                1.0
            } else {
                let harmonic = column.div_ceil(2);
                let frequency = signed_frequencies[config.num_harmonics + harmonic];
                let angle = std::f64::consts::TAU * frequency * time_points[row];
                if column % 2 == 1 {
                    angle.cos()
                } else {
                    angle.sin()
                }
            }
        });
        let coordinates = inverse_transform.full_piv_lu().solve(&samples);
        if (0..basis_size).any(|row| !coordinates[(row, 0)].is_finite()) {
            return Err(HbError::InvalidConfig(
                "Xyce APFT source transform is singular for the constructed collocation grid"
                    .to_string(),
            )
            .into());
        }

        let sample_scale = (0..basis_size)
            .map(|row| samples[(row, 0)].abs())
            .fold(1.0, Value::max);
        let maximum_residual = (0..basis_size)
            .map(|row| {
                let reconstructed = (0..basis_size)
                    .map(|column| inverse_transform[(row, column)] * coordinates[(column, 0)])
                    .sum::<Value>();
                (reconstructed - samples[(row, 0)]).abs()
            })
            .fold(0.0, Value::max);
        let residual_limit = 4096.0 * Value::EPSILON * basis_size as Value * sample_scale;
        if !maximum_residual.is_finite() || maximum_residual > residual_limit {
            return Err(HbError::InvalidConfig(format!(
                "Xyce APFT source transform failed numerical certification (residual {maximum_residual:.3e}, limit {residual_limit:.3e})"
            ))
            .into());
        }

        let dc = coordinates[(0, 0)];
        let mut harmonics = Vec::new();
        harmonics
            .try_reserve_exact(config.num_harmonics)
            .map_err(|error| {
                HbError::InvalidConfig(format!(
                    "Xyce APFT source-spectrum allocation failed: {error}"
                ))
            })?;
        for harmonic in 1..=config.num_harmonics {
            let cosine = coordinates[(2 * harmonic - 1, 0)];
            let sine = coordinates[(2 * harmonic, 0)];
            // a*cos(wt) + b*sin(wt) = A*cos(wt + phase).
            let phasor = Complex64::new(cosine, -sine);
            let amplitude = phasor.norm();
            if amplitude > 64.0 * Value::EPSILON * sample_scale {
                harmonics.push((harmonic, amplitude, phasor.arg()));
            }
        }
        Ok(HbSourceSpectrum { dc, harmonics })
    }

    fn hb_xyce_collocated_pulse_source_spectrum(
        pulse_spec: &SourceSpec,
        config: &HbConfig,
    ) -> Result<HbSourceSpectrum, SimulationError> {
        // Xyce's single-tone HB time-domain formulation represents the
        // independent drive on the same finite collocation grid used by the
        // nonlinear residual. Preserve that projection in the Xyce dialect;
        // native and ngspice modes retain the continuous analytic Fourier
        // integral above. Using the shared FFT implementation keeps this
        // O(N log N), including for explicitly oversampled production grids.
        let collocation_points = config
            .checked_fft_size()
            .map_err(|error| HbError::InvalidConfig(error.to_string()))?;
        let mut fft = HbFft::try_with_size(config.num_harmonics, collocation_points)
            .map_err(super::hb_grid_failure)?;
        let hb_period = config.fundamental_freq.recip();
        let collocation_step = hb_period / collocation_points as Value;
        let samples = (0..collocation_points)
            .map(|sample| {
                crate::circuit::VoltageSources::evaluate_source_spec_at_time_with_dialect(
                    pulse_spec,
                    sample as Value * collocation_step,
                    collocation_step,
                    hb_period,
                    crate::engine::SpiceDialect::Xyce,
                )
            })
            .collect::<Vec<_>>();
        let coefficients = fft.to_frequency_domain(&samples);
        let dc = coefficients[0].re;
        let harmonics = coefficients
            .into_iter()
            .enumerate()
            .skip(1)
            .filter_map(|(harmonic, coefficient)| {
                let phasor = 2.0 * coefficient;
                let amplitude = phasor.norm();
                (amplitude != 0.0).then_some((harmonic, amplitude, phasor.arg()))
            })
            .collect();
        Ok(HbSourceSpectrum { dc, harmonics })
    }

    /// Build node names from circuit node map
    pub(in crate::engine::hb) fn hb_build_node_names(
        &self,
        circuit: &CircuitData,
        num_nodes: usize,
    ) -> Vec<String> {
        let mut node_names = circuit.node_names_sorted();
        if node_names.len() > num_nodes {
            node_names.truncate(num_nodes);
        } else if node_names.len() < num_nodes {
            let mut synthetic_index = node_names.len() + 1;
            while node_names.len() < num_nodes {
                node_names.push(format!("n{}", synthetic_index));
                synthetic_index += 1;
            }
        }
        node_names
    }

    pub(in crate::engine::hb) fn hb_collect_drive_tones(
        config: &HbConfig,
    ) -> Result<Vec<HbDriveTone>, SimulationError> {
        if config.tones.is_empty() {
            return Ok(vec![HbDriveTone::broadcast(1)]);
        }

        if !config.fundamental_freq.is_finite() || config.fundamental_freq <= 0.0 {
            return Err(HbError::InvalidConfig(
                "HB multi-tone requires a positive basis fundamental frequency".to_string(),
            )
            .into());
        }

        let mut tones: BTreeSet<(usize, Option<String>)> = BTreeSet::new();
        for tone in &config.tones {
            if !tone.frequency.is_finite() || tone.frequency <= 0.0 {
                return Err(HbError::InvalidConfig(format!(
                    "HB tone '{}' has invalid frequency {}",
                    tone.name, tone.frequency
                ))
                .into());
            }

            let ratio = tone.frequency / config.fundamental_freq;
            let harmonic = ratio.round();
            let abs_error = (ratio - harmonic).abs();
            let rel_error = abs_error / harmonic.abs().max(1.0);

            if !harmonic.is_finite() || harmonic < 1.0 {
                return Err(HbError::InvalidConfig(format!(
                    "HB tone '{}' does not map to a positive harmonic of f0={:.6e} Hz",
                    tone.name, config.fundamental_freq
                ))
                .into());
            }
            if rel_error > 1e-9 {
                return Err(HbError::InvalidConfig(format!(
                    "HB tone '{}' at {:.6e} Hz is not an integer harmonic of f0={:.6e} Hz",
                    tone.name, tone.frequency, config.fundamental_freq
                ))
                .into());
            }

            let harmonic = harmonic as usize;
            if harmonic > config.num_harmonics {
                return Err(HbError::InvalidConfig(format!(
                    "HB tone '{}' maps to harmonic {} but num_harmonics is {}",
                    tone.name, harmonic, config.num_harmonics
                ))
                .into());
            }
            let required_harmonic =
                harmonic
                    .checked_mul(tone.num_harmonics.max(1))
                    .ok_or_else(|| {
                        HbError::InvalidConfig(format!(
                            "HB tone '{}' harmonic order overflows the addressable spectrum",
                            tone.name
                        ))
                    })?;
            if required_harmonic > config.num_harmonics {
                return Err(HbError::InvalidConfig(format!(
                    "HB tone '{}' requires common-basis harmonic {} (tone harmonic {} x order {}) but the configured spectrum stops at {}",
                    tone.name,
                    required_harmonic,
                    harmonic,
                    tone.num_harmonics,
                    config.num_harmonics
                ))
                .into());
            }
            let source_filter = tone
                .source_name
                .as_ref()
                .map(|name| name.trim())
                .filter(|name| !name.is_empty())
                .map(|name| name.to_ascii_lowercase());
            tones.insert((harmonic, source_filter));
        }

        let collected: Vec<HbDriveTone> = tones
            .into_iter()
            .map(|(harmonic, source_filter)| HbDriveTone {
                harmonic,
                source_filter,
            })
            .collect();
        if collected.is_empty() {
            Ok(vec![HbDriveTone::broadcast(1)])
        } else {
            Ok(collected)
        }
    }

    /// Refuse a tone that names a source the circuit lacks, or one with no
    /// waveform at the tone's frequency: the tone would drive nothing.
    pub(in crate::engine::hb) fn hb_validate_drive_tone_sources(
        circuit: &CircuitData,
        config: &HbConfig,
        drive_tones: &[HbDriveTone],
        spice_dialect: crate::engine::SpiceDialect,
    ) -> Result<(), SimulationError> {
        for tone in drive_tones {
            let Some(source_filter) = tone.source_filter.as_deref() else {
                continue;
            };
            let named = |names: &[String]| {
                names
                    .iter()
                    .position(|name| source_filter.eq_ignore_ascii_case(name))
            };
            let voltage = &circuit.voltage_sources;
            let current = &circuit.current_sources;
            let (name, dc, spec) = if let Some(index) = named(&voltage.names) {
                (
                    &voltage.names[index],
                    voltage.dc_values[index],
                    voltage.source_specs.get(index),
                )
            } else if let Some(index) = named(&current.names) {
                (
                    &current.names[index],
                    current.dc_values[index],
                    current.source_specs.get(index),
                )
            } else {
                return Err(HbError::InvalidConfig(format!(
                    "HB tone source '{}' is not present in circuit independent sources",
                    source_filter
                ))
                .into());
            };
            let spectrum = Self::hb_source_spectrum(
                dc,
                spec.and_then(Option::as_ref),
                config,
                &[tone.harmonic],
                spice_dialect,
            )?;
            if !spectrum
                .harmonics
                .iter()
                .any(|&(harmonic, amplitude, _)| harmonic == tone.harmonic && amplitude != 0.0)
            {
                let frequency = hertz(tone.harmonic as Value * config.fundamental_freq);
                return Err(HbError::InvalidConfig(format!(
                    "{name} has no waveform at {frequency}, the tone that names it; give {name} a SIN at {frequency}"
                ))
                .into());
            }
        }
        Ok(())
    }

    pub(in crate::engine::hb) fn hb_drive_harmonics_for_source(
        drive_tones: &[HbDriveTone],
        source_name: &str,
    ) -> Vec<usize> {
        let mut harmonics: Vec<usize> = drive_tones
            .iter()
            .filter(|tone| tone.matches_source(source_name))
            .map(|tone| tone.harmonic)
            .collect();
        harmonics.sort_unstable();
        harmonics.dedup();
        harmonics
    }

    pub(in crate::engine::hb) fn hb_periodic_extra_branch_count(
        circuit: &CircuitData,
    ) -> Result<usize, SimulationError> {
        let scalar = circuit
            .tlines
            .iter()
            .filter(|line| {
                line.zero_length_branch_ordinals().is_none()
                    && line.rg_branch_ordinals().is_none()
                    && line.ltra_branch_ordinals().is_none()
                    && line.txl_branch_ordinals().is_none()
            })
            .count()
            .checked_mul(2)
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "periodic scalar transmission-line port count exceeds this platform"
                        .to_string(),
                )
            })?;
        circuit
            .coupled_tlines
            .iter()
            .filter(|line| line.native_branch_ordinals().is_none())
            .try_fold(scalar, |count, line| {
                line.conductors()
                    .checked_mul(2)
                    .and_then(|ports| count.checked_add(ports))
                    .ok_or_else(|| {
                        SimulationError::Circuit(
                            "periodic coupled transmission-line port count exceeds this platform"
                                .to_string(),
                        )
                    })
            })
    }

    pub(in crate::engine::hb) fn hb_device_auxiliary_count(circuit: &CircuitData) -> usize {
        circuit
            .bsim3v3
            .devices
            .iter()
            .filter(|device| device.uses_ac_nqs())
            .count()
            .saturating_add(
                circuit
                    .bsim4v8
                    .devices
                    .iter()
                    .filter(|device| device.uses_ac_nqs())
                    .count(),
            )
            .saturating_add(
                circuit
                    .mosfets
                    .devices
                    .iter()
                    .filter(|device| !device.uses_legacy_bsim())
                    .count(),
            )
            .saturating_mul(3)
            // A GP PTF excess phase carries its undelayed forward current.
            .saturating_add(
                circuit
                    .bjts
                    .devices
                    .iter()
                    .filter(|bjt| bjt.legacy_excess_phase_delay() > 0.0)
                    .count(),
            )
            // A behavioural source's phase carries its input beside its integral.
            .saturating_add(circuit.behavioral_sources.phases().len())
            .saturating_add(Self::hb_veriloga_operator_auxiliary_count(circuit))
            .saturating_add(Self::hb_generated_operator_auxiliary_count(circuit))
    }

    /// Each operator site a generated model carries as unknowns of its own
    /// has its input and its output as periodic unknowns.
    #[cfg(feature = "veriloga-builtins-base")]
    fn hb_generated_operator_auxiliary_count(circuit: &CircuitData) -> usize {
        circuit
            .generated_veriloga_devices()
            .iter()
            .map(|device| device.harmonic_balance_periodic_sites().len())
            .fold(0usize, usize::saturating_add)
            .saturating_mul(2)
    }

    #[cfg(not(feature = "veriloga-builtins-base"))]
    fn hb_generated_operator_auxiliary_count(_circuit: &CircuitData) -> usize {
        0
    }

    /// Each Verilog-A operator site with state carries its input and its
    /// output as periodic unknowns of its own.
    #[cfg(feature = "veriloga")]
    fn hb_veriloga_operator_auxiliary_count(circuit: &CircuitData) -> usize {
        circuit
            .veriloga_devices()
            .iter()
            .map(|device| device.periodic_operator_sites().len())
            .fold(0usize, usize::saturating_add)
            .saturating_mul(2)
    }

    #[cfg(not(feature = "veriloga"))]
    fn hb_veriloga_operator_auxiliary_count(_circuit: &CircuitData) -> usize {
        0
    }

    #[inline]
    pub(in crate::engine::hb) fn hb_node_to_solver_index(node: usize, num_nodes: usize) -> usize {
        if node == 0 { num_nodes } else { node - 1 }
    }
}
