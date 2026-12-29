//! Joint periodic voltage-noise covariance with certified adjoint solves.
//!
//! C[r,c] = E[V_r conj(V_c)] retains complex port and sideband correlations.
//! Independent device mechanisms are streamed separately so callers can
//! exclude physical port terminations without subtracting large noise totals.

use super::*;
use crate::analysis::noise::CompensatedComplex;
mod correlated;

/// One differential voltage observed at a signed output sideband.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeriodicNoiseOutput {
    pub node_pos: Option<usize>,
    pub node_neg: Option<usize>,
    pub sideband: i32,
}

/// A complex linear combination of differential, possibly distinct-sideband
/// voltages. Used to express port noise waves at arbitrary real references.
#[derive(Debug, Clone)]
pub(crate) struct PeriodicNoiseProjection {
    /// Observation response to one radian of phase shift of the full orbit.
    /// Required only by the autonomous phase-velocity solve.
    pub phase_response: Option<Complex64>,
    pub terms: Vec<(PeriodicNoiseOutput, Complex64)>,
}

/// Each differential voltage as the transposed solve reads it: its positive
/// node's row weighted `+w` and its negative node's `-w`.
fn voltage_observations(
    outputs: &[PeriodicNoiseProjection],
    num_nodes: usize,
) -> Result<Vec<PeriodicObservation>, HbError> {
    let allocation = |error: std::collections::TryReserveError| {
        HbError::InvalidCircuit(format!("periodic observation allocation failed: {error}"))
    };
    let mut observations = Vec::new();
    observations
        .try_reserve_exact(outputs.len())
        .map_err(allocation)?;
    for projection in outputs {
        let mut terms = Vec::new();
        terms
            .try_reserve_exact(projection.terms.len().saturating_mul(2))
            .map_err(allocation)?;
        for &(output, weight) in &projection.terms {
            if output.node_pos.is_some_and(|node| node >= num_nodes) {
                return Err(HbError::InvalidCircuit(
                    "a periodic observation names a node outside the circuit".into(),
                ));
            }
            if output.node_neg.is_some_and(|node| node >= num_nodes) {
                return Err(HbError::InvalidCircuit(
                    "a periodic observation names a reference node outside the circuit".into(),
                ));
            }
            if let Some(node) = output.node_pos {
                terms.push((node, output.sideband, weight));
            }
            if let Some(node) = output.node_neg {
                terms.push((node, output.sideband, -weight));
            }
        }
        observations.push(PeriodicObservation {
            phase_response: projection.phase_response,
            terms,
        });
    }
    Ok(observations)
}

/// The adjoints of a solve over a wider window, kept on the `bands`
/// sidebands from solved band `first` on and laid out as a solve of that
/// window alone lays them out.
fn folded_adjoints(
    solved: PeriodicAdjoints,
    first: usize,
    bands: usize,
) -> Result<PeriodicAdjoints, HbError> {
    if (first == 0 && bands == solved.sidebands) || solved.size == 0 {
        return Ok(solved);
    }
    let unknowns = solved.size / solved.sidebands;
    let size = unknowns.checked_mul(bands).ok_or_else(|| {
        HbError::InvalidCircuit("the folded noise window overflows this platform".into())
    })?;
    let channels = solved.values.len() / solved.size;
    let mut values = try_zeroed_complex_values(
        channels.checked_mul(size).ok_or_else(|| {
            HbError::InvalidCircuit("the folded noise adjoints overflow this platform".into())
        })?,
        "folded noise adjoints",
    )?;
    for channel in 0..channels {
        for unknown in 0..unknowns {
            let from = channel * solved.size + unknown * solved.sidebands + first;
            let to = channel * size + unknown * bands;
            values[to..to + bands].copy_from_slice(&solved.values[from..from + bands]);
        }
    }
    Ok(PeriodicAdjoints {
        values,
        size,
        sidebands: bands,
    })
}

