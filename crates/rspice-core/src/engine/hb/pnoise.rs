//! Periodic noise (pnoise) analysis: cyclostationary noise folding around a
//! harmonic-balance operating point.
//!
//! For every sweep offset one adjoint conversion-matrix solve yields the
//! transfer from a unit current at every (node, sideband) to the output at
//! the analysis frequency; each noise source then contributes through the
//! full sideband correlation of its periodically modulated intensity. This
//! captures what the stationary approximation cannot: noise transferred
//! through the LO-modulated small-signal parameters (switching mixers,
//! choppers, samplers), and shot noise that switches on and off with its
//! bias current.

mod bjt;
mod bsim4;
pub(super) use bjt::{NativeNoiseWaveform, NativeNoiseWaveforms};
mod code_models;
mod sampled;
mod sources;
mod veriloga;
pub use sampled::{
    PeriodicNoiseEdge, PeriodicNoiseEdgeDirection, PeriodicNoiseSamplePoint, PeriodicNoiseSampling,
    PeriodicNoiseSamplingEvidence,
};
use sources::colored_noise_token;
pub(super) use veriloga::VerilogANoiseSampler;

use super::*;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::HbSolverState;
// Only the unit tests below construct these records directly; the
// production paths in this module receive them already built.
use crate::analysis::harmonic_balance::{
    HbConfig, PeriodicCurrentTransfer, PeriodicFlickerNoise, PeriodicNoiseRow, PeriodicNoiseSource,
    PeriodicSidebandWindow, ScaledNonnegative,
};
#[cfg(test)]
use crate::circuit::ResistorValues;

/// Frequency channels measured around one periodic operating point.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeriodicNoiseSidebands {
    pub input: i32,
    pub output: i32,
}

/// The elaborated deck decides which aliases name node zero. In particular
/// "gnd" is a live node in Xyce unless REPLACEGROUND is enabled.
struct NoiseProbeNodes<'a> {
    names: &'a [String],
    ground: crate::netlist::GroundPolicy,
}

impl NoiseProbeNodes<'_> {
    fn resolve(&self, name: &str, role: &str) -> Result<Option<usize>, SimulationError> {
        if self.ground.is_ground(name) {
            return Ok(None);
        }
        self.names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name.trim()))
            .map(Some)
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "pnoise {role} node '{name}' not found in circuit nodes"
                ))
            })
    }
}

/// Frequency channels and observations around one periodic operating point.
#[derive(Debug, Clone, Copy)]
pub struct PeriodicNoiseRequest<'a> {
    /// Coherent phase/edge sampling. None measures the selected output sideband.
    pub sampling: Option<&'a PeriodicNoiseSampling>,
    /// Nonnegative offset frequency; channel k is at offset + k * carrier.
    pub offsets: &'a [Value],
    pub output_node: &'a str,
    pub output_ref: Option<&'a str>,
    pub input_source: Option<&'a str>,
    pub max_sideband: i32,
    pub sidebands: PeriodicNoiseSidebands,
}

/// Result of periodic noise analysis.
#[derive(Debug, Clone)]
pub struct PnoiseAnalysisResult {
    /// Present only for a phase-sampled or threshold-crossing observation.
    pub sampling: Option<PeriodicNoiseSamplingEvidence>,
    /// Selected source quantity, as resolved from the circuit excitation.
    pub input_quantity: Option<crate::analysis::noise::NoiseInputQuantity>,
    /// Measured signal and output frequency channels.
    pub sidebands: PeriodicNoiseSidebands,
    /// Offset frequencies (Hz); the selected output channel is at offset + k*f0.
    pub frequencies: Vec<Value>,
    /// Output PSD: V^2/Hz for voltage observations, s^2/Hz for sampled timing.
    pub output_noise: Vec<Value>,
    /// Per-source contributions: `(label, psd per offset)`, summing to the
    /// total at every offset.
    pub contributors: Vec<(String, Vec<Value>)>,
    /// Input-referred noise (V^2/Hz or A^2/Hz): output noise divided by the squared
    /// magnitude of the conversion transfer from the input source (at its
    /// selected input sideband) to the same output observation, including any
    /// sampling/timing projection. Present when an input source was named.
    pub input_noise: Option<Vec<Value>>,
    /// Large-signal fundamental (Hz).
    pub fundamental_freq: Value,
    /// Whether the operating-point solve converged.
    pub converged: bool,
    /// Total output noise over the swept band, in volts RMS (seconds RMS for
    /// sampled timing), when the run was
    /// asked to integrate. `None` means integration was not requested or the
    /// sweep spans no band; an exactly noiseless band produces `Some(0.0)`.
    pub integrated_output_noise: Option<Value>,
    /// Total input-referred noise over the swept band, in volts or amperes RMS, when the
    /// run was asked to integrate and named an input source.
    pub integrated_input_noise: Option<Value>,
}

impl PnoiseAnalysisResult {
    pub fn output_spectral_unit(&self) -> &'static str {
        if self
            .sampling
            .as_ref()
            .is_some_and(|sampling| sampling.request.is_timing())
        {
            "s^2/Hz"
        } else {
            "V^2/Hz"
        }
    }
}

