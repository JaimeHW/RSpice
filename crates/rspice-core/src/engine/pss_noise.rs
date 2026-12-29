//! Oscillator phase noise via the perturbation projection vector (PPV).
//!
//! Implements Demir, Mehrotra, Roychowdhury, "Phase Noise in Oscillators: A
//! Unifying Theory and Numerical Methods for Characterisation" (DAC 1998 /
//! IEEE TCAS-I 47(5), 2000). The driven-circuit conversion-matrix noise
//! analysis degenerates at an oscillator's carrier (the matrix turns
//! singular along the neutrally stable oscillation mode); the correct object
//! is the scalar phase diffusion constant, Eqs. (24) and (44) of TCAS-I:
//!
//! ```text
//! c = (1/T) * integral_0^T  v1^T(t) B(t) B^T(t) v1(t) dt
//! ```
//!
//! where v1(t) is the adjoint Floquet mode of the unity multiplier
//! normalized so v1^T(t) * dx_s/dt = 1 for all t (Remark 5.3). B uses
//! two-sided source intensities because Eq. (7) defines unit white noise
//! with autocorrelation delta(t1-t2). Device noise PSDs are one-sided,
//! so their projected powers must be halved before forming c. The
//! oscillator output spectrum is then a sum of Lorentzians (Eq. (35)); the
//! carrier-normalized single-sideband density around the fundamental is
//!
//! ```text
//! L(f_m) = f0^2 c / (pi^2 f0^4 c^2 + f_m^2)
//! ```
//!
//! whose corner sits at f_c = pi f0^2 c (Eq. (41)) and
//! whose integral preserves the carrier power exactly.
//!
//! The same equation gives the noise an output voltage carries. Its term at
//! harmonic i spreads the power |X_i|^2 of the two-sided line X_i, the
//! output's Fourier coefficient on the orbit, into that unit-area Lorentzian.
//! A one-sided spectrum folds the line at -f0 onto +f0, doubling both the
//! carrier power and the density beside it, so the output noise at f0 + f_m
//! is `P1 * L(f_m)` with `P1 = 2 |X_1|^2`, the fundamental's mean-square
//! power `A^2 / 2` for peak amplitude A. This is PM noise in V^2/Hz on the
//! single-sideband convention of Spectre's `noiseout=pm`: one sideband, half
//! the power of the two.

use super::pss::{PssCompanionStep, PssTraversal};
use super::{Engine, SimulationError};
use crate::abort_signal::AbortSignal;
use crate::analysis::{NoiseSource, NoiseSourceType, PeriodicWaveform, PssConfig, PssResult};
use crate::circuit::ConductanceReader;
use crate::numerics::integration::CompanionCoefficients;
use crate::numerics::integration::IntegrationMethod;
use crate::{Netlist, Value};
use std::collections::HashMap;
mod colored;

/// The voltage an oscillator's periodic noise is read at: `V(node)`, or
/// `V(node, reference)` for a differential output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PnoiseOutputVoltage<'a> {
    /// The positive terminal.
    pub node: &'a str,
    /// The negative terminal; `None` is ground.
    pub reference: Option<&'a str>,
}

/// Result of oscillator phase-noise analysis.
#[derive(Debug, Clone)]
pub struct OscPnoiseResult {
    /// Offset frequencies from the carrier (Hz).
    pub frequencies: Vec<Value>,
    /// Single-sideband phase noise L(f_m) in dBc/Hz.
    pub phase_noise_dbc: Vec<Value>,
    /// Mean-square power of the output voltage's fundamental on the converged
    /// orbit, in V²: one-sided, `2 |X_1|^2` for the output's two-sided Fourier
    /// coefficient X_1, which is `A^2 / 2` for a peak amplitude A.
    pub output_carrier_power: Value,
    /// Single-sideband PM noise density at the output in V²/Hz, on
    /// `frequencies`: the one-sided density at f0 + f_m, which is
    /// `output_carrier_power` times the linear L(f_m).
    pub output_noise: Vec<Value>,
    /// One-sided phase-error PSD in rad²/Hz. Unlike the carrier-normalized
    /// voltage spectrum, this continues to grow inside the oscillator linewidth.
    pub phase_error_psd: Vec<Value>,
    /// The zero-frequency-equivalent phase diffusion constant c (Demir
    /// TCAS-I Eq. (24) for white sources, including finite-DC colored sources).
    pub diffusion_constant: Value,
    /// Solved oscillation period (s).
    pub period: Value,
    /// Lorentzian corner pi*f0^2*c (Hz); below it L flattens to the finite
    /// carrier-preserving value.
    pub corner_hz: Value,
    /// RMS phase error over the swept offset band in radians,
    /// `sqrt(integral S_phi(f) df)`, when the run was asked to integrate.
    /// `None` means integration was not requested or the sweep spans no band.
    pub integrated_phase_noise: Option<Value>,
    /// Per-device phase-error density in rad²/Hz, on `frequencies`.
    /// Correlated ports remain one mechanism before device contributions are summed.
    pub phase_noise_contributors: Vec<(String, Vec<Value>)>,
}

impl OscPnoiseResult {
    /// Integrate phase-error power, rather than the bounded voltage spectrum.
    pub fn integrate_band(&mut self) -> Result<(), SimulationError> {
        self.integrated_phase_noise =
            integrate_spectral_density(&self.frequencies, &self.phase_error_psd)?;
        Ok(())
    }
}

/// The offset-frequency grid one authored `.PNOISE` card sweeps.
fn pnoise_card_offsets(
    card: &crate::netlist::PnoiseCard,
    max_points: usize,
    abort: &dyn AbortSignal,
) -> Result<Vec<Value>, SimulationError> {
    super::sp::card_frequency_grid(
        card.sweep.variation,
        card.sweep.points,
        card.sweep.start_freq,
        card.sweep.stop_freq,
        max_points,
        abort,
    )
}

/// The authored output probe spelling of one `.PNOISE` card.
fn pnoise_card_output(card: &crate::netlist::PnoiseCard) -> String {
    match &card.reference_node {
        Some(reference) => format!("V({},{})", card.output_node, reference),
        None => format!("V({})", card.output_node),
    }
}

/// Integral of a spectral density over the offsets it was sampled on, step
/// by step by the rule `.NOISE` integrates with.
///
/// A single-point sweep spans no band, so there is nothing to integrate and
/// the answer is `None` rather than zero — the same distinction the card's
/// `INTEGRATEDNOISE=NO` makes.
fn integrate_spectral_density(
    offsets: &[Value],
    density: &[Value],
) -> Result<Option<Value>, SimulationError> {
    if offsets.len() != density.len() {
        return Err(noise_integration_error(
            "frequency and density lengths differ",
        ));
    }
    crate::analysis::noise::integrate_noise_density(
        offsets.iter().copied().zip(density.iter().copied()),
    )
    .map_err(noise_integration_error)?
    .map(|total| checked_noise_rms(total.square_root()))
    .transpose()
}

fn noise_integration_error(message: &str) -> SimulationError {
    SimulationError::Circuit(format!("cannot integrate periodic noise: {message}"))
}

fn checked_noise_rms(rms: Value) -> Result<Value, SimulationError> {
    if rms.is_finite() {
        Ok(rms)
    } else {
        Err(noise_integration_error(
            "RMS is outside the representable range",
        ))
    }
}

/// RMS phase error over a swept single-sideband spectrum, in radians.
///
/// `L(f)` is the single-sideband, carrier-normalized density in dBc/Hz, so
/// outside the oscillator linewidth the small-phase approximation gives
/// mean-square phase `2 * integral L(f) df`. This comparison helper must
/// not be used to integrate the bounded voltage spectrum inside the linewidth.
#[cfg(test)]
fn integrate_phase_noise(
    offsets: &[Value],
    phase_noise_dbc: &[Value],
) -> Result<Option<Value>, SimulationError> {
    if offsets.len() != phase_noise_dbc.len() {
        return Err(noise_integration_error(
            "frequency and density lengths differ",
        ));
    }
    crate::analysis::noise::integrate_decibel_noise(
        offsets.iter().copied().zip(phase_noise_dbc.iter().copied()),
        None,
    )
    .map_err(noise_integration_error)?
    .map(|total| checked_noise_rms(total.phase_rms()))
    .transpose()
}