/// The same two-pass, compensated accumulation is used for PSD and complex
/// covariance; only diagonal entries must be real and nonnegative.
fn source_covariance(
    left: &[Complex64],
    right: &[Complex64],
    source: &PeriodicNoiseSource,
    window: PeriodicSidebandWindow,
    fundamental_hz: Value,
    abort: &dyn AbortSignal,
) -> Result<(Complex64, Value), HbError> {
    let visit = |visitor: &mut dyn FnMut(ScaledComplex) -> Result<(), &'static str>| {
        let mut count = 0_usize;
        let mut cancelled = false;
        let result = visit_periodic_noise_terms(
            left,
            right,
            source,
            window.sideband_min,
            window.offset_hz,
            fundamental_hz,
            |term| {
                if count.is_multiple_of(256) && abort.is_aborted() {
                    cancelled = true;
                    return Err("periodic covariance accumulation cancelled");
                }
                count += 1;
                visitor(term)
            },
        );
        if cancelled {
            Err(HbError::Aborted)
        } else {
            result
        }
    };
    let mut common_exponent = None;
    let term_count = visit(&mut |term| {
        validate_scaled_complex(term)?;
        if !term.is_zero() {
            common_exponent = Some(
                common_exponent.map_or(term.exponent, |current: i32| current.max(term.exponent)),
            );
        }
        Ok(())
    })?;
    let multiplier = 32.0 * term_count.max(1) as Value;
    let (mut value, absolute_sum, floor) = if let Some(exponent) = common_exponent {
        let mut accumulator = ScaledComplexAccumulator::new(exponent);
        visit(&mut |term| accumulator.add_bounded(term))?;
        let (value, absolute_sum) = accumulator.finish().map_err(|reason| {
            HbError::InvalidCircuit(format!(
                "pnoise source '{}' noise accumulation is invalid: {reason}",
                source.name
            ))
        })?;
        // A contribution below binary64's normal range rounded to a subnormal
        // or to zero; its bound must still cover that rounding.
        let floor =
            crate::numerics::scaled_noise::subnormal_roundoff_floor(absolute_sum, multiplier);
        (value, absolute_sum, floor)
    } else {
        (Complex64::ZERO, 0.0, 0.0)
    };
    let roundoff = (absolute_sum * Value::EPSILON * 32.0 * term_count.max(1) as Value).max(floor);
    if !roundoff.is_finite() {
        return Err(HbError::InvalidCircuit(format!(
            "pnoise source '{}' roundoff bound is non-finite",
            source.name
        )));
    }
    if std::ptr::eq(left, right) {
        if value.im.abs() > roundoff {
            return Err(HbError::InvalidCircuit(format!(
                "pnoise source '{}' produced a non-Hermitian density ({:+.6e}{:+.6e}j)",
                source.name, value.re, value.im
            )));
        }
        if value.re < -roundoff {
            return Err(HbError::InvalidCircuit(format!(
                "pnoise source '{}' produced a negative output-noise density {:.6e}",
                source.name, value.re
            )));
        }
        value = Complex64::new(value.re.max(0.0), 0.0);
    }
    Ok((value, roundoff))
}

impl HbSolver {
    /// Stream each source's row-major complex voltage covariance (V²/Hz).
    /// Output order is caller-owned; source indices match `sources`. Shares
    /// the conversion operator and preconditioner across all output adjoints.
    /// The callback can cancel and must not publish a partial sweep as complete.
    #[cfg(test)]
    pub(crate) fn solve_periodic_noise_correlations_each(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        outputs: &[PeriodicNoiseOutput],
        sources: &[PeriodicNoiseSource],
        abort: &dyn AbortSignal,
        consume: impl FnMut(usize, &[Complex64]) -> Result<(), HbError>,
    ) -> Result<(), HbError> {
        let projections = outputs
            .iter()
            .copied()
            .map(|output| PeriodicNoiseProjection {
                phase_response: None,
                terms: vec![(output, Complex64::new(1.0, 0.0))],
            })
            .collect::<Vec<_>>();
        self.solve_periodic_noise_projected_correlations_each(
            state,
            window,
            &projections,
            sources,
            abort,
            consume,
        )
    }

    /// Correlate complex linear observations of all retained noise sidebands.
    #[cfg(test)]
    pub(crate) fn solve_periodic_noise_projected_correlations_each(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        outputs: &[PeriodicNoiseProjection],
        sources: &[PeriodicNoiseSource],
        abort: &dyn AbortSignal,
        consume: impl FnMut(usize, &[Complex64]) -> Result<(), HbError>,
    ) -> Result<(), HbError> {
        self.solve_periodic_noise_projected_correlations_with_adjoints_each(
            state,
            window,
            (window.sideband_min, window.sideband_max),
            outputs,
            sources,
            &mut PeriodicCurrentTransfer::default(),
            None,
            &crate::ResourceLimits::default(),
            abort,
            consume,
        )
        .map(|_| ())
    }

