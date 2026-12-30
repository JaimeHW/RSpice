//! Intrinsic periodic noise waves at the authored power-wave references.

use super::super::periodic_ac::ConversionPass;
use super::*;
use crate::analysis::harmonic_balance::{PeriodicNoiseOutput, PeriodicNoiseProjection};
use crate::analysis::s_param::PeriodicPortNoiseReference;

/// E[c_r conj(c_c)] in W/Hz, excluding the external port terminations.
#[derive(Debug, Clone)]
pub struct PspNoiseCorrelation {
    /// The swept offset in hertz. Channel k is at offset + k * fundamental.
    pub frequency: Value,
    /// Square row-major covariance, with the same physical-port-major,
    /// ascending-sideband channel order as the associated scattering matrix.
    pub wave_correlation: Vec<Vec<Complex64>>,
    /// For each port in the result's order, what its termination adds to
    /// `wave_correlation` from the solved sidebands that are not reported,
    /// for one watt per hertz entering the port at each of them.
    pub unreported_terminations: Vec<Vec<Vec<Complex64>>>,
}

impl PspNoiseCorrelation {
    /// The correlations with the noise the ports' terminations convert into
    /// the reported channels from the sidebands that are not reported, in
    /// W/Hz: the part of the terminations' noise the reported scattering does
    /// not hold. Each is at the temperature `reference` gives an unselected
    /// channel: one for all, or its own port's, with the output port silent.
    pub fn with_unreported_terminations(
        &self,
        reference: &PeriodicPortNoiseReference,
        port_temperatures_kelvin: &[Value],
        boltzmann: Value,
    ) -> Vec<Vec<Complex64>> {
        let mut total = self.wave_correlation.clone();
        for (port, converted) in self.unreported_terminations.iter().enumerate() {
            let kelvin = if !reference.terminations_at_ports {
                reference.termination_temperature_kelvin
            } else if port + 1 == reference.output_port {
                0.0
            } else {
                port_temperatures_kelvin.get(port).copied().unwrap_or(0.0)
            };
            for (total, converted) in total.iter_mut().zip(converted) {
                for (total, converted) in total.iter_mut().zip(converted) {
                    *total += converted * (boltzmann * kelvin);
                }
            }
        }
        total
    }

    /// The correlations between the channels of `ports` alone, zero-based
    /// and in that order, `sidebands` of them a port.
    pub fn of_ports(&self, ports: &[usize], sidebands: usize) -> Self {
        let channels = ports
            .iter()
            .flat_map(|port| (0..sidebands).map(move |band| port * sidebands + band))
            .collect::<Vec<_>>();
        let kept = |matrix: &Vec<Vec<Complex64>>| {
            channels
                .iter()
                .map(|&row| channels.iter().map(|&column| matrix[row][column]).collect())
                .collect()
        };
        Self {
            frequency: self.frequency,
            wave_correlation: kept(&self.wave_correlation),
            unreported_terminations: ports
                .iter()
                .map(|&port| kept(&self.unreported_terminations[port]))
                .collect(),
        }
    }
}

/// Compare two solves' correlations, the devices' in units of the thermal
/// noise power at the 290 K reference temperature, where the run's
/// tolerances read them as they read scattering coefficients.
pub(super) fn observe(
    pass: &mut ConversionPass<'_>,
    prior: &PspNoiseCorrelation,
    value: &PspNoiseCorrelation,
) {
    let thermal = crate::constants::K_BOLTZMANN * 290.0;
    let entries = prior.wave_correlation.iter().flatten();
    for (&prior, &value) in entries.zip(value.wave_correlation.iter().flatten()) {
        pass.observe(prior / thermal, value / thermal);
    }
    let entries = prior.unreported_terminations.iter().flatten().flatten();
    for (&prior, &value) in entries.zip(value.unreported_terminations.iter().flatten().flatten()) {
        pass.observe(prior, value);
    }
}