/// Fill in whatever one authored `.PNOISE` card asked for beyond the
/// spectrum itself: the contributor breakdown and the integrated total.
fn apply_pnoise_card_reporting(
    card: &crate::netlist::PnoiseCard,
    result: &mut super::PnoiseAnalysisResult,
) -> Result<(), SimulationError> {
    if !card.noise_summary {
        result.contributors.clear();
    }
    if card.integrated_noise {
        result.integrated_output_noise =
            integrate_spectral_density(&result.frequencies, &result.output_noise)?;
        result.integrated_input_noise = result
            .input_noise
            .as_ref()
            .map(|density| integrate_spectral_density(&result.frequencies, density))
            .transpose()?
            .flatten();
    }
    Ok(())
}

/// Whether one authored `.PNOISE` card may be measured around this carrier.
///
/// `OUTPUT` is the card's default and means "the noise at the probe". Around
/// a free-running orbit, without sampling, that measurement is the
/// carrier-normalized phase noise. An unsampled autonomous carrier keeps
/// selecting the oscillator driver —
/// the rule that predates `NOISEREF=` and the only one a bare `.PNOISE`
/// beneath `.PSS AUTONOMOUS=YES` can mean. The two combinations that would
/// answer a different question from the one the card asked are refused.
fn check_pnoise_card_carrier(
    card: &crate::netlist::PnoiseCard,
    autonomous: bool,
) -> Result<(), SimulationError> {
    use crate::netlist::PnoiseReference;

    if let Some(sampling) = &card.sampling {
        sampling.validate().map_err(SimulationError::Circuit)?;
        if card.noise_reference == PnoiseReference::Phase || card.output_sideband != 0 {
            return Err(SimulationError::Circuit(
                "sampled PNOISE requires output sideband zero and output or input noise reference"
                    .into(),
            ));
        }
    }

    if (autonomous
        && card.sampling.is_none()
        && (card.input_sideband != 0 || card.output_sideband != 0))
        || (card.noise_reference != PnoiseReference::Input && card.input_sideband != 0)
    {
        return Err(SimulationError::Circuit("PNOISE conversion sidebands require driven noise; a nonzero input sideband also requires input-referred noise".into()));
    }
    match (card.noise_reference, autonomous) {
        (PnoiseReference::Phase, false) => Err(SimulationError::Circuit(
            "`.PNOISE NOISEREF=PHASE` needs an autonomous carrier: a driven orbit has no free \
             phase to diffuse, so author `.PSS AUTONOMOUS=YES` or ask for output-referred noise"
                .to_string(),
        )),
        (PnoiseReference::Input, true) if card.sampling.is_none() => Err(SimulationError::Circuit(
            "`.PNOISE INPUT=` refers noise to a driving source, and an autonomous carrier has \
             none; author `NOISEREF=PHASE` for an oscillator's phase noise"
                .to_string(),
        )),
        _ => Ok(()),
    }
}

/// Every shape a periodic-noise run produces, in one type the shared result
/// document accepts.
///
/// A periodic conversion run reports output voltage or sampled timing PSD
/// with a per-source breakdown; an oscillator phase-noise run reports a
/// carrier-normalized single-sideband spectrum in dBc/Hz plus the Demir phase
/// diffusion constant, and the PM noise that spectrum puts on the output
/// probe in V^2/Hz. Converting either into the other's units would either
/// invent a carrier the driven run does not have or discard the diffusion
/// evidence, so the two stay distinct and the document projection handles
/// both. The authored output probe travels with the result because the
/// runners take it as a parameter and never put it in their own return value.
#[expect(
    clippy::large_enum_variant,
    reason = "public result variants retain their established inline payload types"
)]
#[derive(Debug, Clone)]
pub enum PeriodicNoiseResult {
    /// Absolute periodic-noise density around a `.PSS` or `.HB` carrier.
    /// This also carries sampled autonomous PSS results; the legacy variant
    /// name remains for API compatibility. Sampling determines V²/Hz or s²/Hz.
    Driven {
        /// Authored output probe spelling, such as `V(out)`.
        output: String,
        result: super::PnoiseAnalysisResult,
    },
    /// An autonomous oscillator phase-noise run.
    Oscillator {
        /// Authored output probe spelling.
        output: String,
        result: OscPnoiseResult,
    },
    /// A spectral phase-noise result assembled directly, as the standalone
    /// PNoise analyzer produces it.
    Spectral(crate::analysis::pnoise::PnoiseResult),
}

impl PeriodicNoiseResult {
    /// Offset frequencies the run swept, in hertz.
    pub fn offset_frequencies(&self) -> Vec<Value> {
        match self {
            Self::Driven { result, .. } => result.frequencies.clone(),
            Self::Oscillator { result, .. } => result.frequencies.clone(),
            Self::Spectral(result) => result
                .spectral_points
                .iter()
                .map(|point| point.offset_freq)
                .collect(),
        }
    }

    /// Authored output probe this run measured.
    pub fn output(&self) -> &str {
        match self {
            Self::Driven { output, .. } | Self::Oscillator { output, .. } => output,
            Self::Spectral(result) => &result.output_node,
        }
    }

    /// Whether the periodic operating point the run linearized around
    /// converged. An oscillator run only returns at all when its autonomous
    /// PSS converged, so it reports `true`.
    pub fn converged(&self) -> bool {
        match self {
            Self::Driven { result, .. } => result.converged,
            Self::Oscillator { .. } => true,
            Self::Spectral(result) => result.converged,
        }
    }
}

impl Engine {
    fn ensure_pss_noise_delay_supported(
        circuit: &crate::circuit::CircuitData,
    ) -> Result<(), SimulationError> {
        if circuit
            .tlines
            .iter()
            .any(|line| !line.is_memoryless_two_port())
        {
            return Err(SimulationError::unsupported_capability(
                "analysis.pss.noise.delay_history",
                "oscillator noise requires the adjoint boundary injection for transmission-line delay histories".to_string(),
            ));
        }
        Ok(())
    }

    /// Run one authored `.PNOISE` card against a retained shooting-`.PSS`
    /// operating point.
    ///
    /// The card's offset sweep, output probe, input source and sideband depth
    /// are read here rather than on each frontend, and the result comes back
    /// in the one type the shared document accepts. An unsampled autonomous
    /// carrier selects the oscillator phase-noise driver. Sampling instead
    /// uses the phase-preserving conversion solver and retains voltage or
    /// timing density, crossing geometry and the requested input referral.
    pub fn run_pnoise_card_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        card: &crate::netlist::PnoiseCard,
        operating_point: &super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PeriodicNoiseResult, SimulationError> {
        let offsets =
            pnoise_card_offsets(card, self.config.resource_limits.max_result_values, abort)?;
        let output = pnoise_card_output(card);
        let autonomous = operating_point.config().is_autonomous();
        check_pnoise_card_carrier(card, autonomous)?;
        if autonomous && card.sampling.is_none() {
            let mut result = self.run_pnoise_oscillator_from_pss_with_abort(
                netlist,
                operating_point.config().clone(),
                &offsets,
                PnoiseOutputVoltage {
                    node: &card.output_node,
                    reference: card.reference_node.as_deref(),
                },
                operating_point,
                abort,
            )?;
            if card.integrated_noise {
                result.integrate_band()?;
            }
            if !card.noise_summary {
                result.phase_noise_contributors.clear();
            }
            return Ok(PeriodicNoiseResult::Oscillator { output, result });
        }
        let mut result = self.run_pnoise_from_pss_request_with_abort(
            netlist,
            &super::PeriodicNoiseRequest {
                sampling: card.sampling.as_ref(),
                offsets: &offsets,
                output_node: &card.output_node,
                output_ref: card.reference_node.as_deref(),
                input_source: card.input_source.as_deref(),
                max_sideband: card.max_sideband,
                sidebands: super::PeriodicNoiseSidebands {
                    input: card.input_sideband,
                    output: card.output_sideband,
                },
            },
            operating_point,
            abort,
        )?;
        apply_pnoise_card_reporting(card, &mut result)?;
        Ok(PeriodicNoiseResult::Driven { output, result })
    }