    /// Return the certified plain-transpose adjoints used for these covariances.
    /// The buffer is projection-major, then MNA-unknown-major and sideband-min
    /// to sideband-max of `window`. Its dot product with an excitation RHS
    /// gives the exact projected input gain without a second, independently
    /// solved operator.
    ///
    /// `window` holds the sidebands whose noise is folded. The transposed
    /// solve spans `solved`, which holds it, so that a pump reaching past the
    /// window still converts between the sidebands folded.
    #[expect(
        clippy::too_many_arguments,
        reason = "numerical API keeps independent circuit, spectral, and resource inputs explicit"
    )]
    pub(crate) fn solve_periodic_noise_projected_correlations_with_adjoints_each(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        solved: (i32, i32),
        outputs: &[PeriodicNoiseProjection],
        sources: &[PeriodicNoiseSource],
        current: &mut PeriodicCurrentTransfer,
        autonomous_tolerance: Option<Value>,
        limits: &crate::ResourceLimits,
        abort: &dyn AbortSignal,
        mut consume: impl FnMut(usize, &[Complex64]) -> Result<(), HbError>,
    ) -> Result<Vec<Complex64>, HbError> {
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        let n = self.num_nodes;
        let num_unknowns = n
            .checked_add(self.periodic_mna_branches.len())
            .ok_or_else(|| {
                HbError::InvalidCircuit("pnoise node and branch count overflows usize".to_string())
            })?;
        for source in sources {
            if let Some(waveform) = &source.correlated {
                if waveform.samples.len() != self.fft.size()
                    || source.flicker.is_some()
                    || source.psd.iter().any(|v| *v != Complex64::ZERO)
                    || source.binary_scale_exponent != 0
                {
                    return Err(HbError::InvalidCircuit(format!(
                        "pnoise source '{}' has an invalid correlated waveform or mixed source laws",
                        source.name
                    )));
                }
                for sample in &waveform.samples {
                    sample.validate(n).map_err(|reason| {
                        HbError::InvalidCircuit(format!(
                            "pnoise source '{}': {reason}",
                            source.name
                        ))
                    })?;
                }
                continue;
            }
            if let Some(block) = &source.nport {
                if block.rows.len() != block.port.ports()
                    || block.rows.iter().any(|&row| row >= num_unknowns)
                    || !block.temperature.is_finite()
                    || block.temperature <= 0.0
                {
                    return Err(HbError::InvalidCircuit(format!(
                        "pnoise source '{}' reaches a row outside the periodic state or has \
                         an invalid temperature",
                        source.name
                    )));
                }
                continue;
            }
            let normalized_pos = (source.node_pos < n).then_some(source.node_pos);
            let normalized_neg = (source.node_neg < n).then_some(source.node_neg);
            if source.further_rows.is_empty() && normalized_pos == normalized_neg {
                return Err(HbError::InvalidCircuit(format!(
                    "pnoise source '{}' has identical terminals and no effective injection",
                    source.name
                )));
            }
            if source
                .further_rows
                .iter()
                .any(|to| to.row >= num_unknowns || !to.gain.is_finite() || !to.charge.is_finite())
                || (!source.further_rows.is_empty()
                    && normalized_pos == normalized_neg
                    && source
                        .further_rows
                        .iter()
                        .all(|to| to.gain == 0.0 && to.charge == 0.0))
            {
                return Err(HbError::InvalidCircuit(format!(
                    "pnoise source '{}' reaches a row outside the periodic state, with a \
                     non-finite weight, or no row at all",
                    source.name
                )));
            }
            if source.psd.is_empty() {
                return Err(HbError::InvalidCircuit(format!(
                    "pnoise source '{}' has no periodic PSD coefficients",
                    source.name
                )));
            }
            if source
                .psd
                .iter()
                .any(|coefficient| !coefficient.re.is_finite() || !coefficient.im.is_finite())
            {
                return Err(HbError::InvalidCircuit(format!(
                    "pnoise source '{}' contains a non-finite periodic PSD coefficient",
                    source.name
                )));
            }
            let coefficient_scale = source
                .psd
                .iter()
                .map(|coefficient| coefficient.norm())
                .fold(0.0, Value::max);
            let dc_tolerance =
                coefficient_scale * Value::EPSILON * 32.0 * source.psd.len() as Value;
            let dc = source.psd[0];
            if !dc_tolerance.is_finite() || dc.re < -dc_tolerance || dc.im.abs() > dc_tolerance {
                return Err(HbError::InvalidCircuit(format!(
                    "pnoise source '{}' has an invalid DC PSD coefficient ({:+.6e}{:+.6e}j)",
                    source.name, dc.re, dc.im
                )));
            }
            if let Some(flicker) = &source.flicker {
                if !flicker.coefficient.is_finite()
                    || flicker.coefficient < 0.0
                    || !flicker.exponent.is_finite()
                {
                    return Err(HbError::InvalidCircuit(format!(
                        "pnoise source '{}' has invalid flicker parameters ({}, {})",
                        source.name, flicker.coefficient, flicker.exponent
                    )));
                }
                if flicker.modulation.is_empty()
                    || flicker.modulation.len() > i32::MAX as usize
                    || flicker.modulation.iter().any(|&v| !complex_is_finite(v))
                    || flicker.modulation[0].im != 0.0
                {
                    return Err(HbError::InvalidCircuit(format!(
                        "pnoise source '{}' has an invalid flicker modulation spectrum (requires finite coefficients and real DC)",
                        source.name
                    )));
                }
            }
        }
        let channels = outputs.len();
        let covariance_len = channels.checked_mul(channels).ok_or_else(|| {
            HbError::InvalidCircuit("pnoise covariance dimensions overflow this platform".into())
        })?;
        let observations = voltage_observations(outputs, n)?;
        let (solved_min, solved_max) = solved;
        if solved_min > window.sideband_min || solved_max < window.sideband_max {
            return Err(HbError::InvalidCircuit(
                "the solved sidebands must hold every folded sideband".into(),
            ));
        }
        let solved_adjoints = self.solve_periodic_adjoints(
            state,
            PeriodicSidebandWindow {
                sideband_min: solved_min,
                sideband_max: solved_max,
                ..window
            },
            &observations,
            autonomous_tolerance,
            abort,
        )?;
        // The solve has refused a window that runs backwards, so the folded
        // one, which it holds, runs forwards.
        let first = usize::try_from(i64::from(window.sideband_min) - i64::from(solved_min))
            .map_err(|_| {
                HbError::InvalidCircuit("the folded noise window exceeds this platform".into())
            })?;
        let bands =
            usize::try_from(i64::from(window.sideband_max) - i64::from(window.sideband_min) + 1)
                .map_err(|_| {
                    HbError::InvalidCircuit("the folded noise window exceeds this platform".into())
                })?;
        let PeriodicAdjoints {
            values: adjoints,
            size,
            sidebands: s,
        } = folded_adjoints(solved_adjoints, first, bands)?;
        let PeriodicSidebandWindow { sideband_min, .. } = window;
        let mut covariance = try_zeroed_complex_values(covariance_len, "pnoise covariance")?;
        let gain_len = channels.checked_mul(s).ok_or_else(|| {
            HbError::InvalidCircuit("pnoise gain dimensions overflow this platform".into())
        })?;
        let mut gains = try_zeroed_complex_values(gain_len, "pnoise source gains")?;
        let mut diagonal_roundoff = Vec::new();
        diagonal_roundoff
            .try_reserve_exact(channels)
            .map_err(|error| {
                HbError::InvalidCircuit(format!("pnoise roundoff allocation failed: {error}"))
            })?;
        diagonal_roundoff.resize(channels, 0.0);
        let project = autonomous_tolerance.is_none() && PeriodicCurrentTransfer::may_recover(self);
        for (source_index, source) in sources.iter().enumerate() {
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            if let Some(waveform) = &source.correlated {
                let folded = self.fold_correlated_noise(
                    waveform, &adjoints, channels, size, window, limits, abort,
                )?;
                for row in 0..channels {
                    for column in row..channels {
                        let value = correlated::covariance(
                            &folded,
                            row,
                            column,
                            waveform.binary_scale_exponent,
                            abort,
                        )?;
                        covariance[row * channels + column] = value;
                        covariance[column * channels + row] = value.conj();
                    }
                }
                consume(source_index, &covariance)?;
                continue;
            }
            if let Some(block) = &source.nport {
                // Stationary noise is independent between sidebands, so each
                // sideband adds its own correlation, carried to the outputs
                // through the branch rows' adjoints.
                covariance.fill(Complex64::ZERO);
                let mut amplitudes = vec![Complex64::ZERO; channels];
                for band in 0..s {
                    if abort.is_aborted() {
                        return Err(HbError::Aborted);
                    }
                    let sideband = (i64::from(sideband_min) + band as i64) as Value;
                    let frequency =
                        sideband.mul_add(self.config.fundamental_freq, window.offset_hz);
                    let mut malformed = false;
                    let mut accumulate = |factor: &[Complex64]| {
                        if factor.len() != block.rows.len() {
                            malformed = true;
                            return;
                        }
                        for (channel, amplitude) in amplitudes.iter_mut().enumerate() {
                            let adjoint = &adjoints[channel * size..(channel + 1) * size];
                            *amplitude = CompensatedComplex::sum(
                                block
                                    .rows
                                    .iter()
                                    .zip(factor)
                                    .map(|(&row, &weight)| adjoint[row * s + band] * weight),
                            );
                        }
                        for row in 0..channels {
                            for column in 0..channels {
                                covariance[row * channels + column] +=
                                    amplitudes[row] * amplitudes[column].conj();
                            }
                        }
                    };
                    block
                        .port
                        .visit_factors(frequency, block.temperature, &mut accumulate)
                        .map_err(|error| {
                            HbError::InvalidCircuit(format!(
                                "pnoise source '{}' at {frequency} Hz: {error}",
                                source.name
                            ))
                        })?;
                    if malformed {
                        return Err(HbError::InvalidCircuit(format!(
                            "pnoise source '{}' has a covariance factor with the wrong port count",
                            source.name
                        )));
                    }
                }
                if covariance.iter().any(|value| !complex_is_finite(*value)) {
                    return Err(HbError::InvalidCircuit(format!(
                        "pnoise source '{}' has a non-finite covariance",
                        source.name
                    )));
                }
                consume(source_index, &covariance)?;
                continue;
            }
            let terminal_pair = project && source.node_pos < n && source.node_neg < n;
            for channel in 0..channels {
                for band in 0..s {
                    let adjoint = &adjoints[channel * size..(channel + 1) * size];
                    let response = |node: usize| {
                        if node < n {
                            adjoint[node * s + band]
                        } else {
                            Complex64::ZERO
                        }
                    };
                    let (a, b) = (response(source.node_pos), response(source.node_neg));
                    let mut gain = if terminal_pair && crate::analysis::ac::cancellation(a, b) {
                        current.recover(
                            self,
                            [source.node_pos, source.node_neg],
                            [a, b],
                            |row| Ok::<_, HbError>(adjoint[row * s + band]),
                        )?
                    } else {
                        a - b
                    };
                    let sideband = (i64::from(sideband_min) + band as i64) as Value;
                    let omega = std::f64::consts::TAU
                        * sideband.mul_add(self.config.fundamental_freq, window.offset_hz);
                    for to in &source.further_rows {
                        gain +=
                            adjoint[to.row * s + band] * Complex64::new(to.gain, omega * to.charge);
                    }
                    if !complex_is_finite(gain) {
                        return Err(HbError::InvalidCircuit(format!(
                            "pnoise source '{}' has a non-finite adjoint gain at sideband {}",
                            source.name,
                            i64::from(sideband_min) + band as i64
                        )));
                    }
                    gains[channel * s + band] = gain;
                }
                let row = &gains[channel * s..(channel + 1) * s];
                let (density, roundoff) = source_covariance(
                    row,
                    row,
                    source,
                    window,
                    self.config.fundamental_freq,
                    abort,
                )?;
                covariance[channel * channels + channel] = density;
                diagonal_roundoff[channel] = roundoff;
            }
            for row in 0..channels {
                if abort.is_aborted() {
                    return Err(HbError::Aborted);
                }
                for column in row + 1..channels {
                    let (cross, roundoff) = source_covariance(
                        &gains[row * s..(row + 1) * s],
                        &gains[column * s..(column + 1) * s],
                        source,
                        window,
                        self.config.fundamental_freq,
                        abort,
                    )?;
                    // The pairwise PSD bound catches non-physical source
                    // spectra. Normalize before measuring the complex magnitude.
                    let limit = covariance[row * channels + row].re.sqrt()
                        * covariance[column * channels + column].re.sqrt();
                    let scale = limit.max(cross.re.abs()).max(cross.im.abs());
                    if scale > 0.0 {
                        let tolerance = roundoff / scale
                            + (diagonal_roundoff[row] / scale).sqrt()
                                * (diagonal_roundoff[column] / scale).sqrt()
                            + 64.0 * Value::EPSILON;
                        if (cross / scale).norm() > limit / scale + tolerance {
                            return Err(HbError::InvalidCircuit(format!(
                                "pnoise source '{}' covariance exceeds its diagonal noise-power bound",
                                source.name
                            )));
                        }
                    }
                    covariance[row * channels + column] = cross;
                    covariance[column * channels + row] = cross.conj();
                }
            }
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            consume(source_index, &covariance)?;
        }
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        Ok(adjoints)
    }
}

#[cfg(test)]
mod tests;