enum PnoiseOperatingPoint<'a> {
    Shooting(&'a super::super::PssOperatingPoint),
    HarmonicBalance(&'a HbOperatingPoint),
}

fn validate_resistor_noise_metadata(circuit: &CircuitData) -> Result<(), SimulationError> {
    let count = circuit.resistors.len();
    for (label, actual) in [
        ("stamps", circuit.resistors.stamps.len()),
        ("conductances", circuit.resistors.conductances.len()),
        (
            "small-signal conductances",
            circuit.resistors.small_signal_conductances.len(),
        ),
        (
            "noise-temperature offsets",
            circuit.resistors.noise_temperature_offsets.len(),
        ),
        ("NOISY controls", circuit.resistors.noisy.len()),
        ("flicker controls", circuit.resistors.flicker.len()),
    ] {
        if actual != count {
            return Err(SimulationError::Circuit(format!(
                "pnoise resistor metadata is misaligned: {count} names but {actual} {label}"
            )));
        }
    }
    let absolute_count = circuit.resistor_absolute_noise_temperature_count();
    if absolute_count > count {
        return Err(SimulationError::Circuit(format!(
            "pnoise resistor metadata is misaligned: {count} names but {absolute_count} absolute noise temperatures"
        )));
    }
    let branch_count = circuit.resistor_branches.len();
    for (label, actual) in [
        ("positive nodes", circuit.resistor_branches.node_pos.len()),
        ("negative nodes", circuit.resistor_branches.node_neg.len()),
        (
            "branch indices",
            circuit.resistor_branches.branch_indices.len(),
        ),
        (
            "DC resistances",
            circuit.resistor_branches.resistances.len(),
        ),
        (
            "small-signal resistances",
            circuit.resistor_branches.small_signal_resistances.len(),
        ),
        (
            "reported resistances",
            circuit.resistor_branches.reported_resistances.len(),
        ),
        (
            "noise-temperature offsets",
            circuit.resistor_branches.noise_temperature_offsets.len(),
        ),
        (
            "absolute noise temperatures",
            circuit.resistor_branches.absolute_noise_temperatures.len(),
        ),
        ("NOISY controls", circuit.resistor_branches.noisy.len()),
        ("flicker controls", circuit.resistor_branches.flicker.len()),
    ] {
        if actual != branch_count {
            return Err(SimulationError::Circuit(format!(
                "pnoise branch-form resistor metadata is misaligned: {branch_count} names but {actual} {label}"
            )));
        }
    }
    Ok(())
}

pub(super) fn checked_scaled_positive_product(
    factors: &[Value],
    quantity: &str,
) -> Result<ScaledNonnegative, SimulationError> {
    let mut mantissa = 1.0;
    let mut exponent = 0i32;
    for &factor in factors {
        if !factor.is_finite() || factor < 0.0 {
            return Err(SimulationError::Circuit(format!(
                "{quantity} contains an invalid factor {factor}"
            )));
        }
        if factor == 0.0 {
            return Ok(ScaledNonnegative {
                mantissa: 0.0,
                exponent: 0,
            });
        }
        let factor_exponent = libm::ilogb(factor);
        let factor_mantissa = libm::scalbn(factor, -factor_exponent);
        mantissa *= factor_mantissa;
        let mantissa_exponent = libm::ilogb(mantissa);
        mantissa = libm::scalbn(mantissa, -mantissa_exponent);
        exponent = exponent
            .checked_add(factor_exponent)
            .and_then(|value| value.checked_add(mantissa_exponent))
            .ok_or_else(|| {
                SimulationError::Circuit(format!("{quantity} exponent exceeds this platform"))
            })?;
    }
    if !mantissa.is_finite() || mantissa <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "{quantity} normalized mantissa is invalid ({mantissa})"
        )));
    }
    Ok(ScaledNonnegative { mantissa, exponent })
}

pub(super) fn checked_scaled_positive_ratio(
    factors: &[Value],
    divisor: Value,
    quantity: &str,
) -> Result<ScaledNonnegative, SimulationError> {
    if !divisor.is_finite() || divisor <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "{quantity} has invalid positive divisor {divisor}"
        )));
    }
    let divisor_exponent = libm::ilogb(divisor);
    let divisor_mantissa = libm::scalbn(divisor, -divisor_exponent);
    if !divisor_mantissa.is_finite() || divisor_mantissa <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "{quantity} normalized divisor is invalid ({divisor_mantissa})"
        )));
    }
    let mut normalized_factors = Vec::new();
    normalized_factors
        .try_reserve_exact(factors.len().saturating_add(1))
        .map_err(|error| {
            SimulationError::Circuit(format!("{quantity} factor allocation failed: {error}"))
        })?;
    normalized_factors.extend_from_slice(factors);
    normalized_factors.push(1.0 / divisor_mantissa);
    let mut scaled = checked_scaled_positive_product(&normalized_factors, quantity)?;
    scaled.exponent = scaled
        .exponent
        .checked_sub(divisor_exponent)
        .ok_or_else(|| {
            SimulationError::Circuit(format!("{quantity} exponent exceeds this platform"))
        })?;
    Ok(scaled)
}

fn checked_pnoise_total(
    per_source: &[Value],
    sources: &[PeriodicNoiseSource],
    offset: Value,
) -> Result<Value, SimulationError> {
    if per_source.len() != sources.len() {
        return Err(SimulationError::Circuit(format!(
            "pnoise solver returned {} contributions for {} sources at offset {offset:.6e} Hz",
            per_source.len(),
            sources.len()
        )));
    }

    // Neumaier compensation preserves contributors far below the largest
    // source without reordering the public contributor list.
    let mut sum = 0.0;
    let mut compensation = 0.0;
    for (source, &value) in sources.iter().zip(per_source) {
        if !value.is_finite() || value < 0.0 {
            return Err(SimulationError::Circuit(format!(
                "pnoise source '{}' produced invalid output-noise density {value} at offset {offset:.6e} Hz",
                source.name
            )));
        }
        let next = sum + value;
        if !next.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "pnoise total output-noise density overflowed at offset {offset:.6e} Hz"
            )));
        }
        let correction = if sum.abs() >= value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        compensation += correction;
        if !compensation.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "pnoise output-noise accumulation became non-finite at offset {offset:.6e} Hz"
            )));
        }
        sum = next;
    }

    let total = sum + compensation;
    if !total.is_finite() || total < 0.0 {
        return Err(SimulationError::Circuit(format!(
            "pnoise total output-noise density is invalid ({total}) at offset {offset:.6e} Hz"
        )));
    }
    Ok(total)
}