// All arguments belong to the already-authenticated PreparedPsp. Keeping the
// projection here lets the lower solver certify each complete observation.
#[allow(clippy::too_many_arguments)]
pub(super) fn solve_noise_waves(
    solver: &mut HbSolver,
    state: &HbSolverState,
    config: &PacConfig,
    window: PeriodicSidebandWindow,
    pass: &mut ConversionPass<'_>,
    nodes: &[(Option<usize>, Option<usize>)],
    references: &[Value],
    noise: &PreparedNoise,
    current: &mut PeriodicCurrentTransfer,
    limits: &crate::ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<PspNoiseCorrelation, SimulationError> {
    let channels = references.len();
    // Bound the adjoints retained by the joint noise calculation.
    crate::ResourceLimitError::ensure(
        crate::ResourceKind::ResultValues,
        channels
            .checked_mul(pass.lifted_unknowns)
            .and_then(|n| n.checked_mul(2))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "PSP noise adjoint dimensions overflow this platform".into(),
                )
            })?,
        limits.max_result_values,
    )?;
    // Each port is matched at its reference, where the wave leaving it is
    // V / sqrt(Z0).
    let mut observations = Vec::with_capacity(channels);
    for (port, &(node_pos, node_neg)) in nodes.iter().enumerate() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        for sideband in config.sideband_min..=config.sideband_max {
            let weight = references[port * config.num_sidebands()].sqrt().recip();
            observations.push(PeriodicNoiseProjection {
                terms: vec![(
                    PeriodicNoiseOutput {
                        node_pos,
                        node_neg,
                        sideband,
                    },
                    Complex64::new(weight, 0.0),
                )],
                phase_response: None,
            });
        }
    }
    let entries = channels.checked_mul(channels).ok_or_else(|| {
        SimulationError::Circuit("PSP covariance dimensions overflow this platform".into())
    })?;
    let mut sums = vec![Complex64::ZERO; entries];
    let mut corrections = vec![Complex64::ZERO; entries];
    let adjoints = solver
        .solve_periodic_noise_projected_correlations_with_adjoints_each(
            state,
            window,
            pass.bounds,
            &observations,
            &noise.sources,
            current,
            None,
            limits,
            abort,
            |_, covariance| {
                for (index, &value) in covariance.iter().enumerate() {
                    if index.is_multiple_of(256) && abort.is_aborted() {
                        return Err(HbError::Aborted);
                    }
                    crate::numerics::compensated_add(
                        &mut sums[index].re,
                        &mut corrections[index].re,
                        value.re,
                    );
                    crate::numerics::compensated_add(
                        &mut sums[index].im,
                        &mut corrections[index].im,
                        value.im,
                    );
                    if !sums[index].re.is_finite()
                        || !sums[index].im.is_finite()
                        || !corrections[index].re.is_finite()
                        || !corrections[index].im.is_finite()
                    {
                        return Err(HbError::InvalidCircuit(
                            "PSP noise covariance accumulation overflowed".into(),
                        ));
                    }
                }
                Ok(())
            },
        )
        .map_err(|error| match error {
            HbError::Aborted => SimulationError::Aborted,
            error => SimulationError::Circuit(format!("PSP correlated noise failed: {error}")),
        })?;
    for adjoint in adjoints.chunks_exact(pass.lifted_unknowns) {
        pass.inspect_along(&noise.edges, adjoint);
    }
    for (sum, correction) in sums.iter_mut().zip(corrections) {
        *sum += correction;
        if !sum.re.is_finite() || !sum.im.is_finite() {
            return Err(SimulationError::Circuit(
                "PSP completed noise covariance overflowed".into(),
            ));
        }
    }
    let wave_correlation = sums
        .chunks_exact(channels)
        .map(<[Complex64]>::to_vec)
        .collect();
    // A watt per hertz entering a port is 2 sqrt(Z0) volts of its source, and
    // the adjoint at that source's equation is what one volt of it leaves on
    // the observed wave.
    let sidebands = config.num_sidebands();
    let lead = pass.reported_lead()?;
    let mut unreported_terminations = Vec::with_capacity(nodes.len());
    let mut arriving = Vec::with_capacity(channels);
    for (port, row) in noise.drive_rows.iter().enumerate() {
        let launch = 2.0 * references[port * sidebands].sqrt();
        let mut converted = vec![vec![Complex64::ZERO; channels]; channels];
        for band in (0..lead).chain(lead + sidebands..pass.count) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let at = row * pass.count + band;
            arriving.clear();
            arriving.extend(
                adjoints
                    .chunks_exact(pass.lifted_unknowns)
                    .map(|adjoint| adjoint[at] * launch),
            );
            for (entries, &wave) in converted.iter_mut().zip(&arriving) {
                for (entry, other) in entries.iter_mut().zip(&arriving) {
                    *entry += wave * other.conj();
                }
            }
        }
        if converted
            .iter()
            .flatten()
            .any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(SimulationError::Circuit(
                "PSP termination noise overflowed".into(),
            ));
        }
        unreported_terminations.push(converted);
    }
    Ok(PspNoiseCorrelation {
        frequency: window.offset_hz,
        wave_correlation,
        unreported_terminations,
    })
}
