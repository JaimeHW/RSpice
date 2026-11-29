//! Code-model port noise folded over the orbit.

use super::bjt::{NativeNoiseWaveform, sampled_noise_sources};
use super::*;

impl Engine {
    /// The port noise of every code model harmonic balance sampled, over the
    /// retained orbit. Each mechanism's white density is its intensity at
    /// each sample, as the model states it at that sample's inputs; a flicker
    /// corner adds the power `white * corner` of the amplitude that
    /// modulates one stationary `1/f` process, the law the code model's
    /// small-signal noise gives at its operating point.
    pub(in crate::engine::hb) fn code_model_periodic_noise_sources(
        solver: &mut HbSolver,
        state: &HbSolverState,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<PeriodicNoiseSource>, SimulationError> {
        let noises = solver
            .code_model_noise(state, abort)
            .map_err(|error| match error {
                crate::analysis::HbError::Aborted => SimulationError::Aborted,
                error => SimulationError::Circuit(format!(
                    "code-model periodic-noise sampling failed: {error}"
                )),
            })?;
        let mut waveforms = Vec::new();
        for noise in noises {
            let white = noise
                .white
                .iter()
                .map(|&density| checked_scaled_positive_product(&[density], &noise.name))
                .collect::<Result<Vec<_>, _>>()?;
            if noise.corner > 0.0 {
                let flicker = noise
                    .white
                    .iter()
                    .map(|&density| {
                        checked_scaled_positive_product(&[density, noise.corner], &noise.name)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                waveforms.push(NativeNoiseWaveform {
                    name: format!("{} flicker", noise.name),
                    nodes: noise.terminals,
                    further_rows: Vec::new(),
                    frequency_exponent: Some(1.0),
                    samples: flicker,
                });
            }
            waveforms.push(NativeNoiseWaveform {
                name: noise.name,
                nodes: noise.terminals,
                further_rows: Vec::new(),
                frequency_exponent: None,
                samples: white,
            });
        }
        sampled_noise_sources(solver, waveforms, abort)
    }
}