fn checked_input_referred_pnoise(
    output_noise: Value,
    transfer: Complex64,
    offset: Value,
) -> Result<Value, SimulationError> {
    if !output_noise.is_finite() || output_noise < 0.0 {
        return Err(SimulationError::Circuit(format!(
            "pnoise output-noise density is invalid ({output_noise}) before input referral at offset {offset:.6e} Hz"
        )));
    }
    if !transfer.re.is_finite() || !transfer.im.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "pnoise input transfer is non-finite at offset {offset:.6e} Hz"
        )));
    }
    let transfer_scale = transfer.re.abs().max(transfer.im.abs());
    if transfer_scale == 0.0 {
        return Err(SimulationError::Circuit(format!(
            "pnoise input-referred density is undefined at the zero input-transfer magnitude at offset {offset:.6e} Hz"
        )));
    }
    if output_noise == 0.0 {
        return Ok(0.0);
    }

    // Form output_noise / |H|^2 in normalized binary parts. Direct norm_sqr
    // can overflow for a finite H or underflow before the division, and two
    // sequential divisions can round a representable subnormal to zero.
    let numerator_exponent = libm::ilogb(output_noise);
    let numerator_mantissa = libm::scalbn(output_noise, -numerator_exponent);
    let transfer_exponent = libm::ilogb(transfer_scale);
    let scaled_real = libm::scalbn(transfer.re, -transfer_exponent);
    let scaled_imag = libm::scalbn(transfer.im, -transfer_exponent);
    let squared_mantissa = scaled_real * scaled_real + scaled_imag * scaled_imag;
    if !squared_mantissa.is_finite() || squared_mantissa <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "pnoise normalized input-transfer magnitude is invalid at offset {offset:.6e} Hz"
        )));
    }
    let mantissa_exponent = libm::ilogb(squared_mantissa);
    let denominator_mantissa = libm::scalbn(squared_mantissa, -mantissa_exponent);
    let denominator_exponent = transfer_exponent
        .checked_mul(2)
        .and_then(|value| value.checked_add(mantissa_exponent))
        .ok_or_else(|| {
            SimulationError::Circuit(format!(
                "pnoise input-transfer exponent exceeds this platform at offset {offset:.6e} Hz"
            ))
        })?;
    let exponent = numerator_exponent
        .checked_sub(denominator_exponent)
        .ok_or_else(|| {
            SimulationError::Circuit(format!(
                "pnoise input-referred-noise exponent exceeds this platform at offset {offset:.6e} Hz"
            ))
        })?;
    let mantissa = numerator_mantissa / denominator_mantissa;
    let input_noise = libm::scalbn(mantissa, exponent);
    if !input_noise.is_finite() || input_noise <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "pnoise input-referred density is not representable ({input_noise}) at offset {offset:.6e} Hz"
        )));
    }
    Ok(input_noise)
}

impl Engine {
    pub(in crate::engine::hb) fn periodic_resistor_thermal_noise_name(
        circuit: &CircuitData,
        index: usize,
    ) -> String {
        if let Some((device, mechanism)) = circuit.series_noise_mechanism(index) {
            return format!("{device}:{mechanism}");
        }
        format!("{} thermal", circuit.resistors.names[index])
    }

    /// Run periodic noise analysis at `output_node` (optionally referenced
    /// to `output_ref` for a differential output) over `offsets`.
    ///
    /// `fundamental_freq` is the large-signal periodicity; `max_sideband`
    /// bounds the folding range (sidebands -K..=K participate). Resistor
    /// thermal noise is stationary; junction shot noise and FET channel
    /// thermal noise are modulated by the periodic operating point.
    #[allow(clippy::too_many_arguments)]
    pub fn run_pnoise(
        &self,
        netlist: &Netlist,
        fundamental_freq: Value,
        offsets: &[Value],
        output_node: &str,
        output_ref: Option<&str>,
        input_source: Option<&str>,
        max_sideband: i32,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        self.run_pnoise_with_abort(
            netlist,
            fundamental_freq,
            offsets,
            output_node,
            output_ref,
            input_source,
            max_sideband,
            &NoAbort,
        )
    }

    /// Run driven periodic noise with cooperative cancellation.
    #[allow(clippy::too_many_arguments)]
    pub fn run_pnoise_with_abort(
        &self,
        netlist: &Netlist,
        fundamental_freq: Value,
        offsets: &[Value],
        output_node: &str,
        output_ref: Option<&str>,
        input_source: Option<&str>,
        max_sideband: i32,
        abort: &dyn AbortSignal,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pnoise_impl(
            netlist,
            fundamental_freq,
            &PeriodicNoiseRequest {
                sampling: None,
                offsets,
                output_node,
                output_ref,
                input_source,
                max_sideband,
                sidebands: PeriodicNoiseSidebands::default(),
            },
            None,
            abort,
        )
    }

    /// Run driven periodic noise from an exact retained shooting-PSS orbit.
    /// No periodic operating-point solve is performed in this path.
    #[allow(clippy::too_many_arguments)]
    pub fn run_pnoise_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        offsets: &[Value],
        output_node: &str,
        output_ref: Option<&str>,
        input_source: Option<&str>,
        max_sideband: i32,
        operating_point: &super::super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if operating_point.config().is_autonomous() {
            return Err(SimulationError::Circuit(
                "driven pnoise cannot consume an autonomous PSS operating point; use oscillator pnoise"
                    .to_string(),
            ));
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pnoise_impl(
            netlist,
            operating_point.analysis().result.frequency,
            &PeriodicNoiseRequest {
                sampling: None,
                offsets,
                output_node,
                output_ref,
                input_source,
                max_sideband,
                sidebands: PeriodicNoiseSidebands::default(),
            },
            Some(PnoiseOperatingPoint::Shooting(operating_point)),
            abort,
        )
    }