    /// Run one authored `.PNOISE` card against a retained harmonic-balance
    /// operating point.
    pub fn run_pnoise_card_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        card: &crate::netlist::PnoiseCard,
        operating_point: &super::HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PeriodicNoiseResult, SimulationError> {
        let offsets =
            pnoise_card_offsets(card, self.config.resource_limits.max_result_values, abort)?;
        // A harmonic-balance carrier is driven by construction: its tones are
        // the deck's own sources.
        check_pnoise_card_carrier(card, false)?;
        let mut result = self.run_pnoise_from_hb_request_with_abort(
            netlist,
            &super::PeriodicNoiseRequest {
                sampling: card.sampling.as_ref(),
                offsets: &offsets,
                output_node: &card.output_node,
                output_ref: card.reference_node.as_deref(),
                input_source: card.input_source.as_deref(),
                max_sideband: card.max_sideband,
                sidebands: super::PeriodicNoiseSidebands {
                    input: card.input_sideband,
                    output: card.output_sideband,
                },
            },
            operating_point,
            abort,
        )?;
        apply_pnoise_card_reporting(card, &mut result)?;
        Ok(PeriodicNoiseResult::Driven {
            output: pnoise_card_output(card),
            result,
        })
    }

    /// Compute oscillator single-sideband phase noise at the given carrier
    /// offsets from an exact retained autonomous shooting-PSS state.
    ///
    /// Extracts the adjoint unity Floquet mode along the orbit, projects the
    /// complete device-noise source set through the instantaneous linearized
    /// network, and evaluates Demir's white- and colored-noise coefficients.
    /// This includes disabled/noisy resistor semantics, temperature offsets,
    /// diode and BJT shot noise, MOS/JFET/EKV/BSIM channel and flicker noise,
    /// tabulated and Verilog-A sources, and correlated BSIM4 thermal noise.
    /// Separable flicker, Lorentzian and tabulated spectra fold through the
    /// resolved signed PPV harmonics. Converge the shooting grid and use
    /// offsets small compared with the carrier for the phase reduction.
    /// Frequency expressions that also depend on the orbit retain the
    /// low-frequency signed-mean approximation. The correlated BSIM4 pair
    /// retains its local cross power at the requested offset.
    ///
    /// The phase noise is a property of the orbit; `output` names the voltage
    /// whose single-sideband PM noise is reported beside it in V²/Hz.
    pub fn run_pnoise_oscillator_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        offsets: &[Value],
        output: PnoiseOutputVoltage<'_>,
        operating_point: &super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<OscPnoiseResult, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pnoise_oscillator_impl(netlist, config, offsets, output, operating_point, abort)
    }

    fn run_pnoise_oscillator_impl(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        offsets: &[Value],
        output: PnoiseOutputVoltage<'_>,
        operating_point: &super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<OscPnoiseResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if offsets.is_empty() {
            return Err(SimulationError::Circuit(
                "oscillator pnoise needs at least one offset frequency".to_string(),
            ));
        }
        if let Some(offset) = offsets
            .iter()
            .copied()
            .find(|offset| !offset.is_finite() || *offset <= 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "oscillator pnoise offset frequencies must be finite and strictly positive, got {offset}"
            )));
        }
        if !config.is_autonomous() {
            return Err(SimulationError::Circuit(
                "oscillator pnoise requires an autonomous PSS configuration".to_string(),
            ));
        }
        config
            .validate()
            .map_err(|error| SimulationError::Circuit(format!("Invalid PSS config: {error}")))?;
        operating_point.authenticate_for_reuse(
            netlist,
            &self.config,
            &config,
            crate::identity::AnalysisKind::PNoise,
        )?;
        // Read before the costly projection, so a probe that names no node
        // is refused at once.
        let output_carrier_power = output_carrier_power(
            &operating_point.analysis().result,
            output,
            netlist.ground_policy(),
            abort,
        )?;

        let (period, mut circuit, mut matrix, x0) = {
            // The circuit the orbit was solved on, state for state.
            let mut circuit = self.build_time_domain_circuit_with_abort(netlist, abort)?;
            circuit.set_independent_source_context(
                crate::circuit::SourceTimeBasis::new(
                    config.period() / config.points_per_period as Value,
                    config.period(),
                ),
                self.source_rules(netlist),
                self.config.resource_limits,
            );
            Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Pnoise)?;
            Self::ensure_pss_noise_delay_supported(&circuit)?;
            let matrix = self.build_matrix(&circuit)?;
            circuit.link_indices(&matrix);
            operating_point.authenticate_for_reuse(
                netlist,
                &self.config,
                &config,
                crate::identity::AnalysisKind::PNoise,
            )?;
            let mut circuit = super::pss::PssCircuit::new_with_abort(
                circuit,
                self.config.resource_limits,
                abort,
            )?;
            operating_point.validate_shooting_basis_for_circuit(&circuit)?;
            circuit.integration_steps = operating_point
                .analysis()
                .result
                .time
                .len()
                .saturating_sub(1);
            circuit.integration_mesh = Some(super::pss::PssIntegrationMesh::from_times(
                operating_point.analysis().period,
                operating_point.analysis().result.time.clone(),
            )?);
            let state_dimension = circuit.state_dimension();
            if operating_point.shooting_state().len() != state_dimension {
                return Err(SimulationError::Circuit(format!(
                    "retained PSS reactive-state dimension {} does not match dependent circuit dimension {state_dimension}",
                    operating_point.shooting_state().len()
                )));
            }
            (
                operating_point.analysis().period,
                circuit,
                matrix,
                operating_point.shooting_state().to_vec(),
            )
        };
        Self::ensure_pss_noise_delay_supported(&circuit)?;
        self.prepare_conductances(&mut circuit, ConductanceReader::Noise)?;
        let source_integral_count = circuit.behavioral_sources.integral_count();
        let integral_count = source_integral_count + circuit.capacitors.integral_count();
        let f0 = 1.0 / period;

        // ------------------------------------------------------------------
        // Base trajectory on the fixed grid, with state and node solutions.
        // ------------------------------------------------------------------
        let mut base = super::pss::PssStateTrace::default();
        self.pss_set_reactive_state(&mut circuit, &x0)?;
        circuit.begin_integral_scale_observation();
        let max_step = period / circuit.grid_steps(&config) as f64;
        let seed = self.pss_initial_node_solution(&mut circuit, abort)?;
        self.pss_run_tran_internal(
            &mut circuit,
            &mut matrix,
            seed,
            PssTraversal {
                tstop: period,
                max_step,
                fixed_grid: true,
                integration_method: config.integration_method,
                retain_waveform: false,
            },
            Some(&mut base),
            abort,
        )?;

        circuit.finish_integral_scale_observation(period);

        let n_state = x0.len();
        let n_grid = base.times.len();
        if n_grid < 8 || n_state == 0 {
            return Err(SimulationError::Circuit(
                "oscillator pnoise: trajectory too short".to_string(),
            ));
        }
        self.ensure_result_values(
            n_grid
                .saturating_mul(n_state)
                .saturating_mul(n_state)
                .saturating_add(offsets.len().saturating_mul(4)),
        )?;

        // ------------------------------------------------------------------
        // State-transition matrices Phi(t_k, 0) by central differences on
        // the smooth fixed-grid map: one traced pair of integrations per
        // state column.
        // ------------------------------------------------------------------
        let fd_step = 1e-8;
        // Both consumers need Phi^T. Each trajectory pair writes one
        // contiguous row, avoiding a second transpose at every phase.
        let mut phi_t = vec![vec![vec![0.0; n_state]; n_state]; n_grid];
        for j in 0..n_state {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let h = fd_step
                * circuit.perturbation_scale(
                    j,
                    x0[j],
                    self.current_abstol() / self.voltage_abstol(),
                    self.config.convergence_config.charge_abstol / self.voltage_abstol(),
                );

            let mut x_plus = x0.clone();
            x_plus[j] += h;
            let mut tr_plus = super::pss::PssStateTrace::default();
            self.pss_set_reactive_state(&mut circuit, &x_plus)?;
            let seed_p = self.pss_initial_node_solution(&mut circuit, abort)?;
            self.pss_run_tran_internal(
                &mut circuit,
                &mut matrix,
                seed_p,
                PssTraversal {
                    tstop: period,
                    max_step,
                    fixed_grid: true,
                    integration_method: config.integration_method,
                    retain_waveform: false,
                },
                Some(&mut tr_plus),
                abort,
            )?;

            let mut x_minus = x0.clone();
            x_minus[j] -= h;
            let mut tr_minus = super::pss::PssStateTrace::default();
            self.pss_set_reactive_state(&mut circuit, &x_minus)?;
            let seed_m = self.pss_initial_node_solution(&mut circuit, abort)?;
            self.pss_run_tran_internal(
                &mut circuit,
                &mut matrix,
                seed_m,
                PssTraversal {
                    tstop: period,
                    max_step,
                    fixed_grid: true,
                    integration_method: config.integration_method,
                    retain_waveform: false,
                },
                Some(&mut tr_minus),
                abort,
            )?;

            for (k, step) in phi_t.iter_mut().enumerate() {
                for ((entry, &plus), &minus) in step[j]
                    .iter_mut()
                    .zip(&tr_plus.states[k])
                    .zip(&tr_minus.states[k])
                    .take(n_state)
                {
                    *entry = (plus - minus) / (2.0 * h);
                }
            }
        }

        // ------------------------------------------------------------------
        // Orbit tangent ds/dt on the grid (periodic central differences) and
        // the adjoint unity mode v1(0) from the monodromy Phi(T, 0).
        // ------------------------------------------------------------------
        let trajectory_rate = |k: usize, samples: &[Vec<Value>]| -> Vec<Value> {
            // s(0) == s(T) on the converged orbit, so wrap periodically.
            let k = if k + 1 == n_grid { 0 } else { k };
            let prev = if k == 0 { n_grid - 2 } else { k - 1 };
            let next = k + 1;
            let left_dt = if k == 0 {
                period - base.times[prev]
            } else {
                base.times[k] - base.times[prev]
            };
            let right_dt = base.times[next] - base.times[k];
            let left_weight = right_dt / (left_dt + right_dt);
            let right_weight = left_dt / (left_dt + right_dt);
            (0..samples[k].len())
                .map(|i| {
                    left_weight * (samples[k][i] - samples[prev][i]) / left_dt
                        + right_weight * (samples[next][i] - samples[k][i]) / right_dt
                })
                .collect()
        };
        let tangent = |k| trajectory_rate(k, &base.states);

        let mut v1_0 = vec![1.0; n_state];
        // Inverse iteration on (M^T - (1+eps) I) for the unity left mode.
        let mut shifted = phi_t[n_grid - 1].clone();
        for (index, row) in shifted.iter_mut().enumerate() {
            row[index] -= 1.0 + 1e-9;
        }
        for _ in 0..50 {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let next = self.pss_solve_linear_system(&shifted, &v1_0)?;
            let norm: Value = next.iter().map(|v| v * v).sum::<Value>().sqrt();
            if !norm.is_finite() || norm <= 0.0 {
                break;
            }
            v1_0 = next.iter().map(|v| v / norm).collect();
        }
        drop(shifted);
        // Demir Remark 4.3 normalization: v1^T(0) * ds/dt(0) = 1.
        let t0 = tangent(0);
        let proj: Value = v1_0.iter().zip(&t0).map(|(a, b)| a * b).sum();
        if proj.abs() < 1e-30 {
            return Err(SimulationError::Circuit(
                "oscillator pnoise: degenerate phase normalization (orbit tangent \
                 orthogonal to the unity adjoint mode)"
                    .to_string(),
            ));
        }
        let v1_0: Vec<Value> = v1_0.iter().map(|v| v / proj).collect();

        // v1(t_k): adjoint propagation via Phi(t_k,0)^T v1(t_k) = v1(0),
        // renormalized against the local tangent (exact in exact arithmetic;
        // numerically this absorbs grid-level drift).
        let mut v1: Vec<Vec<Value>> = Vec::with_capacity(n_grid);
        // pss_solve_linear_system solves A x = -b.
        let neg: Vec<Value> = v1_0.iter().map(|v| -v).collect();
        for (k, step) in phi_t.into_iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let v1_k = if k == 0 {
                v1_0.clone()
            } else {
                self.pss_solve_linear_system(&step, &neg)?
            };
            let tk = tangent(k);
            let p: Value = v1_k.iter().zip(&tk).map(|(a, b)| a * b).sum();
            if p.abs() < 1e-30 {
                return Err(SimulationError::Circuit(
                    "oscillator pnoise: adjoint mode lost tangent normalization".to_string(),
                ));
            }
            v1.push(v1_k.iter().map(|v| v / p).collect());
        }

        // ------------------------------------------------------------------
        // Noise projection: one frozen network adjoint per physical phase.
        // Physical companions and SDT must use the same derivative coefficient.
        // Integral entries come from analytic input derivatives at held state;
        // subtracting tiny trial increments from accepted history loses them.
        // ------------------------------------------------------------------
        let dt_freeze = period * 1e-9;
        let coeff = CompanionCoefficients::for_method(if integral_count == 0 {
            IntegrationMethod::BackwardEuler
        } else {
            // The behavioral VM uses a trapezoidal accepted-step update.
            IntegrationMethod::Trapezoidal
        });
        let frozen_rate = coeff.coeff_g / dt_freeze;
        let temperature = self.config.temperature;
        // Delay histories were refused above. Memoryless RG lines have
        // frequency-independent branch factors, shared across the orbit.
        let line_sources = Self::line_noise_sources(&circuit, false)?
            .into_iter()
            .map(|(identity, line)| {
                let factors = line.factors(0.0, temperature).map_err(|error| {
                    SimulationError::Circuit(format!("oscillator line '{identity}': {error}"))
                })?;
                Ok((identity, line.rows, factors))
            })
            .collect::<Result<Vec<_>, SimulationError>>()?;
        let mut evaluation_frequencies = Vec::with_capacity(offsets.len() + 1);
        evaluation_frequencies.push(0.0);
        evaluation_frequencies.extend_from_slice(offsets);

        let size = circuit.matrix_size();
        let mut white_integrals = vec![0.0; evaluation_frequencies.len()];
        let mut previous_white = vec![0.0; evaluation_frequencies.len()];
        let mut device_integrals: HashMap<String, Vec<Value>> = HashMap::new();
        let mut previous_devices: HashMap<String, Vec<Value>> = HashMap::new();
        let mut colored_integrals: HashMap<PssNoiseKey, Vec<Value>> = HashMap::new();
        let mut previous_colored: HashMap<PssNoiseKey, Vec<Value>> = HashMap::new();
        let mut folded = HashMap::<PssNoiseKey, colored::Projection>::new();
        let mut found_noise_source = !line_sources.is_empty();
        let mut rhs_scratch = vec![0.0; size];
        let mut network_adjoint = vec![0.0; size];
        for (k, v1_k) in v1.iter().enumerate().take(n_grid) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            // Restore the traced reactive state and linearize at the traced
            // node solution: pss_stamp_system reads cap/inductor history.
            self.pss_set_reactive_state(&mut circuit, &base.states[k])?;
            let solution = base.solutions[k].clone();
            if source_integral_count != 0 {
                // Reset installs integration constants at t=0. Move them to the
                // traced phase before accepting its actual input at zero dt.
                circuit
                    .behavioral_sources
                    .rebase_accepted_history(base.times[k])
                    .map_err(SimulationError::Circuit)?;
                circuit
                    .behavioral_sources
                    .accept_transient_step(&solution, base.times[k])
                    .map_err(|error| SimulationError::Circuit(error.to_string()))?;
            }
            let solution_rates = trajectory_rate(k, &base.solutions);
            let capacitor_rates: Vec<_> = circuit
                .capacitors
                .stamps
                .iter()
                .map(|stamp| {
                    let rate = |node: usize| {
                        if node == 0 {
                            0.0
                        } else {
                            solution_rates[node - 1]
                        }
                    };
                    rate(stamp.pp.row) - rate(stamp.nn.row)
                })
                .collect();
            rhs_scratch.fill(0.0);
            circuit.prepare_prescribed_forcing(base.times[k] + dt_freeze, abort)?;
            self.pss_stamp_system(
                &mut circuit,
                &mut matrix,
                &mut rhs_scratch,
                PssCompanionStep {
                    coeff: &coeff,
                    t_next: base.times[k] + dt_freeze,
                    dt: dt_freeze,
                    initialization: false,
                },
                &solution,
                true,
                Some((base.times[k], &capacitor_rates)),
            )?;

            let super::noise::CollectedNoiseSources {
                elementary: sources,
                elementary_absolute_temperatures,
                correlated: correlated_sources,
                private_bjts,
            } = Self::try_collect_noise_sources_at_bjt_states(
                &circuit,
                &solution,
                self.config.mos_noise_model,
                circuit.bjt_noise_snapshots(),
            )?;
            let bjt_projection = super::noise::BjtNoiseProjection::new(
                &circuit,
                &solution,
                &private_bjts,
                frozen_rate,
                circuit.bjt_noise_snapshots(),
            );
            // For state observer P, frozen network M and source b,
            // v^T P M^-1 b = (M^-T P^T v)^T b. Most injections are
            // simply a signed pair of entries of this one solution.
            let use_transpose =
                (!sources.is_empty() || !correlated_sources.is_empty() || !line_sources.is_empty())
                    && circuit.physical_observation_transpose(v1_k, &solution, &mut rhs_scratch);
            if use_transpose {
                matrix
                    .solve_transpose_into(&rhs_scratch, &mut network_adjoint)
                    .map_err(SimulationError::Solver)?;
            }
            let mut projection =
                |node_pos: usize, node_neg: usize| -> Result<Value, SimulationError> {
                    if use_transpose && node_pos <= size && node_neg <= size {
                        let at = |node: usize| {
                            if node == 0 {
                                0.0
                            } else {
                                network_adjoint[node - 1]
                            }
                        };
                        return Ok((at(node_pos) - at(node_neg)) * frozen_rate);
                    }
                    rhs_scratch.fill(0.0);
                    bjt_projection.stamp(node_pos, 1.0, &mut rhs_scratch)?;
                    bjt_projection.stamp(node_neg, -1.0, &mut rhs_scratch)?;
                    if use_transpose {
                        let value: Value = network_adjoint
                            .iter()
                            .zip(&rhs_scratch)
                            .map(|(a, b)| a * b)
                            .sum();
                        return Ok(value * frozen_rate);
                    }
                    // SDT coordinates use the direct derivative path.
                    let delta = matrix
                        .solve(&rhs_scratch)
                        .map_err(SimulationError::Solver)?;

                    let physical_count = n_state - integral_count;
                    let physical: Value = v1_k
                        .iter()
                        .take(physical_count)
                        .zip(circuit.project_perturbation(&delta, &solution))
                        .map(|(adjoint, perturbation)| adjoint * perturbation * frozen_rate)
                        .sum();
                    let capacitor_start = physical_count + source_integral_count;
                    let mut integral_rates = circuit
                        .behavioral_sources
                        .integral_rate_directions(
                            &solution,
                            &delta,
                            &base.states[k][physical_count..capacitor_start],
                            base.times[k],
                        )
                        .map_err(SimulationError::Circuit)?;
                    integral_rates.extend(
                        circuit
                            .capacitors
                            .integral_rate_directions(
                                &solution,
                                &delta,
                                &base.states[k][capacitor_start..],
                                base.times[k],
                            )
                            .map_err(SimulationError::Circuit)?,
                    );
                    let integral: Value = v1_k[physical_count..]
                        .iter()
                        .zip(integral_rates)
                        .map(|(adjoint, rate)| adjoint * rate)
                        .sum();
                    Ok(physical + integral)
                };

            found_noise_source |= !sources.is_empty() || !correlated_sources.is_empty();
            let mut white = vec![0.0; evaluation_frequencies.len()];
            let mut devices: HashMap<String, Vec<Value>> = HashMap::new();
            let mut colored: HashMap<PssNoiseKey, Vec<Value>> = HashMap::new();
            let mut colored_occurrences: HashMap<PssNoiseIdentity, usize> = HashMap::new();
            debug_assert_eq!(sources.len(), elementary_absolute_temperatures.len());
            for (source, &absolute_temperature) in
                sources.iter().zip(&elementary_absolute_temperatures)
            {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let projected = projection(source.node_pos, source.node_neg)?;
                let source_temperature =
                    Self::elementary_noise_temperature(temperature, absolute_temperature);
                if pss_noise_is_colored(source) {
                    let identity = PssNoiseIdentity::from(source);
                    let occurrence = colored_occurrences.entry(identity.clone()).or_default();
                    let key = PssNoiseKey {
                        identity,
                        occurrence: *occurrence,
                    };
                    *occurrence += 1;
                    if let Some((law, amplitude)) = colored::sample(source, source_temperature, f0)?
                    {
                        let next_count = folded.len().saturating_add(1);
                        let waveform = match folded.entry(key) {
                            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                            std::collections::hash_map::Entry::Vacant(entry) => {
                                self.ensure_result_values(next_count.saturating_mul(n_grid))?;
                                entry.insert(colored::Projection::new(law.clone(), n_grid))
                            }
                        };
                        waveform.set(k, projected * amplitude, &law, &source.identity)?;
                        continue;
                    }
                    // A general frequency expression may change its shape
                    // with bias. Retain the signed low-frequency projection.
                    let amplitudes = evaluation_frequencies
                        .iter()
                        .map(|&frequency| {
                            let density = Self::evaluated_noise_density(
                                source,
                                frequency,
                                source_temperature,
                            )?;
                            Ok(if density > 0.0 {
                                projected * density.sqrt()
                            } else {
                                0.0
                            })
                        })
                        .collect::<Result<Vec<_>, SimulationError>>()?;
                    colored.insert(key, amplitudes);
                } else {
                    let density = Self::evaluated_noise_density(source, 0.0, source_temperature)?;
                    if density > 0.0 {
                        let contribution = density * projected * projected;
                        if !contribution.is_finite() {
                            return Err(SimulationError::Circuit(format!(
                                "PSS noise projection produced a non-finite density for '{}'",
                                source.identity.device
                            )));
                        }
                        let device = devices
                            .entry(source.identity.device.clone())
                            .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
                        for value in device {
                            *value += contribution;
                        }
                        for value in &mut white {
                            *value += contribution;
                            if !value.is_finite() {
                                return Err(SimulationError::Circuit(
                                    "PSS white-noise density overflowed".to_string(),
                                ));
                            }
                        }
                    }
                }
            }

            for (identity, rows, factors) in &line_sources {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let first = projection(rows[0] + 1, 0)?;
                let second = projection(rows[1] + 1, 0)?;
                let contribution = factors
                    .iter()
                    .map(|&[u, v]| (first * u + second * v).powi(2))
                    .sum::<Value>();
                let device = devices
                    .entry(identity.device.clone())
                    .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
                for (value, total) in device.iter_mut().zip(&mut white) {
                    *value += contribution;
                    *total += contribution;
                    if !total.is_finite() {
                        return Err(SimulationError::Circuit(format!(
                            "PSS line noise overflowed for '{identity}'"
                        )));
                    }
                }
            }

            // BSIM4 tnoiMod=2 is a single correlated thermal mechanism at
            // two current-injection ports. Preserve its relative phase before
            // taking the squared magnitude; treating the ports independently
            // would double count or discard their covariance.
            for source in &correlated_sources {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let first = projection(source.first.node_pos, source.first.node_neg)?;
                let second = projection(source.second.node_pos, source.second.node_neg)?;
                for (index, &frequency) in evaluation_frequencies.iter().enumerate() {
                    let Some(densities) =
                        Self::evaluated_correlated_noise_densities(source, frequency, temperature)?
                    else {
                        continue;
                    };
                    let first_amplitude = first * densities.first_psd.sqrt();
                    let second_amplitude = second * densities.second_psd.sqrt();
                    let contribution = first_amplitude * first_amplitude
                        + second_amplitude * second_amplitude
                        + 2.0 * first_amplitude * second_amplitude * densities.phase_rad.cos();
                    if !contribution.is_finite() {
                        return Err(SimulationError::Circuit(format!(
                            "PSS correlated-noise projection produced a non-finite density for '{}'",
                            source.identity.device
                        )));
                    }
                    devices
                        .entry(source.identity.device.clone())
                        .or_insert_with(|| vec![0.0; evaluation_frequencies.len()])[index] +=
                        contribution;
                    white[index] += contribution;
                    if !white[index].is_finite() {
                        return Err(SimulationError::Circuit(
                            "PSS correlated-noise density overflowed".to_string(),
                        ));
                    }
                }
            }

            if k > 0 {
                let dt = base.times[k] - base.times[k - 1];
                for (name, values) in &devices {
                    let previous = previous_devices.get(name);
                    let integral = device_integrals
                        .entry(name.clone())
                        .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
                    for index in 0..integral.len() {
                        integral[index] += 0.5
                            * (values[index] + previous.map_or(0.0, |values| values[index]))
                            * dt;
                    }
                }
                for (name, previous) in &previous_devices {
                    if devices.contains_key(name) {
                        continue;
                    }
                    let integral = device_integrals
                        .entry(name.clone())
                        .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
                    for index in 0..integral.len() {
                        integral[index] += 0.5 * previous[index] * dt;
                    }
                }
                for index in 0..white_integrals.len() {
                    white_integrals[index] += 0.5 * (white[index] + previous_white[index]) * dt;
                }

                for (key, amplitudes) in &colored {
                    let previous = previous_colored.get(key);
                    let integral = colored_integrals
                        .entry(key.clone())
                        .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
                    for index in 0..integral.len() {
                        integral[index] += 0.5
                            * (amplitudes[index] + previous.map_or(0.0, |values| values[index]))
                            * dt;
                    }
                }
                for (key, amplitudes) in &previous_colored {
                    if colored.contains_key(key) {
                        continue;
                    }
                    let integral = colored_integrals
                        .entry(key.clone())
                        .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
                    for index in 0..integral.len() {
                        integral[index] += 0.5 * amplitudes[index] * dt;
                    }
                }
            }
            previous_white = white;
            previous_devices = devices;
            previous_colored = colored;
        }
        if !found_noise_source {
            return Err(SimulationError::Circuit(
                "oscillator pnoise: no modeled noise sources in the circuit".to_string(),
            ));
        }

        let mut coefficients: Vec<Value> = white_integrals
            .into_iter()
            .map(|integral| integral / period)
            .collect();
        for values in device_integrals.values_mut() {
            for value in values {
                *value /= period;
            }
        }
        for (key, integrals) in &colored_integrals {
            let device = device_integrals
                .entry(key.identity.device_name.clone())
                .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
            for (value, integral) in device.iter_mut().zip(integrals) {
                *value += (integral / period).powi(2);
            }
            for (coefficient, integral) in coefficients.iter_mut().zip(integrals) {
                // Demir's colored-noise coefficient is |V0|^2, where V0 is
                // the period-average signed PPV/source-amplitude projection;
                // it is not the average of the squared projection used for
                // white noise (ICCAD 1998, Eqs. 89-93).
                *coefficient += (integral / period).powi(2);
            }
        }
        if !folded.is_empty() {
            let samples = n_grid - 1; // the last point closes the period
            let mut fft =
                crate::analysis::harmonic_balance::HbFft::try_with_size((samples - 1) / 2, samples)
                    .map_err(|error| {
                        SimulationError::Circuit(format!("oscillator PPV transform: {error}"))
                    })?;
            for (key, waveform) in folded {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let device = device_integrals
                    .entry(key.identity.device_name.clone())
                    .or_insert_with(|| vec![0.0; evaluation_frequencies.len()]);
                let spectrum = waveform.spectrum(&base.times, period, &mut fft);
                for (i, &offset) in evaluation_frequencies.iter().enumerate() {
                    if abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    let power = waveform.power(&spectrum, offset, f0).map_err(|reason| {
                        SimulationError::Circuit(format!(
                            "oscillator source '{}' at {offset} Hz: {reason}",
                            key.identity.device_name
                        ))
                    })?;
                    device[i] += power;
                    coefficients[i] += power;
                }
            }
        }
        // Device PSDs are one-sided. Demir's c is a variance growth rate,
        // defined using unit-white autocorrelation delta(t1-t2) (TCAS-I 2000,
        // Eqs. 7, 24, 44), so its source intensities are two-sided. Convert
        // every total/device power together, including colored projections
        // and correlated ports, after their phase-sensitive accumulation.
        for coefficient in &mut coefficients {
            *coefficient *= 0.5;
        }
        for values in device_integrals.values_mut() {
            for value in values {
                *value *= 0.5;
            }
        }
        let c = coefficients[0];
        if !c.is_finite() || c < 0.0 {
            return Err(SimulationError::Circuit(
                "oscillator pnoise produced a non-finite diffusion coefficient".to_string(),
            ));
        }

        let corner_hz = std::f64::consts::PI * f0 * f0 * c;
        let carrier_normalized: Vec<Value> = offsets
            .iter()
            .zip(coefficients.iter().skip(1))
            .map(|(&fm, &coefficient)| carrier_normalized_density(f0, corner_hz, coefficient, fm))
            .collect();
        let phase_noise_dbc: Vec<Value> = carrier_normalized
            .iter()
            .map(|&l| {
                if l > 0.0 {
                    10.0 * l.log10()
                } else {
                    Value::NEG_INFINITY
                }
            })
            .collect();
        let output_noise = carrier_normalized
            .iter()
            .map(|&l| {
                let density = if l > 0.0 {
                    output_carrier_power * l
                } else {
                    0.0
                };
                if density.is_finite() {
                    Ok(density)
                } else {
                    Err(SimulationError::Circuit(
                        "oscillator output noise is outside the representable range".into(),
                    ))
                }
            })
            .collect::<Result<Vec<_>, _>>()?;

        let phase_error_psd = offsets
            .iter()
            .zip(coefficients.iter().skip(1))
            .map(|(&offset, &coefficient)| oscillator_phase_error_density(f0, offset, coefficient))
            .collect::<Result<Vec<_>, _>>()?;

        let mut phase_noise_contributors = device_integrals
            .into_iter()
            .map(|(name, values)| {
                let density = offsets
                    .iter()
                    .zip(values.iter().skip(1))
                    .map(|(&fm, &coefficient)| oscillator_phase_error_density(f0, fm, coefficient))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((name, density))
            })
            .collect::<Result<Vec<_>, SimulationError>>()?;
        phase_noise_contributors.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(OscPnoiseResult {
            frequencies: offsets.to_vec(),
            phase_noise_dbc,
            output_carrier_power,
            output_noise,
            phase_error_psd,
            diffusion_constant: c,
            period,
            corner_hz,
            // Integration is a card-level request; the `.PNOISE` entry point
            // that read the card fills it in.
            integrated_phase_noise: None,
            phase_noise_contributors,
        })
    }
}

