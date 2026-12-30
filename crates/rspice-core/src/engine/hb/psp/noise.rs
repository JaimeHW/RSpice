//! Intrinsic periodic noise waves at the authored power-wave references.

use super::super::periodic_ac::ConversionPass;
use super::*;
use crate::analysis::harmonic_balance::{PeriodicNoiseOutput, PeriodicNoiseProjection};

/// E[c_r conj(c_c)] in W/Hz, excluding the external port terminations.
#[derive(Debug, Clone)]
pub struct PspNoiseCorrelation {
    /// The swept offset in hertz. Channel k is at offset + k * fundamental.
    pub frequency: Value,
    /// Square row-major covariance, with the same physical-port-major,
    /// ascending-sideband channel order as the associated scattering matrix.
    pub wave_correlation: Vec<Vec<Complex64>>,
}

/// Compare two solves' correlations in units of the thermal noise power at
/// the 290 K reference temperature, where the run's tolerances read them as
/// they read scattering coefficients.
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
    Ok(PspNoiseCorrelation {
        frequency: window.offset_hz,
        wave_correlation,
    })
}