    /// Run driven periodic noise from an exact retained harmonic-balance
    /// operating point. The frozen spectral state is consumed directly and
    /// the large-signal operating point is never re-solved.
    #[allow(clippy::too_many_arguments)]
    pub fn run_pnoise_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        offsets: &[Value],
        output_node: &str,
        output_ref: Option<&str>,
        input_source: Option<&str>,
        max_sideband: i32,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pnoise_impl(
            netlist,
            operating_point.config().fundamental_freq,
            &PeriodicNoiseRequest {
                sampling: None,
                offsets,
                output_node,
                output_ref,
                input_source,
                max_sideband,
                sidebands: PeriodicNoiseSidebands::default(),
            },
            Some(PnoiseOperatingPoint::HarmonicBalance(operating_point)),
            abort,
        )
    }

    /// Measure selected conversion channels from an authenticated retained HB state.
    pub fn run_pnoise_from_hb_request_with_abort(
        &self,
        netlist: &Netlist,
        request: &PeriodicNoiseRequest<'_>,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pnoise_impl(
            netlist,
            operating_point.config().fundamental_freq,
            request,
            Some(PnoiseOperatingPoint::HarmonicBalance(operating_point)),
            abort,
        )
    }

    /// Measure selected conversion channels from an authenticated PSS orbit.
    /// Autonomous carriers require sampling: these are small-signal spectra
    /// about the retained orbit, with unwrapped edge-time errors, rather than
    /// the stationary carrier-broadened voltage spectrum.
    pub fn run_pnoise_from_pss_request_with_abort(
        &self,
        netlist: &Netlist,
        request: &PeriodicNoiseRequest<'_>,
        operating_point: &super::super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if operating_point.config().is_autonomous() && request.sampling.is_none() {
            return Err(SimulationError::Circuit(
                "driven pnoise cannot consume an autonomous PSS operating point; use oscillator pnoise".into(),
            ));
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pnoise_impl(
            netlist,
            operating_point.analysis().result.frequency,
            request,
            Some(PnoiseOperatingPoint::Shooting(operating_point)),
            abort,
        )
    }

    fn run_pnoise_impl(
        &self,
        netlist: &Netlist,
        fundamental_freq: Value,
        request: &PeriodicNoiseRequest<'_>,
        operating_point: Option<PnoiseOperatingPoint<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        // An orbit event shooting solved has no spectral projection; its
        // noise is folded on the orbit itself, in the time domain.
        if let Some(PnoiseOperatingPoint::Shooting(point)) = &operating_point
            && point.is_event_orbit()
        {
            return self.run_event_pnoise(netlist, request, point, abort);
        }
        let PeriodicNoiseRequest {
            sampling,
            offsets,
            output_node,
            output_ref,
            input_source,
            max_sideband,
            sidebands,
        } = *request;
        let (input_sideband, output_sideband) = (sidebands.input, sidebands.output);
        let autonomous_tolerance = match &operating_point {
            Some(PnoiseOperatingPoint::Shooting(point)) if point.config().is_autonomous() => {
                // Shooting closure and integration-grid accuracy have separate
                // owners. The retained orbit is qualified to both requested
                // budgets; a spectral phase check cannot assume the tighter
                // endpoint tolerance also governed its time discretization.
                Some(point.config().tolerance.max(self.voltage_reltol()))
            }
            _ => None,
        };
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if !fundamental_freq.is_finite() || fundamental_freq <= 0.0 {
            return Err(SimulationError::Circuit(
                "pnoise requires a positive fundamental frequency".to_string(),
            ));
        }
        if offsets.is_empty() {
            return Err(SimulationError::Circuit(
                "pnoise frequency sweep is empty".to_string(),
            ));
        }
        if let Some((index, offset)) = offsets
            .iter()
            .copied()
            .enumerate()
            .find(|(_, offset)| !offset.is_finite() || *offset < 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "pnoise offset frequencies must be finite and non-negative, got offsets[{index}]={offset}"
            )));
        }
        if max_sideband < 0 {
            return Err(SimulationError::Circuit(
                "pnoise max_sideband must be non-negative".to_string(),
            ));
        }
        if input_sideband.unsigned_abs() > max_sideband as u32
            || output_sideband.unsigned_abs() > max_sideband as u32
        {
            return Err(SimulationError::Circuit(
                "pnoise input and output sidebands must lie within the folding window".into(),
            ));
        }
        if let Some(sampling) = sampling {
            sampling.validate().map_err(SimulationError::Circuit)?;
            if output_sideband != 0
                || offsets.iter().any(|offset| {
                    crate::analysis::pnoise::offset_exceeds_sampled_band(*offset, fundamental_freq)
                })
            {
                return Err(SimulationError::Circuit("sampled PNOISE requires output sideband zero and offsets no higher than half the carrier frequency".into()));
            }
        }
        let sideband_count = (max_sideband as usize).saturating_mul(2).saturating_add(1);

        let span = (max_sideband as usize).saturating_mul(2);
        // Eight harmonics is a default for a carrier solved here, not a
        // minimum imposed on an explicitly configured retained carrier.
        let op_harmonics = span.max(if operating_point.is_some() { 1 } else { 8 });
        if let Some(operating_point) = &operating_point
            && op_harmonics
                > match operating_point {
                    PnoiseOperatingPoint::Shooting(point) => point.spectral_harmonic_capacity(),
                    PnoiseOperatingPoint::HarmonicBalance(point) => {
                        point.spectral_harmonic_capacity()
                    }
                }
        {
            let capacity = match operating_point {
                PnoiseOperatingPoint::Shooting(point) => point.spectral_harmonic_capacity(),
                PnoiseOperatingPoint::HarmonicBalance(point) => point.spectral_harmonic_capacity(),
            };
            return Err(SimulationError::Circuit(format!(
                "pnoise requires {op_harmonics} periodic harmonics for its sideband span, but the retained periodic state has capacity {capacity}"
            )));
        }
        // A shooting orbit is projected onto every harmonic its samples
        // resolve, not only the folding window's: the conductances and noise
        // intensities the window reads are functions of the whole waveform.
        // Cut at the window, an ASM-HEMT stage driven into compression (its
        // drain 2.9e-3 of the fundamental at harmonic 12) gave noise 1.0e-3
        // low. The basis already holds the orbit's spectrum, so twice its
        // width samples the products without folding them into the window.
        let hb_config = match &operating_point {
            Some(PnoiseOperatingPoint::HarmonicBalance(point)) => point.config().clone(),
            Some(PnoiseOperatingPoint::Shooting(point)) => HbConfig::new(fundamental_freq)
                .with_harmonics(point.spectral_harmonic_capacity())
                .with_oversample(2),
            None => HbConfig::new(fundamental_freq)
                .with_harmonics(op_harmonics)
                .with_oversample(4),
        };
        let hb_config = self.hb_config_for_netlist(netlist, hb_config)?;
        self.hb_validate_config(&hb_config)?;
        if let Some(PnoiseOperatingPoint::HarmonicBalance(point)) = &operating_point {
            point.authenticate_for_reuse(netlist, &self.config, &hb_config)?;
        }
        if let Some(PnoiseOperatingPoint::Shooting(point)) = &operating_point {
            point.authenticate_for_reuse(
                netlist,
                &self.config,
                point.config(),
                crate::identity::AnalysisKind::PNoise,
            )?;
        }

        let circuit = self.build_circuit_with_abort(netlist, abort)?;
        // Driven periodic noise folds device noise through a periodic
        // linearization, which a mixed Verilog-AMS module has no form for; the
        // refusal is the same one AC, noise, PSS and HB give, placed at the
        // first point the circuit exists. See `prepare_periodic_ac` for why
        // the omission this replaces was silent. The carrier decides which
        // Verilog-A it linearizes, as it does for periodic AC.
        Self::ensure_carrier_analysis_capability(
            &circuit,
            crate::engine::CapabilityAnalysis::Pnoise,
            match &operating_point {
                Some(PnoiseOperatingPoint::Shooting(_)) => {
                    crate::engine::analysis_capability::PeriodicCarrier::Shooting
                }
                Some(PnoiseOperatingPoint::HarmonicBalance(_)) | None => {
                    crate::engine::analysis_capability::PeriodicCarrier::HarmonicBalance
                }
            },
        )?;
        validate_resistor_noise_metadata(&circuit)?;
        let hb_config = match &operating_point {
            Some(PnoiseOperatingPoint::HarmonicBalance(_)) => hb_config,
            Some(PnoiseOperatingPoint::Shooting(_)) if autonomous_tolerance.is_some() => hb_config,
            point => self.hb_config_for_dependent_sources(
                &circuit,
                hb_config,
                match point {
                    Some(PnoiseOperatingPoint::Shooting(point)) => {
                        Some(point.spectral_harmonic_capacity())
                    }
                    _ => None,
                },
                abort,
            )?,
        };
        // Preserve the complete selected carrier basis for modulation and
        // storage accounting, independently of the conversion window.
        let op_harmonics = hb_config.num_harmonics;
        let num_nodes = circuit.num_nodes();
        if num_nodes == 0 {
            return Err(SimulationError::Circuit("Circuit has no nodes".to_string()));
        }
        let periodic_branches = circuit
            .num_branches()
            .checked_add(Self::hb_periodic_extra_branch_count(&circuit)?)
            .and_then(|count| count.checked_add(circuit.behavioral_sources.integral_count()))
            .and_then(|count| count.checked_add(circuit.capacitors.periodic_auxiliary_count()))
            .and_then(|count| count.checked_add(Self::hb_device_auxiliary_count(&circuit)))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "pnoise canonical and distributed-network branch count overflows this platform"
                        .to_string(),
                )
            })?;
        let periodic_unknowns = num_nodes.checked_add(periodic_branches).ok_or_else(|| {
            SimulationError::Circuit(
                "pnoise periodic node and branch count overflows this platform".to_string(),
            )
        })?;
        let lifted_unknowns = periodic_unknowns.checked_mul(sideband_count).ok_or_else(|| {
            SimulationError::Circuit(format!(
                "pnoise lifted dimension {periodic_unknowns} MNA unknowns x {sideband_count} sidebands overflows this platform"
            ))
        })?;
        self.ensure_matrix_unknowns(
            lifted_unknowns
                .checked_add(usize::from(autonomous_tolerance.is_some()))
                .ok_or_else(|| {
                    SimulationError::Circuit(
                        "pnoise phase border dimension overflows this platform".into(),
                    )
                })?,
        )?;
        if let Some(summary) =
            periodic_capability::summarize(&periodic_capability::periodic_residual_gaps(&circuit))
        {
            return Err(HbError::UnsupportedNonlinearDevices(summary).into());
        }
        if let Some(summary) =
            periodic_capability::summarize(&periodic_capability::periodic_descriptor_gaps(&circuit))
        {
            return Err(SimulationError::unsupported_capability(
                "analysis.pnoise.periodic_mna",
                format!(
                    "pnoise exact periodic MNA is unavailable because the circuit contains {summary}"
                ),
            ));
        }
        self.validate_periodic_noise_circuit(&circuit)?;

        self.ensure_result_shape(op_harmonics.saturating_add(1), num_nodes.saturating_mul(2))?;
        let drive_tones = Self::hb_collect_drive_tones(&hb_config)?;

        let mut solver = self.new_hb_solver(hb_config.clone(), num_nodes)?;
        let node_names = self.hb_build_node_names(&circuit, num_nodes);
        solver.set_node_names(node_names.clone());

        // One exact canonical V/L/R MNA registry owns both the periodic
        // operating point and every subsequent adjoint/forward linearization.
        // Register authored voltage-source spectra first so the canonical
        // descriptors carry the same large-signal constraints Newton solves.
        self.hb_stamp_resistors(&circuit, &mut solver);
        self.hb_stamp_capacitors(&circuit, &mut solver);
        if autonomous_tolerance.is_some() {
            // A retained autonomous orbit supplies the large-signal state.
            // Startup waveforms are not periodic drives and their RHS is not
            // consumed by the noise linearization. Keep every ideal voltage
            // constraint/current unknown; the neutral-mode check below rejects
            // an orbit whose phase derivative still depends on a periodic drive.
            for index in 0..circuit.voltage_sources.len() {
                if circuit.is_part_tie(index) {
                    continue;
                }
                solver
                    .try_add_named_voltage_source_branch_harmonics(
                        circuit.voltage_sources.node_pos[index],
                        circuit.voltage_sources.node_neg[index],
                        0.0,
                        &[],
                        &circuit.voltage_sources.names[index],
                    )
                    .map_err(|error| {
                        SimulationError::Circuit(format!(
                            "autonomous noise voltage-constraint registration failed: {error}"
                        ))
                    })?;
            }
        } else {
            self.hb_stamp_voltage_sources(&circuit, &mut solver, &hb_config, &drive_tones)?;
            self.hb_stamp_current_sources(&circuit, &mut solver, &hb_config, &drive_tones)?;
        }
        self.hb_stamp_periodic_mna_branches(&circuit, &mut solver)?;

        let has_nonlinear = periodic_capability::has_exact_periodic_nonlinear_devices(&circuit);
        if has_nonlinear {
            self.hb_stamp_supported_nonlinear_devices(
                &circuit,
                &mut solver,
                num_nodes,
                BehavioralBasis::Periodic {
                    autonomous: autonomous_tolerance.is_some(),
                    retained: operating_point.is_some(),
                    abort,
                },
            )?;
        }
        let branch_names = solver.try_periodic_mna_branch_names().map_err(|error| {
            SimulationError::Circuit(format!(
                "pnoise branch metadata construction failed: {error}"
            ))
        })?;

        if let Some(PnoiseOperatingPoint::HarmonicBalance(point)) = &operating_point {
            point.authenticate_for_reuse(netlist, &self.config, &hb_config)?;
        }
        if let Some(PnoiseOperatingPoint::Shooting(point)) = &operating_point {
            point.authenticate_for_reuse(
                netlist,
                &self.config,
                point.config(),
                crate::identity::AnalysisKind::PNoise,
            )?;
        }

        let solve_operating_point = operating_point.is_none();
        let mut state = if let Some(operating_point) = operating_point {
            match operating_point {
                PnoiseOperatingPoint::Shooting(point) => self.hb_state_from_pss_operating_point(
                    point,
                    &circuit,
                    &hb_config,
                    &node_names,
                    &branch_names,
                    abort,
                )?,
                PnoiseOperatingPoint::HarmonicBalance(point) => point.to_solver_state(
                    &node_names,
                    &branch_names[..solver.physical_branch_count()],
                    &branch_names[solver.physical_branch_count()..],
                )?,
            }
        } else {
            HbSolverState::new(num_nodes, op_harmonics)
        };
        state
            .try_prepare_mna_branches(branch_names.len(), hb_config.num_harmonics)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "pnoise operating-point MNA state construction failed: {error}"
                ))
            })?;
        // A retained orbit's `idtmod` phases keep the turns it solved with.
        if !solve_operating_point {
            solver
                .adopt_wrapped_turns(&state)
                .map_err(super::periodic_ac::wrapped_phase_error)?;
        }
        if solve_operating_point {
            if has_nonlinear {
                self.hb_solve_from_start(
                    (netlist, &hb_config),
                    &mut solver,
                    None,
                    &node_names,
                    abort,
                    |solver| solver.solve_newton_with_abort(&mut state, abort),
                )?
                .map_err(|e| match e {
                    crate::analysis::HbError::Aborted => SimulationError::Aborted,
                    _ => SimulationError::Circuit(format!(
                        "pnoise operating-point solve failed: {e}"
                    )),
                })?;
            } else {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                self.hb_solve_from_start(
                    (netlist, &hb_config),
                    &mut solver,
                    None,
                    &node_names,
                    abort,
                    |solver| solver.solve_linear(&mut state),
                )?
                .map_err(|e| {
                    SimulationError::Circuit(format!("pnoise operating-point solve failed: {e}"))
                })?;
            }
        }

        let probes = NoiseProbeNodes {
            names: &node_names,
            ground: netlist.ground_policy(),
        };
        let out_idx = probes.resolve(output_node, "output")?;
        let ref_idx = output_ref
            .map(|name| probes.resolve(name, "output reference"))
            .transpose()?
            .flatten();

        let sampled = sampling
            .map(|request| {
                sampled::PreparedSampling::prepare(
                    request,
                    &state,
                    &probes,
                    (out_idx, ref_idx),
                    fundamental_freq,
                    abort,
                )
            })
            .transpose()?;
        let sources =
            self.prepare_periodic_noise_sources(&circuit, &mut solver, &state, &[], abort)?;
        let values_per_point = sources
            .len()
            .checked_add(2)
            .and_then(|count| count.checked_add(usize::from(input_source.is_some())))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "pnoise retained result width overflows this platform".to_string(),
                )
            })?;
        self.ensure_result_shape(offsets.len(), values_per_point)?;

        // Input transfer for input-referred noise: the conversion transfer
        // from the named source at its selected sideband to the selected
        // output channel, using the same conversion window as the noise.
        let input_port = input_source
            .map(|name| Self::pac_input_port(&circuit, name, num_nodes))
            .transpose()?;
        let input_branch_voltage = input_port
            .as_ref()
            .and_then(|port| port.voltage_source_index)
            .map(|source_index| {
                solver
                    .periodic_voltage_source_branch(source_index)
                    .map(|branch| (branch, Complex64::new(1.0, 0.0)))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "pnoise input voltage source '{}' has no periodic MNA branch",
                            input_source.unwrap_or("")
                        ))
                    })
            })
            .transpose()?;

        // The transposed solve spans the sidebands periodic AC spans for the
        // same window: the folding window grown by the pump's reach at the
        // run's RELTOL, within the harmonics the steady state holds. A hard
        // switch converts through sidebands past the window on its way
        // between the folded ones; solving them keeps that path, and only
        // the folding window's sidebands are summed.
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let reach = solver
            .conversion_reach(&state, self.voltage_reltol())
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "pnoise could not read the steady state's conversion spectra: {error}"
                ))
            })?;
        let solved =
            super::periodic_ac::conversion_window(-max_sideband, max_sideband, reach, op_harmonics);
        if solved != (-max_sideband, max_sideband) {
            let solved_sidebands = usize::try_from(i64::from(solved.1) - i64::from(solved.0) + 1)
                .map_err(|_| {
                SimulationError::Circuit(
                    "pnoise solved sideband count exceeds this platform".into(),
                )
            })?;
            self.ensure_matrix_unknowns(
                periodic_unknowns
                    .checked_mul(solved_sidebands)
                    .and_then(|size| size.checked_add(usize::from(autonomous_tolerance.is_some())))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "pnoise lifted dimension {periodic_unknowns} MNA unknowns x {solved_sidebands} sidebands overflows this platform"
                        ))
                    })?,
            )?;
            log::info!(
                "pnoise solved sidebands {} to {} to fold {} to {}: the steady state converts \
                 across {reach} harmonics",
                solved.0,
                solved.1,
                -max_sideband,
                max_sideband
            );
        }

        let mut result_frequencies = Vec::new();
        result_frequencies
            .try_reserve_exact(offsets.len())
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "pnoise frequency-result allocation failed: {error}"
                ))
            })?;
        result_frequencies.extend_from_slice(offsets);

        let mut output_noise = Vec::new();
        output_noise
            .try_reserve_exact(offsets.len())
            .map_err(|error| {
                SimulationError::Circuit(format!("pnoise output-result allocation failed: {error}"))
            })?;
        let mut input_noise = if input_port.is_some() {
            let mut values = Vec::new();
            values.try_reserve_exact(offsets.len()).map_err(|error| {
                SimulationError::Circuit(format!("pnoise input-result allocation failed: {error}"))
            })?;
            Some(values)
        } else {
            None
        };
        let mut contributors: Vec<(String, Vec<Value>)> = Vec::new();
        contributors
            .try_reserve_exact(sources.len())
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "pnoise contributor-result allocation failed: {error}"
                ))
            })?;
        for source in &sources {
            let mut name = String::new();
            name.try_reserve_exact(source.name.len()).map_err(|error| {
                SimulationError::Circuit(format!(
                    "pnoise contributor-name allocation failed: {error}"
                ))
            })?;
            name.push_str(&source.name);
            let mut values = Vec::new();
            values.try_reserve_exact(offsets.len()).map_err(|error| {
                SimulationError::Circuit(format!(
                    "pnoise contributor-value allocation failed for '{}': {error}",
                    source.name
                ))
            })?;
            contributors.push((name, values));
        }
        let mut current = PeriodicCurrentTransfer::default();
        for &offset in offsets {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let projection = sampled
                .as_ref()
                .map(|sampling| sampling.projection(offset, fundamental_freq, max_sideband))
                .unwrap_or_else(
                    || crate::analysis::harmonic_balance::PeriodicNoiseProjection {
                        phase_response: None,
                        terms: vec![(
                            crate::analysis::harmonic_balance::PeriodicNoiseOutput {
                                node_pos: out_idx,
                                node_neg: ref_idx,
                                sideband: output_sideband,
                            },
                            Complex64::new(1.0, 0.0),
                        )],
                    },
                );
            let mut per_source = Vec::with_capacity(sources.len());
            let adjoint = solver
                .solve_periodic_noise_projected_correlations_with_adjoints_each(
                    &state,
                    PeriodicSidebandWindow {
                        offset_hz: offset,
                        sideband_min: -max_sideband,
                        sideband_max: max_sideband,
                    },
                    solved,
                    std::slice::from_ref(&projection),
                    &sources,
                    &mut current,
                    autonomous_tolerance,
                    &self.config.resource_limits,
                    abort,
                    |_, covariance| {
                        per_source.push(covariance[0].re);
                        Ok(())
                    },
                )
                .map_err(|error| match error {
                    crate::analysis::HbError::Aborted => SimulationError::Aborted,
                    error => SimulationError::Circuit(format!(
                        "pnoise solve failed at offset {offset:.6e} Hz: {error}"
                    )),
                })?;
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let total = checked_pnoise_total(&per_source, &sources, offset)?;
            output_noise.push(total);
            for (slot, &value) in contributors.iter_mut().zip(&per_source) {
                slot.1.push(value);
            }

            if let (Some(port), Some(acc)) = (input_port.as_ref(), input_noise.as_mut()) {
                let input_band = usize::try_from(
                    i64::from(max_sideband) + i64::from(input_sideband),
                )
                .map_err(|_| {
                    SimulationError::Circuit(
                        "pnoise input-sideband index exceeds this platform".into(),
                    )
                })?;
                let response = |unknown: usize| -> Result<Complex64, SimulationError> {
                    unknown.checked_mul(sideband_count)
                        .and_then(|index| index.checked_add(input_band))
                        .and_then(|index| adjoint.get(index))
                        .copied()
                        .ok_or_else(|| SimulationError::Circuit(format!(
                            "pnoise input transfer has an incomplete adjoint at offset {offset:.6e} Hz"
                        )))
                };
                // Y^T a = p implies p^T Y^-1 b = a^T b. No conjugation:
                // the noise covariance uses these same complex gain weights.
                let mut gain = match port.node_injections.as_slice() {
                    &[(from, a), (into, b)] if autonomous_tolerance.is_none() && a == -b => {
                        current.difference(&solver, [into, from], response)? * b
                    }
                    injections => {
                        let mut gain = Complex64::ZERO;
                        for &(node, amplitude) in injections {
                            gain += response(node)? * amplitude;
                        }
                        gain
                    }
                };
                if let Some((branch, amplitude)) = input_branch_voltage {
                    gain += response(num_nodes + branch)? * amplitude;
                }
                acc.push(checked_input_referred_pnoise(total, gain, offset)?);
            }
        }

        if output_noise.len() != offsets.len()
            || contributors
                .iter()
                .any(|(_, values)| values.len() != offsets.len())
            || input_noise
                .as_ref()
                .is_some_and(|values| values.len() != offsets.len())
            || input_source.is_some() != input_noise.is_some()
        {
            return Err(SimulationError::Circuit(
                "pnoise result publication is incomplete".to_string(),
            ));
        }

        Ok(PnoiseAnalysisResult {
            sampling: sampled.map(|sampling| sampling.evidence),
            input_quantity: input_port.as_ref().map(|port| {
                use crate::analysis::noise::NoiseInputQuantity;
                if port.voltage_source_index.is_some() {
                    NoiseInputQuantity::Voltage
                } else {
                    NoiseInputQuantity::Current
                }
            }),
            sidebands,
            frequencies: result_frequencies,
            output_noise,
            contributors,
            input_noise,
            fundamental_freq,
            converged: state.converged,
            // Integration is a card-level request, so it is filled in by the
            // `.PNOISE` entry point that read the card, not by every run.
            integrated_output_noise: None,
            integrated_input_noise: None,
        })
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn driven_pnoise_rejects_every_misaligned_branch_resistor_noise_vector() {
        let mut base = crate::CircuitData::new();
        let out = base.get_or_create_node("out");
        let branch = base.allocate_branch_named("RAuth");
        base.resistor_branches.add_with_reported(
            "RAuth".to_string(),
            out,
            0,
            branch,
            ResistorValues {
                resistance: 0.6,
                small_signal_resistance: 1.2,
                reported_resistance: 0.6,
            },
        );
        for label in [
            "noise-temperature offsets",
            "absolute noise temperatures",
            "NOISY controls",
            "flicker controls",
        ] {
            let mut circuit = base.clone();
            match label {
                "noise-temperature offsets" => {
                    circuit.resistor_branches.noise_temperature_offsets.clear();
                }
                "absolute noise temperatures" => {
                    circuit
                        .resistor_branches
                        .absolute_noise_temperatures
                        .clear();
                }
                "NOISY controls" => circuit.resistor_branches.noisy.clear(),
                "flicker controls" => circuit.resistor_branches.flicker.clear(),
                _ => unreachable!(),
            }
            let error = validate_resistor_noise_metadata(&circuit).unwrap_err();
            let message = error.to_string();
            assert!(
                message.contains("branch-form resistor metadata is misaligned")
                    && message.contains(label),
                "unexpected {label} alignment diagnostic: {message}"
            );
        }
    }

    #[test]
    fn input_referral_is_scale_safe_and_rejects_a_transfer_null() {
        let large = checked_input_referred_pnoise(1.0e-200, Complex64::new(1.0e-200, 0.0), 1.0e3)
            .expect("small nonzero gain has a representable input-referred result");
        assert!((large - 1.0e200).abs() <= 4.0 * Value::EPSILON * 1.0e200);

        let small = checked_input_referred_pnoise(1.0e200, Complex64::new(1.0e200, 0.0), 1.0e3)
            .expect("large finite gain has a representable input-referred result");
        assert!((small - 1.0e-200).abs() <= 4.0 * Value::EPSILON * 1.0e-200);

        let maximum_components = checked_input_referred_pnoise(
            Value::MAX,
            Complex64::new(Value::MAX, Value::MAX),
            1.0e3,
        )
        .expect("finite gain components need not have a materialized finite magnitude");
        let expected = 0.5 / Value::MAX;
        assert_eq!(maximum_components.to_bits(), expected.to_bits());

        let null = checked_input_referred_pnoise(1.0, Complex64::new(0.0, 0.0), 1.0e3)
            .expect_err("input referral is undefined at an exact transfer null");
        assert!(null.to_string().contains("zero input-transfer"));
    }

    #[test]
    fn contributor_publication_rejects_shape_and_range_failures() {
        let source = |name: &str| PeriodicNoiseSource {
            correlated: None,
            name: name.to_string(),
            node_pos: 0,
            node_neg: usize::MAX,
            further_rows: Vec::new(),
            psd: vec![Complex64::new(0.0, 0.0)],
            binary_scale_exponent: 0,
            nport: None,
            flicker: None,
        };

        let mismatch = checked_pnoise_total(&[], &[source("one")], 1.0e3)
            .expect_err("a truncated solver result must fail publication");
        assert!(mismatch.to_string().contains("1 sources"));

        let overflow = checked_pnoise_total(
            &[Value::MAX, Value::MAX],
            &[source("one"), source("two")],
            1.0e3,
        )
        .expect_err("an unrepresentable total must fail publication");
        assert!(overflow.to_string().contains("overflowed"));

        let minimum = Value::from_bits(1);
        let subnormal =
            checked_pnoise_total(&[minimum, minimum], &[source("one"), source("two")], 1.0e3)
                .expect("a representable subnormal total must remain published");
        assert_eq!(subnormal, Value::from_bits(2));
    }
}