/// The carrier-normalized single-sideband density L(f_m), linear and per
/// hertz: Demir's Lorentzian around the fundamental, of unit area over all
/// offsets, whose corner is the zero-frequency `corner_hz`.
///
/// This smooth form is exact for the white-noise Lorentzian and has Demir's
/// colored-noise limiting forms: the finite-DC coefficient controls the
/// carrier linewidth, while away from the carrier L(fm) -> f0^2*c(fm)/fm^2.
fn carrier_normalized_density(
    f0: Value,
    corner_hz: Value,
    coefficient: Value,
    offset: Value,
) -> Value {
    f0 * f0 * coefficient / (corner_hz * corner_hz + offset * offset)
}

/// Mean-square power `2 |X_1|^2` of one output voltage's fundamental on the
/// converged orbit, in V².
///
/// The harmonic projection returns the physical peak amplitude A = 2 |X_1|,
/// so the power is `A^2 / 2`. A terminal the netlist calls ground reads zero.
fn output_carrier_power(
    orbit: &PssResult,
    output: PnoiseOutputVoltage<'_>,
    ground: crate::netlist::GroundPolicy,
    abort: &dyn AbortSignal,
) -> Result<Value, SimulationError> {
    let terminal = |name: &str| -> Result<Option<&[Value]>, SimulationError> {
        let name = name.trim();
        if ground.is_ground(name) {
            return Ok(None);
        }
        orbit
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .and_then(|index| orbit.waveforms.get(index))
            .map(|waveform| Some(waveform.values.as_slice()))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "pnoise output node '{name}' not found in the periodic orbit's nodes"
                ))
            })
    };
    let positive = terminal(output.node)?;
    let negative = output.reference.map(terminal).transpose()?.flatten();
    let samples = orbit.time.len();
    if [positive, negative]
        .into_iter()
        .flatten()
        .any(|values| values.len() != samples)
    {
        return Err(SimulationError::Circuit(
            "the periodic orbit's output waveform does not cover its time grid".into(),
        ));
    }
    let level = |values: Option<&[Value]>, index: usize| values.map_or(0.0, |values| values[index]);
    let difference = PeriodicWaveform::from_values(
        (0..samples)
            .map(|index| level(positive, index) - level(negative, index))
            .collect(),
    );
    let harmonics = difference
        .compute_harmonics_with_abort(&orbit.time, orbit.frequency, 1, abort)
        .map_err(|error| match error {
            crate::analysis::fourier::FourierError::Aborted => SimulationError::Aborted,
            other => SimulationError::Circuit(format!(
                "cannot read the output's fundamental from the periodic orbit: {other}"
            )),
        })?;
    let amplitude = harmonics
        .get(1)
        .map_or(0.0, |fundamental| fundamental.magnitude);
    let power = 0.5 * amplitude * amplitude;
    if power.is_finite() {
        Ok(power)
    } else {
        Err(SimulationError::Circuit(
            "the output's carrier power is outside the representable range".into(),
        ))
    }
}

/// Phase is the integral of the PPV-projected frequency disturbance, so its
/// PSD has the f^-2 response even where oscillator *voltage* noise broadens
/// into a Lorentzian. In Demir's diffusion convention S_phi = 2 f0² c(f) / f².
/// Logarithms avoid squaring a very large frequency before multiplying by a
/// small diffusion coefficient.
fn oscillator_phase_error_density(
    f0: Value,
    offset: Value,
    coefficient: Value,
) -> Result<Value, SimulationError> {
    if !f0.is_finite()
        || f0 <= 0.0
        || !offset.is_finite()
        || offset <= 0.0
        || !coefficient.is_finite()
        || coefficient < 0.0
    {
        return Err(SimulationError::Circuit(
            "oscillator phase-error spectrum has an invalid frequency or diffusion coefficient"
                .into(),
        ));
    }
    if coefficient == 0.0 {
        return Ok(0.0);
    }
    let value = (std::f64::consts::LN_2 + coefficient.ln() + 2.0 * (f0.ln() - offset.ln())).exp();
    if !value.is_finite() || value == 0.0 {
        return Err(SimulationError::Circuit(
            "oscillator phase-error density is outside the representable range".into(),
        ));
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PssNoiseKey {
    identity: PssNoiseIdentity,
    occurrence: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PssNoiseIdentity {
    device_name: String,
    mechanism: Option<String>,
    noise_type: NoiseSourceType,
    node_pos: usize,
    node_neg: usize,
}

impl From<&NoiseSource> for PssNoiseIdentity {
    fn from(source: &NoiseSource) -> Self {
        Self {
            device_name: source.identity.device.clone(),
            mechanism: source.identity.mechanism.clone(),
            noise_type: source.noise_type,
            node_pos: source.node_pos,
            node_neg: source.node_neg,
        }
    }
}

/// Classify the frequency law with the orbit state held fixed. A white
/// source can have a time-varying amplitude or a signed projection whose
/// mean vanishes. Its power must be averaged *after* squaring.
fn pss_noise_is_colored(source: &NoiseSource) -> bool {
    match source.noise_type {
        NoiseSourceType::Flicker
        | NoiseSourceType::Bsim4Flicker
        | NoiseSourceType::Bsim3Flicker => source.ef != 0.0,
        NoiseSourceType::Burst => true,
        NoiseSourceType::Table => source
            .table
            .as_ref()
            .is_none_or(|table| table.0.windows(2).any(|pair| pair[0].1 != pair[1].1)),
        NoiseSourceType::Spectral => source.spectrum.as_ref().is_none_or(|spectrum| {
            spectrum.corner != 0.0
                || spectrum
                    .expression
                    .instructions
                    .iter()
                    .any(|op| matches!(op, crate::expr::Instruction::PushFreq))
        }),
        NoiseSourceType::Thermal
        | NoiseSourceType::Shot
        | NoiseSourceType::White
        | NoiseSourceType::Bsim4CorrelatedThermal => false,
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;

    #[test]
    fn flat_laws_stay_white_at_zero_frequency_and_as_bias_varies() {
        for current in [-3.0, 0.0, 2.0] {
            let flat = NoiseSource::flicker_with_frequency_exponent(
                "R".into(),
                1,
                0,
                2.0,
                2.0,
                0.0,
                current,
            );
            assert!(!pss_noise_is_colored(&flat));
            assert_eq!(flat.spectral_density(0.0, 300.0), 2.0 * current * current);
            assert_eq!(
                flat.spectral_density(0.0, 300.0),
                flat.spectral_density(2e9, 300.0)
            );
        }
        let colored = NoiseSource::flicker_psd("R".into(), 1, 0, 2.0, 1.0);
        assert!(pss_noise_is_colored(&colored));
        assert_eq!(colored.spectral_density(0.0, 300.0), 0.0);
        for log in [false, true] {
            for middle in [3.0, 4.0] {
                let table = NoiseSource::tabulated(
                    "N".into(),
                    1,
                    0,
                    2.0,
                    vec![(1.0, 3.0), (100.0, middle), (1e8, 3.0)],
                    log,
                );
                assert_eq!(pss_noise_is_colored(&table), middle != 3.0);
                assert_eq!(table.spectral_density(0.0, 300.0), 6.0);
            }
        }
    }

    #[test]
    fn oscillator_phase_error_keeps_diffusion_inside_voltage_linewidth() {
        let carrier: Value = 1000.0;
        let diffusion = 1e-4;
        let corner = std::f64::consts::PI * carrier * carrier * diffusion;
        let offsets = vec![1.0, 2.0];
        let phase_error_psd = offsets
            .iter()
            .map(|&offset| oscillator_phase_error_density(carrier, offset, diffusion).unwrap())
            .collect::<Vec<_>>();
        let voltage = offsets
            .iter()
            .map(|&offset| {
                10.0 * (carrier * carrier * diffusion / (corner * corner + offset * offset)).log10()
            })
            .collect::<Vec<_>>();
        let mut result = OscPnoiseResult {
            frequencies: offsets,
            phase_noise_dbc: voltage,
            output_carrier_power: 1.0,
            output_noise: vec![0.0; 2],
            phase_error_psd,
            diffusion_constant: diffusion,
            period: 1.0 / carrier,
            corner_hz: corner,
            integrated_phase_noise: None,
            phase_noise_contributors: Vec::new(),
        };
        assert!((result.phase_error_psd[0] / 200.0 - 1.0).abs() < 1e-13);
        assert!((result.phase_error_psd[1] / 50.0 - 1.0).abs() < 1e-13);
        result.integrate_band().unwrap();
        // The retained two-point spectrum is integrated as the power law through
        // its ends, which this 1/f^2 phase error is: 200/f^2 over 1..2 Hz is 100.
        assert!((result.integrated_phase_noise.unwrap() / 100.0_f64.sqrt() - 1.0).abs() < 1e-13);
        let voltage_equivalent =
            integrate_phase_noise(&result.frequencies, &result.phase_noise_dbc)
                .unwrap()
                .unwrap();
        assert!(result.integrated_phase_noise.unwrap() > 200.0 * voltage_equivalent);
    }

    #[test]
    fn oscillator_phase_error_avoids_intermediate_frequency_square_overflow() {
        for (carrier, offset, coefficient) in [(1e200, 1e150, 1e-100), (1e-200, 1e-100, 1e200)] {
            assert!(
                (oscillator_phase_error_density(carrier, offset, coefficient).unwrap() / 2.0 - 1.0)
                    .abs()
                    < 1e-12
            );
        }
        assert_eq!(
            oscillator_phase_error_density(1e300, 1.0, 0.0).unwrap(),
            0.0
        );
        for (carrier, offset, coefficient) in [
            (0.0, 1.0, 1.0),
            (1.0, 0.0, 1.0),
            (1.0, 1.0, -1.0),
            (1e300, 1.0, 1.0),
            (1e-300, 1.0, 1.0),
        ] {
            assert!(oscillator_phase_error_density(carrier, offset, coefficient).is_err());
        }
    }

    /// Demir's Eq. (35) spreads each carrier line's power into a unit-area
    /// Lorentzian, so the output noise `P1 * L` integrated over every offset,
    /// on both sides of the carrier, gives back exactly the carrier power P1.
    /// Substituting `f_m = f_c tan(theta)` maps the whole offset axis onto a
    /// finite interval, so the tails are counted rather than cut off.
    #[test]
    fn output_noise_integrates_to_the_carrier_power_it_was_spread_from() {
        let samples = 4096;
        let step = std::f64::consts::PI / samples as Value;
        for (carrier, diffusion, carrier_power) in [
            (1.0e3, 1.0e-4, 0.37),
            (159.155e3, 3.0e-20, 1.33),
            (2.4e9, 1.0e-21, 2.5e-3),
        ] {
            let corner = std::f64::consts::PI * carrier * carrier * diffusion;
            let integral: Value = (0..samples)
                .map(|index| {
                    let theta = -std::f64::consts::FRAC_PI_2 + (index as Value + 0.5) * step;
                    let offset = corner * theta.tan();
                    let jacobian = corner / theta.cos().powi(2);
                    carrier_power
                        * carrier_normalized_density(carrier, corner, diffusion, offset)
                        * jacobian
                        * step
                })
                .sum();
            assert!(
                (integral / carrier_power - 1.0).abs() < 1e-11,
                "{carrier} Hz carrier: {integral:e} V² of {carrier_power:e} V²"
            );
        }
    }

    #[test]
    fn periodic_noise_integration_preserves_finite_rms_range() {
        for (offsets, density, expected) in [
            ([1.0, 2.0], Value::MAX, Value::MAX.sqrt()),
            ([1e-300, 2e-300], 1e-300, 1e-300),
            ([1e100, 2e100], 1e300, 1e200),
            (
                [Value::from_bits(1), Value::from_bits(2)],
                Value::from_bits(1),
                Value::from_bits(1),
            ),
        ] {
            let actual = integrate_spectral_density(&offsets, &[density; 2])
                .unwrap()
                .unwrap();
            assert!(
                (actual / expected - 1.0).abs() < 3e-15,
                "{actual:e} vs {expected:e}"
            );
        }
    }

    #[test]
    fn periodic_phase_integration_keeps_decibels_and_sidebands_scaled() {
        for (offsets, density, expected) in [
            ([1.0, 2.0], 3080.0, 2.0_f64.sqrt() * 1e154),
            ([1e100, 2e100], -4000.0, 2.0_f64.sqrt() * 1e-150),
            ([1e-300, 2e-300], 4000.0, 2.0_f64.sqrt() * 1e50),
            ([1.0, 2.0], -4000.0, 2.0_f64.sqrt() * 1e-200),
        ] {
            let actual = integrate_phase_noise(&offsets, &[density; 2])
                .unwrap()
                .unwrap();
            assert!(
                (actual / expected - 1.0).abs() < 3e-13,
                "{actual:e} vs {expected:e}"
            );
        }
        assert_eq!(
            integrate_phase_noise(&[1.0, 2.0], &[Value::NEG_INFINITY; 2]).unwrap(),
            Some(0.0)
        );
        for density in [10000.0, -10000.0, Value::MAX, -Value::MAX] {
            assert!(
                integrate_phase_noise(&[1.0, 2.0], &[density; 2])
                    .unwrap_err()
                    .to_string()
                    .contains("representable range")
            );
        }
    }

    #[test]
    fn periodic_noise_integration_distinguishes_invalid_zero_and_absent_bands() {
        for offsets in [
            [2.0, 1.0],
            [1.0, 1.0],
            [-1.0, 1.0],
            [1.0, Value::INFINITY],
            [1.0, Value::NAN],
        ] {
            assert!(integrate_spectral_density(&offsets, &[1.0; 2]).is_err());
            assert!(integrate_phase_noise(&offsets, &[0.0; 2]).is_err());
        }
        assert!(integrate_spectral_density(&[1.0, 2.0], &[-1.0, 3.0]).is_err());
        for density in [Value::NAN, Value::INFINITY] {
            assert!(integrate_spectral_density(&[1.0, 2.0], &[density; 2]).is_err());
            assert!(integrate_phase_noise(&[1.0, 2.0], &[density; 2]).is_err());
        }
        assert!(integrate_spectral_density(&[1.0, 2.0], &[1.0]).is_err());
        assert!(integrate_phase_noise(&[1.0, 2.0], &[0.0]).is_err());
        assert_eq!(integrate_spectral_density(&[1.0], &[1.0]).unwrap(), None);
        assert_eq!(integrate_phase_noise(&[1.0], &[0.0]).unwrap(), None);
        assert_eq!(
            integrate_spectral_density(&[1.0, 2.0], &[0.0; 2]).unwrap(),
            Some(0.0)
        );
    }
}
