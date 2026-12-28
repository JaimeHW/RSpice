mod bjt;
mod input;
pub(in crate::engine) use bjt::BjtNoiseProjection;
use input::NoiseInputReference;
use std::sync::Arc;
mod port;
pub(super) use port::{PortNoiseWorkspace, PreparedPortNoise, validate_port_noise_frequencies};

use super::data::{FrequencyDataOptions, FrequencyDataResult};
use super::transfer::DirectTransfer;
use super::{Engine, SimulationError};

/// A probed noise-source set: one source per contribution, and the absolute
/// temperature each was evaluated at where the model reports one.
type ProbedNoiseSources = (Vec<NoiseSource>, Vec<Option<Value>>);
#[cfg(feature = "veriloga")]
use super::transient::device_noise::processes::veriloga_noise_mechanism;
/// A noise sweep and the `device:param` values of its bias point.
type NoiseSweepWithBias = (Vec<NoiseResult>, Vec<(String, Value)>);

enum NoiseRetention<'a> {
    Detailed,
    WithBias(&'a mut Vec<(String, Value)>),
    Totals(&'a mut SpiceNoiseBand),
    Spectra,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoiseBias {
    Instantaneous,
    HeldSweep,
    DcSweep,
}

#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
use super::transient::device_noise::processes::{
    CollectedNoiseProcess, NoiseProcessSpectrum, collect_noise_processes,
};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::noise::{
    Bsim3FlickerNoise, Bsim4FlickerNoise, CorrelatedNoisePair, LineNoise, NoiseContribution,
    NoisePort, NoiseResult, NoiseSource, NoiseSourceIdentity, NoiseTotals,
    PortNoiseCorrelationResult, ResistorAcNoise, SpiceNoiseBand,
};
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
use crate::analysis::noise::{NoiseSourceType, T_NOMINAL};
use crate::circuit::{ConductanceReader, DcVoltageDrops};
use crate::{CircuitData, Complex64, Netlist, Value};
#[cfg(any(test, feature = "veriloga", feature = "veriloga-builtins-base"))]
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};

impl CircuitData {
    /// The builder records both model and instance NOISELESS by the authored
    /// device name. Use that name before expanding any noise mechanisms.
    pub(in crate::engine) fn device_is_noiseless(&self, name: &str) -> bool {
        if self.noiseless_devices.is_empty() {
            return false;
        }
        if name.bytes().any(|b| b.is_ascii_lowercase()) {
            self.noiseless_devices.contains(&name.to_ascii_uppercase())
        } else {
            self.noiseless_devices.contains(name)
        }
    }

    pub(in crate::engine) fn resistor_noise_enabled(&self, index: usize) -> bool {
        // A semiconductor's materialized series resistor belongs to that
        // device, even though its internal resistor name differs.
        let owner = self
            .resistors
            .device_owners
            .get(index)
            .and_then(Option::as_deref)
            .or_else(|| self.resistors.names.get(index).map(String::as_str));
        self.resistors.noisy.get(index).copied().unwrap_or(true)
            && !owner.is_some_and(|name| self.device_is_noiseless(name))
    }

    pub(in crate::engine) fn branch_resistor_noise_enabled(&self, index: usize) -> bool {
        self.resistor_branches.noisy[index]
            && !self.device_is_noiseless(&self.resistor_branches.names[index])
    }
}

#[derive(Clone, Copy, Debug)]
struct NoiseGain {
    magnitude: Value,
    divisor: Value,
}

impl NoiseGain {
    const UNIT: Self = Self {
        magnitude: 1.,
        divisor: 1.,
    };

    // Recover an input from the unrounded amplitude only where dividing
    // the binary64 output could magnify its subnormal rounding error.
    fn needs_unrounded_output(self, output: Value) -> bool {
        output < Value::MIN_POSITIVE
            && self.divisor < 1.
            && (self.divisor > 0. || self.magnitude > 0.)
    }

    fn referral_amplitude(self) -> Value {
        if self.divisor >= Value::MIN_POSITIVE {
            self.divisor.sqrt()
        } else {
            self.magnitude
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct NoiseDensity {
    output: Value,
    input: Value,
}

impl NoiseDensity {
    fn contribution(
        self,
        identity: NoiseSourceIdentity,
        noise_type: crate::analysis::noise::NoiseSourceType,
    ) -> NoiseContribution {
        NoiseContribution {
            identity,
            noise_type,
            output_contribution: self.output,
            input_contribution: self.input,
            percentage: 0.,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::engine) enum NoiseOutputPort<'a> {
    NodeIds {
        positive: usize,
        negative: Option<usize>,
    },
    NodeNames {
        positive: &'a str,
        negative: Option<&'a str>,
    },
}

pub(in crate::engine) struct CollectedNoiseSources {
    pub(in crate::engine) elementary: Vec<NoiseSource>,
    pub(in crate::engine) elementary_absolute_temperatures: Vec<Option<Value>>,
    pub(in crate::engine) correlated: Vec<CorrelatedNoisePair>,
    /// Appended noise-node blocks, in BJT_INTERNAL_STATE_DIM units after MNA.
    pub(in crate::engine) private_bjts: Vec<usize>,
}

// Noise probes compare both components without regard to ASCII case. Keep
// the components separate so an unlabelled device cannot alias a mechanism.
fn noise_catalog_key(identity: &NoiseSourceIdentity) -> NoiseSourceIdentity {
    NoiseSourceIdentity {
        device: identity.device.to_ascii_lowercase(),
        mechanism: identity.mechanism.as_ref().map(|s| s.to_ascii_lowercase()),
    }
}

fn unique_noise_catalog(mut catalog: Vec<NoiseSourceIdentity>) -> Vec<NoiseSourceIdentity> {
    let mut seen = HashSet::with_capacity(catalog.len());
    catalog.retain(|identity| seen.insert(noise_catalog_key(identity)));
    catalog
}

/// Complex amplitude represented as `value * 2^exponent`.  Keeping the power
/// of two separate lets ordinary noise combine very large transfer functions
/// with very small PSDs (and vice versa) without overflowing an intermediate
/// that cancels in the physical result.
#[derive(Clone, Copy)]
struct BinaryScaledComplex {
    value: Complex64,
    exponent: i32,
}

#[derive(Clone, Copy, Default)]
#[cfg(any(test, feature = "veriloga", feature = "veriloga-builtins-base"))]
struct CompensatedComplex {
    sum: Complex64,
    correction: Complex64,
}

#[cfg(any(test, feature = "veriloga", feature = "veriloga-builtins-base"))]
impl CompensatedComplex {
    fn add(&mut self, value: Complex64) {
        crate::numerics::compensated_add(&mut self.sum.re, &mut self.correction.re, value.re);
        crate::numerics::compensated_add(&mut self.sum.im, &mut self.correction.im, value.im);
    }

    fn total(self) -> Complex64 {
        self.sum + self.correction
    }
}

/// Exponent-binned compensated sum. Opposite large terms cancel inside their
/// binary-exponent bin before lower-magnitude bins are combined, retaining a
/// physically meaningful residual such as `[1e16, 1, -1e16]`.
#[derive(Default)]
#[cfg(any(test, feature = "veriloga", feature = "veriloga-builtins-base"))]
struct ComplexBinAccumulator {
    real_bins: BTreeMap<i32, CompensatedComplex>,
    imaginary_bins: BTreeMap<i32, CompensatedComplex>,
}

impl Engine {
    /// Build this schedule once per sweep. A dissipative line has one
    /// contributor and two correlated port equations. A lossless line
    /// has no independent noise, even at a singular through frequency.
    pub(in crate::engine) fn line_noise_sources(
        circuit: &CircuitData,
        periodic: bool,
    ) -> Result<Vec<(NoiseSourceIdentity, LineNoise)>, SimulationError> {
        for line in &circuit.coupled_tlines {
            if !circuit.device_is_noiseless(&line.name) && line.lossless_frequency_data().is_none()
            {
                return Err(SimulationError::unsupported_capability(
                    "analysis.noise.lossy_cpl",
                    format!(
                        "Coupled line '{}' has no exact distributed thermal covariance",
                        line.name
                    ),
                ));
            }
        }
        let mut sources = Vec::new();
        // hb_stamp_periodic_mna_branches appends private delay-line ports
        // after the canonical branches in device order.
        let mut next = circuit.num_nodes() + circuit.num_branches();
        for line in &circuit.tlines {
            let rows = if periodic {
                match line
                    .zero_length_branch_ordinals()
                    .or_else(|| line.rg_branch_ordinals())
                    .or_else(|| line.ltra_branch_ordinals())
                {
                    Some((a, b)) => [circuit.num_nodes() + a - 1, circuit.num_nodes() + b - 1],
                    None => {
                        next += 2;
                        [next - 2, next - 1]
                    }
                }
            } else {
                match line.branch_matrix_indices() {
                    Some((a, b)) if a > 0 && b > 0 => [a - 1, b - 1],
                    _ => [usize::MAX; 2],
                }
            };
            if circuit.device_is_noiseless(&line.name) {
                continue;
            }
            if let Some(source) = LineNoise::new(line, rows, periodic) {
                if !periodic && rows.iter().any(|&row| row >= circuit.matrix_size()) {
                    return Err(SimulationError::Circuit(format!(
                        "Thermal noise of line '{}' has no AC branch rows",
                        line.name
                    )));
                }
                sources.push((NoiseSourceIdentity::device(line.name.clone()), source));
            }
        }
        Ok(sources)
    }

    /// A VDMOS's noise sources at the bias `solution`: the thermal noise of
    /// its series drain, source, gate and body-diode resistances, its
    /// channel's thermal and flicker noise, and, where the dialect carries it,
    /// the body diode's shot noise. The small-signal noise analysis takes
    /// them at the operating point, the periodic ones at each sample.
    pub(in crate::engine) fn append_vdmos_noise_sources(
        vdmos: &crate::device::Vdmos,
        solution: &[Value],
        noise_sources: &mut Vec<NoiseSource>,
        absolute_temperatures: &mut HashMap<crate::analysis::NoiseSourceIdentity, Value>,
    ) -> Result<(), SimulationError> {
        const VDMOS_OXIDE_CAPACITANCE: Value = 3.9 * 8.854214871e-12 / 1e-7;
        let op = vdmos.noise_operating_point(solution);
        let mut thermal = |mechanism: &str, pos, neg, resistance| {
            let mut source =
                NoiseSource::thermal(vdmos.name.clone(), pos, neg, resistance).with_identity(
                    crate::analysis::NoiseSourceIdentity::mechanism(&vdmos.name, mechanism),
                );
            if let Some(offset) = vdmos.noise_temperature_offset {
                source.temperature_offset = offset;
            } else {
                absolute_temperatures.insert(source.identity.clone(), vdmos.d1_temperature_kelvin);
            }
            source
        };
        for (mechanism, resistor) in [
            ("RD", op.drain_resistor),
            ("RS", op.source_resistor),
            ("RG", op.gate_resistor),
            ("RB", op.body_diode_resistor),
        ] {
            if let Some((node_pos, node_neg, resistance)) = resistor {
                noise_sources.push(thermal(mechanism, node_pos, node_neg, resistance));
            }
        }
        if let Some((drain, junction, current)) = op.body_diode_junction
            && current != 0.0
        {
            noise_sources.push(
                NoiseSource::shot(vdmos.name.clone(), drain, junction, current).with_identity(
                    crate::analysis::NoiseSourceIdentity::mechanism(&vdmos.name, "D1"),
                ),
            );
        }
        let (drain, source) = op.channel;
        let label = format!("{}:ID", vdmos.name);
        let conductance =
            Self::checked_noise_product(&label, 2.0 / 3.0, op.transconductance.abs())?;
        if let Some(resistance) = Self::noise_resistance_from_conductance(&label, conductance)? {
            noise_sources.push(thermal("ID", drain, source, resistance));
        }
        if vdmos.flicker_kf != 0.0 {
            noise_sources.push(Self::semiconductor_flicker_source(
                NoiseSource::flicker_with_frequency_exponent(
                    vdmos.name.clone(),
                    drain,
                    source,
                    vdmos.flicker_kf / (VDMOS_OXIDE_CAPACITANCE * VDMOS_OXIDE_CAPACITANCE),
                    vdmos.flicker_af,
                    1.0,
                    op.drain_current,
                )
                .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                    &vdmos.name,
                    "FN",
                )),
                op.flicker_multiplicity,
            )?);
        }
        Ok(())
    }

    pub(in crate::engine) fn append_classic_mos_noise_sources(
        mos: &crate::device::Mosfet,
        mos_noise_model: crate::config::MosNoiseModel,
        noise_sources: &mut Vec<NoiseSource>,
        absolute_temperatures: &mut std::collections::HashMap<
            crate::analysis::NoiseSourceIdentity,
            Value,
        >,
    ) -> Result<(), SimulationError> {
        let conductance = mos
            .channel_noise_conductance(mos_noise_model)
            .map_err(|reason| {
                SimulationError::Circuit(format!("Noise source '{}:ID': {reason}", mos.name))
            })?;
        if conductance != 0.0 {
            let label = format!("{}:ID", mos.name);
            let resistance = Self::noise_resistance_from_conductance(&label, conductance)?
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Noise source '{label}' unexpectedly has zero conductance"
                    ))
                })?;
            let mut source = NoiseSource::thermal(
                mos.name.clone(),
                mos.node_drain,
                mos.node_source,
                resistance,
            )
            .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                &mos.name, "ID",
            ));
            source.temperature_offset = mos.noise_temperature_offset;
            if let Some(temperature) = mos.noise_absolute_temperature() {
                absolute_temperatures.insert(source.identity.clone(), temperature);
            }
            noise_sources.push(source);
        }

        // The device selects its family's flicker law and normalization.
        let flicker = mos
            .flicker_noise_source_terms(mos_noise_model)
            .map_err(|reason| {
                SimulationError::Circuit(format!("Noise source '{}:FN': {reason}", mos.name))
            })?;
        if let Some(flicker) = flicker {
            let mut source = NoiseSource::flicker_with_frequency_exponent(
                mos.name.clone(),
                mos.node_drain,
                mos.node_source,
                flicker.coefficient,
                flicker.af,
                flicker.ef,
                flicker.current,
            )
            .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                &mos.name, "FN",
            ));
            source.parameter_exponent = flicker.binary_scale;
            noise_sources.push(source);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn add_complex_bin(
        accumulator: &mut ComplexBinAccumulator,
        value: Complex64,
        label: &str,
        frequency: Value,
    ) -> Result<(), SimulationError> {
        if !value.re.is_finite() || !value.im.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' has a non-finite coherent injection at {frequency} Hz"
            )));
        }
        for (component, bins, imaginary) in [
            (value.re, &mut accumulator.real_bins, false),
            (value.im, &mut accumulator.imaginary_bins, true),
        ] {
            if component == 0.0 {
                continue;
            }
            let (_, exponent) = Self::decompose_positive(component.abs());
            let normalized = component / Self::binary_power(exponent);
            let normalized = if imaginary {
                Complex64::new(0.0, normalized)
            } else {
                Complex64::new(normalized, 0.0)
            };
            bins.entry(exponent).or_default().add(normalized);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn finish_complex_bins(
        accumulator: ComplexBinAccumulator,
        label: &str,
        frequency: Value,
    ) -> Result<Complex64, SimulationError> {
        fn finish_component(bins: BTreeMap<i32, CompensatedComplex>, imaginary: bool) -> Value {
            let totals = bins
                .into_iter()
                .map(|(exponent, bin)| {
                    let value = bin.total();
                    (exponent, if imaginary { value.im } else { value.re })
                })
                .filter(|(_, value)| *value != 0.0)
                .collect::<Vec<_>>();
            let Some(max_exponent) = totals.iter().map(|(exponent, _)| *exponent).max() else {
                return 0.0;
            };
            let mut sum = 0.0;
            let mut correction = 0.0;
            for (exponent, value) in totals {
                let difference = max_exponent - exponent;
                if difference <= 1074 {
                    crate::numerics::compensated_add(
                        &mut sum,
                        &mut correction,
                        value * Engine::binary_power(-difference),
                    );
                }
            }
            (sum + correction) * Engine::binary_power(max_exponent)
        }

        let result = Complex64::new(
            finish_component(accumulator.real_bins, false),
            finish_component(accumulator.imaginary_bins, true),
        );
        if !result.re.is_finite() || !result.im.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' coherent injection sum overflowed at {frequency} Hz"
            )));
        }
        Ok(result)
    }

    fn binary_power(exponent: i32) -> Value {
        debug_assert!((-1074..=1023).contains(&exponent));
        if exponent >= -1022 {
            Value::from_bits(((exponent + 1023) as u64) << 52)
        } else {
            Value::from_bits(1_u64 << (exponent + 1074))
        }
    }

    fn decompose_positive(value: Value) -> (Value, i32) {
        debug_assert!(value.is_finite() && value > 0.0);
        let bits = value.to_bits();
        let encoded_exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = bits & ((1_u64 << 52) - 1);
        if encoded_exponent != 0 {
            let mantissa_bits = (1023_u64 << 52) | fraction;
            (Value::from_bits(mantissa_bits), encoded_exponent - 1023)
        } else {
            let leading_bit = 63_i32 - fraction.leading_zeros() as i32;
            let scale = (1_u64 << leading_bit) as Value;
            (fraction as Value / scale, leading_bit - 1074)
        }
    }

    /// `mantissa * 2^exponent` as a binary64 output density. One below the
    /// binary64 range rounds as IEEE 754 rounds it, to a subnormal or to zero:
    /// a contribution that small is negligible, not invalid. One above the
    /// range is refused.
    fn compose_positive(
        label: impl std::fmt::Display,
        mantissa: Value,
        exponent: i32,
        frequency: Value,
    ) -> Result<Value, SimulationError> {
        debug_assert!(mantissa.is_finite() && (1.0..2.0).contains(&mantissa));
        if exponent > 1023 {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' output density overflowed at {frequency} Hz"
            )));
        }
        // Below half the least subnormal, nearest rounding gives zero.
        if exponent < -1075 {
            return Ok(0.0);
        }
        let result = if exponent == -1075 {
            (mantissa * 0.5) * Value::from_bits(1)
        } else {
            mantissa * Self::binary_power(exponent)
        };
        if !result.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' output density overflowed at {frequency} Hz"
            )));
        }
        Ok(result)
    }

    fn normalize_scaled_complex(mut scaled: BinaryScaledComplex) -> BinaryScaledComplex {
        let maximum = scaled.value.re.abs().max(scaled.value.im.abs());
        debug_assert!(maximum.is_finite() && maximum > 0.0);
        let (_, exponent) = Self::decompose_positive(maximum);
        scaled.value /= Self::binary_power(exponent);
        scaled.exponent += exponent;
        scaled
    }

    fn scaled_noise_amplitude(
        gain: Complex64,
        psd: Value,
        phase_rad: Value,
    ) -> Option<BinaryScaledComplex> {
        if psd == 0.0 || gain == Complex64::new(0.0, 0.0) {
            return None;
        }
        let maximum = gain.re.abs().max(gain.im.abs());
        let (gain_mantissa, gain_exponent) = Self::decompose_positive(maximum);
        let root_psd = psd.sqrt();
        let (psd_mantissa, psd_exponent) = Self::decompose_positive(root_psd);
        let normalized_gain = gain / maximum;
        let (sin_phase, cos_phase) = phase_rad.sin_cos();
        let rotated = Complex64::new(
            normalized_gain
                .re
                .mul_add(cos_phase, -(normalized_gain.im * sin_phase)),
            normalized_gain
                .re
                .mul_add(sin_phase, normalized_gain.im * cos_phase),
        );
        Some(Self::normalize_scaled_complex(BinaryScaledComplex {
            value: rotated * (gain_mantissa * psd_mantissa),
            exponent: gain_exponent + psd_exponent,
        }))
    }

    fn add_scaled_noise_amplitudes(
        left: Option<BinaryScaledComplex>,
        right: Option<BinaryScaledComplex>,
    ) -> Option<BinaryScaledComplex> {
        let (mut larger, smaller) = match (left, right) {
            (None, None) => return None,
            (Some(value), None) | (None, Some(value)) => return Some(value),
            (Some(left), Some(right)) if left.exponent >= right.exponent => (left, right),
            (Some(left), Some(right)) => (right, left),
        };
        let difference = larger.exponent - smaller.exponent;
        if difference <= 1074 {
            larger.value += smaller.value * Self::binary_power(-difference);
        }
        if larger.value == Complex64::new(0.0, 0.0) {
            None
        } else {
            Some(Self::normalize_scaled_complex(larger))
        }
    }

    fn scaled_amplitude_density(
        label: impl std::fmt::Display,
        amplitude: Option<BinaryScaledComplex>,
        frequency: Value,
        gain: NoiseGain,
    ) -> Result<NoiseDensity, SimulationError> {
        let Some(amplitude) = amplitude else {
            return Ok(NoiseDensity::default());
        };
        let magnitude = amplitude.value.norm();
        let coefficient = magnitude * magnitude;
        let (mantissa, coefficient_exponent) = Self::decompose_positive(coefficient);
        let amplitude_exponent = amplitude.exponent.checked_mul(2).ok_or_else(|| {
            SimulationError::Circuit(format!(
                "Noise source '{label}' output-density exponent overflowed at {frequency} Hz"
            ))
        })?;
        let output_exponent = coefficient_exponent
            .checked_add(amplitude_exponent)
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Noise source '{label}' output-density exponent overflowed at {frequency} Hz"
                ))
            })?;
        let output = Self::compose_positive(&label, mantissa, output_exponent, frequency)?;
        let input = if gain.needs_unrounded_output(output) {
            // Divide the significands and subtract the exponents before
            // rounding. Either the output or the squared gain may be zero
            // in binary64 even though the referred density is normal.
            let (divisor, shift) = Self::decompose_positive(gain.referral_amplitude());
            let (ratio, adjustment) = Self::decompose_positive(mantissa / (divisor * divisor));
            Self::compose_positive(
                format_args!("input-referred {label}"),
                ratio,
                output_exponent + adjustment - 2 * shift,
                frequency,
            )?
        } else {
            Self::referred_noise_density(label, output, gain, frequency)?
        };
        Ok(NoiseDensity { output, input })
    }

    fn transferred_noise_density(
        label: impl std::fmt::Display,
        psd: Value,
        transfer: Complex64,
        frequency: Value,
        gain: NoiseGain,
    ) -> Result<NoiseDensity, SimulationError> {
        if !psd.is_finite() || psd < 0.0 || !transfer.re.is_finite() || !transfer.im.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' has invalid transfer arithmetic at {frequency} Hz"
            )));
        }
        Self::scaled_amplitude_density(
            label,
            Self::scaled_noise_amplitude(transfer, psd, 0.0),
            frequency,
            gain,
        )
    }

    fn correlated_transferred_noise_density(
        label: impl std::fmt::Display,
        first_gain: Complex64,
        second_gain: Complex64,
        densities: crate::analysis::noise::CorrelatedNoiseDensities,
        frequency: Value,
        gain: NoiseGain,
    ) -> Result<NoiseDensity, SimulationError> {
        if !first_gain.re.is_finite()
            || !first_gain.im.is_finite()
            || !second_gain.re.is_finite()
            || !second_gain.im.is_finite()
            || !densities.first_psd.is_finite()
            || densities.first_psd < 0.0
            || !densities.second_psd.is_finite()
            || densities.second_psd < 0.0
            || !densities.phase_rad.is_finite()
        {
            return Err(SimulationError::Circuit(format!(
                "Correlated noise source '{label}' has invalid transfer arithmetic at {frequency} Hz"
            )));
        }
        let first = Self::scaled_noise_amplitude(first_gain, densities.first_psd, 0.0);
        let second =
            Self::scaled_noise_amplitude(second_gain, densities.second_psd, densities.phase_rad);
        Self::scaled_amplitude_density(
            label,
            Self::add_scaled_noise_amplitudes(first, second),
            frequency,
            gain,
        )
    }

    /// Lines and N-ports expose independent complex factors. Revisit them
    /// only when squaring the amplitudes lost useful input precision.
    fn factored_noise_density(
        label: &NoiseSourceIdentity,
        amplitudes: impl Iterator<Item = Complex64> + Clone,
        frequency: Value,
        gain: NoiseGain,
    ) -> Result<NoiseDensity, SimulationError> {
        let output: Value = amplitudes.clone().map(|a| a.norm_sqr()).sum();
        if !output.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Thermal noise of '{label}' overflowed at {frequency} Hz"
            )));
        }
        let input = if gain.needs_unrounded_output(output) {
            let divisor = gain.referral_amplitude();
            let input: Value = amplitudes.map(|a| (a / divisor).norm_sqr()).sum();
            if !input.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "Input-referred noise for '{label}' overflowed at {frequency} Hz"
                )));
            }
            input
        } else {
            Self::referred_noise_density(label, output, gain, frequency)?
        };
        Ok(NoiseDensity { output, input })
    }

    fn noise_gain(
        gain: Complex64,
        source_name: &str,
        frequency: Value,
        gain_squared_floor: Value,
    ) -> Result<NoiseGain, SimulationError> {
        if !gain.re.is_finite() || !gain.im.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Input-referred noise gain is non-finite for source '{source_name}' at {frequency} Hz"
            )));
        }
        let magnitude = gain.norm();
        let squared = magnitude * magnitude;
        if !squared.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Input-referred noise gain squared overflowed for source '{source_name}' at {frequency} Hz"
            )));
        }
        let divisor = squared.max(gain_squared_floor);
        Ok(NoiseGain { magnitude, divisor })
    }

    fn referred_noise_density(
        label: impl std::fmt::Display,
        output_density: Value,
        gain: NoiseGain,
        frequency: Value,
    ) -> Result<Value, SimulationError> {
        if output_density == 0.0 {
            return Ok(0.0);
        }
        // A quotient below the binary64 range rounds to a subnormal or to
        // zero, as the output contribution it refers does.
        let referred = if gain.divisor >= Value::MIN_POSITIVE {
            output_density / gain.divisor
        } else if gain.magnitude != 0.0 {
            // Squaring an extremely small transfer can underflow even when the
            // quotient is representable. Both divisions increase the result.
            output_density / gain.magnitude / gain.magnitude
        } else {
            // No finite referral at a null. The channel is omitted by consumers
            // via NoiseResult::input_referral_available, preserving output PSD.
            return Ok(0.0);
        };
        if !referred.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Input-referred noise for '{label}' overflowed at {frequency} Hz"
            )));
        }
        Ok(referred)
    }

    fn add_noise_density(
        sum: &mut Value,
        compensation: &mut Value,
        term: Value,
        frequency: Value,
    ) -> Result<(), SimulationError> {
        debug_assert!(term.is_finite() && term >= 0.0);
        let updated = *sum + term;
        if !updated.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Total output-noise density overflowed at {frequency} Hz"
            )));
        }
        let correction = if sum.abs() >= term.abs() {
            (*sum - updated) + term
        } else {
            (term - updated) + *sum
        };
        *compensation += correction;
        if !compensation.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Total output-noise compensation overflowed at {frequency} Hz"
            )));
        }
        *sum = updated;
        Ok(())
    }

    pub(in crate::engine) fn noise_source_label(
        identity: &crate::analysis::NoiseSourceIdentity,
    ) -> String {
        identity.to_string()
    }

    /// Give each physical `.OPTIONS RSHUNT` resistor a stable contributor
    /// identity without inventing an authored element.  All node shunts are
    /// mechanisms of the synthetic `RSHUNT` owner, so `DNO(RSHUNT)` remains a
    /// useful whole-option sum.  The readable stem comes from the canonical
    /// node spelling while the domain-separated digest prevents punctuation
    /// normalization or truncation from merging distinct nodes.
    fn global_shunt_noise_identity(node_name: &str) -> crate::analysis::NoiseSourceIdentity {
        const MAX_READABLE_BYTES: usize = 80;
        let mut readable = String::with_capacity(MAX_READABLE_BYTES);
        for byte in node_name.bytes() {
            let mapped = if byte.is_ascii_alphanumeric() {
                byte as char
            } else {
                '_'
            };
            if mapped == '_' && readable.ends_with('_') {
                continue;
            }
            if readable.len() == MAX_READABLE_BYTES {
                break;
            }
            readable.push(mapped);
        }
        let readable = readable.trim_matches('_');
        let readable = if readable.is_empty() {
            "NODE"
        } else {
            readable
        };

        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rspice-noise-rshunt-node-v1\0");
        hasher.update(node_name.as_bytes());
        let digest = hasher.finalize().to_hex();
        let mechanism = format!("NODE_{readable}_{}", &digest.as_str()[..16]);
        debug_assert!(crate::analysis::is_persistable_noise_mechanism(&mechanism));
        crate::analysis::NoiseSourceIdentity::mechanism("RSHUNT", mechanism)
    }

    /// Evaluate one elementary PSD without allowing invalid numerical
    /// evidence to masquerade as an inactive source.
    pub(in crate::engine) fn evaluated_noise_density(
        source: &NoiseSource,
        frequency: Value,
        temperature: Value,
    ) -> Result<Value, SimulationError> {
        Self::checked_noise_density(
            source,
            frequency,
            temperature,
            source.parameter,
            &source.identity,
        )
    }

    fn checked_noise_density(
        source: &NoiseSource,
        frequency: Value,
        temperature: Value,
        resistance: Value,
        label: impl std::fmt::Display,
    ) -> Result<Value, SimulationError> {
        let density = source
            .try_density_at(frequency, temperature, resistance)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "Noise source '{label}' failed at {frequency} Hz: {error}"
                ))
            })?;

        // The primitive laws are strictly positive for strictly positive
        // physical inputs.  A zero result in that state is floating-point
        // underflow, not an inactive mechanism.  Treating it as zero would
        // silently delete authored noise just as surely as an explicit
        // magnitude cutoff did.
        let should_be_positive = match source.noise_type {
            crate::analysis::noise::NoiseSourceType::Thermal => resistance > 0.,
            crate::analysis::noise::NoiseSourceType::Shot
            | crate::analysis::noise::NoiseSourceType::White => source.parameter > 0.0,
            crate::analysis::noise::NoiseSourceType::Flicker => {
                frequency > 0.0 && source.parameter > 0.0 && source.current != 0.0
            }
            crate::analysis::noise::NoiseSourceType::Burst => {
                source.parameter > 0.0 && source.current != 0.0
            }
            crate::analysis::noise::NoiseSourceType::Bsim4Flicker
            | crate::analysis::noise::NoiseSourceType::Bsim3Flicker => {
                frequency > 0.0 && source.current != 0.0
            }
            crate::analysis::noise::NoiseSourceType::Table
            | crate::analysis::noise::NoiseSourceType::Spectral
            | crate::analysis::noise::NoiseSourceType::Bsim4CorrelatedThermal => false,
        };
        if density == 0.0 && should_be_positive {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' underflowed to zero at {frequency} Hz"
            )));
        }
        Ok(density)
    }

    // Use the same held state and active FREQ as the transfer operator.
    // Only a live resistor needs a per-point source parameter.
    fn frequency_noise_density(
        circuit: &mut CircuitData,
        bias: &[Value],
        source: &NoiseSource,
        frequency: Value,
        temperature: Value,
    ) -> Result<Value, SimulationError> {
        let Some(ResistorAcNoise::FrequencyDependent(index)) = source.ac_resistor else {
            return Self::evaluated_noise_density(source, frequency, temperature);
        };
        let control = &mut circuit
            .behavioral_resistors
            .get_mut(&index)
            .expect("noise and AC use the same resistor schedule")
            .conductance_mut()
            .map_err(SimulationError::Circuit)?;
        control.set_frequency(frequency);
        let g = control
            .evaluate(bias, circuit.small_signal_time)
            .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        let Some(resistance) = Self::noise_resistance_from_conductance(&control.name, g)? else {
            return Ok(0.);
        };
        Self::checked_noise_density(source, frequency, temperature, resistance, &source.identity)
    }

    /// Multiply two physical scale factors without allowing overflow or
    /// underflow to turn an active noise mechanism into invalid/zero state.
    pub(in crate::engine) fn checked_noise_product(
        label: &str,
        lhs: Value,
        rhs: Value,
    ) -> Result<Value, SimulationError> {
        if !lhs.is_finite() || !rhs.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' has non-finite scale factors ({lhs:e}, {rhs:e})"
            )));
        }
        let product = lhs * rhs;
        if !product.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' scale overflowed ({lhs:e} * {rhs:e})"
            )));
        }
        if product == 0.0 && lhs != 0.0 && rhs != 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' scale underflowed ({lhs:e} * {rhs:e})"
            )));
        }
        Ok(product)
    }

    /// Convert a physical conductance into the resistance representation used
    /// by `NoiseSource::thermal`. Exact zero means the mechanism is absent;
    /// every positive finite and representable conductance is retained.
    pub(in crate::engine) fn noise_resistance_from_conductance(
        label: &str,
        conductance: Value,
    ) -> Result<Option<Value>, SimulationError> {
        if !conductance.is_finite() || conductance < 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' conductance must be finite and nonnegative, got {conductance:e} S"
            )));
        }
        if conductance == 0.0 {
            return Ok(None);
        }
        let resistance = 1.0 / conductance;
        if !resistance.is_finite() || resistance <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' resistance is not representable for conductance {conductance:e} S"
            )));
        }
        Ok(Some(resistance))
    }

    fn validate_resistor_noise_storage(circuit: &CircuitData) -> Result<(), SimulationError> {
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
                    "noise resistor metadata is misaligned: {count} names but {actual} {label}"
                )));
            }
        }
        let absolute_count = circuit.resistor_absolute_noise_temperature_count();
        if absolute_count > count {
            return Err(SimulationError::Circuit(format!(
                "noise resistor metadata is misaligned: {count} names but {absolute_count} absolute noise temperatures"
            )));
        }

        let count = circuit.resistor_branches.len();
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
            if actual != count {
                return Err(SimulationError::Circuit(format!(
                    "noise branch-form resistor metadata is misaligned: {count} names but {actual} {label}"
                )));
            }
        }
        Ok(())
    }

    /// Require a computed parameter that is mathematically positive in the
    /// caller's active branch to remain positive and finite after evaluation.
    fn checked_positive_noise_parameter(
        label: &str,
        parameter: Value,
    ) -> Result<Value, SimulationError> {
        if !parameter.is_finite() || parameter <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{label}' positive parameter is not representable, got {parameter:e}"
            )));
        }
        Ok(parameter)
    }

    /// The diode, Gummel-Poon and JFET laws use per-instance current with
    /// a 1e-38 A logarithm floor. Keep KF*M in binary-normalized form until
    /// frequency evaluation; KF*M^(1-AF) can overflow even at ordinary KF.
    fn semiconductor_flicker_source(
        mut source: NoiseSource,
        multiplicity: Value,
    ) -> Result<NoiseSource, SimulationError> {
        for (name, value, positive) in [
            ("KF", source.parameter, true),
            ("AF", source.af, false),
            ("EF", source.ef, false),
            ("multiplicity", multiplicity, true),
            ("current", source.current, false),
        ] {
            if !value.is_finite() || (positive && value <= 0.0) {
                return Err(SimulationError::Circuit(format!(
                    "Noise source '{}': {name} must be finite{}; got {value:e}",
                    Self::noise_source_label(&source.identity),
                    if positive { " and positive" } else { "" },
                )));
            }
        }
        let current = source.current.abs() / multiplicity;
        if !current.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{}': per-instance current is not representable",
                Self::noise_source_label(&source.identity),
            )));
        }
        source.current = current.max(1e-38);
        (source.parameter, source.parameter_exponent) =
            crate::numerics::product_binary_normalization(&[source.parameter, multiplicity], &[]);
        Ok(source)
    }

    /// Select the evaluation temperature for an elementary source. An
    /// authored absolute `TEMP` bypasses the analysis ambient; sources without
    /// one retain the public `temperature + temperature_offset` contract.
    #[inline]
    pub(in crate::engine) fn elementary_noise_temperature(
        ambient: Value,
        absolute: Option<Value>,
    ) -> Value {
        absolute.unwrap_or(ambient)
    }

    /// Evaluate a correlated device-noise mechanism with the same fail-closed
    /// contract as elementary sources.
    pub(in crate::engine) fn evaluated_correlated_noise_densities(
        source: &CorrelatedNoisePair,
        frequency: Value,
        temperature: Value,
    ) -> Result<Option<crate::analysis::noise::CorrelatedNoiseDensities>, SimulationError> {
        source
            .try_spectral_densities(frequency, temperature)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "Correlated noise source '{}' failed at {frequency} Hz: {error}",
                    Self::noise_source_label(&source.identity)
                ))
            })
    }

    #[inline]
    pub(in crate::engine) fn noise_node_voltage(voltages: &[Value], node: usize) -> Value {
        if node == 0 {
            0.0
        } else {
            voltages.get(node - 1).copied().unwrap_or(0.0)
        }
    }

    #[inline]
    #[cfg(test)]
    fn stamp_unit_noise_current_rhs(rhs: &mut [Complex64], node_pos: usize, node_neg: usize) {
        // Noise current sources use one-based unified MNA unknown IDs. Ordinary
        // current noise references node-voltage IDs; generated potential noise
        // references its concrete branch-equation ID in the same namespace.
        if node_pos > 0 && node_pos <= rhs.len() {
            rhs[node_pos - 1] += Complex64::new(1.0, 0.0);
        }
        if node_neg > 0 && node_neg <= rhs.len() {
            rhs[node_neg - 1] -= Complex64::new(1.0, 0.0);
        }
    }

    #[inline]
    fn noise_transfer_from_adjoint(
        adjoint: &[Complex64],
        node_pos: usize,
        node_neg: usize,
    ) -> Complex64 {
        let positive = if node_pos > 0 && node_pos <= adjoint.len() {
            adjoint[node_pos - 1]
        } else {
            Complex64::new(0.0, 0.0)
        };
        let negative = if node_neg > 0 && node_neg <= adjoint.len() {
            adjoint[node_neg - 1]
        } else {
            Complex64::new(0.0, 0.0)
        };
        positive - negative
    }

    // Physical Norton sources can use a branch equation when their two
    // adjoint coordinates cancel. Private BJT coordinates are virtual.
    #[inline]
    fn norton_noise_transfer(
        adjoint: &[Complex64],
        nodes: usize,
        positive: usize,
        negative: usize,
        recover: impl FnOnce([usize; 2]) -> Option<Complex64>,
    ) -> Complex64 {
        if let [Some(p), Some(n)] = [positive, negative].map(|i| i.checked_sub(1))
            && p != n
            && p < nodes
            && n < nodes
            && super::transfer::cancellation(adjoint[p], adjoint[n])
            && let Some(value) = recover([p, n])
        {
            return value;
        }
        Self::noise_transfer_from_adjoint(adjoint, positive, negative)
    }

    // For Vp - Vn - R I = 0, drive that equation with R times the Norton
    // current. A separate current across Vp and Vn would bypass the I read
    // by dependent sources. Scale the transfer, avoiding an explicit R².
    fn elementary_noise_transfer(
        adjoint: &[Complex64],
        source: &NoiseSource,
        norton: impl FnOnce(usize, usize) -> Complex64,
    ) -> Complex64 {
        match source.ac_resistor {
            Some(ResistorAcNoise::Series(row, scale)) => adjoint[row - 1] * scale,
            _ => norton(source.node_pos, source.node_neg),
        }
    }

    #[cfg(feature = "veriloga-builtins-base")]
    fn generated_noise_source(
        circuit: &CircuitData,
        instance_name: &str,
        source: crate::device::veriloga_builtins::BuiltinEvaluatedNoiseSource,
    ) -> Result<NoiseSource, SimulationError> {
        use crate::device::veriloga_builtins::{GeneratedNoiseInjection, GeneratedNoiseKind};

        let descriptor = source.mapped.descriptor;
        let evaluation = source.evaluation;
        let invalid = |detail: String| {
            SimulationError::Circuit(format!(
                "Generated Verilog-A device '{instance_name}' noise mechanism '{}' is invalid: {detail}",
                descriptor.mechanism
            ))
        };
        let (node_pos, node_neg) = match source.mapped.injection {
            GeneratedNoiseInjection::Current { node_pos, node_neg } => {
                if node_pos > circuit.num_nodes() || node_neg > circuit.num_nodes() {
                    return Err(invalid(format!(
                        "mapped current endpoints ({node_pos}, {node_neg}) exceed the {} circuit nodes",
                        circuit.num_nodes()
                    )));
                }
                (node_pos, node_neg)
            }
            GeneratedNoiseInjection::Potential { branch } => {
                if branch == 0 || branch > circuit.num_branches() {
                    return Err(invalid(format!(
                        "mapped potential branch {branch} is outside the {} circuit branches",
                        circuit.num_branches()
                    )));
                }
                (circuit.get_branch_matrix_index(branch), 0)
            }
        };
        let display_name = format!(
            "{instance_name}:{}",
            descriptor.label.unwrap_or(descriptor.mechanism)
        );

        let noise = match descriptor.kind {
            GeneratedNoiseKind::White => {
                if descriptor.table_len != 0
                    || evaluation.exponent.is_some()
                    || !evaluation.table_operands.is_empty()
                {
                    return Err(invalid(
                        "white noise carried flicker or table metadata".to_string(),
                    ));
                }
                NoiseSource::white(display_name, node_pos, node_neg, evaluation.psd)
            }
            GeneratedNoiseKind::Flicker => {
                if descriptor.table_len != 0 || !evaluation.table_operands.is_empty() {
                    return Err(invalid("flicker noise carried table metadata".to_string()));
                }
                let exponent = if evaluation.active {
                    evaluation.exponent.ok_or_else(|| {
                        invalid("active flicker noise has no frequency exponent".to_string())
                    })?
                } else {
                    evaluation.exponent.unwrap_or(1.0)
                };
                NoiseSource::flicker_psd(display_name, node_pos, node_neg, evaluation.psd, exponent)
            }
            GeneratedNoiseKind::Table => {
                if evaluation.exponent.is_some() {
                    return Err(invalid(
                        "table noise carried a flicker exponent".to_string(),
                    ));
                }
                let points = if evaluation.active {
                    if descriptor.table_len == 0
                        || !descriptor.table_len.is_multiple_of(2)
                        || evaluation.table_operands.len() != descriptor.table_len
                    {
                        return Err(invalid(format!(
                            "active table metadata declares {} operands and evaluated {}",
                            descriptor.table_len,
                            evaluation.table_operands.len()
                        )));
                    }
                    let mut points = Vec::with_capacity(descriptor.table_len / 2);
                    for pair in evaluation.table_operands.chunks_exact(2) {
                        let frequency = pair[0];
                        let power = pair[1];
                        let valid = if !frequency.is_finite() || !power.is_finite() {
                            false
                        } else if descriptor.table_log_interp {
                            frequency > 0.0 && power > 0.0
                        } else {
                            frequency >= 0.0 && power >= 0.0
                        };
                        if !valid {
                            return Err(invalid(format!(
                                "table point ({frequency}, {power}) violates {} interpolation requirements",
                                if descriptor.table_log_interp {
                                    "positive log-log"
                                } else {
                                    "nonnegative linear"
                                }
                            )));
                        }
                        points.push((frequency, power));
                    }
                    points.sort_by(|left, right| left.0.total_cmp(&right.0));
                    if let Some(duplicate) = points
                        .windows(2)
                        .find(|adjacent| adjacent[0].0 == adjacent[1].0)
                    {
                        return Err(invalid(format!(
                            "table frequency points must be unique; duplicate frequency {}",
                            duplicate[0].0
                        )));
                    }
                    points
                } else {
                    Vec::new()
                };
                NoiseSource::tabulated(
                    display_name,
                    node_pos,
                    node_neg,
                    evaluation.psd,
                    points,
                    descriptor.table_log_interp,
                )
            }
        };
        Ok(
            noise.with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                instance_name,
                descriptor.mechanism,
            )),
        )
    }

    /// Generated Verilog-A instances this build compiled without their noise
    /// schedules.
    ///
    /// `veriloga-builtins-models` selects the generated catalog on its own
    /// because the noise schedules are more than half of the checked-in
    /// generated source and a build that never runs a noise analysis should not
    /// pay for them. The consequence is that a generated device in such a build
    /// contributes no noise at all, and it does so without saying anything: the
    /// descriptor table is simply empty. Naming the instances here is what makes a `DNO` against
    /// one report the missing feature instead of reporting a device the deck
    /// plainly contains as unknown.
    fn generated_noise_schedules_missing(circuit: &CircuitData) -> Vec<String> {
        #[cfg(all(
            feature = "veriloga-builtins-base",
            not(feature = "veriloga-builtins-noise")
        ))]
        {
            let instances = circuit
                .generated_veriloga_devices()
                .iter()
                .map(|device| device.instance_name.clone())
                .collect::<Vec<_>>();
            if !instances.is_empty() {
                static ANNOUNCED: std::sync::Once = std::sync::Once::new();
                ANNOUNCED.call_once(|| {
                    log::warn!(
                        "this build compiled the generated Verilog-A catalog without its noise                          schedules, so its devices contribute no noise; rebuild with the '{}'                          feature to restore them",
                        crate::analysis::noise::MISSING_GENERATED_NOISE_FEATURE
                    );
                });
            }
            instances
        }
        #[cfg(not(all(
            feature = "veriloga-builtins-base",
            not(feature = "veriloga-builtins-noise")
        )))]
        {
            let _ = circuit;
            Vec::new()
        }
    }

    #[inline]
    fn add_port_noise_outer_product(
        covariance: &mut [Vec<Complex64>],
        compensation: &mut [Vec<Complex64>],
        amplitude: &[Complex64],
    ) -> Result<(), SimulationError> {
        // Every outer product is Hermitian. Accumulate one triangle,
        // retaining a small cross term even if the next term cancels
        // the entire leading sum.
        for row in 0..amplitude.len() {
            for column in row..amplitude.len() {
                let contribution = amplitude[row] * amplitude[column].conj();
                if !contribution.re.is_finite() || !contribution.im.is_finite() {
                    return Err(SimulationError::Circuit(
                        "Port-noise transfer produced a non-finite covariance contribution"
                            .to_string(),
                    ));
                }

                let sum = &mut covariance[row][column];
                let correction = &mut compensation[row][column];
                crate::numerics::compensated_add(&mut sum.re, &mut correction.re, contribution.re);
                crate::numerics::compensated_add(&mut sum.im, &mut correction.im, contribution.im);
            }
        }
        Ok(())
    }

    pub(in crate::engine) fn collect_bsim3v3_noise_sources(
        device: &crate::device::mosfet::bsim3v3::Bsim3v3Device,
    ) -> Result<Vec<NoiseSource>, SimulationError> {
        let mut sources = Vec::new();
        let (op, bias) = device.noise_operating_point();
        let core = &device.core;
        let model = &core.model;
        let size = &core.size;
        let mult = device.multiplier;
        if !mult.is_finite() || mult < 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{}:ID' has invalid multiplicity {mult:e}",
                device.name
            )));
        }
        if mult == 0.0 {
            return Ok(sources);
        }
        let charged_op = if matches!(model.noi_mod, 2 | 4) {
            Some(device.noise_operating_point_with_charge().0)
        } else {
            None
        };
        let op = charged_op.as_ref().unwrap_or(op);

        let gm_sum = op.gm + op.gds + op.gmbs;
        let channel_thermal_conductance = match model.noi_mod {
            1 | 3 => Some((2.0 / 3.0) * gm_sum.abs() * mult),
            2 | 4 => {
                let qinv = op.qinv.abs();
                let denom = size.leff * size.leff + op.ueff * qinv * op.rds;
                if op.ueff > 0.0 && qinv > 0.0 && denom > 0.0 {
                    Some(mult * op.ueff * qinv / denom)
                } else {
                    None
                }
            }
            5 | 6 => {
                if op.vdsat != 0.0 {
                    let vds = bias.vds.min(op.vdsat);
                    Some(((3.0 - vds / op.vdsat) / 3.0) * gm_sum.abs() * mult)
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some(conductance) = channel_thermal_conductance
            && let Some(resistance) = Self::noise_resistance_from_conductance(
                &format!("{}:ID", device.name),
                conductance,
            )?
        {
            sources.push(
                NoiseSource::thermal(
                    format!("{}:id", device.name),
                    device.node_drain,
                    device.node_source,
                    resistance,
                )
                .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                    &device.name,
                    "ID",
                )),
            );
        }

        match model.noi_mod {
            1 | 4 | 5 => {
                let denom = size.leff * size.leff * model.cox;
                if model.kf > 0.0 && denom > 0.0 && op.cd != 0.0 {
                    let coefficient = Self::checked_positive_noise_parameter(
                        &format!("{}:FN", device.name),
                        mult * model.kf / denom,
                    )?;
                    sources.push(
                        NoiseSource::flicker_with_frequency_exponent(
                            format!("{}:flicker", device.name),
                            device.node_drain,
                            device.node_source,
                            coefficient,
                            model.af,
                            model.ef,
                            op.cd,
                        )
                        .with_identity(
                            crate::analysis::NoiseSourceIdentity::mechanism(&device.name, "FN"),
                        ),
                    );
                }
            }
            2 | 3 | 6 => {
                let leff_noise = size.leff - 2.0 * model.lintnoi;
                let trap_noise_enabled = model.oxide_trap_density_a != 0.0
                    || model.oxide_trap_density_b != 0.0
                    || model.oxide_trap_density_c != 0.0;
                if leff_noise > 0.0 && op.cd != 0.0 && trap_noise_enabled {
                    sources.push(
                        NoiseSource::bsim3_flicker(
                            format!("{}:flicker", device.name),
                            device.node_drain,
                            device.node_source,
                            Bsim3FlickerNoise {
                                multiplier: mult,
                                cd: op.cd,
                                vds: bias.vds,
                                vdseff: op.vdseff,
                                vsattemp: size.vsattemp,
                                ueff: op.ueff,
                                abulk: op.abulk,
                                ab_ov_vgst2vtm: op.ab_ov_vgst2vtm,
                                vgsteff: op.vgsteff,
                                leff: size.leff,
                                leff_noise,
                                litl: size.litl,
                                weff: size.weff,
                                cox: model.cox,
                                oxide_trap_density_a: model.oxide_trap_density_a,
                                oxide_trap_density_b: model.oxide_trap_density_b,
                                oxide_trap_density_c: model.oxide_trap_density_c,
                                em: model.em,
                                ef: model.ef,
                            },
                        )
                        .with_identity(
                            crate::analysis::NoiseSourceIdentity::mechanism(&device.name, "FN"),
                        ),
                    );
                }
            }
            _ => {}
        }

        Ok(sources)
    }

    /// BSIM4 exports fourteen elementary mechanisms across one card, and every
    /// one of them was folding its mechanism into the instance name: the
    /// identities read `m1:id`, `m1.rbps`, `m1:corl` with no mechanism at all.
    /// Nothing can probe those. `DNO(M1)` resolves a device against the deck's
    /// element names and fails on a card the deck plainly contains, and — the
    /// quieter half — a device name per mechanism means the whole-device sum
    /// has nothing to sum, so even a resolvable spelling would omit the very
    /// contributions it was asked for. The mechanism names are the ones the
    /// sibling MOS ports already export for the same physical branches (`ID`,
    /// `FN`, `RD`, `RS`, `RG`), which is what the checked-in Xyce NOISE decks
    /// spell in `DNO(M1,RD)`; the body network and the correlated pair have no
    /// sibling, so they keep b4noi.c's own names.
    pub(in crate::engine) fn collect_bsim4v8_noise_sources(
        device: &crate::device::mosfet::bsim4v8::Bsim4v8Device,
    ) -> Result<(Vec<NoiseSource>, Vec<CorrelatedNoisePair>), SimulationError> {
        let mut sources = Vec::new();
        let mut correlated_sources = Vec::new();
        let (op, bias) = device.noise_operating_point();
        let core = &device.core;
        let model = &core.model;
        let size = &core.size;
        let inst = &core.inst;
        let mult = device.multiplier;
        if !mult.is_finite() || mult < 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Noise source '{}:ID' has invalid multiplicity {mult:e}",
                device.name
            )));
        }
        if mult == 0.0 {
            return Ok((sources, correlated_sources));
        }

        if model.rbody_mod != 0 {
            let mut push_rbody = |mechanism: &str,
                                  node_pos: usize,
                                  node_neg: usize,
                                  conductance: Value|
             -> Result<(), SimulationError> {
                let label = format!("{}:{mechanism}", device.name);
                let effective_g = Self::checked_noise_product(&label, conductance, mult)?;
                if let Some(resistance) =
                    Self::noise_resistance_from_conductance(&label, effective_g)?
                {
                    sources.push(
                        NoiseSource::thermal(device.name.clone(), node_pos, node_neg, resistance)
                            .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                                &device.name,
                                mechanism,
                            )),
                    );
                }
                Ok(())
            };

            if inst.body_resistance_mode == 3 || inst.body_resistance_mode == 5 {
                push_rbody(
                    "RBPS",
                    device.node_bulk,
                    device.node_source_body,
                    inst.body_prime_source_conductance,
                )?;
                push_rbody(
                    "RBPD",
                    device.node_bulk,
                    device.node_drain_body,
                    inst.body_prime_drain_conductance,
                )?;
            }
            push_rbody(
                "RBPB",
                device.node_bulk,
                device.node_bulk_external,
                inst.body_prime_bulk_conductance,
            )?;
            if inst.body_resistance_mode == 5 {
                push_rbody(
                    "RBSB",
                    device.node_bulk_external,
                    device.node_source_body,
                    inst.body_source_bulk_conductance,
                )?;
                push_rbody(
                    "RBDB",
                    device.node_bulk_external,
                    device.node_drain_body,
                    inst.body_drain_bulk_conductance,
                )?;
            }
        }

        if model.rgate_mod == 2 && op.gcrg != 0.0 {
            // b4noi.c: for RGATEMOD=2 the electrode gate resistance noise is
            // attenuated by the bias-dependent channel gate-resistance branch.
            if !op.gcrg.is_finite() || op.gcrg < 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "Noise source '{}:RG' has invalid channel gate conductance {:e} S",
                    device.name, op.gcrg
                )));
            }
            let t0 = 1.0 + inst.gate_conductance / op.gcrg;
            let label = format!("{}:RG", device.name);
            let numerator = Self::checked_noise_product(&label, inst.gate_conductance, mult)?;
            let effective_g = numerator / (t0 * t0);
            if numerator != 0.0 {
                Self::checked_positive_noise_parameter(&label, effective_g)?;
            }
            if let Some(resistance) = Self::noise_resistance_from_conductance(&label, effective_g)?
            {
                sources.push(
                    NoiseSource::thermal(
                        device.name.clone(),
                        device.node_gate,
                        device.node_gate_external,
                        resistance,
                    )
                    .with_identity(
                        crate::analysis::NoiseSourceIdentity::mechanism(&device.name, "RG"),
                    ),
                );
            }
        }

        let channel_thermal_conductance = match model.tnoi_mod {
            0 => {
                let rds_noise = if op.grdsw > 0.0 { 1.0 / op.grdsw } else { 0.0 };
                let t0 = op.ueff * op.qinv.abs();
                let denom = t0 * rds_noise + size.leff * size.leff;
                if t0 > 0.0 && denom > 0.0 {
                    Some((t0 / denom) * model.ntnoi * mult)
                } else {
                    None
                }
            }
            1 => {
                if op.idovvds > 0.0 && op.esat_l != 0.0 {
                    let vgsteff_over_esat_l = op.vgsteff / op.esat_l;
                    let shape = vgsteff_over_esat_l * vgsteff_over_esat_l;
                    let npart_beta = model.rnoia * (1.0 + shape * model.tnoia * size.leff);
                    let mut npart_theta = model.rnoib * (1.0 + shape * model.tnoib * size.leff);
                    if npart_theta > 0.9 {
                        npart_theta = 0.9;
                    }
                    if npart_theta > 0.9 * npart_beta {
                        npart_theta = 0.9 * npart_beta;
                    }

                    let gm_sum = op.gm + op.gmbs + op.gds;
                    let igsquare = npart_theta * npart_theta * gm_sum * gm_sum / op.idovvds;
                    let weighted = npart_beta * (op.gm + op.gmbs) + op.gds;
                    let conductance = (weighted * weighted / op.idovvds) - igsquare;
                    Some(conductance * mult)
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some(conductance) = channel_thermal_conductance
            && let Some(resistance) = Self::noise_resistance_from_conductance(
                &format!("{}:ID", device.name),
                conductance,
            )?
        {
            sources.push(
                NoiseSource::thermal(
                    device.name.clone(),
                    device.node_drain,
                    device.node_source,
                    resistance,
                )
                .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                    &device.name,
                    "ID",
                )),
            );
        }

        if model.tnoi_mod == 2
            && op.noi_gd0 > 0.0
            && op.vgsteff > 0.0
            && op.esat_l != 0.0
            && size.leff > 0.0
        {
            let eta = 1.0 - op.vdseff * op.ab_ov_vgst2vtm;
            let t0 = 1.0 - eta;
            let t1 = 1.0 + eta;
            let t2 = t1 + 2.0 * op.abulk * core.model_temp.vtm / op.vgsteff;
            let lvsat = size.leff * (1.0 + op.vdseff / op.esat_l);
            if t2 != 0.0 && lvsat != 0.0 {
                let t6 = size.leff / lvsat;
                if t6 != 0.0 {
                    let mut gamma = t6 * (0.5 * t1 + t0 * t0 / (6.0 * t2));
                    let t3 = t2 * t2;
                    let t4 = t0 * t0;
                    let t5 = t3 * t3;
                    if t3 != 0.0 && t5 != 0.0 {
                        let mut delta = (t1 / t3 - (5.0 * t1 + t2) * t4 / (15.0 * t5)
                            + t4 * t4 / (9.0 * t5 * t2))
                            / (6.0 * t6 * t6 * t6);
                        let t7 = t0 / t2;
                        let epsilon = (t7 - t7 * t7 * t7 / 3.0) / (6.0 * t6);
                        let t8 = {
                            let ratio = op.vgsteff / op.esat_l;
                            ratio * ratio
                        };

                        let npart_c = model.rnoic * (1.0 + t8 * model.tnoic * size.leff);
                        let mut ctnoi = if gamma * delta > 0.0 {
                            epsilon / (gamma * delta).sqrt() * (2.5316 * npart_c)
                        } else {
                            1.0
                        };
                        ctnoi = ctnoi.clamp(0.0, 1.0);

                        let npart_beta = model.rnoia * (1.0 + t8 * model.tnoia * size.leff);
                        let npart_theta = model.rnoib * (1.0 + t8 * model.tnoib * size.leff);
                        gamma *= 3.0 * npart_beta * npart_beta;
                        delta *= 3.75 * npart_theta * npart_theta;

                        let gamma_gd0 = gamma * op.noi_gd0;
                        let c0 = op.coxeff * size.weff_cv * inst.nf * size.leff_cv;
                        let sigrat = if gamma > 0.0 && delta > 0.0 && op.noi_gd0 > 0.0 {
                            c0 / op.noi_gd0 * (delta / gamma).sqrt()
                        } else {
                            0.0
                        };

                        if gamma_gd0.is_finite() && gamma_gd0 > 0.0 {
                            let ctnoi_sq = ctnoi * ctnoi;
                            let uncorrelated_g = gamma_gd0 * (1.0 - ctnoi_sq) * mult;
                            if let Some(resistance) = Self::noise_resistance_from_conductance(
                                &format!("{}:ID", device.name),
                                uncorrelated_g,
                            )? {
                                sources.push(
                                    NoiseSource::thermal(
                                        device.name.clone(),
                                        device.node_drain,
                                        device.node_source,
                                        resistance,
                                    )
                                    .with_identity(
                                        crate::analysis::NoiseSourceIdentity::mechanism(
                                            &device.name,
                                            "ID",
                                        ),
                                    ),
                                );
                            }

                            let (first, second) = if op.mode >= 0 {
                                (
                                    NoisePort {
                                        node_pos: device.node_drain,
                                        node_neg: device.node_source,
                                    },
                                    NoisePort {
                                        node_pos: device.node_gate,
                                        node_neg: device.node_source,
                                    },
                                )
                            } else {
                                (
                                    NoisePort {
                                        node_pos: device.node_source,
                                        node_neg: device.node_drain,
                                    },
                                    NoisePort {
                                        node_pos: device.node_gate,
                                        node_neg: device.node_drain,
                                    },
                                )
                            };
                            correlated_sources.push(CorrelatedNoisePair::bsim4_tnoi2(
                                crate::analysis::NoiseSourceIdentity::mechanism(
                                    &device.name,
                                    "CORL",
                                ),
                                first,
                                second,
                                gamma_gd0,
                                ctnoi,
                                sigrat,
                                mult,
                            ));
                        }
                    }
                }
            }
        }

        match model.fnoi_mod {
            0 => {
                let coxe = model.coxe();
                let denom = size.leff * size.leff * coxe;
                if model.kf > 0.0 && denom > 0.0 && op.cd != 0.0 {
                    let coefficient = Self::checked_positive_noise_parameter(
                        &format!("{}:FN", device.name),
                        mult * model.kf / denom,
                    )?;
                    sources.push(
                        NoiseSource::flicker_with_frequency_exponent(
                            device.name.clone(),
                            device.node_drain,
                            device.node_source,
                            coefficient,
                            model.af,
                            model.ef,
                            op.cd,
                        )
                        .with_identity(
                            crate::analysis::NoiseSourceIdentity::mechanism(&device.name, "FN"),
                        ),
                    );
                }
            }
            1 => {
                let leff_noise = size.leff - 2.0 * model.lintnoi;
                let trap_noise_enabled = model.oxide_trap_density_a != 0.0
                    || model.oxide_trap_density_b != 0.0
                    || model.oxide_trap_density_c != 0.0;
                if leff_noise > 0.0 && op.cd != 0.0 && trap_noise_enabled {
                    sources.push(
                        NoiseSource::bsim4_flicker(
                            device.name.clone(),
                            device.node_drain,
                            device.node_source,
                            Bsim4FlickerNoise {
                                multiplier: mult,
                                cd: op.cd,
                                vds: bias.vds,
                                vdseff: op.vdseff,
                                vsattemp: inst.vsattemp,
                                ueff: op.ueff,
                                abulk: op.abulk,
                                ab_ov_vgst2vtm: op.ab_ov_vgst2vtm,
                                vgsteff: op.vgsteff,
                                nstar: op.nstar,
                                leff: size.leff,
                                leff_noise,
                                litl: size.litl,
                                weff: size.weff,
                                nf: inst.nf,
                                coxe: model.coxe(),
                                oxide_trap_density_a: model.oxide_trap_density_a,
                                oxide_trap_density_b: model.oxide_trap_density_b,
                                oxide_trap_density_c: model.oxide_trap_density_c,
                                em: model.em,
                                ef: model.ef,
                            },
                        )
                        .with_identity(
                            crate::analysis::NoiseSourceIdentity::mechanism(&device.name, "FN"),
                        ),
                    );
                }
            }
            _ => {}
        }

        let (igs_current, igd_current) = if op.mode >= 0 {
            (op.igs + op.igcs, op.igd + op.igcd)
        } else {
            (op.igs + op.igcd, op.igd + op.igcs)
        };
        if igs_current != 0.0 {
            let current =
                Self::checked_noise_product(&format!("{}:IGS", device.name), mult, igs_current)?;
            sources.push(
                NoiseSource::shot(
                    device.name.clone(),
                    device.node_gate,
                    device.node_source,
                    current,
                )
                .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                    &device.name,
                    "IGS",
                )),
            );
        }
        if igd_current != 0.0 {
            let current =
                Self::checked_noise_product(&format!("{}:IGD", device.name), mult, igd_current)?;
            sources.push(
                NoiseSource::shot(
                    device.name.clone(),
                    device.node_gate,
                    device.node_drain,
                    current,
                )
                .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                    &device.name,
                    "IGD",
                )),
            );
        }
        if op.igb != 0.0 {
            let current =
                Self::checked_noise_product(&format!("{}:IGB", device.name), mult, op.igb)?;
            sources.push(
                NoiseSource::shot(
                    device.name.clone(),
                    device.node_gate,
                    device.node_bulk,
                    current,
                )
                .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                    &device.name,
                    "IGB",
                )),
            );
        }

        Ok((sources, correlated_sources))
    }

    #[cfg(test)]
    pub(in crate::engine) fn collect_noise_sources(
        circuit: &CircuitData,
        dc_solution: &[Value],
    ) -> (Vec<NoiseSource>, Vec<CorrelatedNoisePair>) {
        let collected = Self::try_collect_noise_sources(
            circuit,
            dc_solution,
            crate::config::MosNoiseModel::Nlev,
        )
        .unwrap_or_else(|err| panic!("{err}"));
        (collected.elementary, collected.correlated)
    }

    /// Evaluate only runtime-compiled and build-time generated Verilog-A
    /// noise schedules. Native device noise remains cached at the operating
    /// point; this narrow surface is what a lifecycle-sensitive final
    /// frequency refreshes transactionally.
    fn try_collect_veriloga_noise_sources(
        circuit: &CircuitData,
        dc_solution: &[Value],
    ) -> Result<Vec<NoiseSource>, SimulationError> {
        let mut noise_sources = Vec::new();

        // Verilog-A white_noise()/flicker_noise() sources, with PSDs
        // evaluated at the operating point. Potential-contribution noise
        // arrives as a series EMF on the branch-equation row, which is an
        // ordinary system unknown here, so both kinds inject the same way.
        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices().iter() {
            if device.uses_grouped_noise_processes() {
                continue;
            }
            let mut probe = device.clone();
            let instance = probe.name.clone();
            probe.try_set_analysis_type(3).map_err(|err| {
                SimulationError::Circuit(format!(
                    "Verilog-A device '{instance}' noise analysis setup failed: {err}"
                ))
            })?;
            let sources = probe.try_noise_sources(dc_solution).map_err(|err| {
                SimulationError::Circuit(format!(
                    "Verilog-A device '{instance}' noise evaluation failed: {err}"
                ))
            })?;
            for source in sources {
                let mechanism = veriloga_noise_mechanism(&source.name);
                let device = instance.to_string();
                let identity =
                    crate::analysis::NoiseSourceIdentity::mechanism(device.clone(), mechanism);
                let noise = match (source.table, source.exponent) {
                    (Some((points, log_interp)), _) => NoiseSource::tabulated(
                        device,
                        source.node_pos,
                        source.node_neg,
                        source.psd,
                        points,
                        log_interp,
                    ),
                    (None, None) => {
                        NoiseSource::white(device, source.node_pos, source.node_neg, source.psd)
                    }
                    (None, Some(ef)) => NoiseSource::flicker_psd(
                        device,
                        source.node_pos,
                        source.node_neg,
                        source.psd,
                        ef,
                    ),
                };
                noise_sources.push(noise.with_identity(identity));
            }
        }

        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices().iter() {
            if device.has_grouped_noise_processes() {
                continue;
            }
            let evaluated = device
                .evaluate_noise_sources(
                    dc_solution,
                    circuit.num_nodes(),
                    circuit.generated_simulation_parameters,
                )
                .map_err(|err| match err {
                    crate::device::veriloga_builtins::BuiltinNoiseEvaluationError::Aborted => {
                        SimulationError::Aborted
                    }
                    err => SimulationError::Circuit(format!(
                        "Generated Verilog-A device '{}' noise evaluation failed: {err}",
                        device.instance_name
                    )),
                })?;
            for source in evaluated {
                noise_sources.push(Self::generated_noise_source(
                    circuit,
                    &device.instance_name,
                    source,
                )?);
            }
        }

        #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
        let _ = (circuit, dc_solution, &mut noise_sources);

        Ok(noise_sources)
    }

    /// The thermal noise of every finite-resistance converter output at the
    /// held state (design S11): `4kT·G` at the circuit temperature across each
    /// D/A element not driving Z. This is the physical driver the output
    /// resistance models, and it keeps a converter and a held-source twin of
    /// it (whose resistor is noisy) equivalent.
    ///
    /// A converter the build inserted is named by the port it serves with its
    /// module as the mechanism, `XDUT.q[3]` and `d2a`: the deck has no
    /// instance of that name. One that the deck places keeps its own name.
    fn converter_thermal_noise_sources(
        circuit: &CircuitData,
    ) -> Result<Vec<NoiseSource>, SimulationError> {
        let mut sources = Vec::new();
        let invalid = |instance: &str, conductance: Value| {
            SimulationError::Circuit(format!(
                "converter '{instance}' reports an invalid noise conductance {conductance:e} S"
            ))
        };
        let names = circuit.converter_names();
        for instance in &circuit.xspice_instances {
            let conductances = instance.converter_noise_conductances();
            let vector = conductances.len() > 1;
            let device = names.device(&instance.name);
            let record = names.record(&instance.name);
            for (element, conductance) in conductances {
                if !conductance.is_finite() || conductance <= 0.0 {
                    return Err(invalid(device, conductance));
                }
                let Some((node_pos, node_neg)) = instance.output_element_nodes(element) else {
                    continue;
                };
                let mechanism = match (record, vector) {
                    (Some(record), false) => record.module.clone(),
                    (Some(record), true) => format!("{}_{element}", record.module),
                    (None, false) => "THERMAL".to_owned(),
                    (None, true) => format!("THERMAL{element}"),
                };
                sources.push(
                    NoiseSource::thermal(device.to_owned(), node_pos, node_neg, 1.0 / conductance)
                        .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                            device, mechanism,
                        )),
                );
            }
        }
        Ok(sources)
    }

    /// The device noise code models drive between their port terminals: a
    /// white source, and a 1/f source for a flicker corner, or one source
    /// whose density is an expression of frequency read at the operating
    /// point `dc_solution`, node voltages and branch currents alike.
    fn code_model_port_noise_sources(
        circuit: &CircuitData,
        dc_solution: &[Value],
    ) -> Result<Vec<NoiseSource>, SimulationError> {
        use crate::xspice::PortConnection;
        let mut sources = Vec::new();
        for instance in &circuit.xspice_instances {
            for noise in instance.port_noise_currents() {
                if noise.white <= 0.0 {
                    continue;
                }
                let (pos, neg) = match instance.connection(noise.port) {
                    Some(PortConnection::Analog(node)) => (*node, 0),
                    Some(
                        PortConnection::Differential(pos, neg)
                        | PortConnection::CurrentOutput { pos, neg },
                    ) => (*pos, *neg),
                    _ => continue,
                };
                let identity = crate::analysis::NoiseSourceIdentity::mechanism(
                    instance.name.clone(),
                    noise.mechanism,
                );
                if let Some(expression) = noise.spectrum {
                    let mut voltages = vec![0.0; expression.node_map.len()];
                    for (name, &index) in &expression.node_map {
                        let node = name.to_ascii_uppercase();
                        if crate::naming::is_spice_ground_name(&node) {
                            continue;
                        }
                        let Some(id) = circuit.get_node_by_name(&node) else {
                            return Err(SimulationError::Circuit(format!(
                                "{}: noise density {} reads node {node}, which no element \
                                 connects",
                                instance.name, noise.mechanism
                            )));
                        };
                        voltages[index] = id
                            .checked_sub(1)
                            .and_then(|row| dc_solution.get(row))
                            .copied()
                            .unwrap_or(0.0);
                    }
                    let mut currents = vec![0.0; expression.branch_map.len()];
                    for (name, &index) in &expression.branch_map {
                        let Some(branch) = circuit.get_branch_by_name(name) else {
                            return Err(SimulationError::Circuit(format!(
                                "{}: noise density {} reads the current of {name}, \
                                 which no branch carries",
                                instance.name, noise.mechanism
                            )));
                        };
                        currents[index] = circuit
                            .get_branch_matrix_index(branch)
                            .checked_sub(1)
                            .and_then(|row| dc_solution.get(row))
                            .copied()
                            .unwrap_or(0.0);
                    }
                    let spectrum = crate::analysis::noise::SpectralDensity {
                        expression,
                        voltages,
                        currents,
                        scale: noise.white,
                        corner: noise.corner.max(0.0),
                    };
                    sources.push(
                        NoiseSource::spectral(instance.name.clone(), pos, neg, spectrum)
                            .with_identity(identity),
                    );
                    continue;
                }
                sources.push(
                    NoiseSource::white(instance.name.clone(), pos, neg, noise.white)
                        .with_identity(identity.clone()),
                );
                if noise.corner > 0.0 {
                    sources.push(
                        NoiseSource::flicker_psd(
                            instance.name.clone(),
                            pos,
                            neg,
                            noise.white * noise.corner,
                            1.0,
                        )
                        .with_identity(identity),
                    );
                }
            }
        }
        Ok(sources)
    }

    /// The thermal noise of every switch's present conductance: `4kT·G`
    /// across its terminals at the circuit temperature, for voltage-,
    /// current- and expression-controlled switches alike.
    ///
    /// ngspice evaluates exactly this source for its `S` and `W` devices
    /// (`src/spicelib/devices/sw/swnoise.c` and `csw/cswnoise.c`:
    /// `NevalSrc(THERMNOISE, pos, neg, on ? onConduct : offConduct)`). `G` is
    /// the conductance the small-signal network stamps at the same bias, so
    /// the source and the admittance it drives are one resistor. ngspice's own
    /// small-signal state differs here: its AC and noise loads take the switch
    /// state from `CKTstate1`, which a DC operating point never writes
    /// (`swload.c` under `MODEINITSMSIG`), so after `.op` it evaluates every
    /// switch at its OFF conductance, in `.AC` as in `.NOISE`. The noise
    /// follows the operating point RSpice's own AC stamp uses. Xyce gives its
    /// switch no noise source (`N_DEV_SW.C` has no `getNumNoiseSources`); a
    /// resistance with no Johnson noise is not physical, so the source is
    /// collected in every dialect, as the native MOS6 flicker law is.
    fn switch_thermal_noise_sources(
        circuit: &CircuitData,
        solution: &[Value],
    ) -> Result<Vec<NoiseSource>, SimulationError> {
        let mut sources = Vec::with_capacity(
            circuit.vswitches.len() + circuit.iswitches.len() + circuit.generic_switches.len(),
        );
        let switches = circuit
            .vswitches
            .iter()
            .map(|switch| {
                (
                    &switch.name,
                    switch.node_pos,
                    switch.node_neg,
                    switch.small_signal_conductance(solution),
                    switch.current_row,
                )
            })
            .chain(circuit.iswitches.iter().map(|switch| {
                (
                    &switch.name,
                    switch.node_pos,
                    switch.node_neg,
                    switch.small_signal_conductance(solution),
                    switch.current_row,
                )
            }))
            .chain(circuit.generic_switches.iter().map(|switch| {
                (
                    &switch.name,
                    switch.node_pos,
                    switch.node_neg,
                    switch.conductance(),
                    None,
                )
            }));
        for (name, node_pos, node_neg, conductance, row) in switches {
            if !conductance.is_finite() || conductance <= 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "switch '{name}' reports an invalid noise conductance {conductance:e} S"
                )));
            }
            let resistance = Self::noise_resistance_from_conductance(name, conductance)?
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Noise source '{name}' unexpectedly has zero conductance"
                    ))
                })?;
            let mut source = NoiseSource::thermal(name.clone(), node_pos, node_neg, resistance);
            // stamp_switch_current divides the constitutive row by max(1,g).
            // Place the intrinsic Norton noise in that row, with the same
            // scale, so current controls see the complete lead current.
            source.ac_resistor =
                row.map(|row| ResistorAcNoise::Series(row, 1. / conductance.max(1.)));
            sources.push(source);
        }
        Ok(sources)
    }

    /// Refuse a noise analysis over a device whose reference simulators give
    /// it noise this build does not model, naming the instance, instead of
    /// returning that device's silent zero.
    ///
    /// The native BSIMSOI ports (ngspice levels 55/56/57 and 10, Xyce
    /// level 10) are the one such family: ngspice evaluates their drain,
    /// source and channel noise, flicker and floating-body shot noise
    /// (`bsim3soi_dd/b3soiddnoi.c`, `bsim3soi_fd/b3soifdnoi.c`,
    /// `bsim3soi_pd/b3soipdnoi.c`, `bsimsoi/b4soinoi.c`), and Xyce its
    /// B3SOI's (`N_DEV_MOSFET_B3SOI.C`, `getNumNoiseSources`).
    pub(in crate::engine) fn ensure_device_noise_implemented(
        circuit: &CircuitData,
        analysis: super::CapabilityAnalysis,
    ) -> Result<(), SimulationError> {
        let unmodeled =
            circuit
                .b3soi
                .devices
                .first()
                .map(|device| (device.name.as_str(), "BSIMSOI dynamic-depletion (B3SOIDD)"))
                .or_else(|| {
                    circuit
                        .b3soi_fd
                        .devices
                        .first()
                        .map(|device| (device.name.as_str(), "BSIMSOI fully-depleted (B3SOIFD)"))
                })
                .or_else(|| {
                    circuit.b3soi_pd.devices.first().map(|device| {
                        (device.name.as_str(), "BSIMSOI partially-depleted (B3SOIPD)")
                    })
                });
        let Some((instance, family)) = unmodeled else {
            return Ok(());
        };
        Err(super::UnsupportedCapabilityError::new(
            "analysis.noise.device",
            format!(
                "{} does not support {family} instance '{instance}': its drain, source, channel, \
                 flicker and floating-body noise sources are not implemented, and a noise result \
                 without them would silently omit the device",
                analysis.label()
            ),
        )
        .for_analysis_kind(analysis.kind())
        .for_instance(instance)
        .into())
    }

    /// Say which placed code models leave noise out of `analysis`'s result:
    /// the ones that stand for a noisy part and describe none. An ideal block
    /// has no noise to leave out.
    pub(in crate::engine) fn warn_noiseless_code_models(circuit: &CircuitData, analysis: &str) {
        const SHOWN: usize = 8;
        let models = &circuit.noiseless_code_models;
        if models.is_empty() {
            return;
        }
        let mut names = models
            .iter()
            .take(SHOWN)
            .map(|(instance, model)| format!("{instance} ({model})"))
            .collect::<Vec<_>>();
        if models.len() > SHOWN {
            names.push(format!("{} more", models.len() - SHOWN));
        }
        let last = names.pop().expect("a named code model");
        let (names, why) = if names.is_empty() {
            (
                last,
                "this code model describes no noise. The part it stands for makes noise of its \
                 own",
            )
        } else {
            (
                format!("{} and {last}", names.join(", ")),
                "these code models describe no noise. The parts they stand for make noise of \
                 their own",
            )
        };
        let line = format!(
            "{analysis}: the result leaves out the noise of {names}, because {why}, so the \
             result is too low. If that noise matters, use a part that describes it instead: a \
             resistor, a voltage switch, a diode, or an S-parameter block for a line."
        );
        if crate::log_scope::first_saying(&line) {
            log::warn!("{line}");
        }
    }

    /// Every Verilog-A noise process the analysis reports, by identity, and
    /// independently of whether the process is active at the bias: runtime and
    /// generated devices with grouped processes, and every mixed module's
    /// analog half (S11). The order is the shared collector's.
    fn veriloga_noise_process_catalog(
        circuit: &CircuitData,
    ) -> Vec<crate::analysis::NoiseSourceIdentity> {
        #[cfg_attr(
            not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
            allow(unused_mut)
        )]
        let mut catalog = Vec::new();
        #[cfg(feature = "veriloga")]
        let runtime_catalog =
            |catalog: &mut Vec<_>,
             instance: &str,
             device: &rspice_veriloga::device::VerilogADevice| {
                for (_, label) in device.grouped_noise_process_catalog() {
                    catalog.push(crate::analysis::NoiseSourceIdentity::mechanism(
                        instance.to_owned(),
                        veriloga_noise_mechanism(&label),
                    ));
                }
            };
        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices().iter() {
            runtime_catalog(&mut catalog, &device.name, device);
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices().iter() {
            for (_, mechanism) in device.grouped_noise_process_catalog() {
                catalog.push(crate::analysis::NoiseSourceIdentity::mechanism(
                    device.instance_name.clone(),
                    mechanism.to_owned(),
                ));
            }
        }
        #[cfg(feature = "veriloga")]
        {
            let names = circuit.converter_names();
            for host in &circuit.mixed_signal_hosts {
                let device = names.device(host.instance_name());
                runtime_catalog(&mut catalog, device, host.analog_device());
            }
        }
        #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
        let _ = circuit;
        catalog
    }

    /// One collected process's density at `frequency`.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn collected_process_density(
        process: &CollectedNoiseProcess,
        frequency: Value,
    ) -> Result<Value, SimulationError> {
        let instance = String::new();
        let source = match &process.spectrum {
            NoiseProcessSpectrum::Table { points, log_interp } => {
                NoiseSource::tabulated(instance, 0, 0, process.psd, points.clone(), *log_interp)
            }
            NoiseProcessSpectrum::White => NoiseSource::white(instance, 0, 0, process.psd),
            NoiseProcessSpectrum::Flicker { exponent } => {
                NoiseSource::flicker_psd(instance, 0, 0, process.psd, *exponent)
            }
        };
        Self::checked_noise_density(
            &source,
            frequency,
            T_NOMINAL,
            source.parameter,
            &process.instance,
        )
    }

    /// The contribution kind a collected process reports as.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn collected_process_noise_type(process: &CollectedNoiseProcess) -> NoiseSourceType {
        match process.spectrum {
            NoiseProcessSpectrum::White => NoiseSourceType::White,
            NoiseProcessSpectrum::Flicker { .. } => NoiseSourceType::Flicker,
            NoiseProcessSpectrum::Table { .. } => NoiseSourceType::Table,
        }
    }

    /// The coherent transfer of one process to an output: its injections
    /// share one unit train, so their transfers add before squaring (LRM 2.4
    /// §4.6.4.6).
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn collected_process_transfer(
        response: impl Fn(usize, usize) -> Complex64,
        process: &CollectedNoiseProcess,
        frequency: Value,
    ) -> Result<Complex64, SimulationError> {
        let mut transfer_sum = ComplexBinAccumulator::default();
        for injection in &process.injections {
            Self::add_complex_bin(
                &mut transfer_sum,
                response(injection.node_pos, injection.node_neg) * injection.gain,
                &process.mechanism,
                frequency,
            )?;
        }
        Self::finish_complex_bins(transfer_sum, &process.mechanism, frequency)
    }

    fn has_veriloga_noise_devices(circuit: &CircuitData) -> bool {
        #[cfg(feature = "veriloga")]
        if circuit.has_veriloga_devices() {
            return true;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if circuit.has_generated_veriloga_devices() {
            return true;
        }
        #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
        let _ = circuit;
        false
    }

    fn try_refresh_veriloga_noise_sources(
        circuit: &CircuitData,
        dc_solution: &[Value],
        base_sources: &[NoiseSource],
        base_absolute_temperatures: &[Option<Value>],
    ) -> Result<(Vec<NoiseSource>, Vec<Option<Value>>), SimulationError> {
        debug_assert_eq!(base_sources.len(), base_absolute_temperatures.len());
        let mut veriloga_device_names: HashSet<String> = HashSet::new();
        #[cfg(feature = "veriloga")]
        veriloga_device_names.extend(
            circuit
                .veriloga_devices()
                .iter()
                .map(|device| device.name.to_ascii_lowercase()),
        );
        #[cfg(feature = "veriloga-builtins-base")]
        veriloga_device_names.extend(
            circuit
                .generated_veriloga_devices()
                .iter()
                .map(|device| device.instance_name.to_ascii_lowercase()),
        );
        #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
        let _ = &mut veriloga_device_names;
        if veriloga_device_names.is_empty() {
            return Ok((base_sources.to_vec(), base_absolute_temperatures.to_vec()));
        }
        let veriloga_sources = Self::try_collect_veriloga_noise_sources(circuit, dc_solution)?;
        Ok(Self::merge_refreshed_noise_sources(
            base_sources,
            base_absolute_temperatures,
            &veriloga_device_names,
            veriloga_sources,
        ))
    }

    fn merge_refreshed_noise_sources(
        base_sources: &[NoiseSource],
        base_absolute_temperatures: &[Option<Value>],
        veriloga_device_names: &HashSet<String>,
        veriloga_sources: Vec<NoiseSource>,
    ) -> ProbedNoiseSources {
        // Repeated noise calls may share one mechanism identity. Pop their
        // indices in original order, retaining each source exactly once.
        let mut by_identity: HashMap<NoiseSourceIdentity, Vec<usize>> =
            HashMap::with_capacity(veriloga_sources.len());
        for (position, source) in veriloga_sources.iter().enumerate().rev() {
            by_identity
                .entry(noise_catalog_key(&source.identity))
                .or_default()
                .push(position);
        }
        let mut pending_veriloga_sources =
            veriloga_sources.into_iter().map(Some).collect::<Vec<_>>();
        let mut refreshed_sources = Vec::with_capacity(base_sources.len());
        let mut refreshed_temperatures = Vec::with_capacity(base_absolute_temperatures.len());
        for (source, &absolute_temperature) in base_sources.iter().zip(base_absolute_temperatures) {
            if veriloga_device_names.contains(&source.identity.device.to_ascii_lowercase()) {
                if let Some(position) = by_identity
                    .get_mut(&noise_catalog_key(&source.identity))
                    .and_then(Vec::pop)
                {
                    refreshed_sources.push(
                        pending_veriloga_sources[position]
                            .take()
                            .expect("matched Verilog-A noise source remains available"),
                    );
                    refreshed_temperatures.push(None);
                }
            } else {
                refreshed_sources.push(source.clone());
                refreshed_temperatures.push(absolute_temperature);
            }
        }

        for source in pending_veriloga_sources.into_iter().flatten() {
            refreshed_sources.push(source);
            refreshed_temperatures.push(None);
        }
        (refreshed_sources, refreshed_temperatures)
    }

    fn try_probe_final_veriloga_noise_sources(
        circuit: &CircuitData,
        dc_solution: &[Value],
        base_sources: &[NoiseSource],
        base_absolute_temperatures: &[Option<Value>],
    ) -> Result<Option<ProbedNoiseSources>, SimulationError> {
        if !Self::has_veriloga_noise_devices(circuit) {
            return Ok(None);
        }
        let mut final_probe = circuit.clone();
        final_probe
            .prepare_veriloga_frequency_analysis_point(3, true)
            .map_err(SimulationError::Circuit)?;
        Self::try_refresh_veriloga_noise_sources(
            &final_probe,
            dc_solution,
            base_sources,
            base_absolute_temperatures,
        )
        .map(Some)
    }

    pub(in crate::engine) fn try_collect_noise_sources(
        circuit: &CircuitData,
        dc_solution: &[Value],
        mos_noise_model: crate::config::MosNoiseModel,
    ) -> Result<CollectedNoiseSources, SimulationError> {
        Self::try_collect_noise_sources_at_bjt_states(circuit, dc_solution, mos_noise_model, &[])
    }

    pub(in crate::engine) fn try_collect_noise_sources_at_bjt_states(
        circuit: &CircuitData,
        dc_solution: &[Value],
        mos_noise_model: crate::config::MosNoiseModel,
        bjt_snapshots: &[Option<crate::device::semiconductor::BjtChargeSnapshot>],
    ) -> Result<CollectedNoiseSources, SimulationError> {
        Self::collect_noise_schedule(
            circuit,
            dc_solution,
            mos_noise_model,
            bjt_snapshots,
            NoiseBias::Instantaneous,
        )
    }

    fn noise_sweep_bias(&self) -> NoiseBias {
        if self.small_signal_state.is_some() {
            NoiseBias::HeldSweep
        } else {
            NoiseBias::DcSweep
        }
    }

    fn collect_noise_schedule(
        circuit: &CircuitData,
        dc_solution: &[Value],
        mos_noise_model: crate::config::MosNoiseModel,
        bjt_snapshots: &[Option<crate::device::semiconductor::BjtChargeSnapshot>],
        bias: NoiseBias,
    ) -> Result<CollectedNoiseSources, SimulationError> {
        Self::validate_resistor_noise_storage(circuit)?;
        let mut noise_sources = Vec::new();
        let mut private_bjts = Vec::new();
        let mut correlated_noise_sources = Vec::new();
        let mut absolute_temperatures = HashMap::new();
        let mut bsim4_series_noise_conductances: HashMap<String, Value> = HashMap::new();

        // `.OPTIONS RSHUNT` is an authored physical resistor from every
        // electrical node to ground, not a numerical conditioning aid.  Its
        // independent Norton sources therefore belong in every analysis that
        // consumes this shared catalog.  Private DAE state rows are excluded
        // exactly as they are by the global-shunt matrix stamp; GMIN remains
        // absent because it is a solver aid rather than physical circuitry.
        let shunt_conductance =
            circuit.global_shunt_conductance() - circuit.large_signal_shunt_conductance;
        if shunt_conductance != 0.0 {
            if !shunt_conductance.is_finite() || shunt_conductance < 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "RSHUNT noise conductance must be finite and nonnegative, got {shunt_conductance:e} S"
                )));
            }
            let shunt_resistance = 1.0 / shunt_conductance;
            if !shunt_resistance.is_finite() || shunt_resistance <= 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "RSHUNT resistance is not representable for conductance {shunt_conductance:e} S"
                )));
            }
            let node_names = circuit.node_names_sorted();
            for node_index in 0..circuit.num_nodes() {
                if !circuit.has_global_shunt_at(node_index) {
                    continue;
                }
                let node = node_index + 1;
                let fallback_name;
                let node_name = if let Some(name) = node_names.get(node_index) {
                    name.as_str()
                } else {
                    fallback_name = format!("N{node}");
                    &fallback_name
                };
                noise_sources.push(
                    NoiseSource::thermal("RSHUNT".to_owned(), node, 0, shunt_resistance)
                        .with_identity(Self::global_shunt_noise_identity(node_name)),
                );
            }
        }

        noise_sources.extend(Self::converter_thermal_noise_sources(circuit)?);
        noise_sources.extend(Self::code_model_port_noise_sources(circuit, dc_solution)?);

        // The public noise temperature may differ from the operating-point
        // ambient. Only an explicit TEMP fixes the absolute noise temperature.
        let mut bsim_temperature = |sources: &mut [NoiseSource], offset: Option<Value>, temp| {
            if offset != Some(0.0) {
                for source in sources {
                    if let Some(offset) = offset {
                        source.temperature_offset = offset;
                    } else {
                        absolute_temperatures.insert(source.identity.clone(), temp);
                    }
                }
            }
        };
        for bsim3 in &circuit.bsim3v3.devices {
            let start = noise_sources.len();
            noise_sources.extend(Self::collect_bsim3v3_noise_sources(bsim3)?);
            bsim_temperature(
                &mut noise_sources[start..],
                bsim3.noise_temperature_offset,
                bsim3.core.model_temp.temp,
            );
        }

        for bsim4 in &circuit.bsim4v8.devices {
            let start = noise_sources.len();
            let (bsim4_sources, mut bsim4_correlated) = Self::collect_bsim4v8_noise_sources(bsim4)?;
            noise_sources.extend(bsim4_sources);
            for pair in &mut bsim4_correlated {
                if let Some(offset) = bsim4.noise_temperature_offset {
                    pair.temperature_offset = offset;
                } else {
                    pair.absolute_temperature = Some(bsim4.core.model_temp.temp);
                }
            }
            correlated_noise_sources.extend(bsim4_correlated);

            if bsim4.core.model.rds_mod == 1 {
                let (op, bias) = bsim4.noise_operating_point();
                if let Some((mut drain_g, mut source_g)) =
                    bsim4.external_rds_conductances(dc_solution)
                {
                    if bsim4.core.model.tnoi_mod == 1 && op.idovvds > 0.0 && op.esat_l != 0.0 {
                        let model = &bsim4.core.model;
                        let size = &bsim4.core.size;
                        let shape = (op.vgsteff / op.esat_l).powi(2);
                        let npart_beta = model.rnoia * (1.0 + shape * model.tnoia * size.leff);
                        let mut npart_theta = model.rnoib * (1.0 + shape * model.tnoib * size.leff);
                        if npart_theta > 0.9 {
                            npart_theta = 0.9;
                        }
                        if npart_theta > 0.9 * npart_beta {
                            npart_theta = 0.9 * npart_beta;
                        }

                        let adjusted = |g: Value| {
                            if g > 0.0 && g.is_finite() {
                                g * (1.0 + npart_theta * npart_theta * g / op.idovvds)
                            } else {
                                g
                            }
                        };
                        if bias.vds >= 0.0 {
                            source_g = adjusted(source_g);
                        } else {
                            drain_g = adjusted(drain_g);
                        }
                    }

                    let mult = bsim4.multiplier;
                    if !mult.is_finite() || mult < 0.0 {
                        return Err(SimulationError::Circuit(format!(
                            "Noise source '{}:RD' has invalid multiplicity {mult:e}",
                            bsim4.name
                        )));
                    }
                    if drain_g != 0.0 && mult != 0.0 {
                        let label = format!("{}:RD", bsim4.name);
                        let effective_g = Self::checked_noise_product(&label, drain_g, mult)?;
                        let resistance =
                            Self::noise_resistance_from_conductance(&label, effective_g)?
                                .ok_or_else(|| {
                                    SimulationError::Circuit(format!(
                                        "Noise source '{label}' unexpectedly has zero conductance"
                                    ))
                                })?;
                        noise_sources.push(
                            NoiseSource::thermal(
                                bsim4.name.clone(),
                                bsim4.node_drain,
                                bsim4.node_drain_external,
                                resistance,
                            )
                            .with_identity(
                                crate::analysis::NoiseSourceIdentity::mechanism(&bsim4.name, "RD"),
                            ),
                        );
                    }
                    if source_g != 0.0 && mult != 0.0 {
                        let label = format!("{}:RS", bsim4.name);
                        let effective_g = Self::checked_noise_product(&label, source_g, mult)?;
                        let resistance =
                            Self::noise_resistance_from_conductance(&label, effective_g)?
                                .ok_or_else(|| {
                                    SimulationError::Circuit(format!(
                                        "Noise source '{label}' unexpectedly has zero conductance"
                                    ))
                                })?;
                        noise_sources.push(
                            NoiseSource::thermal(
                                bsim4.name.clone(),
                                bsim4.node_source,
                                bsim4.node_source_external,
                                resistance,
                            )
                            .with_identity(
                                crate::analysis::NoiseSourceIdentity::mechanism(&bsim4.name, "RS"),
                            ),
                        );
                    }
                }
            } else if bsim4.core.model.tnoi_mod == 1 {
                let (op, bias) = bsim4.noise_operating_point();
                if op.idovvds > 0.0 && op.esat_l != 0.0 {
                    let model = &bsim4.core.model;
                    let size = &bsim4.core.size;
                    let inst = &bsim4.core.inst;
                    let shape = (op.vgsteff / op.esat_l).powi(2);
                    let npart_beta = model.rnoia * (1.0 + shape * model.tnoia * size.leff);
                    let mut npart_theta = model.rnoib * (1.0 + shape * model.tnoib * size.leff);
                    if npart_theta > 0.9 {
                        npart_theta = 0.9;
                    }
                    if npart_theta > 0.9 * npart_beta {
                        npart_theta = 0.9 * npart_beta;
                    }

                    let adjusted = |g: Value| {
                        if g > 0.0 && g.is_finite() {
                            g * (1.0 + npart_theta * npart_theta * g / op.idovvds)
                        } else {
                            g
                        }
                    };
                    let drain_g = if bias.vds < 0.0 {
                        adjusted(inst.drain_conductance)
                    } else {
                        inst.drain_conductance
                    };
                    let source_g = if bias.vds >= 0.0 {
                        adjusted(inst.source_conductance)
                    } else {
                        inst.source_conductance
                    };
                    let mult = bsim4.multiplier;
                    if !mult.is_finite() || mult < 0.0 {
                        return Err(SimulationError::Circuit(format!(
                            "Noise source '{}:RD' has invalid multiplicity {mult:e}",
                            bsim4.name
                        )));
                    }
                    if drain_g != 0.0 && mult != 0.0 {
                        let effective_g = Self::checked_noise_product(
                            &format!("{}:RD", bsim4.name),
                            drain_g,
                            mult,
                        )?;
                        bsim4_series_noise_conductances
                            .insert(format!("{}.__rd", bsim4.name), effective_g);
                    }
                    if source_g != 0.0 && mult != 0.0 {
                        let effective_g = Self::checked_noise_product(
                            &format!("{}:RS", bsim4.name),
                            source_g,
                            mult,
                        )?;
                        bsim4_series_noise_conductances
                            .insert(format!("{}.__rs", bsim4.name), effective_g);
                    }
                }
            }
            bsim_temperature(
                &mut noise_sources[start..],
                bsim4.noise_temperature_offset,
                bsim4.core.model_temp.temp,
            );
        }

        noise_sources.extend(Self::try_collect_veriloga_noise_sources(
            circuit,
            dc_solution,
        )?);

        // Builder-owned device series resistors are physical resistor
        // stamps, but Xyce exposes their noise under the parent MOS device as
        // their parent device mechanisms.  Build the ownership table from device
        // topology rather than inferring arbitrary user resistor names.
        let mut device_series_noise_owners = circuit
            .mosfets
            .devices
            .iter()
            .flat_map(|mos| {
                [
                    (
                        format!("{}.__rd", mos.name).to_ascii_lowercase(),
                        crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, "RD"),
                    ),
                    (
                        format!("{}.__rs", mos.name).to_ascii_lowercase(),
                        crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, "RS"),
                    ),
                ]
            })
            .collect::<HashMap<_, _>>();
        for mos in &circuit.bsim3v3.devices {
            device_series_noise_owners.extend([
                (
                    format!("{}.__rd", mos.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, "RD"),
                ),
                (
                    format!("{}.__rs", mos.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, "RS"),
                ),
            ]);
        }
        // BSIM4 externalizes the same two series resistances, and RGATEMOD=1
        // and 3 externalize the electrode gate resistance as a third one. They
        // are the device's own RD, RS and RG mechanisms wherever the builder
        // put the stamp, which is what keeps `DNO(M1)` a sum over the whole
        // card rather than a sum over whichever branches stayed internal.
        for mos in &circuit.bsim4v8.devices {
            device_series_noise_owners.extend([
                (
                    format!("{}.__rd", mos.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, "RD"),
                ),
                (
                    format!("{}.__rs", mos.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, "RS"),
                ),
                (
                    format!("{}.__rg", mos.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, "RG"),
                ),
            ]);
        }
        for bjt in circuit
            .bjts
            .devices
            .iter()
            .filter(|bjt| bjt.uses_legacy_gummel_poon())
        {
            device_series_noise_owners.extend([
                (
                    format!("{}.__rc", bjt.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&bjt.name, "RC"),
                ),
                (
                    format!("{}.__rb", bjt.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&bjt.name, "RB"),
                ),
                (
                    format!("{}.__re", bjt.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&bjt.name, "RE"),
                ),
            ]);
        }
        // A diode's externalized RS and its sidewall's RSW are the diode's
        // own thermal sources (dionoise.c's `_rs` and `_rsw`), not resistors
        // a user wrote.
        for diode in circuit
            .diodes
            .devices
            .iter()
            .filter(|diode| diode.split_sidewall_owner().is_none())
        {
            device_series_noise_owners.extend([
                (
                    format!("{}.__rs", diode.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&diode.name, "RS"),
                ),
                (
                    format!("{}.__rsw", diode.name).to_ascii_lowercase(),
                    crate::analysis::NoiseSourceIdentity::mechanism(&diode.name, "RSW"),
                ),
            ]);
        }

        // A transient snapshot owns its terminal voltages. Only a fresh
        // DC bias may recover a lost difference from the DC source rows.
        // Collect those rows once, on the first affected flicker law.
        let mut drops = None;
        let mut bias_voltage = |p, n| {
            let a = Self::noise_node_voltage(dc_solution, p);
            let b = Self::noise_node_voltage(dc_solution, n);
            if bias == NoiseBias::DcSweep && p != n && DcVoltageDrops::needs_resolution(a, b) {
                return drops
                    .get_or_insert_with(|| circuit.dc_voltage_drops(dc_solution))
                    .get(p, n)
                    .unwrap_or(a - b);
            }
            a - b
        };
        // Resistor thermal noise (4kT/R) and model-card flicker noise
        // (resnoise.c), both gated by the per-instance `noisy` switch.
        for (i, stamp) in circuit.resistors.stamps.iter().enumerate() {
            if !circuit.resistor_noise_enabled(i) {
                continue;
            }
            let name = circuit
                .resistors
                .names
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("R{}", i + 1));
            let conductance = bsim4_series_noise_conductances
                .get(&name)
                .copied()
                .unwrap_or_else(|| circuit.resistors.small_signal_conductance(i));
            // A large but finite physical resistance still has a representable
            // Johnson-Nyquist density.  Reject only states that cannot describe
            // a positive finite resistance; an arbitrary magnitude cutoff
            // silently deletes real noise from high-impedance circuits.
            let Some(resistance) = Self::noise_resistance_from_conductance(&name, conductance)?
            else {
                continue;
            };

            let owner = device_series_noise_owners.get(&name.to_ascii_lowercase());
            let mut source =
                NoiseSource::thermal(name.clone(), stamp.pp.row, stamp.nn.row, resistance);
            if let Some(identity) = owner {
                source.identity = identity.clone();
            }
            source.temperature_offset = circuit.resistors.noise_temperature_offset(i);
            if let Some(temperature) = circuit.resistor_absolute_noise_temperature(i) {
                absolute_temperatures.insert(source.identity.clone(), temperature);
            }
            noise_sources.push(source);

            if let Some(&Some(crate::circuit::ResistorFlickerNoise {
                coefficient,
                binary_scale,
                af,
                ef,
            })) = circuit.resistors.flicker.get(i)
                && coefficient != 0.0
            {
                let current = circuit
                    .resistors
                    .conductances
                    .get(i)
                    .copied()
                    .unwrap_or(0.0)
                    * bias_voltage(stamp.pp.row, stamp.nn.row);
                if current != 0.0 || af <= 0.0 {
                    // The flicker source belongs to whichever device owns the
                    // thermal stamp beside it, under the resistive family's FN.
                    // Naming it `r1:flicker` made it a device of its own, so a
                    // `DNO(R1)` sum silently left the model card's 1/f out of
                    // the total it was asked for.
                    let device = owner.map_or(name.as_str(), |identity| identity.device.as_str());
                    let mut source = NoiseSource::flicker_with_frequency_exponent(
                        device.to_string(),
                        stamp.pp.row,
                        stamp.nn.row,
                        coefficient,
                        af,
                        ef,
                        current,
                    )
                    .with_identity(
                        crate::analysis::NoiseSourceIdentity::mechanism(device, "FN"),
                    );
                    source.parameter_exponent = binary_scale;
                    noise_sources.push(source);
                }
            }
        }

        // The large-signal expression carries the bias current. AC=, when
        // present, selects the thermal conductance as for a scalar resistor.
        for (&index, resistor) in &circuit.behavioral_resistors {
            let control = resistor.law();
            let name = &control.name;
            if !resistor.noise.enabled || circuit.device_is_noiseless(name) {
                continue;
            }
            let np = control.node_pos;
            let nn = control.node_neg;
            if np == nn {
                continue;
            }
            let bias_conductance = || {
                let mut control = resistor
                    .conductance()
                    .map_err(SimulationError::Circuit)?
                    .clone();
                control.set_frequency(0.);
                control
                    .evaluate(dc_solution, circuit.small_signal_time)
                    .map_err(|error| SimulationError::Circuit(error.to_string()))
            };
            let mut thermal = if let Some(ac) = resistor.ac_resistance {
                NoiseSource::thermal(name.clone(), np, nn, ac)
            } else if control.is_frequency_dependent() {
                if bias == NoiseBias::Instantaneous {
                    return Err(SimulationError::Circuit(format!(
                        "Resistor '{name}' has a frequency-dependent resistance: specify AC= for thermal noise or NOISY=0"
                    )));
                }
                // A frequency-dependent R may have no value at zero Hz.
                // Fill its thermal parameter only at an actual sweep point.
                let mut source = NoiseSource::thermal(name.clone(), np, nn, Value::NAN);
                source.ac_resistor = Some(ResistorAcNoise::FrequencyDependent(index));
                source
            } else {
                let Some(r) = Self::noise_resistance_from_conductance(name, bias_conductance()?)?
                else {
                    continue;
                };
                NoiseSource::thermal(name.clone(), np, nn, r)
            };
            thermal.temperature_offset = resistor.noise.temperature_offset;
            if let Some(temperature) = resistor.noise.absolute_temperature {
                absolute_temperatures.insert(thermal.identity.clone(), temperature);
            }
            noise_sources.push(thermal);
            if let Some(flicker) = resistor.noise.flicker
                && flicker.coefficient != 0.
            {
                let current = bias_conductance()? * bias_voltage(np, nn);
                if current != 0. || flicker.af <= 0. {
                    let mut source = NoiseSource::flicker_with_frequency_exponent(
                        name.clone(),
                        np,
                        nn,
                        flicker.coefficient,
                        flicker.af,
                        flicker.ef,
                        current,
                    )
                    .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(name, "FN"));
                    source.parameter_exponent = flicker.binary_scale;
                    noise_sources.push(source);
                }
            }
        }

        // Thermal and flicker fluctuations share the same AC branch equation.
        // Flicker uses the retained DC current, even with an AC override.
        for i in 0..circuit.resistor_branches.len() {
            if !circuit.branch_resistor_noise_enabled(i) {
                continue;
            }
            let name = &circuit.resistor_branches.names[i];
            let resistance = circuit.resistor_branches.small_signal_resistances[i];
            if !resistance.is_finite() || resistance < 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "Noise source '{name}' branch-form resistance must be finite and nonnegative, got {resistance:e} ohm"
                )));
            }
            // An ideal zero-ohm branch has zero Thevenin voltage-noise power;
            // a parallel Norton source only circulates through the constraint
            // and cannot perturb any terminal voltage, so it is omitted.
            if resistance == 0.0 {
                continue;
            }
            let np = circuit.resistor_branches.node_pos[i];
            let nn = circuit.resistor_branches.node_neg[i];
            let ordinal = circuit.resistor_branches.branch_indices[i];
            let row = circuit
                .num_nodes()
                .checked_add(ordinal)
                .filter(|&row| ordinal > 0 && row <= dc_solution.len())
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Noise source '{name}' has invalid branch ordinal {ordinal}"
                    ))
                })?;
            let mut source = NoiseSource::thermal(name.clone(), np, nn, resistance);
            source.ac_resistor = Some(ResistorAcNoise::Series(row, resistance));
            let source_temperature = circuit.resistor_branches.noise_temperature(i, 0.0);
            if let Some(temperature) = circuit.resistor_branches.absolute_noise_temperatures[i] {
                absolute_temperatures.insert(source.identity.clone(), temperature);
            } else {
                source.temperature_offset = source_temperature;
            }
            noise_sources.push(source);

            if let Some(crate::circuit::ResistorFlickerNoise {
                coefficient,
                binary_scale,
                af,
                ef,
            }) = circuit.resistor_branches.flicker[i]
                && coefficient != 0.0
            {
                let current = dc_solution[row - 1];
                if !current.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "Noise source '{name}:FN' branch current is non-finite ({current:e})"
                    )));
                }
                if current != 0.0 || af <= 0.0 {
                    let mut source = NoiseSource::flicker_with_frequency_exponent(
                        name.clone(),
                        np,
                        nn,
                        coefficient,
                        af,
                        ef,
                        current,
                    )
                    .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(name, "FN"));
                    source.ac_resistor = Some(ResistorAcNoise::Series(row, resistance));
                    source.parameter_exponent = binary_scale;
                    noise_sources.push(source);
                }
            }
        }

        noise_sources.extend(Self::switch_thermal_noise_sources(circuit, dc_solution)?);

        // Diode shot noise (2qI) and KF flicker, both across the junction
        // (the builder externalizes RS onto an internal anode node, so
        // node_anode is the junction side and the series resistance already
        // contributes thermal noise through the resistor walk above —
        // dionoise.c's source set exactly). Flicker follows dionoise.c:
        // m·KF·max(|Id/m|, 1e-38)^AF / f.
        // A split RSW sidewall is its owner's sidewall shot and flicker
        // source (dionoise.c's `_idsw`/`_1overfsw`), not a device of its own.
        for diode in &circuit.diodes.devices {
            if diode.is_noiseless() {
                continue;
            }
            let (device, shot, flicker) = match diode.split_sidewall_owner() {
                Some(owner) => (owner, "IDSW", "FNSW"),
                None => (diode.name.as_str(), "ID", "FN"),
            };
            let vd = diode.voltage_at(
                Self::noise_node_voltage(dc_solution, diode.node_anode),
                Self::noise_node_voltage(dc_solution, diode.node_cathode),
            );
            let id = diode.current(vd);
            let factor = diode.series_noise_factor();
            if id != 0.0 {
                noise_sources.push(
                    NoiseSource::shot(
                        device.to_string(),
                        diode.node_anode,
                        diode.node_cathode,
                        id * factor,
                    )
                    .with_identity(
                        crate::analysis::NoiseSourceIdentity::mechanism(device, shot),
                    ),
                );
            }
            if let Some((kf, af)) = diode.flicker_noise_coefficients() {
                noise_sources.push(Self::semiconductor_flicker_source(
                    NoiseSource::flicker_with_frequency_exponent(
                        device.to_string(),
                        diode.node_anode,
                        diode.node_cathode,
                        kf * factor,
                        af,
                        1.0,
                        id,
                    )
                    .with_identity(
                        crate::analysis::NoiseSourceIdentity::mechanism(device, flicker),
                    ),
                    diode.multiplicity,
                )?);
            }
        }

        for (bjt_index, bjt) in circuit.bjts.devices.iter().enumerate() {
            let offset = dc_solution
                .len()
                .checked_add(
                    private_bjts
                        .len()
                        .checked_mul(crate::device::semiconductor::BJT_INTERNAL_STATE_DIM)
                        .ok_or_else(|| {
                            SimulationError::Circuit("BJT noise node count overflow".into())
                        })?,
                )
                .ok_or_else(|| SimulationError::Circuit("BJT noise node count overflow".into()))?;
            if Self::append_bjt_noise_sources(
                bjt,
                dc_solution,
                bjt_snapshots.get(bjt_index).and_then(Option::as_ref),
                offset,
                &mut noise_sources,
                &mut absolute_temperatures,
            )? {
                private_bjts.push(bjt_index);
            }
        }

        // MOS channel thermal noise and 1/f noise. Both are mechanisms of the
        // card rather than devices of their own, whatever level selected this
        // evaluator: a level outside 1..=3 used to name its channel source
        // `m1:thermal`, which no `DNO(M1)` can resolve and which no
        // whole-device sum can reach.
        for mos in &circuit.mosfets.devices {
            Self::append_classic_mos_noise_sources(
                mos,
                mos_noise_model,
                &mut noise_sources,
                &mut absolute_temperatures,
            )?;
        }

        // JFET channel thermal noise, gate shot noise, and flicker noise. Each
        // is a mechanism of J1 rather than a device of its own: `j1:thermal`
        // as the device is what a `DNO(J1)` probe cannot resolve, and what
        // leaves the whole-device query nothing to sum over. The names are the
        // ones the MOS ports already export for the same physical branches.
        for jfet in &circuit.jfets {
            let vd = Self::noise_node_voltage(dc_solution, jfet.drain);
            let vg = Self::noise_node_voltage(dc_solution, jfet.gate);
            let vs = Self::noise_node_voltage(dc_solution, jfet.source);
            let vgs = vg - vs;
            let vds = vd - vs;
            let vgd = vg - vd;
            let temp = jfet.analysis_temperature();
            let (ids, gm, _) = jfet.calculate(vgs, vds, temp);
            if gm != 0.0 {
                let label = format!("{}:ID", jfet.name);
                let conductance = Self::checked_noise_product(&label, 2.0 / 3.0, gm.abs())?;
                let resistance = Self::noise_resistance_from_conductance(&label, conductance)?
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Noise source '{label}' unexpectedly has zero conductance"
                        ))
                    })?;
                let mut source =
                    NoiseSource::thermal(jfet.name.clone(), jfet.drain, jfet.source, resistance)
                        .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                            &jfet.name, "ID",
                        ));
                source.temperature_offset = jfet.noise_dtemp;
                if let Some(temperature) = jfet.noise_absolute_temperature() {
                    absolute_temperatures.insert(source.identity.clone(), temperature);
                }
                noise_sources.push(source);
            }

            // Gate shot noise is a deliberate deviation from both references:
            // ngspice's `jfet/jfetnoi.c` and `jfet2/jfet2noi.c` give a JFET
            // only RD, RS, channel and flicker noise, and Xyce's JFET has no
            // noise at all. The gate is a junction, though, and its diffusion
            // and generation current crosses a barrier and carries full shot
            // noise 2q|I_G| (van der Ziel; the input current noise
            // sqrt(2q·I_G) JFET-input amplifiers specify) exactly as the diode
            // and bipolar junctions here do, so every dialect keeps it. Only
            // the junction current counts: the GMIN shunt the solver lays
            // across each junction carries none.
            let (igs, igd) = jfet.gate_shot_noise_currents(vgs, vgd, temp);
            if igs != 0.0 {
                noise_sources.push(
                    NoiseSource::shot(jfet.name.clone(), jfet.gate, jfet.source, igs)
                        .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                            &jfet.name, "IGS",
                        )),
                );
            }
            if igd != 0.0 {
                noise_sources.push(
                    NoiseSource::shot(jfet.name.clone(), jfet.gate, jfet.drain, igd).with_identity(
                        crate::analysis::NoiseSourceIdentity::mechanism(&jfet.name, "IGD"),
                    ),
                );
            }

            // jfetnoi.c uses the drain terminal current (channel minus gate-drain
            // leakage), per instance, with an explicit M factor.
            // EF retains the native frequency-exponent extension (default 1).
            if let Some((kf, af, ef)) = jfet.flicker_noise_coefficients() {
                noise_sources.push(Self::semiconductor_flicker_source(
                    NoiseSource::flicker_with_frequency_exponent(
                        jfet.name.clone(),
                        jfet.drain,
                        jfet.source,
                        kf,
                        af,
                        ef,
                        ids - igd,
                    )
                    .with_identity(
                        crate::analysis::NoiseSourceIdentity::mechanism(&jfet.name, "FN"),
                    ),
                    jfet.m,
                )?);
            }
        }

        // VDMOS: thermal noise of the series drain and source resistors,
        // 2/3·|gm| channel thermal noise and KF·|Id|^AF/(f·Cox²) flicker
        // across the channel, as ngspice's `vdmos/vdmosnoi.c` gives them.
        // A VDMOS card has no oxide, so ngspice fixes Cox at a 100 nm oxide
        // (`vdmos/vdmosset.c:233`) and uses the combined drain current.
        // LTspice and QSPICE sum independent channels instead, so the
        // default evaluates M·|Id/M|^AF. Xyce's VDMOS exports no noise.
        // Its LEVEL=18 card carries ngspice's resistor and channel sources.
        // The series gate resistor RG is thermal noise too: QSPICE and
        // LTspice both list it (`onoise_m1.rg`, `v(M1.rg)`, each 1.0177e-7
        // V/√Hz at the drain of an RG = 100 Ω common-source stage at 1 kHz).
        // So is the body diode's RB: QSPICE's `rs` entry for M1's diode and
        // LTspice's `v(M1.rb)` both read 1.32002e-11 V/√Hz at 100 MHz on an
        // RB = 50 mΩ card, where the stage's whole output is 4.10502e-10.
        // `vdmosnoi.c` leaves both out. The RDS leakage path has no separate
        // thermal source in either LTspice or QSPICE, even with explicit RDS.
        // The body diode's shot noise, 2q·|I|, is QSPICE's alone.
        for vdmos in &circuit.vdmoses.devices {
            Self::append_vdmos_noise_sources(
                vdmos,
                dc_solution,
                &mut noise_sources,
                &mut absolute_temperatures,
            )?;
        }

        // A ranked contributor row is named after the mechanism its source
        // carries, and a frontend persists that name verbatim, so a source
        // whose mechanism falls outside the persistable shape writes a result
        // its own reader refuses. Nothing here can produce one — the fixed
        // mechanisms are literals and the generated ones are composed by the
        // Verilog-A code generator out of sanitized identifiers — and this is
        // what holds that true as emitters are added.
        debug_assert!(
            noise_sources.iter().all(|source| {
                source
                    .identity
                    .mechanism
                    .as_deref()
                    .is_none_or(crate::analysis::is_persistable_noise_mechanism)
            }),
            "a noise source names a mechanism no result can be written with"
        );

        // A device built from a `noiseless` model card contributes nothing.
        if !circuit.noiseless_devices.is_empty() {
            noise_sources.retain(|source| !circuit.device_is_noiseless(&source.identity.device));
            correlated_noise_sources
                .retain(|pair| !circuit.device_is_noiseless(&pair.identity.device));
        }
        let elementary_absolute_temperatures = noise_sources
            .iter()
            .map(|source| absolute_temperatures.get(&source.identity).copied())
            .collect();
        Ok(CollectedNoiseSources {
            elementary: noise_sources,
            elementary_absolute_temperatures,
            correlated: correlated_noise_sources,
            private_bjts,
        })
    }

    /// Run noise analysis
    ///
    /// Computes thermal, shot, and flicker noise at each frequency point.
    /// Sensed resistor currents include the device's intrinsic thermal and
    /// flicker fluctuations, as measured by an ideal series ammeter.
    pub fn run_noise(
        &self,
        netlist: &Netlist,
        output_node: usize,
        frequencies: &[Value],
        temperature: Value,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        self.run_noise_with_abort(netlist, output_node, frequencies, temperature, &NoAbort)
    }

    /// Run single-ended noise analysis with cooperative cancellation.
    pub fn run_noise_with_abort(
        &self,
        netlist: &Netlist,
        output_node: usize,
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        self.run_noise_ports_with_abort(netlist, output_node, None, frequencies, temperature, abort)
    }

    /// Run noise analysis with optional differential output reference and
    /// explicit input source for input-referred normalization.
    pub fn run_noise_with_input_source(
        &self,
        netlist: &Netlist,
        output_pos: usize,
        output_neg: Option<usize>,
        input_source: &str,
        frequencies: &[Value],
        temperature: Value,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        self.run_noise_with_input_source_and_abort(
            netlist,
            output_pos,
            output_neg,
            input_source,
            frequencies,
            temperature,
            &NoAbort,
        )
    }

    /// Run input-referred noise analysis with cooperative cancellation.
    #[allow(clippy::too_many_arguments)]
    pub fn run_noise_with_input_source_and_abort(
        &self,
        netlist: &Netlist,
        output_pos: usize,
        output_neg: Option<usize>,
        input_source: &str,
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        self.run_noise_internal(
            netlist,
            NoiseOutputPort::NodeIds {
                positive: output_pos,
                negative: output_neg,
            },
            Some(input_source),
            frequencies,
            temperature,
            NoiseRetention::Detailed,
            abort,
        )
    }

    /// Run differential noise analysis with cooperative cancellation.
    ///
    /// The measured output noise is based on:
    /// - `V(output_pos)` when `output_neg` is `None`
    /// - `V(output_pos) - V(output_neg)` when `output_neg` is provided
    pub fn run_noise_ports_with_abort(
        &self,
        netlist: &Netlist,
        output_pos: usize,
        output_neg: Option<usize>,
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        self.run_noise_internal(
            netlist,
            NoiseOutputPort::NodeIds {
                positive: output_pos,
                negative: output_neg,
            },
            None,
            frequencies,
            temperature,
            NoiseRetention::Detailed,
            abort,
        )
    }

    /// Run input-referred noise analysis using case-insensitive SPICE node
    /// names. Ground aliases resolve to node zero. The circuit is built only
    /// once; name resolution and analysis use the same canonical topology.
    /// The default gain is measured with a unit excitation at the selected
    /// source alone. NoiseReference::AcOutput uses all authored AC drives.
    /// Both modes retain ordinary AC voltages and branch currents.
    #[allow(clippy::too_many_arguments)]
    pub fn run_noise_named_with_input_source_and_abort(
        &self,
        netlist: &Netlist,
        output_pos: &str,
        output_neg: Option<&str>,
        input_source: &str,
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        self.run_noise_internal(
            netlist,
            NoiseOutputPort::NodeNames {
                positive: output_pos,
                negative: output_neg,
            },
            Some(input_source),
            frequencies,
            temperature,
            NoiseRetention::Detailed,
            abort,
        )
    }

    /// Compute only the output and input-referred spectra and gain.
    /// Per-source values are validated, then discarded without allocating
    /// contributions. AC traces and the contribution catalog are empty.
    /// For the integrated RAW plot use
    /// [Self::run_noise_totals_named_with_input_source_and_abort].
    #[allow(clippy::too_many_arguments)]
    pub fn run_noise_spectra_named_with_input_source_and_abort(
        &self,
        netlist: &Netlist,
        output_pos: &str,
        output_neg: Option<&str>,
        input_source: &str,
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        self.run_noise_internal(
            netlist,
            NoiseOutputPort::NodeNames {
                positive: output_pos,
                negative: output_neg,
            },
            Some(input_source),
            frequencies,
            temperature,
            NoiseRetention::Spectra,
            abort,
        )
    }

    /// Solve the same named sweep as [Self::run_noise_named_with_input_source_and_abort],
    /// keeping only the two spectra, transfer gain and rawfile band totals.
    /// This opt-in mode processes points in order and retains at most two
    /// frequencies' contributions, even when the parallel solver is enabled.
    #[allow(clippy::too_many_arguments)]
    pub fn run_noise_totals_named_with_input_source_and_abort(
        &self,
        netlist: &Netlist,
        output_pos: &str,
        output_neg: Option<&str>,
        input_source: &str,
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<NoiseTotals, SimulationError> {
        let mut band = SpiceNoiseBand::default();
        let mut points = self.run_noise_internal(
            netlist,
            NoiseOutputPort::NodeNames {
                positive: output_pos,
                negative: output_neg,
            },
            Some(input_source),
            frequencies,
            temperature,
            NoiseRetention::Totals(&mut band),
            abort,
        )?;
        if let Some(last) = points.last_mut() {
            last.contributions = Vec::new();
        }
        Ok(NoiseTotals {
            spice_band_totals: band.totals(&points),
            points,
        })
    }

    /// Run named-node input-referred noise as
    /// [`Self::run_noise_named_with_input_source_and_abort`] does, with the
    /// `device:param` values a `.PRINT DC` card reads at the analysis's own
    /// bias point. A Xyce `.PRINT NOISE` card prints them on every row; no
    /// second operating point is solved for them.
    #[allow(clippy::too_many_arguments)]
    pub fn run_noise_named_reporting_operating_point_with_abort(
        &self,
        netlist: &Netlist,
        output_pos: &str,
        output_neg: Option<&str>,
        input_source: &str,
        frequencies: &[Value],
        temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<NoiseSweepWithBias, SimulationError> {
        let mut operating_point = Vec::new();
        let results = self.run_noise_internal(
            netlist,
            NoiseOutputPort::NodeNames {
                positive: output_pos,
                negative: output_neg,
            },
            Some(input_source),
            frequencies,
            temperature,
            NoiseRetention::WithBias(&mut operating_point),
            abort,
        )?;
        Ok((results, operating_point))
    }

    /// Execute a Xyce-style table-driven noise sweep. Every `.DATA` row is
    /// applied atomically to a freshly resolved netlist, and rows are solved
    /// in authored order at their literal `FREQ` or `HERTZ` value.
    #[allow(clippy::too_many_arguments)]
    pub fn run_noise_data_named_with_input_source_and_abort(
        &self,
        netlist: &Netlist,
        output_pos: &str,
        output_neg: Option<&str>,
        input_source: &str,
        table_name: &str,
        default_temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Netlist>, Vec<NoiseResult>), SimulationError> {
        let (rows, result) = self.run_noise_data_impl(
            netlist,
            output_pos,
            output_neg,
            input_source,
            table_name,
            default_temperature,
            true,
            abort,
        )?;
        Ok((rows, result.points))
    }

    /// Execute table-driven noise with compact, typed coordinates for each row.
    /// A `TEMP` coordinate selects the row's physical temperature. Otherwise a
    /// resolved caller retains its run temperature; an unresolved caller uses
    /// the row's options, falling back to the Kelvin argument. Circuit equations
    /// and noise densities use that same selected temperature.
    #[allow(clippy::too_many_arguments)]
    pub fn run_noise_table_named_with_input_source_and_abort(
        &self,
        netlist: &Netlist,
        output_pos: &str,
        output_neg: Option<&str>,
        input_source: &str,
        table_name: &str,
        default_temperature: Value,
        abort: &dyn AbortSignal,
    ) -> Result<FrequencyDataResult<NoiseResult>, SimulationError> {
        self.run_noise_data_impl(
            netlist,
            output_pos,
            output_neg,
            input_source,
            table_name,
            default_temperature,
            false,
            abort,
        )
        .map(|(_, result)| result)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_noise_data_impl(
        &self,
        netlist: &Netlist,
        output_pos: &str,
        output_neg: Option<&str>,
        input_source: &str,
        table_name: &str,
        default_temperature: Value,
        retain_netlists: bool,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Netlist>, FrequencyDataResult<NoiseResult>), SimulationError> {
        self.run_frequency_data(
            netlist,
            table_name,
            FrequencyDataOptions {
                analysis: ".NOISE",
                positive_frequency: true,
                retain_netlists,
                default_temperature: Some(default_temperature),
            },
            abort,
            |engine, row, frequency, abort| {
                engine.run_noise_named_with_input_source_and_abort(
                    row,
                    output_pos,
                    output_neg,
                    input_source,
                    &[frequency],
                    engine.config().temperature,
                    abort,
                )
            },
            NoiseResult::retained_value_count,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_noise_internal(
        &self,
        netlist: &Netlist,
        output_port: NoiseOutputPort<'_>,
        input_source: Option<&str>,
        frequencies: &[Value],
        temperature: Value,
        retention: NoiseRetention<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<NoiseResult>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if frequencies.is_empty() {
            return Err(SimulationError::Circuit(
                "Noise analysis requires at least one frequency".to_string(),
            ));
        }
        if let Some(frequency) = frequencies
            .iter()
            .find(|frequency| !frequency.is_finite() || **frequency <= 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "Noise frequencies must be finite and strictly positive, got {frequency}"
            )));
        }
        if !temperature.is_finite() || temperature <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Noise temperature must be finite and strictly positive, got {temperature}"
            )));
        }
        let engine = self.resolved_for_netlist(netlist);
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        circuit.resistors.validate_ac_overrides()?;
        Self::ensure_device_noise_implemented(&circuit, super::CapabilityAnalysis::Noise)?;
        let resolve_node = |name: &str| {
            circuit.get_node_by_name(name.trim()).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Noise output node '{}' was not found",
                    name.trim()
                ))
            })
        };
        let (output_pos, output_neg) = match output_port {
            NoiseOutputPort::NodeIds { positive, negative } => (positive, negative),
            NoiseOutputPort::NodeNames { positive, negative } => (
                resolve_node(positive)?,
                negative.map(resolve_node).transpose()?,
            ),
        };
        Self::warn_noiseless_code_models(&circuit, "Noise analysis");
        // Bias-dependent noise is evaluated at the held equilibrium.
        let super::small_signal_bias::SmallSignalBias {
            mut circuit,
            mut matrix,
            bias: dc_solution,
        } = engine
            .prepare_small_signal_bias(
                netlist,
                Some(circuit),
                super::CapabilityAnalysis::Noise,
                3,
                super::small_signal_bias::BiasSource::OperatingPoint,
                abort,
            )?
            .with_ac_capacitor_currents(&engine, frequencies, abort)?;
        let spectra_only = matches!(retention, NoiseRetention::Spectra);
        let mut band = match retention {
            NoiseRetention::Detailed | NoiseRetention::Spectra => None,
            NoiseRetention::WithBias(report) => {
                *report =
                    Self::operating_point_device_parameters(netlist, &mut circuit, &dc_solution)?;
                None
            }
            NoiseRetention::Totals(band) => Some(band),
        };
        let integrate = band.is_some();
        let totals_only = spectra_only || integrate;
        engine.prepare_conductances(&mut circuit, ConductanceReader::Noise)?;
        let CollectedNoiseSources {
            elementary: noise_sources,
            elementary_absolute_temperatures,
            correlated: correlated_noise_sources,
            private_bjts,
        } = Self::collect_noise_schedule(
            &circuit,
            &dc_solution,
            engine.config.mos_noise_model,
            &[],
            engine.noise_sweep_bias(),
        )?;
        #[cfg(behavioral_kernels)]
        let noise_sources = {
            let mut sources = noise_sources;
            engine.install_noise_kernels(&mut sources)?;
            sources
        };
        // A lifecycle guard may expose a Verilog-A mechanism only when the
        // public sweep reaches final_step. Probe that transactional state once
        // up front so every result publishes one activation-independent
        // catalog. Reuse the same merged source schedule at the final point;
        // this preserves base-source order, appends genuinely final-only
        // identities deterministically, and retains the selected physical
        // constants without accepting speculative model state.
        let final_veriloga_noise_sources = Self::try_probe_final_veriloga_noise_sources(
            &circuit,
            &dc_solution,
            &noise_sources,
            &elementary_absolute_temperatures,
        )?;
        let line_sources = Self::line_noise_sources(&circuit, false)?;
        let unique_catalog: Arc<[NoiseSourceIdentity]> = if totals_only {
            let count = frequencies
                .len()
                .saturating_mul(NoiseResult::SCALARS_PER_POINT);
            engine.ensure_result_values(count.saturating_add(if integrate { 2 } else { 0 }))?;
            Arc::default()
        } else {
            let process_catalog = Self::veriloga_noise_process_catalog(&circuit);
            let maximum_elementary_sources = final_veriloga_noise_sources
                .as_ref()
                .map_or(noise_sources.len(), |sources| {
                    noise_sources.len().max(sources.0.len())
                })
                .saturating_add(process_catalog.len());
            engine.ensure_result_shape(
                frequencies.len(),
                circuit
                    .ac_output_size()
                    .saturating_mul(2)
                    .saturating_add(NoiseResult::SCALARS_PER_POINT)
                    .saturating_add(
                        maximum_elementary_sources
                            .saturating_add(correlated_noise_sources.len())
                            .saturating_add(line_sources.len())
                            .saturating_add(circuit.nports.len())
                            .saturating_mul(3),
                    ),
            )?;
            let mut contribution_catalog = noise_sources
                .iter()
                .map(|source| source.identity.clone())
                .collect::<Vec<_>>();
            contribution_catalog.extend(
                correlated_noise_sources
                    .iter()
                    .map(|source| source.identity.clone()),
            );
            if let Some((final_sources, _)) = &final_veriloga_noise_sources {
                contribution_catalog
                    .extend(final_sources.iter().map(|source| source.identity.clone()));
            }
            contribution_catalog.extend(process_catalog);
            contribution_catalog.extend(line_sources.iter().map(|(id, _)| id.clone()));
            contribution_catalog.extend(
                circuit
                    .nports
                    .iter()
                    .filter(|port| !matches!(port.noise, crate::device::nport::NPortNoise::Off))
                    .map(|port| NoiseSourceIdentity::device(port.name.clone())),
            );
            for mos in &circuit.mosfets.devices {
                contribution_catalog.extend(["RD", "RS", "ID", "FN"].map(|mechanism| {
                    crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, mechanism)
                }));
            }
            for mos in &circuit.bsim3v3.devices {
                contribution_catalog.extend(["RD", "RS", "ID", "FN"].map(|mechanism| {
                    crate::analysis::NoiseSourceIdentity::mechanism(&mos.name, mechanism)
                }));
            }
            for bjt in circuit
                .bjts
                .devices
                .iter()
                .filter(|bjt| bjt.uses_legacy_gummel_poon())
            {
                contribution_catalog.extend(["RC", "RB", "RE", "IC", "IB", "FN"].map(
                    |mechanism| {
                        crate::analysis::NoiseSourceIdentity::mechanism(&bjt.name, mechanism)
                    },
                ));
            }
            unique_noise_catalog(contribution_catalog).into()
        };
        let mechanisms_unavailable: Arc<[String]> =
            Self::generated_noise_schedules_missing(&circuit).into();

        let num_nodes = circuit.num_nodes();
        let size = circuit.matrix_size();
        let (node_names, branch_names): (Arc<[String]>, Arc<[String]>) = if totals_only {
            Default::default()
        } else {
            (
                circuit.node_names_sorted().into(),
                circuit.ac_branch_names().into(),
            )
        };

        if output_pos > num_nodes {
            return Err(SimulationError::Circuit(format!(
                "Invalid node for noise analysis: output_pos={} (max={})",
                output_pos, num_nodes
            )));
        }
        if let Some(node) = output_neg {
            if node > num_nodes {
                return Err(SimulationError::Circuit(format!(
                    "Invalid node for noise analysis: output_neg={} (max={})",
                    node, num_nodes
                )));
            }
            if node == output_pos {
                return Err(SimulationError::Circuit(
                    "Invalid noise output port: output_pos and output_neg cannot be the same"
                        .to_string(),
                ));
            }
        }

        let input_reference = input_source
            .map(|name| NoiseInputReference::resolve(&circuit, name))
            .transpose()?;
        let input_quantity = input_reference.as_ref().map(|input| input.quantity);
        let has_input_source = input_reference.is_some();

        // The observed AC phasors are independent of noise normalization.
        let ac_excitation_rhs = Self::build_ac_excitation_rhs(&circuit);
        #[cfg(feature = "veriloga")]
        let drives = super::ac::AcDriveSweep::new(
            &circuit,
            if engine.small_signal_state.is_some() {
                super::ac::AcDriveBias::NoiseTransient
            } else {
                super::ac::AcDriveBias::NoiseEquilibrium
            },
        );
        let noise_reference = engine.config.noise_reference;
        let gain_squared_floor = engine.config.resolved_noise_gain_squared_floor();

        // Solve one frequency using caller-owned workspaces. Keeping every
        // mutable cache/work vector explicit lets the sequential path reuse a
        // single set and the parallel path reuse one set per contiguous
        // worker chunk, with no per-point allocation or synchronization.
        let solve_at_frequency = |circuit: &mut CircuitData,
                                  ac_matrix: &mut rspice_matrix::ComplexMatrix,
                                  rhs: &mut Vec<Complex64>,
                                  ac_solution: &mut Vec<Complex64>,
                                  transfer_solution: &mut Vec<Complex64>,
                                  direct: &mut DirectTransfer,
                                  freq: Value,
                                  final_step: bool|
         -> Result<NoiseResult, SimulationError> {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let point = super::ac::SmallSignalFrequency::from_hz(freq);
            circuit.refuse_translated_transfers_at(point.omega)?;
            circuit
                .prepare_veriloga_frequency_analysis_point(3, final_step)
                .map_err(SimulationError::Circuit)?;
            circuit
                .prepare_behavioral_small_signal_at_frequency(&dc_solution, freq)
                .map_err(SimulationError::Circuit)?;
            Self::try_fill_small_signal_matrix_with_vbic_delay_mode(
                circuit,
                ac_matrix,
                &dc_solution,
                point,
                super::ac::SmallSignalAnalysisKind::Noise,
                true,
                true,
            )?;

            // Noise schedules are normally invariant over the sweep and are
            // captured once above. The final public frequency is the one
            // exception: final_step may update model state used by a noise
            // expression, so use the schedule probed transactionally against
            // the same accepted initial state and final lifecycle flag. Both
            // that probe and matrix assembly operate on private clones; no
            // post-sweep consumer exists, so final-point state is deliberately
            // not accepted.
            let final_noise_sources = if final_step {
                final_veriloga_noise_sources.as_ref()
            } else {
                None
            };
            let point_noise_sources = final_noise_sources
                .map_or(noise_sources.as_slice(), |sources| sources.0.as_slice());
            let point_noise_temperatures = final_noise_sources
                .map_or(elementary_absolute_temperatures.as_slice(), |sources| {
                    sources.1.as_slice()
                });
            let point_correlated_noise_sources = correlated_noise_sources.as_slice();
            // Every grouped Verilog-A process, mixed modules' included, from
            // the one collector transient noise also draws from.
            #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
            let point_processes = collect_noise_processes(circuit, &dc_solution, freq)?;

            let excitation = ac_excitation_rhs.as_slice();
            #[cfg(feature = "veriloga")]
            let excitation = if let Some(drives) = &drives {
                // This workspace is reset before the adjoint solve. No
                // coherent drive enters a noise source or unit transfer.
                rhs.copy_from_slice(excitation);
                drives.fill(circuit, &dc_solution, freq, final_step, rhs)?;
                rhs.as_slice()
            } else {
                excitation
            };
            ac_matrix
                .solve_into(excitation, ac_solution)
                .map_err(SimulationError::Solver)?;
            direct.begin_point();
            let output = [output_pos, output_neg.unwrap_or(0)];
            // Read the actual drive before the adjoint reuses the RHS.
            let driven = (has_input_source
                && noise_reference == crate::config::NoiseReference::AcOutput)
                .then(|| {
                    direct
                        .projection
                        .read(ac_matrix, circuit, output, ac_solution, excitation)
                });
            let currents = if totals_only {
                Vec::new()
            } else {
                super::transfer::ac_branch_currents(
                    circuit,
                    ac_matrix,
                    ac_solution,
                    excitation,
                    point.omega,
                )
            };

            let mut total_noise_v2_hz = 0.0;
            let mut total_noise_compensation = 0.0;
            let mut contributions = if spectra_only {
                Vec::new()
            } else {
                Vec::with_capacity(point_noise_sources.len() + point_correlated_noise_sources.len())
            };
            // Adjoint noise analysis reduces one linear solve per noise
            // source to one transpose solve per output/frequency:
            // c^T A^-1 b = (A^-T c)^T b. This is exact for complex AC
            // matrices (transpose, not conjugate transpose).
            rhs.fill(Complex64::new(0.0, 0.0));
            if output_pos > 0 && output_pos <= num_nodes {
                rhs[output_pos - 1] += Complex64::new(1.0, 0.0);
            }
            if let Some(node) = output_neg
                && node > 0
                && node <= num_nodes
            {
                rhs[node - 1] -= Complex64::new(1.0, 0.0);
            }
            direct.projection.solve_adjoint(
                ac_matrix,
                circuit,
                output,
                rhs,
                transfer_solution,
                || {
                    if abort.is_aborted() {
                        Err(SimulationError::Aborted)
                    } else {
                        Ok(())
                    }
                },
            )?;

            let input_gain = if let Some(input) = &input_reference {
                let gain = if let Some(gain) = driven {
                    gain
                } else {
                    input.gain(transfer_solution, |rows| {
                        direct.solve(
                            ac_matrix,
                            circuit,
                            transfer_solution,
                            (rows, 1.),
                            output,
                            || Ok(()),
                        )
                    })?
                };
                Self::noise_gain(
                    gain,
                    input_source.unwrap_or("<unknown>"),
                    freq,
                    gain_squared_floor,
                )?
            } else {
                NoiseGain::UNIT
            };

            for &index in &private_bjts {
                let recovered = Self::bjt_noise_adjoint(
                    &circuit.bjts.devices[index],
                    &dc_solution,
                    Complex64::new(0.0, point.omega),
                    &transfer_solution[..dc_solution.len()],
                )?;
                transfer_solution.extend_from_slice(&recovered);
            }

            let response = |circuit: &CircuitData, positive: usize, negative: usize| {
                Self::norton_noise_transfer(
                    transfer_solution,
                    num_nodes,
                    positive,
                    negative,
                    |pair| direct.recovered(ac_matrix, circuit, transfer_solution, pair, 1.),
                )
            };

            // Ordinarily refer the compensated output total once. If an
            // individual output loses precision, start summing the referred
            // powers at that point, including everything already seen.
            let mut input_sum = None;
            let mut add = |density: NoiseDensity| -> Result<(), SimulationError> {
                if input_sum.is_none()
                    && density.input > 0.
                    && input_gain.needs_unrounded_output(density.output)
                {
                    let prior = Self::referred_noise_density(
                        input_source.unwrap_or("<unknown>"),
                        total_noise_v2_hz + total_noise_compensation,
                        input_gain,
                        freq,
                    )?;
                    input_sum = Some((prior, 0.));
                }
                if let Some((sum, compensation)) = &mut input_sum {
                    crate::numerics::compensated_add(sum, compensation, density.input);
                }
                if density.output > 0. {
                    Self::add_noise_density(
                        &mut total_noise_v2_hz,
                        &mut total_noise_compensation,
                        density.output,
                        freq,
                    )?;
                }
                Ok(())
            };

            debug_assert_eq!(point_noise_sources.len(), point_noise_temperatures.len());
            for (source, &absolute_temperature) in
                point_noise_sources.iter().zip(point_noise_temperatures)
            {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let source_temperature =
                    Self::elementary_noise_temperature(temperature, absolute_temperature);
                let si = Self::frequency_noise_density(
                    circuit,
                    &dc_solution,
                    source,
                    freq,
                    source_temperature,
                )?;
                let density = if si > 0.0 {
                    let transfer =
                        Self::elementary_noise_transfer(transfer_solution, source, |p, n| {
                            response(circuit, p, n)
                        });
                    Self::transferred_noise_density(
                        &source.identity,
                        si,
                        transfer,
                        freq,
                        input_gain,
                    )?
                } else {
                    NoiseDensity::default()
                };
                add(density)?;
                if !spectra_only {
                    contributions
                        .push(density.contribution(source.identity.clone(), source.noise_type));
                }
            }

            for (identity, source) in &line_sources {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let [a, b] = source.rows.map(|row| transfer_solution[row]);
                let factors = source.factors(freq, temperature).map_err(|error| {
                    SimulationError::Circuit(format!("{identity} at {freq} Hz: {error}"))
                })?;
                let density = Self::factored_noise_density(
                    identity,
                    factors.iter().map(|[u, v]| a * u + b * v),
                    freq,
                    input_gain,
                )?;
                add(density)?;
                if !spectra_only {
                    contributions.push(density.contribution(
                        identity.clone(),
                        crate::analysis::noise::NoiseSourceType::Thermal,
                    ));
                }
            }

            // N-ports: noise sources on their branch rows, correlated
            // across ports, taken as independent factors. With t the adjoint
            // transfer to each branch row, each factor l adds |Σ t_k·l_k|².
            for port in &circuit.nports {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if matches!(port.noise, crate::device::nport::NPortNoise::Off) {
                    continue;
                }
                let factors = port.noise_factors(freq, temperature).map_err(|why| {
                    SimulationError::Circuit(format!("{} at {freq} Hz: {why}", port.name))
                })?;
                let transfer: Vec<Complex64> = port
                    .branches
                    .iter()
                    .map(|&branch| {
                        transfer_solution
                            .get(num_nodes + branch - 1)
                            .copied()
                            .unwrap_or_default()
                    })
                    .collect();
                let identity = NoiseSourceIdentity::device(port.name.clone());
                let density = Self::factored_noise_density(
                    &identity,
                    factors
                        .iter()
                        .map(|factor| transfer.iter().zip(factor).map(|(t, l)| t * l).sum()),
                    freq,
                    input_gain,
                )?;
                add(density)?;
                if !spectra_only {
                    contributions.push(
                        density.contribution(
                            identity,
                            crate::analysis::noise::NoiseSourceType::Thermal,
                        ),
                    );
                }
            }

            #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
            let converter_names = circuit.converter_names();
            #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
            for process in &point_processes {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let device = converter_names.device(&process.instance);
                let density = Self::collected_process_density(process, freq)?;
                let transfer = Self::collected_process_transfer(
                    |p, n| response(circuit, p, n),
                    process,
                    freq,
                )?;
                let power = if density > 0.0 {
                    Self::transferred_noise_density(
                        format_args!("{device}:{}", process.mechanism),
                        density,
                        transfer,
                        freq,
                        input_gain,
                    )?
                } else {
                    NoiseDensity::default()
                };
                add(power)?;
                if !spectra_only {
                    contributions.push(power.contribution(
                        NoiseSourceIdentity::mechanism(device, &process.mechanism),
                        Self::collected_process_noise_type(process),
                    ));
                }
            }

            for source in point_correlated_noise_sources {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let Some(densities) =
                    Self::evaluated_correlated_noise_densities(source, freq, temperature)?
                else {
                    continue;
                };

                let first_gain = response(circuit, source.first.node_pos, source.first.node_neg);
                let second_gain = response(circuit, source.second.node_pos, source.second.node_neg);

                let density = Self::correlated_transferred_noise_density(
                    &source.identity,
                    first_gain,
                    second_gain,
                    densities,
                    freq,
                    input_gain,
                )?;
                add(density)?;
                if !spectra_only && (density.output > 0. || density.input > 0.) {
                    contributions
                        .push(density.contribution(source.identity.clone(), source.noise_type));
                }
            }

            let compensated_total = total_noise_v2_hz + total_noise_compensation;
            if !compensated_total.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "Total output-noise density overflowed while applying compensated accumulation at {freq} Hz"
                )));
            }
            if compensated_total < 0.0 || (compensated_total == 0.0 && total_noise_v2_hz > 0.0) {
                return Err(SimulationError::Circuit(format!(
                    "Total output-noise density became nonpositive while applying compensated accumulation at {freq} Hz"
                )));
            }
            total_noise_v2_hz = compensated_total;

            for contrib in &mut contributions {
                contrib.percentage = if total_noise_v2_hz > 0.0 {
                    100.0 * (contrib.output_contribution / total_noise_v2_hz)
                } else {
                    0.0
                };
            }

            let input_referred_density = if let Some((sum, compensation)) = input_sum {
                let input = sum + compensation;
                if !input.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "Total input-referred noise density overflowed at {freq} Hz"
                    )));
                }
                input
            } else if has_input_source {
                Self::referred_noise_density(
                    input_source.unwrap_or("<unknown>"),
                    total_noise_v2_hz,
                    input_gain,
                    freq,
                )?
            } else {
                total_noise_v2_hz
            };

            let voltages = if totals_only {
                Vec::new()
            } else {
                ac_solution[..num_nodes].to_vec()
            };

            Ok(NoiseResult {
                input_quantity,
                frequency: freq,
                node_names: node_names.clone(),
                branch_names: branch_names.clone(),
                voltages,
                currents,
                output_noise_density: total_noise_v2_hz,
                input_referred_density,
                input_gain_squared: input_gain.divisor,
                input_gain_magnitude: input_gain.magnitude,
                contribution_catalog: unique_catalog.clone(),
                mechanisms_unavailable: mechanisms_unavailable.clone(),
                contributions,
            })
        };

        // Integrate accepted points only. Release the previous allocation
        // after its last use; clearing it would retain its entire capacity.
        let retain = |results: &mut Vec<NoiseResult>,
                      point: NoiseResult,
                      band: Option<&mut SpiceNoiseBand>| {
            if let Some(band) = band
                && let Some(previous) = results.last_mut()
            {
                band.add_step(previous, &point);
                previous.contributions = Vec::new();
            }
            results.push(point);
        };

        if circuit.has_point_analog_tasks() {
            let mut results = Vec::with_capacity(frequencies.len());
            let mut ac_matrix = rspice_matrix::ComplexMatrix::from_real_structure(&matrix);
            let mut rhs = vec![Complex64::new(0.0, 0.0); size];
            let mut ac_solution = Vec::with_capacity(size);
            let mut transfer_solution = Vec::with_capacity(size);
            let mut direct = DirectTransfer::default();
            for (index, &frequency) in frequencies.iter().enumerate() {
                let mut point_circuit = circuit.clone();
                let point = Self::solve_accepted_frequency_point(
                    &mut point_circuit,
                    &mut matrix,
                    &dc_solution,
                    super::analog_tasks::FrequencyModelPoint {
                        analysis: 3,
                        frequency,
                        final_step: index + 1 == frequencies.len(),
                    },
                    abort,
                    |point, final_step| {
                        solve_at_frequency(
                            point,
                            &mut ac_matrix,
                            &mut rhs,
                            &mut ac_solution,
                            &mut transfer_solution,
                            &mut direct,
                            frequency,
                            final_step,
                        )
                    },
                )?;
                retain(&mut results, point, band.as_deref_mut());
                if abort
                    .model_control()
                    .is_some_and(|control| control.is_finished())
                {
                    break;
                }
            }
            return Ok(results);
        }

        // Refactoring reuses row scaling and pivots. Give every retention
        // mode the same history, independent of how many workers run. Keep
        // short serial sweeps intact and amortize a fresh factorization over
        // at least four points, up to the usual 64-way worker budget.
        let block_len = if frequencies.len() < 10 {
            frequencies.len().max(1)
        } else {
            frequencies.len().div_ceil(64).max(4)
        };
        let solve_chunk = |circuit: &mut CircuitData,
                           chunk_start: usize,
                           chunk: &[Value],
                           mut band: Option<&mut SpiceNoiseBand>|
         -> Result<Vec<NoiseResult>, SimulationError> {
            let mut rhs = vec![Complex64::new(0.0, 0.0); size];
            let mut ac_matrix = rspice_matrix::ComplexMatrix::from_real_structure(&matrix);
            let mut ac_solution = Vec::with_capacity(size);
            let mut transfer_solution = Vec::with_capacity(size);
            let mut direct = DirectTransfer::default();
            let mut results = Vec::with_capacity(chunk.len());
            for block in chunk.chunks(block_len) {
                ac_matrix.reset_numeric_history();
                for &frequency in block {
                    let point = solve_at_frequency(
                        circuit,
                        &mut ac_matrix,
                        &mut rhs,
                        &mut ac_solution,
                        &mut transfer_solution,
                        &mut direct,
                        frequency,
                        chunk_start + results.len() + 1 == frequencies.len(),
                    )?;
                    retain(&mut results, point, band.as_deref_mut());
                }
            }
            Ok(results)
        };

        // Assign whole contiguous blocks. Each worker needs just one circuit
        // clone and solve workspace, regardless of how many blocks it solves.
        #[cfg(feature = "parallel")]
        if !integrate && frequencies.len() > block_len {
            use rayon::prelude::*;

            let blocks = frequencies.len().div_ceil(block_len);
            let workers = self.frequency_worker_count(circuit.device_count(), blocks);
            if workers > 1 {
                let chunk_len = blocks.div_ceil(workers) * block_len;
                let mut work: Vec<(CircuitData, usize, &[Value])> = frequencies
                    .chunks(chunk_len)
                    .enumerate()
                    .skip(1)
                    .map(|(chunk_index, chunk)| (circuit.clone(), chunk_index * chunk_len, chunk))
                    .collect();
                // The first chunk owns the circuit itself instead of one more copy.
                work.insert(0, (circuit, 0, &frequencies[..chunk_len]));
                // A chunk's lines belong to the run, on whichever pool thread.
                let log_scope = crate::log_scope::capture();
                let chunk_results: Result<Vec<Vec<NoiseResult>>, SimulationError> = self
                    .install_parallel(|| {
                        work.into_par_iter()
                            .map(|(mut worker_circuit, chunk_start, chunk)| {
                                let _log_scope = crate::log_scope::enter(log_scope.clone());
                                // The run's Stop reaches a Verilog-A loop on this thread too.
                                super::with_loop_abort(abort, || {
                                    solve_chunk(&mut worker_circuit, chunk_start, chunk, None)
                                })
                            })
                            .collect()
                    })?;
                return chunk_results.map(|chunks| chunks.into_iter().flatten().collect());
            }
        }

        solve_chunk(&mut circuit, 0, frequencies, band)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::Engine;
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    use super::super::transient::device_noise::processes::{
        CollectedNoiseProcess, NoiseProcessInjection, NoiseProcessRoute, NoiseProcessSpectrum,
    };
    use super::ComplexBinAccumulator;
    use crate::Netlist;
    use crate::circuit::ResistorValues;

    #[test]
    fn noise_metadata_is_shared_within_each_sweep() {
        use std::sync::Arc;

        let netlist =
            Netlist::parse("Noise metadata\nV1 in 0 0 AC 1\nR1 in out 1k\nC1 out 0 1n\n.end\n")
                .unwrap();
        let engine = Engine::default();
        let solve = |frequencies: &[f64]| {
            engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "out",
                    Some("0"),
                    "V1",
                    frequencies,
                    300.15,
                    &crate::abort_signal::NoAbort,
                )
                .unwrap()
        };
        let frequencies: Vec<_> = (1..=257).map(|i| i as f64 * 1e3).collect();
        let sweep = solve(&frequencies);
        let first = &sweep[0];
        assert_eq!(sweep.len(), frequencies.len());
        assert!(!first.contribution_catalog.is_empty());
        for (point, &frequency) in sweep.iter().zip(&frequencies) {
            assert_eq!(point.frequency, frequency);
            assert!(Arc::ptr_eq(&first.node_names, &point.node_names));
            assert!(Arc::ptr_eq(&first.branch_names, &point.branch_names));
            assert!(Arc::ptr_eq(
                &first.contribution_catalog,
                &point.contribution_catalog
            ));
            assert!(Arc::ptr_eq(
                &first.mechanisms_unavailable,
                &point.mechanisms_unavailable
            ));
            assert!(point.output_noise_density > 0.0);
        }
        let other = solve(&frequencies[..2]);
        assert_eq!(first.contribution_catalog, other[0].contribution_catalog);
        assert!(!Arc::ptr_eq(
            &first.contribution_catalog,
            &other[0].contribution_catalog
        ));
    }

    #[test]
    fn noise_catalog_retains_first_spelling_and_distinct_mechanisms() {
        use crate::analysis::NoiseSourceIdentity as Id;
        let expected = vec![
            Id::device("X1:R1"),
            Id::mechanism("M1", "Id"),
            Id::device("m1"),
            Id::mechanism("M1", "RD"),
            Id::device("M1:ID"),
        ];
        let mut catalog = expected.clone();
        catalog.extend([
            Id::device("x1:r1"),
            Id::mechanism("m1", "ID"),
            Id::device("M1"),
        ]);
        assert_eq!(super::unique_noise_catalog(catalog), expected);
    }

    #[test]
    fn noise_refresh_preserves_duplicates_and_appends_new_sources_in_order() {
        use crate::analysis::{NoiseSource, NoiseSourceIdentity as Id};
        let source =
            |id: Id, value| NoiseSource::thermal(id.device.clone(), 1, 0, value).with_identity(id);
        let base = [
            source(Id::device("R1"), 1.0),
            source(Id::mechanism("X1", "ID"), 2.0),
            source(Id::device("R2"), 3.0),
            source(Id::mechanism("X1", "ID"), 4.0),
            source(Id::mechanism("X1", "OLD"), 5.0),
        ];
        let refreshed = vec![
            source(Id::mechanism("x1", "id"), 6.0),
            source(Id::mechanism("X1", "FN"), 7.0),
            source(Id::mechanism("X1", "Id"), 8.0),
            source(Id::mechanism("X1", "ID"), 9.0),
        ];
        let (sources, temperatures) = Engine::merge_refreshed_noise_sources(
            &base,
            &[Some(273.0), None, Some(300.0), None, None],
            &std::collections::HashSet::from(["x1".into()]),
            refreshed,
        );
        assert_eq!(
            sources.iter().map(|s| s.parameter).collect::<Vec<_>>(),
            [1.0, 6.0, 3.0, 8.0, 7.0, 9.0]
        );
        assert_eq!(
            temperatures,
            [Some(273.0), None, Some(300.0), None, None, None]
        );
    }

    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn collected_process(gains: &[crate::Complex64]) -> CollectedNoiseProcess {
        CollectedNoiseProcess {
            instance: "x1".to_string(),
            module: "m".to_string(),
            route: NoiseProcessRoute::Generated,
            process_id: 0,
            mechanism: "SAME-LABEL".to_string(),
            spectrum: NoiseProcessSpectrum::White,
            psd: 1.0,
            affine_gains: true,
            injections: gains
                .iter()
                .copied()
                .map(|gain| NoiseProcessInjection {
                    node_pos: 1,
                    node_neg: 0,
                    gain,
                })
                .collect(),
        }
    }

    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    #[test]
    fn process_transfer_is_coherent_and_same_label_processes_stay_independent() {
        let adjoint = [crate::Complex64::new(1.0, 0.0)];
        let response = |p, n| Engine::noise_transfer_from_adjoint(&adjoint, p, n);
        let reused = collected_process(&[
            crate::Complex64::new(1.0, 0.0),
            crate::Complex64::new(1.0, 0.0),
        ]);
        let reused_transfer = Engine::collected_process_transfer(response, &reused, 1.0)
            .expect("coherent reused process transfer");
        assert_eq!(reused_transfer.norm_sqr(), 4.0);

        let cancelled = collected_process(&[
            crate::Complex64::new(1.0, 0.0),
            crate::Complex64::new(-1.0, 0.0),
        ]);
        let cancelled_transfer = Engine::collected_process_transfer(response, &cancelled, 1.0)
            .expect("opposite injections cancel");
        assert_eq!(cancelled_transfer, crate::Complex64::new(0.0, 0.0));

        let first = collected_process(&[crate::Complex64::new(1.0, 0.0)]);
        let second = collected_process(&[crate::Complex64::new(1.0, 0.0)]);
        let independent_total = [&first, &second]
            .into_iter()
            .map(|process| {
                Engine::collected_process_transfer(response, process, 1.0)
                    .expect("independent process transfer")
                    .norm_sqr()
            })
            .sum::<f64>();
        assert_eq!(independent_total, 2.0);
    }

    #[test]
    fn coherent_complex_bins_preserve_tiny_imaginary_residual_after_huge_real_cancellation() {
        let mut sum = ComplexBinAccumulator::default();
        Engine::add_complex_bin(
            &mut sum,
            crate::Complex64::new(1.0e308, 1.0e-308),
            "complex-residual",
            1.0,
        )
        .expect("first finite injection accumulates");
        Engine::add_complex_bin(
            &mut sum,
            crate::Complex64::new(-1.0e308, 0.0),
            "complex-residual",
            1.0,
        )
        .expect("canceling finite injection accumulates");
        let result = Engine::finish_complex_bins(sum, "complex-residual", 1.0)
            .expect("finite coherent sum completes");
        assert_eq!(result.re, 0.0);
        assert_eq!(result.im.to_bits(), 1.0e-308_f64.to_bits());
    }

    #[test]
    fn ordinary_noise_rejects_every_misaligned_branch_resistor_noise_vector() {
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
            let error = match Engine::try_collect_noise_sources(
                &circuit,
                &vec![0.0; circuit.matrix_size()],
                crate::config::MosNoiseModel::Nlev,
            ) {
                Ok(_) => panic!("misaligned {label} unexpectedly passed validation"),
                Err(error) => error,
            };
            let message = error.to_string();
            assert!(
                message.contains("branch-form resistor metadata is misaligned")
                    && message.contains(label),
                "unexpected {label} alignment diagnostic: {message}"
            );
        }
    }

    fn xyce_frequency_resistor_netlist(body: &str) -> Netlist {
        Netlist::parse_with_options(
            body,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("frequency-dependent noise deck parses")
    }

    fn xyce_engine() -> Engine {
        Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        )
    }

    fn collected_noise_sources_for_deck(deck: &str) -> Vec<crate::analysis::NoiseSource> {
        collected_noise_sources_for_deck_with_law(
            deck,
            crate::config::SpiceDialect::BestAvailable,
            crate::config::MosNoiseModel::Nlev,
        )
    }

    fn collected_noise_sources_for_deck_with_law(
        deck: &str,
        dialect: crate::config::SpiceDialect,
        law: crate::config::MosNoiseModel,
    ) -> Vec<crate::analysis::NoiseSource> {
        let netlist = Netlist::parse(deck).expect("noise catalog fixture parses");
        // Keep solver conditioning out of the deliberately sub-attoampere
        // device operating points. Numerical GMIN is not physical noise.
        let mut config = crate::engine::SimulationConfig::default().with_spice_dialect(dialect);
        config.mos_noise_model = law;
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        let engine = Engine::new(config).resolved_for_netlist(&netlist);
        let mut circuit = engine
            .build_circuit(&netlist)
            .expect("noise catalog fixture builds");
        let mut matrix = engine
            .build_matrix(&circuit)
            .expect("noise catalog matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("noise catalog operating point converges");
        if circuit.has_nonlinear_devices() {
            circuit.update_nonlinear(&solution);
        }
        Engine::try_collect_noise_sources(&circuit, &solution, engine.config.mos_noise_model)
            .expect("noise catalog collects")
            .elementary
    }

    fn mechanism<'a>(
        sources: &'a [crate::analysis::NoiseSource],
        device: &str,
        mechanism: &str,
    ) -> Option<&'a crate::analysis::NoiseSource> {
        sources.iter().find(|source| {
            source.identity.device.eq_ignore_ascii_case(device)
                && source
                    .identity
                    .mechanism
                    .as_deref()
                    .is_some_and(|actual| actual.eq_ignore_ascii_case(mechanism))
        })
    }

    #[test]
    fn sub_threshold_semiconductor_noise_sources_remain_in_the_catalog() {
        let sources = collected_noise_sources_for_deck(
            "Sub-threshold physical noise must not be cutoff\n\
             VDIO ad 0 1m\n\
             D1 ad 0 DM\n\
             VBC c 0 1m\n\
             VBB b 0 1m\n\
             Q1 c b 0 QN\n\
             VMD md 0 100m\n\
             VMG mg 0 100m\n\
             M1 md mg 0 0 MN W=1 L=1\n\
             VJD jd 0 100m\n\
             VJG jg 0 0\n\
             J1 jd jg 0 JN\n\
             .MODEL DM D IS=1e-20 KF=1e-12 AF=1\n\
             .MODEL QN NPN LEVEL=1 IS=1e-20 BF=100 KF=1e-12 AF=1\n\
             .MODEL MN NMOS LEVEL=1 VTO=0 KP=1e-20 KF=1e-12 NLEV=0\n\
             .MODEL JN NJF VTO=-2 BETA=1e-20 IS=1e-30 KF=1e-12 AF=1\n\
             .OPTIONS GMIN=0\n\
             .END\n",
        );

        let diode = mechanism(&sources, "D1", "ID").expect("sub-1e-15 diode shot source");
        assert!(diode.parameter > 0.0 && diode.parameter < 1.0e-15);
        let bjt = mechanism(&sources, "Q1", "IC").expect("sub-1e-18 BJT shot source");
        assert!(
            bjt.parameter > 0.0 && bjt.parameter < 1.0e-18,
            "BJT shot current is {:e} A",
            bjt.parameter
        );

        let mos = mechanism(&sources, "M1", "ID").expect("sub-1e-18 MOS channel source");
        let mos_conductance = 1.0 / mos.parameter;
        assert!(mos_conductance > 0.0 && mos_conductance < 1.0e-18);
        let jfet = mechanism(&sources, "J1", "ID").expect("sub-1e-18 JFET channel source");
        let jfet_conductance = 1.0 / jfet.parameter;
        assert!(jfet_conductance > 0.0 && jfet_conductance < 1.0e-18);

        for source in [diode, bjt, mos, jfet] {
            assert!(
                Engine::evaluated_noise_density(source, 1.0e3, 300.15)
                    .expect("sub-threshold PSD remains representable")
                    > 0.0
            );
        }
    }

    #[test]
    fn zero_semiconductor_noise_respects_reference_flicker_current_floors() {
        let sources = collected_noise_sources_for_deck(
            "Zero-bias white noise and reference flicker floors\n\
             VDIO ad 0 0\n\
             D1 ad 0 DM\n\
             VBC c 0 0\n\
             VBB b 0 0\n\
             Q1 c b 0 QN\n\
             VMD md 0 0\n\
             VMG mg 0 0\n\
             M1 md mg 0 0 MN W=1 L=1\n\
             VJD jd 0 0\n\
             VJG jg 0 0\n\
             J1 jd jg 0 JN\n\
             .MODEL DM D IS=1e-20 KF=1e-12 AF=1\n\
             .MODEL QN NPN LEVEL=1 IS=1e-20 BF=100 KF=1e-12 AF=1\n\
             .MODEL MN NMOS LEVEL=1 VTO=0 KP=1e-20 KF=1e-12 NLEV=0\n\
             .MODEL JN NJF VTO=-2 BETA=1e-20 IS=1e-30 KF=1e-12 AF=1\n\
             .OPTIONS GMIN=0\n\
             .END\n",
        );

        for (device, mechanisms) in [
            ("D1", &["ID"][..]),
            ("Q1", &["IC", "IB"][..]),
            ("M1", &["ID"][..]),
            ("J1", &["ID", "IGS", "IGD"][..]),
        ] {
            for mechanism_name in mechanisms {
                assert!(
                    mechanism(&sources, device, mechanism_name).is_none(),
                    "exact-zero {device}:{mechanism_name} must be absent"
                );
            }
        }
        for device in ["D1", "Q1", "J1"] {
            let flicker = mechanism(&sources, device, "FN").unwrap();
            let expected = 1e-53;
            assert!((flicker.spectral_density(1000.0, 300.15) - expected).abs() < expected * 1e-12);
        }
        // The classic MOS current law includes the reference N_MINLOG
        // floor even at zero Id; it is not an exactly disabled source.
        let flicker = mechanism(&sources, "M1", "FN").unwrap();
        let cox = 3.9 * 8.854_214_871e-12 / 1e-7;
        let expected = 1e-53 / cox;
        assert!((flicker.spectral_density(1000.0, 300.15) - expected).abs() < expected * 1e-12);
    }

    #[test]
    fn floating_resistor_flicker_uses_the_large_signal_current_for_both_noise_outputs() {
        let engine = Engine::default();
        for (value, dc_resistance) in [("", 1000.), ("{1k+V(x)}", 1001.)] {
            let netlist = Netlist::parse(&format!(
                "Floating flicker\nV1 c d 1 AC 1\nV2 d 0 1e18\nVx x 0 1\n\
                 R1 d c {value} RM L=1 W=1 AC=2k\n.model RM R RSH=1k KF=1e-12 AF=1\n\
                 F1 0 out V1 1\nRout out 0 1 noiseless\n.end\n"
            ))
            .unwrap();
            let expected =
                1e-12 / dc_resistance + 4. * crate::constants::K_BOLTZMANN * 300.15 / 2e3;
            let voltage = engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "out",
                    None,
                    "V1",
                    &[1.],
                    300.15,
                    &crate::NoAbort,
                )
                .unwrap();
            let port = engine
                .run_port_noise_correlation_with_abort(
                    &netlist,
                    &["V1".into()],
                    &[1.],
                    300.15,
                    &crate::NoAbort,
                )
                .unwrap();
            assert!((voltage[0].output_noise_density / expected - 1.).abs() < 1e-10);
            assert!((port[0].current_correlation[0][0].re / expected - 1.).abs() < 1e-10);
        }
    }

    #[test]
    fn sub_threshold_resistor_flicker_survives_and_exact_zero_is_absent() {
        let active = collected_noise_sources_for_deck(
            "Tiny resistor flicker current\n\
             V1 n 0 1e-16\n\
             R1 n 0 RM L=1 W=1\n\
             .MODEL RM R RSH=1k KF=1e-12 AF=1\n\
             .END\n",
        );
        let flicker = mechanism(&active, "R1", "FN").expect("sub-1e-18 resistor flicker");
        assert!(flicker.current.abs() > 0.0 && flicker.current.abs() < 1.0e-18);
        assert!(
            Engine::evaluated_noise_density(flicker, 1.0e3, 300.15)
                .expect("tiny resistor flicker evaluates")
                > 0.0
        );

        let inactive = collected_noise_sources_for_deck(
            "Zero resistor flicker current\n\
             V1 n 0 0\n\
             R1 n 0 RM L=1 W=1\n\
             .MODEL RM R RSH=1k KF=1e-12 AF=1\n\
             .END\n",
        );
        assert!(mechanism(&inactive, "R1", "FN").is_none());
        assert!(
            inactive.iter().any(|source| {
                source.identity.device.eq_ignore_ascii_case("R1")
                    && source.noise_type == crate::analysis::noise::NoiseSourceType::Thermal
            }),
            "zero flicker bias must not disable the resistor's thermal noise"
        );
    }

    #[test]
    fn rshunt_noise_is_one_independent_norton_source_per_electrical_node() {
        let mut circuit = crate::CircuitData::new();
        let out = circuit.get_or_create_node("out");
        let private_state = circuit.get_or_create_node("XMEM.__state");
        let sense = circuit.get_or_create_node("sense-node");
        circuit.non_electrical_state_nodes.insert(private_state);
        circuit.global_shunt_conductance = 1.0e-3;

        let collected = Engine::try_collect_noise_sources(
            &circuit,
            &vec![0.0; circuit.matrix_size()],
            crate::config::MosNoiseModel::Nlev,
        )
        .expect("physical RSHUNT sources collect");
        assert!(collected.correlated.is_empty());
        assert_eq!(collected.elementary.len(), 2);
        assert_eq!(collected.elementary_absolute_temperatures, vec![None, None]);

        let temperature = 300.15;
        let expected = 4.0 * crate::constants::K_BOLTZMANN * temperature * 1.0e-3;
        let mut mechanisms = std::collections::HashSet::new();
        for source in &collected.elementary {
            assert_eq!(source.identity.device, "RSHUNT");
            let mechanism = source
                .identity
                .mechanism
                .as_deref()
                .expect("each node shunt has its own mechanism");
            assert!(crate::analysis::is_persistable_noise_mechanism(mechanism));
            assert!(mechanisms.insert(mechanism));
            assert_eq!(source.node_neg, 0);
            assert!(source.node_pos == out || source.node_pos == sense);
            assert_ne!(source.node_pos, private_state);
            let density = Engine::evaluated_noise_density(source, 1.0e3, temperature)
                .expect("RSHUNT density evaluates");
            assert!((density / expected - 1.0).abs() < 2.0e-15);
        }
        assert!(
            mechanisms.iter().any(|name| name.contains("out")),
            "the contributor label must retain a readable canonical node stem"
        );
        assert!(
            mechanisms.iter().any(|name| name.contains("sense_node")),
            "punctuated node names must remain recognizable after canonicalization"
        );
    }

    #[test]
    fn one_kilohm_rshunt_matches_voltage_and_short_circuit_current_psd() {
        let temperature = 300.15;
        let resistance = 1.0e3;
        let voltage_netlist = Netlist::parse(
            "RSHUNT output-noise oracle\n\
             IQUIET out 0 0\n\
             .OPTIONS RSHUNT=1k\n\
             .END\n",
        )
        .expect("voltage-noise deck parses");
        let voltage = Engine::default()
            .run_noise(&voltage_netlist, 1, &[1.0e3], temperature)
            .expect("RSHUNT output noise solves");
        let expected_voltage = 4.0 * crate::constants::K_BOLTZMANN * temperature * resistance;
        assert!((voltage[0].output_noise_density / expected_voltage - 1.0).abs() < 1.0e-10);

        let current_netlist = Netlist::parse(
            "RSHUNT port-noise oracle\n\
             VPORT out 0 0\n\
             .OPTIONS RSHUNT=1k\n\
             .END\n",
        )
        .expect("current-noise deck parses");
        let current = Engine::default()
            .run_port_noise_correlation_with_abort(
                &current_netlist,
                &["VPORT".to_owned()],
                &[1.0e3],
                temperature,
                &crate::NoAbort,
            )
            .expect("RSHUNT port noise solves");
        let expected_current = 4.0 * crate::constants::K_BOLTZMANN * temperature / resistance;
        let actual_current = current[0].current_correlation[0][0];
        assert_eq!(actual_current.im, 0.0);
        assert!((actual_current.re / expected_current - 1.0).abs() < 1.0e-10);
    }

    #[test]
    fn numerical_gmin_is_not_a_noise_source_and_high_resistance_noise_is_retained() {
        let quiet_netlist = Netlist::parse(
            "GMIN is conditioning only\n\
             RQUIET out 0 1k NOISY=0\n\
             .END\n",
        )
        .expect("quiet deck parses");
        let mut config = crate::engine::SimulationConfig::default();
        config.convergence_config.gmin_target = 1.0e-3;
        let quiet = Engine::new(config)
            .run_noise(&quiet_netlist, 1, &[1.0e3], 300.15)
            .expect("conditioned quiet circuit solves");
        assert_eq!(quiet[0].output_noise_density, 0.0);
        assert!(quiet[0].contributions.is_empty());

        let high_resistance_netlist = Netlist::parse(
            "High resistance remains noisy\n\
             R1 out 0 1e15\n\
             .END\n",
        )
        .expect("high-resistance deck parses");
        let engine = Engine::default();
        let circuit = engine
            .build_circuit(&high_resistance_netlist)
            .expect("high-resistance circuit builds");
        let (sources, correlated) =
            Engine::collect_noise_sources(&circuit, &vec![0.0; circuit.matrix_size()]);
        assert!(correlated.is_empty());
        let source = sources
            .iter()
            .find(|source| source.identity.device.eq_ignore_ascii_case("R1"))
            .expect("finite high resistance must retain thermal noise");
        assert!((source.parameter / 1.0e15 - 1.0).abs() < 2.0e-15);
    }

    #[test]
    fn production_noise_evaluators_fail_closed_on_invalid_psd_evidence() {
        let elementary = crate::analysis::NoiseSource::white("B1".to_string(), 1, 0, f64::NAN)
            .with_identity(crate::analysis::NoiseSourceIdentity::mechanism(
                "B1", "WHITE",
            ));
        let error = Engine::evaluated_noise_density(&elementary, 1.0e3, 300.15)
            .expect_err("NaN elementary PSD must fail");
        assert!(
            error.to_string().contains("B1:WHITE"),
            "the failing mechanism must be diagnosable: {error}"
        );

        let correlated = crate::analysis::noise::CorrelatedNoisePair::bsim4_tnoi2(
            crate::analysis::NoiseSourceIdentity::mechanism("M1", "CORL"),
            crate::analysis::noise::NoisePort {
                node_pos: 1,
                node_neg: 0,
            },
            crate::analysis::noise::NoisePort {
                node_pos: 2,
                node_neg: 0,
            },
            f64::INFINITY,
            0.5,
            1.0e-12,
            1.0,
        );
        let error = Engine::evaluated_correlated_noise_densities(&correlated, 1.0e3, 300.15)
            .expect_err("infinite correlated PSD state must fail");
        assert!(
            error.to_string().contains("M1:CORL"),
            "the failing correlated mechanism must be diagnosable: {error}"
        );

        let underflow =
            crate::analysis::NoiseSource::shot("D1".to_string(), 1, 0, f64::MIN_POSITIVE)
                .with_identity(crate::analysis::NoiseSourceIdentity::mechanism("D1", "ID"));
        let error = Engine::evaluated_noise_density(&underflow, 1.0e3, 300.15)
            .expect_err("a positive physical source must not underflow into inactivity");
        assert!(
            error.to_string().contains("underflowed to zero"),
            "underflow must be explicit and diagnosable: {error}"
        );
    }

    #[test]
    fn transfer_density_scaling_preserves_representable_extremes() {
        let large_transfer = Engine::transferred_noise_density(
            "large-transfer",
            1.0e-300,
            crate::Complex64::new(1.0e200, 0.0),
            1.0e3,
            super::NoiseGain::UNIT,
        )
        .expect("small PSD times large transfer remains representable");
        assert!((large_transfer.output / 1.0e100 - 1.0).abs() < 2.0e-15);

        let large_psd = Engine::transferred_noise_density(
            "large-psd",
            1.0e300,
            crate::Complex64::new(1.0e-200, 0.0),
            1.0e3,
            super::NoiseGain::UNIT,
        )
        .expect("large PSD times small transfer remains representable");
        assert!((large_psd.output / 1.0e-100 - 1.0).abs() < 2.0e-15);

        let subnormal = Engine::transferred_noise_density(
            "subnormal",
            2.0_f64.powi(-1000),
            crate::Complex64::new(2.0_f64.powi(-30), 0.0),
            1.0e3,
            super::NoiseGain::UNIT,
        )
        .expect("an output PSD below the normal range is a subnormal");
        assert_eq!(subnormal.output.to_bits(), 1 << 14);

        let underflow = Engine::transferred_noise_density(
            "underflow",
            f64::from_bits(1),
            crate::Complex64::new(f64::from_bits(1), 0.0),
            1.0e3,
            super::NoiseGain::UNIT,
        )
        .expect("an output PSD below the least subnormal is a negligible contribution");
        assert_eq!(underflow.output.to_bits(), 0.0_f64.to_bits());

        let overflow = Engine::transferred_noise_density(
            "overflow",
            f64::MAX,
            crate::Complex64::new(f64::MAX, 0.0),
            1.0e3,
            super::NoiseGain::UNIT,
        )
        .expect_err("a nonrepresentable output PSD must fail closed");
        assert!(overflow.to_string().contains("overflowed"));
    }

    #[test]
    fn output_and_referred_densities_below_the_binary64_range_round_to_nearest() {
        let compose = |mantissa: f64, exponent: i32| {
            Engine::compose_positive("rounding", mantissa, exponent, 1.0e3)
                .expect("a density below the binary64 range rounds")
                .to_bits()
        };
        assert_eq!(compose(1.0, -1060), 1 << 14);
        assert_eq!(compose(1.25, -1074), 1);
        assert_eq!(compose(1.75, -1074), 2);
        // Half the least subnormal is a tie, and ties round to even.
        assert_eq!(compose(1.0, -1075), 0);
        assert_eq!(compose(1.5, -1075), 1);
        assert_eq!(compose(1.999, -1076), 0);
        assert_eq!(compose(1.0, i32::MIN), 0);

        let refer = |output: f64, gain_squared: f64| {
            Engine::referred_noise_density(
                "rounding",
                output,
                super::NoiseGain {
                    magnitude: gain_squared.sqrt(),
                    divisor: gain_squared,
                },
                1.0e3,
            )
            .expect("a referred density below the binary64 range rounds")
            .to_bits()
        };
        assert_eq!(refer(f64::from_bits(8), 2.0), 4);
        assert_eq!(refer(f64::from_bits(1), 4.0), 0);
        assert_eq!(refer(0.0, 1.0e-20), 0);
    }

    #[test]
    fn correlated_transfer_scaling_preserves_exact_extreme_cancellation() {
        let density = Engine::correlated_transferred_noise_density(
            "cancel",
            crate::Complex64::new(f64::MAX, 0.0),
            crate::Complex64::new(-f64::MAX, 0.0),
            crate::analysis::noise::CorrelatedNoiseDensities {
                first_psd: f64::MAX,
                second_psd: f64::MAX,
                phase_rad: 0.0,
            },
            1.0e3,
            super::NoiseGain::UNIT,
        )
        .expect("opposed fully correlated amplitudes cancel before materialization");
        assert_eq!(density.output, 0.0);
        assert_eq!(density.input, 0.0);
    }

    #[test]
    fn native_referral_scales_tiny_transfers_and_compatibility_uses_n_mingain() {
        use crate::config::SpiceDialect::{BestAvailable, Ngspice, Xyce};
        let transfer = |value, dialect| {
            let floor = crate::SimulationConfig::default()
                .with_spice_dialect(dialect)
                .resolved_noise_gain_squared_floor();
            Engine::noise_gain(crate::Complex64::new(value, 0.0), "VIN", 1.0e3, floor)
        };
        for gain in [0.0, 1e-200, 1e-11, 1e-10, 1e-9, 0.5] {
            assert_eq!(transfer(gain, BestAvailable).unwrap().divisor, gain * gain);
            for dialect in [Ngspice, Xyce] {
                assert_eq!(
                    transfer(gain, dialect).unwrap().divisor,
                    (gain * gain).max(1e-20)
                );
            }
        }
        let tiny = transfer(1e-200, BestAvailable).unwrap();
        let referred = Engine::referred_noise_density("tiny", 1e-300, tiny, 1e3).unwrap();
        assert!((referred / 1e100 - 1.0).abs() < 1e-14);
        assert!(
            transfer(1e200, BestAvailable)
                .unwrap_err()
                .to_string()
                .contains("overflow")
        );
    }

    #[test]
    fn a_transfer_null_preserves_output_and_exposes_compatibility_floor() {
        let bridge = Netlist::parse(
            "Balanced bridge
             VIN in 0 0 AC 1
             R1 in a 1000
             R2 a 0 1000
             R3 in b 1000
             R4 b 0 1000
             .END
",
        )
        .expect("bridge deck parses");
        for dialect in [
            crate::engine::SpiceDialect::BestAvailable,
            crate::engine::SpiceDialect::Ngspice,
            crate::engine::SpiceDialect::Xyce,
        ] {
            let result =
                Engine::new(crate::engine::SimulationConfig::default().with_spice_dialect(dialect))
                    .run_noise_named_with_input_source_and_abort(
                        &bridge,
                        "a",
                        Some("b"),
                        "VIN",
                        &[10.0],
                        300.15,
                        &crate::abort_signal::NoAbort,
                    )
                    .expect("a transfer null refers through the gain floor");
            if dialect == crate::config::SpiceDialect::BestAvailable {
                assert_eq!(result[0].input_gain_squared, 0.0);
                assert!(!result[0].input_referral_available());
                assert!(result[0].output_noise_density > 0.0);
                continue;
            }
            assert!(result[0].input_referral_capped());
            assert_eq!(result[0].input_gain_squared, 1.0e-20);
            let output = result[0].output_noise_density;
            assert!(
                (output - 1.6576e-17).abs() <= 1.0e-3 * 1.6576e-17,
                "{dialect:?}: output noise {output:e}"
            );
            let referred = result[0].input_referred_density;
            assert!(
                (referred - output / 1.0e-20).abs() <= 1.0e-12 * referred,
                "{dialect:?}: input-referred noise {referred:e}"
            );
        }

        let quiet = Netlist::parse(
            "Quiet transfer null
             VIN in 0 0 AC 1
             RIN in 0 1k NOISY=0
             ROUT out 0 1k NOISY=0
             .END
",
        )
        .expect("quiet transfer-null deck parses");
        let result = Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &quiet,
                "out",
                None,
                "VIN",
                &[1.0e3],
                300.15,
                &crate::abort_signal::NoAbort,
            )
            .expect("zero output noise at a transfer null is exactly zero");
        assert_eq!(result[0].output_noise_density, 0.0);
        assert_eq!(result[0].input_referred_density, 0.0);
    }

    #[test]
    fn noise_analyses_reject_nonphysical_instance_temperature_psd() {
        let netlist = Netlist::parse(
            "Invalid resistor noise temperature\n\
             VPORT p 0 0 AC 1\n\
             R1 p 0 1k DTEMP=-400\n\
             .END\n",
        )
        .expect("invalid-noise-state deck still parses");
        let engine = Engine::default();

        let error = engine
            .run_noise(&netlist, 1, &[1.0e3], 300.15)
            .expect_err("negative absolute source temperature must fail noise");
        assert!(
            error.to_string().contains("R1"),
            "ordinary noise must identify the invalid source: {error}"
        );

        let error = engine
            .run_port_noise_correlation_with_abort(
                &netlist,
                &["VPORT".to_string()],
                &[1.0e3],
                300.15,
                &crate::NoAbort,
            )
            .expect_err("negative absolute source temperature must fail port noise");
        assert!(
            error.to_string().contains("R1"),
            "port noise must identify the invalid source: {error}"
        );
    }

    #[test]
    fn chunk_parallel_noise_sweep_is_bit_identical_to_single_worker() {
        let netlist = Netlist::parse(
            "Parallel noise determinism\n\
             V1 in 0 DC 0 AC 1\n\
             R1 in out 1k\n\
             R2 out 0 2k\n\
             .END\n",
        )
        .expect("noise deck parses");
        let frequencies = (0..32)
            .map(|index| 10.0_f64.powf(1.0 + index as f64 / 8.0))
            .collect::<Vec<_>>();

        let mut single = Engine::default();
        single.config.resource_limits.max_parallel_workers = 1;
        let expected = single
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "V1",
                &frequencies,
                300.15,
                &crate::abort_signal::NoAbort,
            )
            .expect("single-worker noise succeeds");

        let mut parallel = Engine::default();
        parallel.config.resource_limits.max_parallel_workers = 4;
        let actual = parallel
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "V1",
                &frequencies,
                300.15,
                &crate::abort_signal::NoAbort,
            )
            .expect("parallel noise succeeds");

        assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    }

    #[test]
    fn chunk_parallel_noise_sweep_keeps_reactive_gains_and_streaming_totals() {
        let netlist = Netlist::parse(
            "Reactive noise sweep\n\
             I1 0 in DC 1m AC 1\n\
             R1 in out 1k\n\
             R2 out 0 2k\n\
             C1 out 0 1.5u\n\
             C2 in 0 10n\n\
             .END\n",
        )
        .unwrap();
        let frequencies = (0..=12)
            .map(|i| 10.0 * 10.0_f64.powf(f64::from(i) / 3.0))
            .collect::<Vec<_>>();
        let sweep = |workers, grid: &[f64]| {
            let mut engine = Engine::default();
            engine.config.resource_limits.max_parallel_workers = workers;
            engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "out",
                    None,
                    "I1",
                    grid,
                    300.15,
                    &crate::NoAbort,
                )
                .unwrap()
        };
        let serial = sweep(1, &frequencies);
        // The last point starts a block. Check its history even on a
        // single-core runner where every requested pool is serial.
        let fresh = sweep(1, &frequencies[12..]);
        assert_eq!(serial[12].voltages, fresh[0].voltages);
        assert_eq!(serial[12].input_gain_squared, fresh[0].input_gain_squared);
        for workers in [2, 4] {
            let parallel = sweep(workers, &frequencies);
            assert_eq!(format!("{parallel:?}"), format!("{serial:?}"));
        }
        let streamed = Engine::default()
            .run_noise_totals_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "I1",
                &frequencies,
                300.15,
                &crate::NoAbort,
            )
            .unwrap();
        assert_eq!(
            streamed.spice_band_totals,
            crate::analysis::noise::IntegratedNoise::from_slice(&serial).spice_band_totals()
        );
    }

    #[test]
    fn noise_data_executor_preserves_rows_and_applies_bindings_atomically() {
        let netlist = xyce_frequency_resistor_netlist(
            "\
noise data executor
.GLOBAL_PARAM mag=1 phase=0
V1 in 0 DC 0 AC {mag} {phase}
R1 in out 1k
R2 out 0 1k
.NOISE V(out) V1 DATA=points
.DATA points
+ mag phase HERTZ
+ 2 20 10
+ 1 10 1
.ENDDATA
.END
",
        );
        let (rows, results) = xyce_engine()
            .run_noise_data_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "V1",
                "points",
                300.15,
                &crate::abort_signal::NoAbort,
            )
            .expect("table-driven noise executes");

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].frequency, 10.0);
        assert_eq!(results[1].frequency, 1.0);
        assert_eq!(rows[0].params.get("mag"), Some(2.0));
        assert_eq!(rows[0].params.get("phase"), Some(20.0));
        assert_eq!(rows[0].params.get("HERTZ"), Some(10.0));
        assert_eq!(rows[1].params.get("mag"), Some(1.0));
        assert_eq!(rows[1].params.get("phase"), Some(10.0));
        assert_eq!(rows[1].params.get("HERTZ"), Some(1.0));
    }

    #[test]
    fn noise_uses_si_unless_the_model_supplies_constants() {
        let temperature = 300.15;
        let current = 2.5e-3;
        let resistance = 750.0;
        let sources = [
            crate::analysis::NoiseSource::shot("Q1:IB".to_string(), 1, 0, current),
            crate::analysis::NoiseSource::thermal("R1".to_string(), 1, 0, resistance),
            crate::analysis::NoiseSource::shot("Q2:IBE".to_string(), 1, 0, current)
                .with_physical_constants(crate::analysis::noise::PhysicalConstants::VBIC_1_3),
        ];

        assert_eq!(
            sources[0].spectral_density(1.0, temperature),
            2.0 * crate::constants::PhysicalConstants::CODATA_2018.electron_charge * current
        );
        assert_eq!(
            sources[1].spectral_density(1.0, temperature),
            4.0 * crate::constants::PhysicalConstants::CODATA_2018.boltzmann * temperature
                / resistance
        );
        assert_eq!(
            sources[2].spectral_density(1.0, temperature),
            2.0 * 1.602189e-19 * current
        );
    }

    #[test]
    fn frequency_resistor_contributes_thermal_noise_at_each_sweep_point() {
        let parallel = xyce_frequency_resistor_netlist(
            "live FREQ noise transfer\n\
             .PARAM RUNTIME_R={FREQ}\n\
             RNOISE out 0 1k\n\
             RF out 0 {RUNTIME_R}\n\
             .END\n",
        );
        let series = xyce_frequency_resistor_netlist(
            "live FREQ port-noise transfer\n\
             .PARAM RUNTIME_R={FREQ}\n\
             VPORT p 0 0\n\
             RNOISE n 0 1k\n\
             RF n p {RUNTIME_R}\n\
             .END\n",
        );
        let frequencies = [10., 100., 10_000.];
        let engine = xyce_engine();
        let voltage = engine
            .run_noise(&parallel, 1, &frequencies, 300.15)
            .unwrap();
        let current = engine
            .run_port_noise_correlation_with_abort(
                &series,
                &["VPORT".into()],
                &frequencies,
                300.15,
                &crate::NoAbort,
            )
            .unwrap();
        let four_kt = 4. * crate::constants::PhysicalConstants::CODATA_2018.boltzmann * 300.15;
        for (i, r) in frequencies.into_iter().enumerate() {
            let z = 1000. * r / (1000. + r);
            let expected_v2 = four_kt * z;
            let expected_i2 = four_kt / (1000. + r);
            let rf = voltage[i]
                .contributions
                .iter()
                .find(|source| source.identity.device.eq_ignore_ascii_case("RF"))
                .unwrap();
            assert!((rf.output_contribution / (four_kt * z * z / r) - 1.).abs() < 1e-9);
            assert!((voltage[i].output_noise_density / expected_v2 - 1.).abs() < 1e-9);
            assert!((current[i].current_correlation[0][0].re / expected_i2 - 1.).abs() < 1e-9);
        }
    }

    #[test]
    fn noise_refreshes_frequency_dependent_behavioral_conductance() {
        let netlist = xyce_frequency_resistor_netlist(
            "live FREQ noise transfer\n\
             .PARAM RUNTIME_R={FREQ}\n\
             RNOISE out 0 1k\n\
             RF out 0 {RUNTIME_R} NOISY=0\n\
             .END\n",
        );
        let results = xyce_engine()
            .run_noise(&netlist, 1, &[10.0, 100.0], 300.15)
            .expect("frequency-dependent noise transfer solves");
        assert_eq!(results.len(), 2);
        assert!(
            results[1].output_noise_density > 80.0 * results[0].output_noise_density,
            "noise operator retained a stale FREQ conductance: {results:?}"
        );
    }

    #[test]
    fn port_noise_refreshes_frequency_dependent_behavioral_conductance() {
        let netlist = xyce_frequency_resistor_netlist(
            "live FREQ port-noise transfer\n\
             .PARAM RUNTIME_R={FREQ}\n\
             VPORT p 0 0\n\
             RNOISE n 0 1k\n\
             RF n p {RUNTIME_R} NOISY=0\n\
             .END\n",
        );
        let results = xyce_engine()
            .run_port_noise_correlation_with_abort(
                &netlist,
                &["VPORT".to_string()],
                &[10.0, 10_000.0],
                300.15,
                &crate::NoAbort,
            )
            .expect("frequency-dependent port-noise transfer solves");
        let low = results[0].current_correlation[0][0].re;
        let high = results[1].current_correlation[0][0].re;
        assert!(
            low > 100.0 * high,
            "port-noise operator retained a stale FREQ conductance: low={low:e}, high={high:e}"
        );
    }

    #[test]
    fn unit_noise_rhs_accepts_unified_branch_equation_ids() {
        let mut rhs = vec![num_complex::Complex64::new(0.0, 0.0); 7];
        Engine::stamp_unit_noise_current_rhs(&mut rhs, 7, 0);

        assert_eq!(rhs[6], num_complex::Complex64::new(1.0, 0.0));
        assert!(rhs[..6].iter().all(|value| *value == 0.0.into()));
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn generated_noise_translation_preserves_identity_table_and_potential_axis() {
        use crate::analysis::{NoiseSourceIdentity, NoiseSourceType};
        use crate::device::veriloga_builtins::{
            BuiltinEvaluatedNoiseSource, GeneratedMappedNoiseDescriptor, GeneratedNoiseDescriptor,
            GeneratedNoiseEndpoint, GeneratedNoiseEvaluation, GeneratedNoiseInjection,
            GeneratedNoiseKind,
        };

        let mut circuit = crate::CircuitData::new();
        let positive = circuit.get_or_create_node("p");
        let branch = circuit.allocate_branch();
        let endpoint = GeneratedNoiseEndpoint {
            local_node: Some(0),
            name: "p",
            is_internal: false,
        };
        let ground = GeneratedNoiseEndpoint {
            local_node: None,
            name: "GND",
            is_internal: false,
        };
        let table_descriptor = GeneratedNoiseDescriptor {
            mechanism: "TABLE_P_GND_CANONICAL",
            label: Some("display label"),
            kind: GeneratedNoiseKind::Table,
            equation: 0,
            is_current: true,
            branch_ordinal: None,
            pos: endpoint,
            neg: ground,
            table_len: 4,
            table_log_interp: false,
        };
        let table = Engine::generated_noise_source(
            &circuit,
            "R1",
            BuiltinEvaluatedNoiseSource {
                mapped: GeneratedMappedNoiseDescriptor {
                    descriptor: table_descriptor,
                    injection: GeneratedNoiseInjection::Current {
                        node_pos: positive,
                        node_neg: 0,
                    },
                },
                evaluation: GeneratedNoiseEvaluation {
                    active: true,
                    psd: 2.0,
                    exponent: None,
                    table_operands: vec![10.0, 4.0, 1.0, 2.0],
                },
            },
        )
        .expect("translate generated table noise");
        assert_eq!(
            table.identity,
            NoiseSourceIdentity::mechanism("R1", "TABLE_P_GND_CANONICAL")
        );
        assert_eq!(table.noise_type, NoiseSourceType::Table);
        assert_eq!(table.node_pos, positive);
        assert_eq!(table.node_neg, 0);
        assert_eq!(table.spectral_density(1.0, 300.15), 4.0);
        assert_eq!(table.spectral_density(10.0, 300.15), 8.0);
        let malformed = Engine::generated_noise_source(
            &circuit,
            "R1",
            BuiltinEvaluatedNoiseSource {
                mapped: GeneratedMappedNoiseDescriptor {
                    descriptor: table_descriptor,
                    injection: GeneratedNoiseInjection::Current {
                        node_pos: positive,
                        node_neg: 0,
                    },
                },
                evaluation: GeneratedNoiseEvaluation {
                    active: true,
                    psd: 1.0,
                    exponent: None,
                    table_operands: vec![1.0, 2.0],
                },
            },
        )
        .expect_err("active generated tables must match their canonical operand count");
        assert!(malformed.to_string().contains("declares 4 operands"));

        for operands in [
            vec![f64::INFINITY, 2.0, 10.0, 4.0],
            vec![1.0, f64::INFINITY, 10.0, 4.0],
            vec![-1.0, 2.0, 10.0, 4.0],
            vec![1.0, -2.0, 10.0, 4.0],
        ] {
            let invalid_point = Engine::generated_noise_source(
                &circuit,
                "R1",
                BuiltinEvaluatedNoiseSource {
                    mapped: GeneratedMappedNoiseDescriptor {
                        descriptor: table_descriptor,
                        injection: GeneratedNoiseInjection::Current {
                            node_pos: positive,
                            node_neg: 0,
                        },
                    },
                    evaluation: GeneratedNoiseEvaluation {
                        active: true,
                        psd: 1.0,
                        exponent: None,
                        table_operands: operands,
                    },
                },
            )
            .expect_err("generated table points must be finite and in-domain");
            assert!(invalid_point.to_string().contains("violates"));
        }

        let duplicate = Engine::generated_noise_source(
            &circuit,
            "R1",
            BuiltinEvaluatedNoiseSource {
                mapped: GeneratedMappedNoiseDescriptor {
                    descriptor: table_descriptor,
                    injection: GeneratedNoiseInjection::Current {
                        node_pos: positive,
                        node_neg: 0,
                    },
                },
                evaluation: GeneratedNoiseEvaluation {
                    active: true,
                    psd: 1.0,
                    exponent: None,
                    table_operands: vec![10.0, 2.0, 10.0, 4.0],
                },
            },
        )
        .expect_err("generated table frequencies must be unique");
        assert!(duplicate.to_string().contains("must be unique"));

        let potential_descriptor = GeneratedNoiseDescriptor {
            mechanism: "WHITE_P_GND_POTENTIAL",
            label: None,
            kind: GeneratedNoiseKind::White,
            equation: 1,
            is_current: false,
            branch_ordinal: Some(0),
            pos: endpoint,
            neg: ground,
            table_len: 0,
            table_log_interp: false,
        };
        let potential = Engine::generated_noise_source(
            &circuit,
            "VNOISE",
            BuiltinEvaluatedNoiseSource {
                mapped: GeneratedMappedNoiseDescriptor {
                    descriptor: potential_descriptor,
                    injection: GeneratedNoiseInjection::Potential { branch },
                },
                evaluation: GeneratedNoiseEvaluation {
                    active: true,
                    psd: 3.0,
                    exponent: None,
                    table_operands: Vec::new(),
                },
            },
        )
        .expect("translate generated potential noise");
        assert_eq!(
            potential.node_pos,
            circuit.num_nodes() + branch,
            "potential noise uses the unified one-based branch equation ID"
        );
        let mut rhs = vec![num_complex::Complex64::new(0.0, 0.0); circuit.matrix_size()];
        Engine::stamp_unit_noise_current_rhs(&mut rhs, potential.node_pos, potential.node_neg);
        assert_eq!(
            rhs[circuit.num_nodes() + branch - 1],
            num_complex::Complex64::new(1.0, 0.0)
        );
    }

    #[cfg(all(feature = "veriloga-model-r2-cmc", feature = "veriloga-builtins-noise"))]
    #[test]
    fn generated_r2_noise_catalog_retains_canonical_mechanisms() {
        let netlist = Netlist::parse(
            r#"
v1 a 0 dc 1
r1 a 0 rmod
.model rmod r2_cmc r=1000 isnoisy=1
.op
.end
"#,
        )
        .expect("R2 noise fixture parses");
        // `r` is an instance parameter of R2_CMC, so a model card carrying it
        // is a Xyce-dialect default rather than a universal one, and outside
        // that dialect the card is refused before any device exists. The
        // subject here is the generated catalog's noise export, so the deck
        // has to be built in the dialect that admits it.
        let engine = xyce_engine().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("R2 circuit builds");
        circuit.begin_veriloga_equilibrium_analysis(3).unwrap();
        circuit
            .prepare_veriloga_equilibrium_analysis_point(3, true, false)
            .unwrap();
        let mut matrix = engine.build_matrix(&circuit).expect("R2 matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("R2 operating point converges");
        engine
            .try_observe_dc_operating_point(&mut circuit, &mut matrix, &solution)
            .unwrap();
        circuit.accept_veriloga_analysis_point().unwrap();
        circuit
            .finish_veriloga_equilibrium_operating_point(3)
            .unwrap();

        let sources = super::collect_noise_processes(&circuit, &solution, 1.0e3)
            .expect("R2 generated noise state initializes");
        let r2_sources = sources
            .iter()
            .filter(|process| process.instance.eq_ignore_ascii_case("r1"))
            .collect::<Vec<_>>();
        assert_eq!(r2_sources.len(), 2, "R2 exports two canonical mechanisms");
        // A generated process carries Xyce's `<kind>_<pos>_<neg>_<label>`
        // name, so DNO(R1,white_n1_n2_thermal) resolves, and the catalog that
        // contribution rows key on names the same mechanisms.
        let mechanisms = r2_sources
            .iter()
            .map(|source| source.mechanism.as_str())
            .collect::<std::collections::HashSet<_>>();
        assert!(mechanisms.contains("WHITE_N1_N2_THERMAL"));
        assert!(mechanisms.contains("FLICKER_N1_N2_FLICKER"));
        let catalog = Engine::veriloga_noise_process_catalog(&circuit);
        let catalogued = catalog
            .iter()
            .filter(|identity| identity.device.eq_ignore_ascii_case("r1"))
            .map(|identity| identity.mechanism.as_deref().expect("named mechanism"))
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(catalogued, mechanisms);
        for source in &r2_sources {
            assert_eq!(source.injections.len(), 1);
            assert_eq!(source.injections[0].node_neg, 0);
            assert!(source.injections[0].node_pos > 0);
        }
        assert!(
            r2_sources
                .iter()
                .find(|source| source.mechanism == "WHITE_N1_N2_THERMAL")
                .expect("thermal mechanism")
                .psd
                > 0.0
        );
    }

    #[cfg(all(
        feature = "veriloga-builtins-noise",
        any(
            feature = "veriloga-model-vbic13",
            feature = "veriloga-model-vbic13-4t"
        )
    ))]
    fn assert_generated_vbic13_noise_initializes(deck: &str, expected_mechanisms: usize) {
        let netlist = Netlist::parse(deck).expect("VBIC13 oracle deck parses");
        // `Q ... LEVEL=11/12` is Xyce's VBIC 1.3 numbering, which every
        // dialect runs on the generated VBIC when the build has it. These are
        // Xyce VANOISE decks, so they are built in the Xyce dialect.
        let engine = xyce_engine().resolved_for_netlist(&netlist);
        let mut circuit = engine
            .build_circuit(&netlist)
            .expect("VBIC13 circuit builds");
        circuit.begin_veriloga_equilibrium_analysis(3).unwrap();
        circuit
            .prepare_veriloga_equilibrium_analysis_point(3, true, false)
            .unwrap();
        let mut matrix = engine.build_matrix(&circuit).expect("VBIC13 matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("VBIC13 operating point converges");
        engine
            .try_observe_dc_operating_point(&mut circuit, &mut matrix, &solution)
            .unwrap();
        circuit.accept_veriloga_analysis_point().unwrap();
        circuit
            .finish_veriloga_equilibrium_operating_point(3)
            .unwrap();

        let sources = super::collect_noise_processes(&circuit, &solution, 1.0e3)
            .expect("VBIC13 generated noise state initializes");
        let vbic = sources
            .iter()
            .filter(|process| process.instance.eq_ignore_ascii_case("q1"))
            .collect::<Vec<_>>();
        assert_eq!(
            vbic.len(),
            expected_mechanisms,
            "Q1 exports one source per canonical mechanism; got {:?}",
            vbic.iter()
                .map(|source| source.mechanism.as_str())
                .collect::<Vec<_>>()
        );
        assert!(vbic.iter().all(|source| source.psd.is_finite()));
        assert!(vbic.iter().all(|source| match source.spectrum {
            super::NoiseProcessSpectrum::Flicker { exponent } => exponent.is_finite(),
            _ => true,
        }));
        // The grouped catalog names logical noise processes independently of
        // their injection equations. Retain every public mechanism identity.
        let catalog = Engine::veriloga_noise_process_catalog(&circuit);
        let mechanisms = catalog
            .iter()
            .filter(|identity| identity.device.eq_ignore_ascii_case("q1"))
            .map(|identity| identity.mechanism.as_deref().expect("named mechanism"))
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            mechanisms.len(),
            expected_mechanisms,
            "generated VBIC13 mechanisms must be distinct: {mechanisms:?}"
        );
    }

    #[cfg(all(feature = "veriloga-model-vbic13", feature = "veriloga-builtins-noise"))]
    #[test]
    fn generated_vbic13_3t_noise_initializes_for_the_new_analysis() {
        assert_generated_vbic13_noise_initializes(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/xyce/Netlists/VANOISE/commonEmitterBjt_vbic13_3T.cir"
            )),
            13,
        );
    }

    #[cfg(all(
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    #[test]
    fn generated_vbic13_4t_noise_initializes_for_the_new_analysis() {
        assert_generated_vbic13_noise_initializes(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/xyce/Netlists/VANOISE/commonEmitterBjt_vbic13.cir"
            )),
            15,
        );
    }

    #[test]
    fn xyce_noise_retains_the_canonical_multi_source_ac_solution() {
        let netlist = Netlist::parse(
            "Noise AC-observable parity\n\
             VIN in 0 0 AC 2 30\n\
             ITRIM out 0 0 AC 750u -40\n\
             R1 in out 1k\n\
             R2 out 0 2k\n\
             .end\n",
        )
        .expect("deck parses");
        let frequencies = [17.0, 2.5e6];
        use crate::config::NoiseReference;
        for reference in [NoiseReference::UnitSource, NoiseReference::AcOutput] {
            let engine = Engine::new(crate::SimulationConfig {
                noise_reference: reference,
                spice_dialect: crate::SpiceDialect::Xyce,
                ..crate::SimulationConfig::default()
            });
            let ac = engine
                .run_ac(&netlist, &frequencies)
                .expect("AC analysis runs");
            let noise = engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "OUT",
                    Some("0"),
                    "vin",
                    &frequencies,
                    300.15,
                    &crate::abort_signal::NoAbort,
                )
                .expect("named noise analysis runs");

            assert_eq!(noise.len(), ac.len());
            for (noise_point, ac_point) in noise.iter().zip(&ac) {
                assert_eq!(noise_point.frequency, ac_point.frequency);
                assert_eq!(noise_point.node_names, ac_point.node_names);
                assert_eq!(noise_point.branch_names, ac_point.branch_names);
                assert_eq!(noise_point.voltages.len(), ac_point.voltages.len());
                assert_eq!(noise_point.currents.len(), ac_point.currents.len());
                for (actual, expected) in noise_point.voltages.iter().zip(&ac_point.voltages) {
                    assert!(
                        (*actual - *expected).norm() <= 1e-13 * expected.norm().max(1.0),
                        "retained voltage {actual:?} differs from AC {expected:?}"
                    );
                }
                for (actual, expected) in noise_point.currents.iter().zip(&ac_point.currents) {
                    assert!(
                        (*actual - *expected).norm() <= 1e-13 * expected.norm().max(1.0),
                        "retained current {actual:?} differs from AC {expected:?}"
                    );
                }

                let output_index = noise_point
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("out"))
                    .expect("output name retained");
                let gain_sq = match reference {
                    // Suppress ITRIM and drive VIN at unity for input referral.
                    NoiseReference::UnitSource => (2.0_f64 / 3.0).powi(2),
                    NoiseReference::AcOutput => noise_point.voltages[output_index].norm_sqr(),
                };
                assert!(gain_sq > 0.0);
                let expected_input_density = noise_point.output_noise_density / gain_sq;
                assert!(
                    (noise_point.input_referred_density - expected_input_density).abs()
                        <= 1e-13 * expected_input_density.max(f64::MIN_POSITIVE),
                    "unexpected input density for {reference:?}"
                );
            }
        }
    }

    #[test]
    fn noise_recovers_a_certified_transpose_for_the_physical_chebyshev_operator() {
        let netlist = Netlist::parse(
            "Physical Chebyshev noise transpose\n\
             .PARAM scaleFactor=10\n\
             V1 1 0 DC 5 AC 1\n\
             R1 1 2 100K\n\
             R2 2 0 100K\n\
             EAMP 3 0 2 0 2\n\
             RS 3 b 1\n\
             C1 b 0 {2.865/scaleFactor}\n\
             L2 b c {0.912/scaleFactor}\n\
             C3 c 0 {3.8774/scaleFactor}\n\
             L4 c d {0.9537/scaleFactor}\n\
             C5 d 0 {3.8774/scaleFactor}\n\
             L6 d e {0.912/scaleFactor}\n\
             C7 e 0 {2.8650/scaleFactor}\n\
             RL e 0 1\n\
             .END\n",
        )
        .expect("physical Chebyshev noise deck parses");

        let engine = Engine::default();
        let mut circuit = engine
            .build_circuit(&netlist)
            .expect("physical Chebyshev circuit builds");
        let mut dc_matrix = engine
            .build_matrix(&circuit)
            .expect("physical Chebyshev matrix builds");
        circuit.link_indices(&dc_matrix);
        let dc_solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut dc_matrix)
            .expect("physical Chebyshev operating point solves");
        let mut ac_matrix = rspice_matrix::ComplexMatrix::from_real_structure(&dc_matrix);
        Engine::try_fill_small_signal_matrix_with_vbic_delay_mode(
            &circuit,
            &mut ac_matrix,
            &dc_solution,
            crate::engine::ac::SmallSignalFrequency::from_hz(1.0e-2),
            crate::engine::ac::SmallSignalAnalysisKind::Noise,
            true,
            true,
        )
        .expect("physical Chebyshev AC operator stamps");
        let output = circuit
            .node_names_sorted()
            .iter()
            .position(|name| name.eq_ignore_ascii_case("e"))
            .expect("output node exists");
        let mut transpose_rhs = vec![num_complex::Complex64::new(0.0, 0.0); circuit.matrix_size()];
        transpose_rhs[output] = num_complex::Complex64::new(1.0, 0.0);
        let mut transpose_solution = Vec::new();
        ac_matrix
            .solve_transpose_into(&transpose_rhs, &mut transpose_solution)
            .expect("strict sparse transpose solve canonicalizes its exact singleton zero");

        let frequencies = [1.0e-2, 1.0e-1, 1.0, 10.0];
        let results = engine
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "e",
                None,
                "V1",
                &frequencies,
                300.15,
                &crate::abort_signal::NoAbort,
            )
            .expect("physical Chebyshev noise operator remains solvable without a shunt");

        assert_eq!(results.len(), frequencies.len());
        for (result, &frequency) in results.iter().zip(&frequencies) {
            assert_eq!(result.frequency, frequency);
            assert!(result.output_noise_density.is_finite());
            assert!(result.output_noise_density > 0.0);
            assert!(result.input_referred_density.is_finite());
            assert!(result.input_gain_squared.is_finite());
            assert!(result.input_gain_squared > 0.0);
            assert!(
                result
                    .voltages
                    .iter()
                    .chain(&result.currents)
                    .all(|value| value.re.is_finite() && value.im.is_finite())
            );
            let contribution_sum = result
                .contributions
                .iter()
                .map(|contribution| contribution.output_contribution)
                .sum::<f64>();
            assert!(
                (contribution_sum - result.output_noise_density).abs()
                    <= 64.0 * f64::EPSILON * result.output_noise_density,
                "noise contribution ledger must close at {frequency} Hz"
            );
        }
    }

    #[test]
    fn named_noise_api_reports_an_unknown_output_node() {
        let netlist = Netlist::parse(
            "Unknown noise output\n\
             V1 in 0 0 AC 1\n\
             R1 in 0 1k\n\
             .end\n",
        )
        .expect("deck parses");
        let error = Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "missing",
                None,
                "V1",
                &[1.0e3],
                300.15,
                &crate::abort_signal::NoAbort,
            )
            .expect_err("unknown output must fail");
        assert!(error.to_string().contains("missing"));
    }

    #[test]
    fn port_noise_correlation_is_hermitian_and_matches_a_series_resistor() {
        // Plain voltage sources are short-circuit probes. RF annotations
        // would add physical termination resistors to this standalone circuit.
        let netlist = Netlist::parse(
            "Series resistor port-noise fixture\n\
             V1 p1 0 0\n\
             R1 p1 p2 50\n\
             V2 p2 0 0\n\
             .end\n",
        )
        .expect("deck parses");
        let temperature = 300.15;
        let frequencies = [1.0e3, 1.0e9];
        let ports = vec!["V1".to_string(), "v2".to_string()];
        let results = Engine::default()
            .run_port_noise_correlation_with_abort(
                &netlist,
                &ports,
                &frequencies,
                temperature,
                &crate::NoAbort,
            )
            .expect("port-noise analysis runs");
        assert_eq!(results.len(), frequencies.len());

        let expected = 4.0 * crate::constants::K_BOLTZMANN * temperature / 50.0;
        for (point, frequency) in results.iter().zip(frequencies) {
            assert_eq!(point.frequency.to_bits(), frequency.to_bits());
            assert_eq!(point.current_correlation.len(), 2);
            let cy = &point.current_correlation;
            let tolerance = expected * 1.0e-11;
            assert!((cy[0][0].re - expected).abs() <= tolerance);
            assert!((cy[1][1].re - expected).abs() <= tolerance);
            assert!((cy[0][1].re + expected).abs() <= tolerance);
            assert!((cy[1][0].re + expected).abs() <= tolerance);
            assert_eq!(cy[0][0].im, 0.0);
            assert_eq!(cy[1][1].im, 0.0);
            assert_eq!(cy[1][0], cy[0][1].conj());
        }
    }

    #[test]
    fn port_noise_correlation_rejects_duplicate_and_unknown_ports() {
        let netlist = Netlist::parse("ports\nV1 p1 0 0\nR1 p1 0 50\n.end\n").expect("deck parses");
        let engine = Engine::default();
        let duplicate = vec!["V1".to_string(), "v1".to_string()];
        let error = engine
            .run_port_noise_correlation_with_abort(
                &netlist,
                &duplicate,
                &[1.0e3],
                300.15,
                &crate::NoAbort,
            )
            .expect_err("duplicate port is rejected")
            .to_string();
        assert!(error.contains("listed more than once"), "{error}");

        let missing = vec!["Vmissing".to_string()];
        let error = engine
            .run_port_noise_correlation_with_abort(
                &netlist,
                &missing,
                &[1.0e3],
                300.15,
                &crate::NoAbort,
            )
            .expect_err("unknown port is rejected")
            .to_string();
        assert!(error.contains("was not found"), "{error}");
    }

    /// onoise_spectrum and onoise_q1_rbp tables of [`RB_NOISE_DECK`] from
    /// ngspice pre-master-48 (built from the branch tip, f14a632a52), in its
    /// default root-spectral-density units. That build carries ngspice
    /// commit 5c4e9ab1d, which moved RBP's thermal noise from the RE nodes
    /// (ei, e) onto RBP itself (bp, cx) and added RS, Iccp and a new Ibex
    /// shot source to the total density; every other per-source density of
    /// this deck is unchanged from ngspice-47 and ngspice-46. With the
    /// parasitic PNP off, a source across RBP only reaches the output through
    /// CJEP/CJCP, so RBP falls from 7.45e-10 to 1.9e-13..1.9e-11 V/sqrt(Hz)
    /// and the total by 1.1e-4. ngspice-47's own per-source table, less its
    /// misplaced RBP term, gives these totals to 1e-7, and LTspice 26.1.1
    /// reads ngspice-47's misplaced 7.45e-10 for RBP.
    const RB_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/vbic_noise_rb_ngspice48pre.dat");

    /// onoise table of [`RB_NOISE_DECK`] from Xyce 7.10 run as its 4-terminal
    /// VBIC 1.3 (LEVEL=12), which carries RBP's thermal noise across RBP. The
    /// deck's parameters mean the same in VBIC 1.3, and Xyce agrees with
    /// ngspice pre-master-48's total to 5e-6, against 1.1e-4 for the
    /// misplaced source. (QSPICE's VBIC has no noise sources at all.)
    const RB_NOISE_XYCE_ORACLE: &str =
        include_str!("../../tests/testdata/vbic_noise_rb_xyce710.dat");

    /// A low-impedance-driven CE stage with large RBX/RBI: the parasitic
    /// base-resistance thermal sources dominate the output noise, so this
    /// deck is blind to nothing the vbicnoise.c port added — unlike the
    /// shipped regression deck, whose 100k network swamps them.
    const RB_NOISE_DECK: &str = "\
VBIC base resistance noise testbench

V1 VCC 0 5
VIN B 0 DC 0.78 AC 1
RC VCC C 1k
Q1 C B 0 0 N1

.OPTIONS NOACCT

.NOISE v(c) VIN DEC 5 100k 10Meg

.MODEL N1 NPN LEVEL=4
+ IS=1e-16 IBEI=1e-18 IBEN=5e-15 IBCI=2e-17 IBCN=5e-15 RCX=10
+ RCI=60 RBX=100 RBI=400 RE=2 RS=20 RBP=40 VEF=10 VER=4 IKF=2e-3
+ CJE=1e-13 CJC=2e-14 CJEP=1e-13 CJCP=4e-13 VO=2 GAMM=2e-11 HRCF=2
+ QCO=1e-12 TF=10e-12 TR=100e-12

.END
";

    /// onoise_spectrum table of [`DIODE_FLICKER_DECK`] from the official
    /// ngspice-46 binary, in its default root-spectral-density units.
    const DIODE_FLICKER_ORACLE: &str =
        include_str!("../../tests/testdata/diode_flicker_ngspice46.dat");

    /// Forward-biased diode with KF flicker at AF=1.3 and instance M=3:
    /// the low-frequency rows are flicker-lifted above the white floor,
    /// and the non-unity AF makes the multiplicity folding observable.
    const DIODE_FLICKER_DECK: &str = "\
Diode flicker noise testbench

V1 IN 0 DC 0.7 AC 1
R1 IN A 100
D1 A 0 DM M=3

.OPTIONS NOACCT

.NOISE v(a) V1 DEC 5 10 100k

.MODEL DM D IS=1e-14 N=1.8 RS=5 CJO=2e-12 KF=1e-12 AF=1.3

.END
";

    /// Diode KF flicker and the externalized-RS source set must reproduce
    /// the official binary, including the m-folding at AF != 1.
    #[test]
    fn diode_flicker_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            DIODE_FLICKER_DECK,
            DIODE_FLICKER_ORACLE,
            "a",
            "V1",
            DEC5_10_100K,
            5e-3,
            "diode flicker",
        );
    }

    /// onoise tables of [`MOS_FLICKER_DECK`] (default NLEV) and its NLEV=0
    /// variant from the official ngspice-46 binary.
    const MOS_FLICKER_NLEV2_ORACLE: &str =
        include_str!("../../tests/testdata/mos_flicker_nlev2_ngspice46.dat");
    const MOS_FLICKER_NLEV0_ORACLE: &str =
        include_str!("../../tests/testdata/mos_flicker_nlev0_ngspice46.dat");

    /// A common-source stage whose low-frequency output noise is flicker
    /// dominated, with AF=1.2 and instance M=2 so both the geometry
    /// normalization and the multiplicity recombination under the folded
    /// width are oracle-observable. The default card exercises the NLEV=2
    /// gm²-law mos1set.c selects when NLEV is not given.
    const MOS_FLICKER_DECK: &str = "\
MOS flicker noise testbench

V1 VDD 0 5
VIN G 0 DC 1.5 AC 1
RD VDD D 10k
M1 D G 0 0 NM W=20u L=2u M=2

.OPTIONS NOACCT

.NOISE v(d) VIN DEC 5 10 100k

.MODEL NM NMOS LEVEL=1 VTO=1.0 KP=60u TOX=20n LD=0.2u
+ CGSO=2e-10 CGDO=2e-10 KF=2e-26 AF=1.2

.END
";

    fn assert_noise_matches_oracle(deck: &str, oracle_table: &str, label: &str) {
        assert_onoise_matches(deck, oracle_table, "d", "VIN", DEC5_10_100K, 5e-3, label);
    }

    /// onoise table of [`GP_RCRE_NOISE_DECK`] from the official ngspice-46
    /// binary.
    const GP_RCRE_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/gp_rcre_noise_ngspice46.dat");

    /// A Gummel-Poon CE stage with RB=0 and dominant collector/emitter
    /// resistances: the builder externalizes RC and RE onto real internal
    /// nodes, so their thermal noise and the prime-node shot injection are
    /// the whole story this deck tells. The base-prime promotion (RB > 0)
    /// is the remaining GP noise increment and is deliberately absent here.
    const GP_RCRE_NOISE_DECK: &str = "\
GP collector emitter resistance noise testbench

V1 VCC 0 5
VIN B 0 DC 0.78 AC 1
RC VCC C 1k
Q1 C B 0 QN

.OPTIONS NOACCT

.NOISE v(c) VIN DEC 5 10k 100Meg

.MODEL QN NPN IS=1e-16 BF=100 BR=2 RB=0 RC=200 RE=50
+ CJE=2e-12 CJC=1e-12 TF=3e-10 TR=5e-9

.END
";

    /// onoise table of [`MOS_RDRS_NOISE_DECK`] from the official ngspice-46
    /// binary.
    const MOS_RDRS_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/mos_rdrs_noise_ngspice46.dat");

    /// A common-source stage whose card carries RD=2k and RS=1k: the source
    /// degeneration reshapes the operating point and gain while both
    /// resistances add thermal noise at the internal nodes, so the rows pin
    /// the previously unparsed drain/source ohmic resistances end to end.
    const MOS_RDRS_NOISE_DECK: &str = "\
MOS drain source resistance noise testbench

V1 VDD 0 5
VIN G 0 DC 1.5 AC 1
RD VDD D 10k
M1 D G 0 0 NM W=20u L=2u

.OPTIONS NOACCT

.NOISE v(d) VIN DEC 2 1k 100k

.MODEL NM NMOS LEVEL=1 VTO=1.0 KP=60u TOX=20n LD=0.2u RD=2k RS=1k
+ CGSO=2e-10 CGDO=2e-10

.END
";

    /// onoise table of the DTEMP=150 variant of [`MOS_RDRS_NOISE_DECK`]
    /// from the official ngspice-46 binary.
    const MOS_DTEMP_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/mos_dtemp_noise_ngspice46.dat");

    #[test]
    fn classic_mos_noise_catalog_owns_series_sources_and_retains_inactive_flicker() {
        let netlist = Netlist::parse(MOS_RDRS_NOISE_DECK).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let output = circuit.get_node_by_name("d").expect("output node");
        let result = engine
            .run_noise_with_input_source(&netlist, output, None, "VIN", &[1.0e3], 300.15)
            .expect("noise analysis runs")
            .into_iter()
            .next()
            .expect("one noise point");

        let contribution = |probe: &str| {
            let probe = crate::analysis::NoiseContributionProbe::parse(probe)
                .expect("contribution probe parses");
            result.contribution(&probe).expect("mechanism is valid")
        };
        let rd = contribution("DNO(M1,RD)");
        let rs = contribution("DNO(m1,rs)");
        let id = contribution("DNO(M1,id)");
        let fn_noise = contribution("DNO(m1,FN)");
        assert!(rd > 0.0, "externalized RD must contribute under M1");
        assert!(rs > 0.0, "externalized RS must contribute under M1");
        assert!(id > 0.0, "channel thermal noise must contribute under M1");
        assert_eq!(fn_noise, 0.0, "KF=0 keeps valid FN inactive");
        let whole = contribution("DNO(M1)");
        let parts = rd + rs + id + fn_noise;
        assert!((whole - parts).abs() <= 1.0e-14 * whole.max(parts));
    }

    /// Instance DTEMP must heat the channel thermal source and both
    /// externalized drain/source resistances exactly as mos1noi.c does
    /// (shot-free deck: every noise source is temperature-bearing).
    #[test]
    fn mos_dtemp_noise_matches_the_ngspice46_oracle() {
        let deck = MOS_RDRS_NOISE_DECK.replace(
            "M1 D G 0 0 NM W=20u L=2u",
            "M1 D G 0 0 NM W=20u L=2u DTEMP=150",
        );
        assert_ne!(deck, MOS_RDRS_NOISE_DECK);
        assert_onoise_matches(
            &deck,
            MOS_DTEMP_NOISE_ORACLE,
            "d",
            "VIN",
            DEC2_1K_100K,
            5e-3,
            "MOS DTEMP",
        );
    }

    /// The externalized MOS drain/source resistances must reproduce the
    /// official binary's operating point and noise.
    #[test]
    fn mos_rdrs_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            MOS_RDRS_NOISE_DECK,
            MOS_RDRS_NOISE_ORACLE,
            "d",
            "VIN",
            DEC2_1K_100K,
            5e-3,
            "MOS RD/RS",
        );
    }

    /// onoise table of [`DIODE_DTEMP_NOISE_DECK`] from the official
    /// ngspice-46 binary.
    const DIODE_DTEMP_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/diode_dtemp_noise_ngspice46.dat");

    /// A forward-biased diode at DTEMP=150 whose series resistance carries a
    /// comparable share of the output noise: dionoise.c heats the RS thermal
    /// source by the instance offset while shot noise stays
    /// temperature-free, so the row values pin the device-resistor
    /// instance-temperature plumbing.
    const DIODE_DTEMP_NOISE_DECK: &str = "\
Diode instance temperature noise testbench

V1 IN 0 DC 0.75 AC 1
R1 IN A 50
D1 A 0 DM DTEMP=150

.OPTIONS NOACCT

.NOISE v(a) V1 DEC 2 1k 100k

.MODEL DM D IS=1e-14 N=1.5 RS=200 CJO=1p

.END
";

    #[test]
    fn passive_parasitics_share_the_owners_instance_temperature() {
        let noise = |device: &str, instance: &str| {
            let netlist = Netlist::parse(&format!(
                "Hot parasitic\nVIN in 0 AC 1\nR0 in out 1k noiseless\n\
                 {device} {instance}\n.end\n"
            ))
            .unwrap();
            Engine::default()
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "out",
                    None,
                    "VIN",
                    &[1.0],
                    300.15,
                    &crate::NoAbort,
                )
                .unwrap()[0]
                .output_noise_density
        };
        // A noiseless drive holds the transfer fixed. Johnson PSD is proportional to T.
        for device in [
            "L1 out 0 1u Rser=1",
            "C1 out 0 1u Rpar=1k M=3",
            "R1 out 0 1k Rpar=500",
        ] {
            let ambient = noise(device, "");
            assert!(ambient > 0.0);
            for setting in ["TEMP=87 DTEMP=-40", "DTEMP=60"] {
                let ratio = noise(device, setting) / ambient;
                assert!(
                    (ratio - 360.15 / 300.15).abs() < 1e-10,
                    "{device} {setting} {ratio}"
                );
            }
        }
    }

    #[test]
    fn diode_series_noise_uses_absolute_temp_or_ambient_plus_dtemp() {
        use crate::engine::{SimulationConfig, SpiceDialect};
        let noise = |dialect, ambient: f64, tnom: f64, instance: &str| {
            let net = Netlist::parse(&format!(
                "Diode thermal noise\nVIN in 0 DC 0 AC 1\nR1 in out 1k noiseless\nD1 out 0 dm {instance}\n\
                 .model dm D(IS=1f RS=1k CJO=1u)\n.options TNOM={tnom}\n.end\n"
            )).unwrap();
            let temperature = ambient + 273.15;
            let engine = Engine::new(SimulationConfig {
                spice_dialect: dialect,
                temperature,
                ..Default::default()
            });
            engine
                .run_noise_named_with_input_source_and_abort(
                    &net,
                    "out",
                    None,
                    "VIN",
                    &[1e6],
                    temperature,
                    &crate::NoAbort,
                )
                .unwrap()[0]
                .output_noise_density
                .sqrt()
        };
        let primary = SpiceDialect::BestAvailable;
        let reference = noise(primary, 27.0, 27.0, "");
        assert!((reference / 2.03569e-9 - 1.0).abs() < 1e-3);
        for ambient in [27.0, 57.0] {
            for tnom in [20.0, 27.0, 40.0] {
                let run = |instance: &str| noise(primary, ambient, tnom, instance);
                let at_ambient = run("");
                for instance in [format!("TEMP={ambient}"), "DTEMP=0".into()] {
                    assert!((run(&instance) / at_ambient - 1.0).abs() < 1e-9);
                }
                let hot = run(&format!("TEMP={}", ambient + 10.0));
                assert!((run("DTEMP=10") / hot - 1.0).abs() < 1e-9);
                assert!(hot > at_ambient);
            }
        }
        let ng = |instance| noise(SpiceDialect::Ngspice, 27.0, 27.0, instance);
        assert!((ng("TEMP=27") / ng("") - (327.15_f64 / 300.15).sqrt()).abs() < 1e-6);
    }

    /// The externalized diode series resistance must heat its thermal noise
    /// by the instance DTEMP exactly as the official binary does.
    #[test]
    fn diode_dtemp_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            DIODE_DTEMP_NOISE_DECK,
            DIODE_DTEMP_NOISE_ORACLE,
            "a",
            "V1",
            DEC2_1K_100K,
            5e-3,
            "diode DTEMP",
        );
    }

    /// onoise table of [`RES_DTEMP_NOISE_DECK`] from the official ngspice-46
    /// binary.
    const RES_DTEMP_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/res_dtemp_noise_ngspice46.dat");

    /// Two equal resistors where one carries DTEMP=150: its thermal noise
    /// runs 150 K hotter (nevalsrc.c THERMNOISE 4k·(CKTtemp+dtemp)·g) while
    /// its resistance is unchanged, so the divider's output noise cleanly
    /// separates the instance-temperature semantics from everything else.
    const RES_DTEMP_NOISE_DECK: &str = "\
Resistor instance temperature noise testbench

V1 IN 0 DC 0 AC 1
R1 IN OUT 10k
R2 OUT 0 10k DTEMP=150

.OPTIONS NOACCT

.NOISE v(out) V1 DEC 2 1k 100k

.END
";

    /// Per-instance DTEMP must heat a resistor's thermal noise exactly as
    /// the official binary does.
    #[test]
    fn resistor_dtemp_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            RES_DTEMP_NOISE_DECK,
            RES_DTEMP_NOISE_ORACLE,
            "out",
            "V1",
            DEC2_1K_100K,
            2e-3,
            "resistor DTEMP",
        );
    }

    /// onoise table of [`GP_RB_NOISE_DECK`] from the official ngspice-46
    /// binary.
    const GP_RB_NOISE_ORACLE: &str = include_str!("../../tests/testdata/gp_rb_noise_ngspice46.dat");

    /// The quantifying deck for the GP noise gap: RB=500 driven from a
    /// low-impedance source, where the base-resistance thermal noise
    /// referred through the stage gain dominates the output (the binary
    /// reports five times the amplitude shot noise alone produces). Without
    /// RBM the base resistance is constant — ngspice defaults RBM to RB,
    /// zeroing the qb-modulated part — so the externalized base node
    /// carries the whole story.
    const GP_RB_NOISE_DECK: &str = "\
GP base resistance noise check

V1 VCC 0 5
VIN B 0 DC 0.78 AC 1
RC VCC C 1k
Q1 C B 0 QN

.OPTIONS NOACCT

.NOISE v(c) VIN DEC 2 100k 10Meg

.MODEL QN NPN IS=1e-16 BF=100 BR=2 RB=500 RC=10 RE=2
+ CJE=2e-12 CJC=1e-12 TF=3e-10 TR=5e-9

.END
";

    /// The acceptance gate for the GP base-resistance increment: closing
    /// the factor-five deficit required the base-prime node in the matrix.
    /// The promotion lands as one piece with its limiting discipline: the
    /// constant base part externalizes onto a real resistor, the device
    /// update replaces its junction voltages per Newton iterate via pnjlim
    /// against the previous iterate (bjtload.c), the companion anchors at
    /// the limited point, a limited iterate reports nonconvergence
    /// (CKTnoncon), and Newton takes full node steps for GP circuits. A
    /// first topology-only attempt passed this gate but broke the general
    /// suite 8/8 -> 5/8 through the engine-side clamp acting on the bare
    /// junction.
    #[test]
    fn gp_rb_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            GP_RB_NOISE_DECK,
            GP_RB_NOISE_ORACLE,
            "c",
            "VIN",
            NoiseSweepGrid {
                points_per_decade: 2,
                fstart: 1e5,
                fstop: 1e7,
            },
            1e-2,
            "Gummel-Poon RB",
        );
    }

    #[test]
    fn gp_noise_catalog_owns_parasitics_and_retains_inactive_flicker() {
        let netlist = Netlist::parse(GP_RB_NOISE_DECK).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let output = circuit.get_node_by_name("c").expect("output node");
        let result = engine
            .run_noise_with_input_source(&netlist, output, None, "VIN", &[1.0e5], 300.15)
            .expect("noise analysis runs")
            .into_iter()
            .next()
            .expect("one noise point");

        let contribution = |probe: &str| {
            let probe = crate::analysis::NoiseContributionProbe::parse(probe)
                .expect("contribution probe parses");
            result.contribution(&probe).expect("mechanism is valid")
        };
        let mechanisms = ["rc", "RB", "re", "IC", "ib"]
            .map(|mechanism| contribution(&format!("DNO(q1,{mechanism})")));
        assert!(mechanisms.iter().all(|value| *value > 0.0));
        let fn_noise = contribution("DNO(Q1,FN)");
        assert_eq!(fn_noise, 0.0, "KF=0 keeps valid GP FN inactive");
        let parts = mechanisms.into_iter().sum::<f64>() + fn_noise;
        let whole = contribution("DNO(Q1)");
        assert!((whole - parts).abs() <= 1.0e-14 * whole.max(parts));
    }

    /// onoise table of the DTEMP=150 variant of the VBIC rb deck from
    /// ngspice pre-master-48, with its onoise_q1_rbp column (see
    /// [`RB_NOISE_ORACLE`]; ngspice-47's per-source table less its misplaced
    /// RBP term gives these totals to 3e-7), and of the GP rc/re deck from
    /// the official ngspice-46 binary.
    const VBIC_DTEMP_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/vbic_dtemp_noise_ngspice48pre.dat");
    const GP_DTEMP_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/gp_dtemp_noise_ngspice46.dat");

    /// The frequency grid an output-noise comparison is run over.
    #[derive(Clone, Copy)]
    struct NoiseSweepGrid {
        points_per_decade: usize,
        fstart: f64,
        fstop: f64,
    }

    /// `DEC 5 10 100k`, the flicker decks' sweep.
    const DEC5_10_100K: NoiseSweepGrid = NoiseSweepGrid {
        points_per_decade: 5,
        fstart: 10.0,
        fstop: 1e5,
    };

    /// `DEC 2 1k 100k`, the DTEMP and RD/RS decks' sweep.
    const DEC2_1K_100K: NoiseSweepGrid = NoiseSweepGrid {
        points_per_decade: 2,
        fstart: 1e3,
        fstop: 1e5,
    };

    /// `DEC 5 10 100Meg`, the BSIM3/BSIM4 decks' sweep.
    const DEC5_10_100MEG: NoiseSweepGrid = NoiseSweepGrid {
        points_per_decade: 5,
        fstart: 10.0,
        fstop: 1e8,
    };

    /// `DEC 5 100k 10Meg`, the VBIC resistance and DTEMP decks' sweep.
    const DEC5_100K_10MEG: NoiseSweepGrid = NoiseSweepGrid {
        points_per_decade: 5,
        fstart: 1e5,
        fstop: 1e7,
    };

    fn assert_onoise_matches(
        deck: &str,
        oracle_table: &str,
        output_node: &str,
        input_source: &str,
        grid: NoiseSweepGrid,
        gate: f64,
        label: &str,
    ) {
        let results = noise_sweep(deck, output_node, input_source, grid);
        let oracle = oracle_column(oracle_table, 1);
        assert_eq!(results.len(), oracle.len(), "{label}: grids must match");
        for (result, (freq_ref, onoise_ref)) in results.iter().zip(&oracle) {
            assert_on_oracle_grid(result, *freq_ref, label);
            let onoise = result.output_noise_rms();
            let relative = (onoise - onoise_ref).abs() / onoise_ref;
            assert!(
                relative <= gate,
                "{label}: onoise at {:e} Hz: ours {:.6e} vs oracle {:.6e} (rel {:.3e})",
                freq_ref,
                onoise,
                onoise_ref,
                relative,
            );
        }
    }

    /// One device mechanism's output density against an oracle table column
    /// (V/sqrt(Hz), as ngspice prints `onoise_<device>_<mechanism>`).
    #[allow(clippy::too_many_arguments)]
    fn assert_mechanism_onoise_matches(
        deck: &str,
        oracle_table: &str,
        column: usize,
        output_node: &str,
        input_source: &str,
        grid: NoiseSweepGrid,
        probe: &str,
        gate: f64,
        label: &str,
    ) {
        let probe = crate::analysis::NoiseContributionProbe::parse(probe)
            .expect("contribution probe parses");
        let results = noise_sweep(deck, output_node, input_source, grid);
        let oracle = oracle_column(oracle_table, column);
        assert_eq!(results.len(), oracle.len(), "{label}: grids must match");
        for (result, (freq_ref, density_ref)) in results.iter().zip(&oracle) {
            assert_on_oracle_grid(result, *freq_ref, label);
            let density = result
                .contribution(&probe)
                .expect("mechanism is valid")
                .sqrt();
            let relative = (density - density_ref).abs() / density_ref;
            assert!(
                relative <= gate,
                "{label}: density at {:e} Hz: ours {:.6e} vs oracle {:.6e} (rel {:.3e})",
                freq_ref,
                density,
                density_ref,
                relative,
            );
        }
    }

    fn noise_sweep(
        deck: &str,
        output_node: &str,
        input_source: &str,
        grid: NoiseSweepGrid,
    ) -> Vec<crate::analysis::NoiseResult> {
        let NoiseSweepGrid {
            points_per_decade,
            fstart,
            fstop,
        } = grid;
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let output = circuit.get_node_by_name(output_node).expect("output node");
        let frequencies = crate::analysis::ac::ac_sweep_frequencies(
            crate::netlist::FreqVariation::Dec,
            points_per_decade,
            fstart,
            fstop,
        );
        engine
            .run_noise_with_input_source(&netlist, output, None, input_source, &frequencies, 300.15)
            .expect("noise analysis runs")
    }

    /// `(frequency, column)` pairs of a whitespace-separated oracle table.
    fn oracle_column(oracle_table: &str, column: usize) -> Vec<(f64, f64)> {
        oracle_table
            .lines()
            .filter(|line| !line.trim_start().starts_with('#') && !line.trim().is_empty())
            .map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                (fields[0].parse().unwrap(), fields[column].parse().unwrap())
            })
            .collect()
    }

    fn assert_on_oracle_grid(result: &crate::analysis::NoiseResult, freq_ref: f64, label: &str) {
        let tolerance = 1e-6 * freq_ref.abs().max(1.0);
        assert!(
            (result.frequency - freq_ref).abs() <= tolerance,
            "{label}: frequency grid diverged from the oracle at {:e} Hz: ours {:.8e} vs oracle {:.8e}",
            freq_ref,
            result.frequency,
            freq_ref,
        );
    }

    const BSIM4_MODELS45: &str = crate::device::mosfet::oracle_cards::BSIM4V8_MODELS45;
    const BSIM4_FNOI1_TNOI0_ORACLE: &str =
        include_str!("../../tests/testdata/bsim4_fnoi1_tnoi0_noise_ngspice46.dat");
    const BSIM4_FNOI0_TNOI0_ORACLE: &str =
        include_str!("../../tests/testdata/bsim4_fnoi0_tnoi0_noise_ngspice46.dat");
    const BSIM4_TNOI2_ORACLE: &str =
        include_str!("../../tests/testdata/bsim4_tnoi2_noise_ngspice46.dat");
    const BSIM4_TNOI1_SERIES_ORACLE: &str =
        include_str!("../../tests/testdata/bsim4_tnoi1_series_noise_ngspice46.dat");
    const BSIM4_RDSMOD1_TNOI1_ORACLE: &str =
        include_str!("../../tests/testdata/bsim4_rdsmod1_tnoi1_noise_ngspice46.dat");
    const BSIM4_RBODYMOD1_ORACLE: &str =
        include_str!("../../tests/testdata/bsim4_rbodymod1_noise_ngspice46.dat");
    const BSIM3_MODELS018: &str = crate::device::mosfet::oracle_cards::BSIM3V3_MODELS018;
    const BSIM3_NOIMOD1_ORACLE: &str =
        include_str!("../../tests/testdata/bsim3_noimod1_noise_ngspice46.dat");
    const BSIM3_NOIMOD2_ORACLE: &str =
        include_str!("../../tests/testdata/bsim3_noimod2_noise_ngspice46.dat");

    fn bsim3_noise_deck(model_header_suffix: &str) -> String {
        let models = if model_header_suffix.is_empty() {
            BSIM3_MODELS018.to_string()
        } else {
            BSIM3_MODELS018.replace(
                ".model n018 nmos level=49",
                &format!(".model n018 nmos level=49 {model_header_suffix}"),
            )
        };
        format!(
            "BSIM3 noise oracle deck\n\n\
             VDD VDD 0 1.8\n\
             VIN IN 0 DC 0.9 AC 1\n\
             RD VDD OUT 3k\n\
             M1 OUT IN 0 0 n018 W=1u L=0.18u AD=0.2p AS=0.2p PD=2.4u PS=2.4u NRD=0 NRS=0\n\n\
             .OPTIONS NOACCT RELTOL=1e-6\n\
             .NOISE v(out) VIN DEC 5 10 100Meg\n\n\
             {models}\n\n\
             .END\n"
        )
    }

    fn bsim4_noise_deck(model_header_suffix: &str) -> String {
        let models = if model_header_suffix.is_empty() {
            BSIM4_MODELS45.to_string()
        } else {
            BSIM4_MODELS45.replace(
                ".model n45 nmos level=54 version=4.8",
                &format!(".model n45 nmos level=54 version=4.8 {model_header_suffix}"),
            )
        };
        format!(
            "BSIM4 noise oracle deck\n\n\
             VDD VDD 0 1.1\n\
             VIN IN 0 DC 0.75 AC 1\n\
             RD VDD OUT 3k\n\
             M1 OUT IN 0 0 n45 W=1u L=45n AD=0.1p AS=0.1p PD=2.2u PS=2.2u NRD=0 NRS=0\n\n\
             .OPTIONS NOACCT RELTOL=1e-6\n\
             .NOISE v(out) VIN DEC 5 10 100Meg\n\n\
             {models}\n\n\
             .END\n"
        )
    }

    fn bsim4_noise_deck_with_load_and_instance(
        model_header_suffix: &str,
        load_resistance: f64,
        instance_suffix: &str,
    ) -> String {
        let models = if model_header_suffix.is_empty() {
            BSIM4_MODELS45.to_string()
        } else {
            BSIM4_MODELS45.replace(
                ".model n45 nmos level=54 version=4.8",
                &format!(".model n45 nmos level=54 version=4.8 {model_header_suffix}"),
            )
        };
        format!(
            "BSIM4 noise oracle deck\n\n\
             VDD VDD 0 1.1\n\
             VIN IN 0 DC 0.75 AC 1\n\
             RD VDD OUT {load_resistance}\n\
             M1 OUT IN 0 0 n45 W=1u L=45n AD=0.1p AS=0.1p PD=2.2u PS=2.2u {instance_suffix}\n\n\
             .OPTIONS NOACCT RELTOL=1e-6\n\
             .NOISE v(out) VIN DEC 5 10 100Meg\n\n\
             {models}\n\n\
             .END\n"
        )
    }

    #[test]
    fn exact_disabled_bsim_physical_flicker_is_omitted_at_collection() {
        let bsim3 =
            collected_noise_sources_for_deck(&bsim3_noise_deck("NOIMOD=2 NOIA=0 NOIB=0 NOIC=0"));
        assert!(
            bsim3.iter().all(|source| {
                source.noise_type != crate::analysis::noise::NoiseSourceType::Bsim3Flicker
            }),
            "zero BSIM3 trap densities must disable physical flicker exactly"
        );

        let bsim4 = collected_noise_sources_for_deck(&bsim4_noise_deck(
            "FNOIMOD=1 TNOIMOD=0 NOIA=0 NOIB=0 NOIC=0",
        ));
        assert!(
            bsim4.iter().all(|source| {
                source.noise_type != crate::analysis::noise::NoiseSourceType::Bsim4Flicker
            }),
            "zero BSIM4 trap densities must disable physical flicker exactly"
        );
    }

    #[test]
    fn active_bsim_physical_flicker_underflow_fails_closed() {
        let mut bsim3 = collected_noise_sources_for_deck(&bsim3_noise_deck("NOIMOD=2"))
            .into_iter()
            .find(|source| {
                source.noise_type == crate::analysis::noise::NoiseSourceType::Bsim3Flicker
            })
            .expect("active BSIM3 physical flicker source");
        let bsim3_model = std::sync::Arc::make_mut(
            bsim3
                .bsim3_flicker
                .as_mut()
                .expect("BSIM3 source carries its physical model"),
        );
        bsim3_model.oxide_trap_density_a = f64::MIN_POSITIVE;
        bsim3_model.oxide_trap_density_b = 0.0;
        bsim3_model.oxide_trap_density_c = 0.0;
        assert_eq!(bsim3.spectral_density(1.0e3, 300.15), 0.0);
        assert!(
            Engine::evaluated_noise_density(&bsim3, 1.0e3, 300.15)
                .expect_err("active BSIM3 PSD underflow must fail")
                .to_string()
                .contains("underflowed to zero")
        );

        let mut bsim4 = collected_noise_sources_for_deck(&bsim4_noise_deck("FNOIMOD=1 TNOIMOD=0"))
            .into_iter()
            .find(|source| {
                source.noise_type == crate::analysis::noise::NoiseSourceType::Bsim4Flicker
            })
            .expect("active BSIM4 physical flicker source");
        let bsim4_model = std::sync::Arc::make_mut(
            bsim4
                .bsim4_flicker
                .as_mut()
                .expect("BSIM4 source carries its physical model"),
        );
        bsim4_model.oxide_trap_density_a = f64::MIN_POSITIVE;
        bsim4_model.oxide_trap_density_b = 0.0;
        bsim4_model.oxide_trap_density_c = 0.0;
        assert_eq!(bsim4.spectral_density(1.0e3, 300.15), 0.0);
        assert!(
            Engine::evaluated_noise_density(&bsim4, 1.0e3, 300.15)
                .expect_err("active BSIM4 PSD underflow must fail")
                .to_string()
                .contains("underflowed to zero")
        );
    }

    #[test]
    fn bsim4_default_flicker_noise_matches_the_ngspice46_oracle() {
        let deck = bsim4_noise_deck("");
        assert_onoise_matches(
            &deck,
            BSIM4_FNOI1_TNOI0_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-2,
            "bsim4-fnoi1-tnoi0",
        );
    }

    #[test]
    fn bsim4_legacy_flicker_noise_matches_the_ngspice46_oracle() {
        let deck = bsim4_noise_deck("FNOIMOD=0 TNOIMOD=0 KF=2e-24 AF=1.3 EF=0.8");
        assert_onoise_matches(
            &deck,
            BSIM4_FNOI0_TNOI0_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-2,
            "bsim4-fnoi0-tnoi0",
        );
    }

    #[test]
    fn bsim4_tnoi2_correlated_thermal_noise_matches_the_ngspice46_oracle() {
        let deck = bsim4_noise_deck("FNOIMOD=0 TNOIMOD=2 KF=0");
        assert_onoise_matches(
            &deck,
            BSIM4_TNOI2_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-2,
            "bsim4-tnoi2",
        );
    }

    #[test]
    fn bsim4_tnoi1_series_noise_adjustment_matches_the_ngspice46_oracle() {
        let deck = bsim4_noise_deck_with_load_and_instance(
            "FNOIMOD=0 TNOIMOD=1 KF=0",
            150.0,
            "NRD=80 NRS=80",
        );
        assert_onoise_matches(
            &deck,
            BSIM4_TNOI1_SERIES_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-4,
            "bsim4-tnoi1-series",
        );
    }

    #[test]
    fn bsim4_rdsmod1_tnoi1_external_series_noise_matches_the_ngspice46_oracle() {
        let deck = bsim4_noise_deck_with_load_and_instance(
            "FNOIMOD=0 TNOIMOD=1 KF=0 RDSMOD=1 RDW=300 RSW=280 RDWMIN=20 RSWMIN=18",
            150.0,
            "NRD=80 NRS=80",
        );
        assert_onoise_matches(
            &deck,
            BSIM4_RDSMOD1_TNOI1_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-4,
            "bsim4-rdsmod1-tnoi1",
        );
    }

    #[test]
    fn bsim4_rbodymod1_substrate_resistor_noise_matches_the_ngspice46_oracle() {
        let deck = bsim4_noise_deck(
            "RBODYMOD=1 RBPB=5 RBPD=15 RBPS=15 RBDB=15 RBSB=15 GBMIN=1e-10 \
             FNOIMOD=0 TNOIMOD=0 KF=0",
        );
        assert_onoise_matches(
            &deck,
            BSIM4_RBODYMOD1_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-4,
            "bsim4-rbodymod1",
        );
    }

    #[test]
    fn bsim4_rbodymod1_collects_all_substrate_resistor_noise_sources() {
        let deck = bsim4_noise_deck(
            "RBODYMOD=1 RBPB=5 RBPD=15 RBPS=15 RBDB=15 RBSB=15 GBMIN=1e-10 \
             FNOIMOD=0 TNOIMOD=0 KF=0",
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        circuit.update_nonlinear(&solution);

        let device = &circuit.bsim4v8.devices[0];
        let expected = [
            (
                "RBPS",
                device.node_bulk,
                device.node_source_body,
                device.core.inst.body_prime_source_conductance,
            ),
            (
                "RBPD",
                device.node_bulk,
                device.node_drain_body,
                device.core.inst.body_prime_drain_conductance,
            ),
            (
                "RBPB",
                device.node_bulk,
                device.node_bulk_external,
                device.core.inst.body_prime_bulk_conductance,
            ),
            (
                "RBSB",
                device.node_bulk_external,
                device.node_source_body,
                device.core.inst.body_source_bulk_conductance,
            ),
            (
                "RBDB",
                device.node_bulk_external,
                device.node_drain_body,
                device.core.inst.body_drain_bulk_conductance,
            ),
        ];

        let (sources, _) = Engine::collect_noise_sources(&circuit, &solution);
        // The body network is five mechanisms of one card, not five devices,
        // so each is found by the mechanism it names under M1.
        for (name, node_pos, node_neg, conductance) in expected {
            let source = sources
                .iter()
                .find(|source| {
                    source.identity.device.eq_ignore_ascii_case("m1")
                        && source
                            .identity
                            .mechanism
                            .as_deref()
                            .is_some_and(|mechanism| mechanism.eq_ignore_ascii_case(name))
                })
                .unwrap_or_else(|| {
                    panic!("{name} thermal noise missing; sources={sources:#?}");
                });
            assert_eq!(source.noise_type.label(), "thermal");
            assert_eq!(source.node_pos, node_pos, "{name} positive node");
            assert_eq!(source.node_neg, node_neg, "{name} negative node");
            let expected_resistance = 1.0 / (conductance * device.multiplier.max(0.0));
            let rel = (source.parameter - expected_resistance).abs() / expected_resistance;
            assert!(
                rel <= 1e-12,
                "{name} resistance: got {:.12e}, expected {:.12e}, rel {:.3e}",
                source.parameter,
                expected_resistance,
                rel,
            );
        }
    }

    #[test]
    fn bsim4_rbodymod2_bodymode1_collects_only_body_prime_bulk_noise_source() {
        let deck = bsim4_noise_deck(
            "RBODYMOD=2 RBPB=5 RBPD=15 RBPS=15 RBDB=15 RBSB=15 GBMIN=1e-10 \
             FNOIMOD=0 TNOIMOD=0 KF=0",
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        circuit.update_nonlinear(&solution);

        let device = &circuit.bsim4v8.devices[0];
        assert_eq!(device.core.inst.body_resistance_mode, 1);

        let (sources, _) = Engine::collect_noise_sources(&circuit, &solution);
        let mut rbody_names = sources
            .iter()
            .filter(|source| source.identity.device.eq_ignore_ascii_case("m1"))
            .filter_map(|source| source.identity.mechanism.as_deref())
            .map(str::to_ascii_lowercase)
            .filter(|mechanism| {
                matches!(
                    mechanism.as_str(),
                    "rbps" | "rbpd" | "rbpb" | "rbsb" | "rbdb"
                )
            })
            .collect::<Vec<_>>();
        rbody_names.sort();
        assert_eq!(
            rbody_names,
            vec!["rbpb".to_string()],
            "RBODYMOD=2 bodymode=1 should only expose rbpb thermal noise; sources={sources:#?}",
        );

        let rbpb = sources
            .iter()
            .find(|source| {
                source.identity.device.eq_ignore_ascii_case("m1")
                    && source
                        .identity
                        .mechanism
                        .as_deref()
                        .is_some_and(|mechanism| mechanism.eq_ignore_ascii_case("rbpb"))
            })
            .expect("M1 RBPB thermal noise source");
        assert_eq!(rbpb.node_pos, device.node_bulk);
        assert_eq!(rbpb.node_neg, device.node_bulk_external);
        let expected_resistance =
            1.0 / (device.core.inst.body_prime_bulk_conductance * device.multiplier.max(0.0));
        let rel = (rbpb.parameter - expected_resistance).abs() / expected_resistance;
        assert!(
            rel <= 1e-12,
            "m1.rbpb resistance: got {:.12e}, expected {:.12e}, rel {:.3e}",
            rbpb.parameter,
            expected_resistance,
            rel,
        );
    }

    #[test]
    fn bsim3_noimod1_noise_matches_the_ngspice46_oracle() {
        let deck = bsim3_noise_deck("NOIMOD=1 KF=2e-24 AF=1.2 EF=0.9");
        assert_onoise_matches(
            &deck,
            BSIM3_NOIMOD1_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-2,
            "bsim3-noimod1",
        );
    }

    #[test]
    fn bsim3_noise_catalog_owns_series_sources_and_retains_inactive_flicker() {
        let deck = bsim3_noise_deck("")
            .replace("rsh=0", "rsh=100")
            .replace("NRD=0 NRS=0", "NRD=1 NRS=1");
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let output = circuit.get_node_by_name("out").expect("output node");
        let result = engine
            .run_noise_with_input_source(&netlist, output, None, "VIN", &[1.0e3], 300.15)
            .expect("noise analysis runs")
            .into_iter()
            .next()
            .expect("one noise point");

        let contribution = |probe: &str| {
            let probe = crate::analysis::NoiseContributionProbe::parse(probe)
                .expect("contribution probe parses");
            result.contribution(&probe).expect("mechanism is valid")
        };
        let rd = contribution("DNO(M1,RD)");
        let rs = contribution("DNO(m1,rs)");
        let id = contribution("DNO(M1,id)");
        let fn_noise = contribution("DNO(m1,FN)");
        assert!(rd > 0.0, "lowered BSIM3 RD must contribute under M1");
        assert!(rs > 0.0, "lowered BSIM3 RS must contribute under M1");
        assert!(
            id > 0.0,
            "BSIM3 channel thermal noise must contribute under M1"
        );
        assert_eq!(fn_noise, 0.0, "KF=0 keeps valid BSIM3 FN inactive");
        let whole = contribution("DNO(M1)");
        let parts = rd + rs + id + fn_noise;
        assert!((whole - parts).abs() <= 1.0e-14 * whole.max(parts));
    }

    #[test]
    #[should_panic(expected = "frequency grid diverged")]
    fn bsim_noise_oracle_helper_rejects_shifted_frequency_grid() {
        let shifted_oracle = BSIM3_NOIMOD1_ORACLE
            .lines()
            .map(|line| {
                if line.trim_start().starts_with('#') || line.trim().is_empty() {
                    return line.to_string();
                }

                let mut fields = line.split_whitespace();
                let freq: f64 = fields.next().unwrap().parse().unwrap();
                let onoise: f64 = fields.next().unwrap().parse().unwrap();
                format!("{:.8e} {:.8e}", freq * 1.01, onoise)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let deck = bsim3_noise_deck("NOIMOD=1 KF=2e-24 AF=1.2 EF=0.9");

        assert_onoise_matches(
            &deck,
            &shifted_oracle,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-2,
            "bsim3-shifted-grid",
        );
    }

    #[test]
    fn bsim3_noimod2_noise_matches_the_ngspice46_oracle() {
        let deck = bsim3_noise_deck("NOIMOD=2");
        assert_onoise_matches(
            &deck,
            BSIM3_NOIMOD2_ORACLE,
            "out",
            "VIN",
            DEC5_10_100MEG,
            5e-2,
            "bsim3-noimod2",
        );
    }

    /// Instance DTEMP must heat the VBIC internal-resistance thermal model
    /// sources and reshape the operating point through the device
    /// temperature scaling exactly as ngspice does. Xyce's VBIC 1.3 is no
    /// oracle here: its temperature mapping differs from older VBIC's and it
    /// reads 2.5 percent above ngspice at DTEMP=150.
    #[test]
    fn vbic_dtemp_noise_matches_the_ngspice_pre48_oracle() {
        let deck = RB_NOISE_DECK.replace("Q1 C B 0 0 N1", "Q1 C B 0 0 N1 DTEMP=150");
        assert_ne!(deck, RB_NOISE_DECK);
        assert_onoise_matches(
            &deck,
            VBIC_DTEMP_NOISE_ORACLE,
            "c",
            "VIN",
            DEC5_100K_10MEG,
            VBIC_RB_NGSPICE_GATE,
            "vbic-dtemp",
        );
        assert_mechanism_onoise_matches(
            &deck,
            VBIC_DTEMP_NOISE_ORACLE,
            2,
            "c",
            "VIN",
            DEC5_100K_10MEG,
            "DNO(q1,rbp)",
            VBIC_RB_NGSPICE_GATE,
            "vbic-dtemp rbp",
        );
    }

    /// Instance DTEMP must heat the externalized GP collector/emitter
    /// resistances exactly as bjtnoise.c does. The band stops at 10 MHz:
    /// above it the +150 K junction-capacitance temperature scaling
    /// diverges from the binary by ~1.7 percent at 100 MHz, a GP
    /// cap-temperature fidelity boundary separate from the noise heating
    /// under test here.
    #[test]
    fn gp_dtemp_noise_matches_the_ngspice46_oracle() {
        let deck = GP_RCRE_NOISE_DECK
            .replace("Q1 C B 0 QN", "Q1 C B 0 QN DTEMP=150")
            .replace(
                ".NOISE v(c) VIN DEC 5 10k 100Meg",
                ".NOISE v(c) VIN DEC 5 10k 10Meg",
            );
        assert_ne!(deck, GP_RCRE_NOISE_DECK);
        assert_onoise_matches(
            &deck,
            GP_DTEMP_NOISE_ORACLE,
            "c",
            "VIN",
            NoiseSweepGrid {
                points_per_decade: 5,
                fstart: 1e4,
                fstop: 1e7,
            },
            1e-2,
            "gp-dtemp",
        );
    }

    /// The externalized GP collector/emitter resistances must reproduce the
    /// official binary's noise on a deck they dominate.
    #[test]
    fn gp_rcre_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            GP_RCRE_NOISE_DECK,
            GP_RCRE_NOISE_ORACLE,
            "c",
            "VIN",
            NoiseSweepGrid {
                points_per_decade: 5,
                fstart: 1e4,
                fstop: 1e8,
            },
            1e-2,
            "Gummel-Poon RC/RE",
        );
    }

    /// onoise table of [`JFET_FLICKER_DECK`] from the official ngspice-46
    /// binary.
    const JFET_FLICKER_ORACLE: &str =
        include_str!("../../tests/testdata/jfet_flicker_ngspice46.dat");

    /// A common-source JFET stage with flicker-dominated low-frequency
    /// noise; AF=1.4 with instance M=2 makes the per-finger multiplicity
    /// recombination observable against the binary.
    const JFET_FLICKER_DECK: &str = "\
JFET flicker noise testbench

V1 VDD 0 12
VIN G 0 DC -0.5 AC 1
RD VDD D 2k
J1 D G 0 JN M=2

.OPTIONS NOACCT

.NOISE v(d) VIN DEC 5 10 100k

.MODEL JN NJF VTO=-2 BETA=1m LAMBDA=0 RD=10 RS=10 CGS=2p CGD=2p
+ KF=1e-16 AF=1.4

.END
";

    /// onoise tables of [`RES_FLICKER_DECK`] and its quiet-R2 variant from
    /// the official ngspice-46 binary.
    const RES_FLICKER_ORACLE: &str = include_str!("../../tests/testdata/res_flicker_ngspice46.dat");
    const RES_QUIET_ORACLE: &str = include_str!("../../tests/testdata/res_quiet_ngspice46.dat");

    /// A current-carrying semiconductor resistor with model-card flicker:
    /// KF at AF=1.5 over the effective noise area
    /// `(L−2·SHORT)^LF·(W−2·NARROW)^WF`, lifting the low-frequency rows
    /// well above the thermal floor.
    const RES_FLICKER_DECK: &str = "\
Resistor flicker noise testbench

V1 IN 0 DC 2 AC 1
R1 IN OUT RMOD L=20u W=2u
R2 OUT 0 1k

.OPTIONS NOACCT

.NOISE v(out) V1 DEC 5 10 100k

.MODEL RMOD R RSH=100 KF=1e-22 AF=1.5 SHORT=0.5u NARROW=0.2u

.END
";

    /// resnoise.c flicker (with the effective-noise-area folding) must
    /// reproduce the official binary.
    #[test]
    fn resistor_flicker_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            RES_FLICKER_DECK,
            RES_FLICKER_ORACLE,
            "out",
            "V1",
            DEC5_10_100K,
            5e-3,
            "res-flicker",
        );
    }

    /// The `noisy=0` instance switch must silence a resistor's thermal and
    /// flicker noise exactly as resnoise.c skips quiet instances.
    #[test]
    fn quiet_resistor_noise_matches_the_ngspice46_oracle() {
        let deck = RES_FLICKER_DECK.replace("R2 OUT 0 1k", "R2 OUT 0 1k NOISY=0");
        assert_ne!(deck, RES_FLICKER_DECK);
        assert_onoise_matches(
            &deck,
            RES_QUIET_ORACLE,
            "out",
            "V1",
            DEC5_10_100K,
            5e-3,
            "res-quiet",
        );
    }

    /// onoise table of the DTEMP=150 variant of [`JFET_FLICKER_DECK`] from
    /// the official ngspice-46 binary.
    const JFET_DTEMP_NOISE_ORACLE: &str =
        include_str!("../../tests/testdata/jfet_dtemp_noise_ngspice46.dat");

    /// Instance DTEMP must heat the JFET channel thermal source and the
    /// externalized drain/source resistances exactly as jfetnoi.c does
    /// (the flicker component is temperature-free, isolating the heating
    /// to the white floor).
    #[test]
    fn jfet_dtemp_noise_matches_the_ngspice46_oracle() {
        let deck = JFET_FLICKER_DECK.replace("J1 D G 0 JN M=2", "J1 D G 0 JN M=2 DTEMP=150");
        assert_ne!(deck, JFET_FLICKER_DECK);
        assert_onoise_matches(
            &deck,
            JFET_DTEMP_NOISE_ORACLE,
            "d",
            "VIN",
            DEC5_10_100K,
            1e-2,
            "jfet-dtemp",
        );
    }

    /// The jfetnoi.c flicker law (per-finger current with an explicit
    /// multiplicity factor) must reproduce the official binary under this
    /// model's folded-beta representation.
    #[test]
    fn jfet_flicker_noise_matches_the_ngspice46_oracle() {
        assert_onoise_matches(
            JFET_FLICKER_DECK,
            JFET_FLICKER_ORACLE,
            "d",
            "VIN",
            DEC5_10_100K,
            5e-3,
            "JFET flicker",
        );
    }

    /// Qualify the legacy equations using actual DC branch currents and a
    /// numerical gate derivative. ngspice-46 b1noi.c/b2noi.c mistakenly use
    /// integer state offsets for cd/gm, so its raw noise output is no oracle.
    #[test]
    fn legacy_bsim_noise_matches_current_and_transconductance_equations() {
        for level in [4, 5] {
            let mobility = if level == 4 {
                "MUZ=400 MUS=500 VDD=2"
            } else {
                "MU0=400 MUS0=500"
            };
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                for (vds, vgs, vbs, dl, dw, tox, m, nf, af) in [
                    (2.0, 1.5, 0.0, 0.0, 0.0, 0.03, 1.0, 1.0, 1.3),
                    (-0.2, 1.5, -0.3, 0.2, 0.1, 0.04, 2.5, 2.0, 0.0),
                    (0.0, -1.0, 0.2, 0.1, 0.05, 0.02, 0.5, 3.0, -0.5),
                ] {
                    let deck = |gate| {
                        format!(
                            "Legacy BSIM source equations\nVD d 0 {}\nVG g 0 {}\nVB b 0 {}\nM1 d g 0 b mm W=0.5u L=1u M={m} NF={nf} AD=1p AS=1p\n.model mm {kind}(LEVEL={level} VFB=-0.7 PHI=0.6 {mobility} TOX={tox} DL={dl} DW={dw} JS=1e4 KF=1e-28 AF={af} NLEV=0 EF=0.7 TNOIA=7 GAMMA_NOISE=8)\n.options rspice_dialect=ngspice\n.options GMIN=0 RELTOL=1e-9 ABSTOL=1e-15 VNTOL=1e-12\n.end\n",
                            p * vds,
                            p * gate,
                            p * vbs,
                        )
                    };
                    let drain_current = |gate| {
                        let netlist = Netlist::parse(&deck(gate)).unwrap();
                        let dc = Engine::default()
                            .resolved_for_netlist(&netlist)
                            .run_dc_op(&netlist)
                            .unwrap();
                        -dc.branch_currents[dc
                            .branch_names
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case("VD"))
                            .unwrap()]
                    };
                    let current = drain_current(vgs);
                    let sources = collected_noise_sources_for_deck(&deck(vgs));
                    let flicker = mechanism(&sources, "M1", "FN").unwrap();
                    let cox = 3.453e-13 / (tox * 1e-4);
                    for frequency in [100.0, 10_000.0] {
                        let expected =
                            1e-28 * m * nf * (current.abs() / (m * nf)).max(1e-38).powf(af)
                                / (frequency * (0.5 - dw) * 1e-6 * (1.0 - dl) * 1e-6 * cox * cox);
                        let actual = flicker.spectral_density(frequency, 300.15);
                        assert!(
                            (actual - expected).abs() < expected * 2e-7,
                            "L{level} {kind} VDS={vds} AF={af} f={frequency}: {actual:e} vs {expected:e}"
                        );
                    }
                    let step = 1e-5;
                    let gm = ((drain_current(vgs + step) - drain_current(vgs - step))
                        / (2.0 * step))
                        .abs();
                    let expected = 4.0 * crate::constants::K_BOLTZMANN * 300.15 * (2.0 / 3.0) * gm;
                    let actual = mechanism(&sources, "M1", "ID")
                        .map_or(0.0, |source| source.spectral_density(100.0, 300.15));
                    assert!(
                        (actual - expected).abs() < 1e-35 + expected * 2e-5,
                        "L{level} {kind} VDS={vds} thermal: {actual:e} vs {expected:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn mos_nlev3_channel_noise_matches_independent_ngspice_reference() {
        // ngspice-46 intrinsic drain-noise density divided by 4*kB*T.
        // A unit-gain CCVS observes current through the clamped drain source.
        let references = [
            (1, 1.4, 0.0, 0.0, 0.0010000000000000005),
            (1, 1.4, 0.1, 0.0, 0.0008809523809523815),
            (1, 1.4, 2.0, 0.0, 0.000666666666666667),
            (1, 1.4, 0.1, 0.2, 0.0010092865141025549),
            (1, 1.4, 0.1, -0.5, 0.0006094569936987759),
            (1, 1.2, -0.2, -0.2, 0.0007777777777777783),
            (2, 1.4, 0.0, 0.0, 0.0009929314165294236),
            (2, 1.4, 0.1, 0.0, 0.0008300142534355684),
            (2, 1.4, 2.0, 0.0, 0.000661954277686282),
            (2, 1.4, 0.1, 0.2, 0.0009359458690425503),
            (2, 1.4, 0.1, -0.5, 0.0005660329944891453),
            (2, 1.2, -0.2, -0.2, 0.0007059349196179217),
            (3, 1.4, 0.0, 0.0, 0.0009865360314846151),
            (3, 1.4, 0.1, 0.0, 0.0008386600588941182),
            (3, 1.4, 2.0, 0.0, 0.0006576906876564103),
            (3, 1.4, 0.1, 0.2, 0.000947672581782392),
            (3, 1.4, 0.1, -0.5, 0.0005654887205203613),
            (3, 1.2, -0.2, -0.2, 0.0007202905401095076),
        ];
        for (level, vg, vd, vb, expected) in references {
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                let extra = match level {
                    1 => "",
                    2 => "VMAX=1e5 DELTA=0.2",
                    _ => "VMAX=1e5 DELTA=0.2 THETA=0.1 KAPPA=0.2 WD=0.1u XL=0.2u XW=0.3u",
                };
                let sources = collected_noise_sources_for_deck(&format!(
                    "NLEV3 reference\nVD d 0 {}\nVG g 0 {}\nVB b 0 {}\nM1 d g 0 b mm W=2u L=1u M=5\n.model mm {kind}(LEVEL={level} VTO={p} KP=100u TOX=20n GAMMA=0.4 PHI=0.6 LAMBDA=0.1 LD=0.1u IS=0 NLEV=3 GDSNOI=2 {extra})\n.options GMIN=0 RELTOL=1e-9 ABSTOL=1e-14 VNTOL=1e-11\n.end\n",
                    p * vd,
                    p * vg,
                    p * vb
                ));
                let source = mechanism(&sources, "M1", "ID").unwrap();
                let actual = source.spectral_density(1000.0, 300.15)
                    / (4.0 * crate::constants::K_BOLTZMANN * 300.15);
                assert!(
                    (actual - expected).abs() < expected * 5e-8,
                    "L{level} {kind} Vg={vg} Vd={vd} Vb={vb}: {actual:e} vs {expected:e}"
                );
            }
        }
    }

    #[test]
    fn classic_mos_flicker_uses_signed_exponents_terminal_current_and_explicit_laws() {
        use crate::Value;
        use crate::config::MosNoiseModel;
        use crate::config::{SimulationConfig, SpiceDialect};
        for (dialect, law) in [
            (SpiceDialect::Ngspice, MosNoiseModel::Nlev),
            (SpiceDialect::Xyce, MosNoiseModel::Nlev),
            (SpiceDialect::Ngspice, MosNoiseModel::FixedCurrent),
            (SpiceDialect::Xyce, MosNoiseModel::FixedCurrent),
        ] {
            for level in [1, 2, 3, 6, 9] {
                if dialect == SpiceDialect::Xyce && level == 9 {
                    continue;
                }
                for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                    let geometry = if matches!(level, 3 | 9) {
                        "WD=0.1u XL=0.2u XW=0.3u"
                    } else {
                        ""
                    };
                    let deck = |gate: Value, noise: &str| {
                        format!(
                            "Classic MOS noise laws\nVD d 0 {}\nVG g 0 {}\nVB b 0 {}\nM1 d g 0 b mm W=2u L=1u M=2.5 NF=2\n.model mm {kind}(LEVEL={level} VTO=1 KP=100u KC=100u TOX=20n LD=0.1u IS=1n {geometry} {noise})\n.options GMIN=0 RELTOL=1e-9 ABSTOL=1e-14 VNTOL=1e-11\n.end\n",
                            p * 0.2,
                            p * gate,
                            p * 0.4
                        )
                    };
                    let current = |gate| {
                        let result =
                            Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
                                .run_dc_op(&Netlist::parse(&deck(gate, "")).unwrap())
                                .unwrap();
                        -result.branch_currents[result
                            .branch_names
                            .iter()
                            .position(|s| s.eq_ignore_ascii_case("VD"))
                            .unwrap()]
                    };
                    let id = current(1.4).abs() / 5.0;
                    let gm = ((current(1.4 + 1e-5) - current(1.4 - 1e-5)) / 2e-5).abs() / 5.0;
                    let cox = 3.9 * 8.854_214_871e-12 / 20e-9;
                    for nlev in 0..=3 {
                        for (af, ef) in [(-0.5, -0.25), (0.0, 0.0), (1.3, 1.2)] {
                            let sources = collected_noise_sources_for_deck_with_law(
                                &deck(1.4, &format!("KF=1e-24 AF={af} EF={ef} NLEV={nlev}")),
                                dialect,
                                law,
                            );
                            let source = mechanism(&sources, "M1", "FN").unwrap();
                            for f in [0.1_f64, 1000.0, 1e6] {
                                let ng_width = if level == 3 { 1.8e-6 } else { 2e-6 };
                                let expected = if law == MosNoiseModel::FixedCurrent || level == 9 {
                                    let width = if level == 9 { 1.8e-6 } else { 2e-6 };
                                    5e-24 * id.powf(af) / (f * width * 0.8e-6 * cox * cox)
                                } else {
                                    match nlev {
                                        0 => {
                                            5e-24 * id.powf(af)
                                                / (f.powf(ef) * 0.8e-6 * 0.8e-6 * cox)
                                        }
                                        1 => {
                                            5e-24 * id.powf(af)
                                                / (f.powf(ef) * ng_width * 0.8e-6 * cox)
                                        }
                                        _ => {
                                            5e-24 * gm * gm / (f.powf(af) * ng_width * 0.8e-6 * cox)
                                        }
                                    }
                                };
                                let actual = source.spectral_density(f, 300.15);
                                assert!(
                                    (actual - expected).abs() < expected * 2e-7,
                                    "{dialect:?} L{level} {kind} NLEV={nlev} AF={af} EF={ef} f={f}: {actual:e} vs {expected:e}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn classic_mos_flicker_retains_the_reference_current_floor_at_cutoff() {
        use crate::config::MosNoiseModel;
        use crate::config::SpiceDialect;
        for (dialect, law) in [
            (SpiceDialect::Ngspice, MosNoiseModel::Nlev),
            (SpiceDialect::Xyce, MosNoiseModel::Nlev),
            (SpiceDialect::Ngspice, MosNoiseModel::FixedCurrent),
            (SpiceDialect::Xyce, MosNoiseModel::FixedCurrent),
        ] {
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                for nlev in 0..=3 {
                    for af in [-0.5, 0.0, 1.0] {
                        let sources = collected_noise_sources_for_deck_with_law(
                            &format!(
                                "MOS cutoff noise\nVG g 0 {}\nM1 0 g 0 0 mm W=2u L=1u M=5\n.model mm {kind}(VTO=1 TOX=20n KF=1e-24 NLEV={nlev} AF={af} EF=0)\n.end\n",
                                -p
                            ),
                            dialect,
                            law,
                        );
                        let source = mechanism(&sources, "M1", "FN");
                        if law == MosNoiseModel::Nlev && nlev >= 2 {
                            assert!(source.is_none(), "zero gm disables the gm-squared law");
                        } else {
                            let cox = 3.9 * 8.854_214_871e-12 / 20e-9;
                            let expected = if law == MosNoiseModel::FixedCurrent {
                                5e-24 * (1e-38_f64).powf(af) / (1000.0 * 2e-12 * cox * cox)
                            } else {
                                5e-24 * (1e-38_f64).powf(af)
                                    / (if nlev == 0 { 1e-12 } else { 2e-12 } * cox)
                            };
                            let actual = source.unwrap().spectral_density(1000.0, 300.15);
                            assert!(
                                (actual - expected).abs() < expected * 1e-12,
                                "{dialect:?} NLEV={nlev} AF={af}: {actual:e} vs {expected:e}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn legacy_bsim_flicker_preserves_zero_current_floor_and_signed_exponents() {
        for level in [4, 5] {
            for af in [-0.5, 0.0, 1.3] {
                let sources = collected_noise_sources_for_deck(&format!(
                    "Legacy BSIM zero-current noise\nVG g 0 -1\nM1 0 g 0 0 mm W=1u L=1u M=2.5\n.model mm NMOS(LEVEL={level} TOX=0.03 KF=1e-28 AF={af})\n.options rspice_dialect=ngspice\n.end\n"
                ));
                let source = mechanism(&sources, "M1", "FN").unwrap();
                let cox = 3.453e-13 / (0.03 * 1e-4);
                let expected = 2.5e-28 * (1e-38_f64).powf(af) / (100.0 * 1e-12 * cox * cox);
                let actual = source.spectral_density(100.0, 300.15);
                assert!(
                    (actual - expected).abs() < expected * 1e-12,
                    "L{level} AF={af}: {actual:e} vs {expected:e}"
                );
            }
        }
    }

    #[test]
    fn legacy_bsim_flicker_evaluates_unrepresentable_coefficients_in_band() {
        for level in [4, 5] {
            for (kf, m, af) in [(1e300, 2.5, 1), (f64::from_bits(1), 1e-200, -6)] {
                let sources = collected_noise_sources_for_deck(&format!(
                    "Legacy BSIM coefficient range\nVG g 0 -1\nM1 0 g 0 0 mm W=1u L=1u M={m}\n.model mm NMOS(LEVEL={level} TOX=0.03 KF={kf} AF={af})\n.options rspice_dialect=ngspice\n.end\n"
                ));
                let source = mechanism(&sources, "M1", "FN").unwrap();
                assert_ne!(source.parameter_exponent, 0);
                let cox = 3.453e-13 / (0.03 * 1e-4);
                let expected = (kf * (1e-38_f64).powi(af)) / (100.0 * 1e-12 * cox * cox) * m;
                let actual = source.try_spectral_density(100.0, 300.15).unwrap();
                assert!(expected.is_normal());
                assert!(
                    (actual - expected).abs() < expected * 3e-13,
                    "L{level} KF={kf} M={m} AF={af}: {actual:e} vs {expected:e}"
                );
                let mut nonrepresentable = source.clone();
                nonrepresentable.parameter_exponent = i32::MAX;
                assert!(
                    nonrepresentable
                        .try_spectral_density(100.0, 300.15)
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn legacy_bsim_active_flicker_rejects_invalid_normalization() {
        for level in [4, 5] {
            for (params, reason) in [
                ("TOX=0.03 KF=-1", "KF"),
                ("TOX=0 KF=1e-28", "TOX"),
                ("TOX=-0.03 KF=1e-28", "TOX"),
                ("TOX=0.03 DL=1 KF=1e-28", "effective"),
                ("TOX=0.03 DW=0.5 KF=1e-28", "effective"),
            ] {
                let netlist = Netlist::parse(&format!(
                    "Invalid legacy BSIM noise\nM1 0 0 0 0 mm W=0.5u L=1u\n.model mm NMOS(LEVEL={level} {params})\n.options rspice_dialect=ngspice\n.end\n"
                )).unwrap();
                let engine = Engine::default().resolved_for_netlist(&netlist);
                let error = match engine.build_circuit(&netlist) {
                    Err(error) => error,
                    Ok(circuit) => {
                        let Err(error) = Engine::try_collect_noise_sources(
                            &circuit,
                            &vec![0.0; circuit.matrix_size()],
                            engine.config.mos_noise_model,
                        ) else {
                            panic!("L{level} {params}: invalid active flicker noise was accepted");
                        };
                        error
                    }
                };
                let error = error.to_string();
                assert!(
                    error.contains("M1") && error.contains(reason),
                    "L{level} {params}: {error}"
                );
            }
        }
    }

    #[test]
    fn legacy_bsim_flicker_output_transfer_matches_resistor_reference() {
        for level in [4, 5] {
            let mobility = if level == 4 {
                "MUZ=400 MUS=500 VDD=2"
            } else {
                "MU0=400 MUS0=500"
            };
            for kf in [0.0, 1e-28] {
                let netlist = Netlist::parse(&format!(
                    "Legacy BSIM noise transfer\nVDD supply 0 2\nVIN gate 0 DC 1.5 AC 1\nRL supply drain 1k\nM1 drain gate 0 0 mm L=1u W=0.5u\n.model mm NMOS(LEVEL={level} VFB=-0.7 PHI=0.6 TOX=0.03 {mobility} KF={kf} AF=1.3)\n.options rspice_dialect=ngspice\n.end\n"
                )).unwrap();
                let engine = Engine::default().resolved_for_netlist(&netlist);
                let circuit = engine.build_circuit(&netlist).unwrap();
                let output = circuit.get_node_by_name("drain").unwrap();
                let dc = engine.run_dc_op(&netlist).unwrap();
                let current = dc.branch_currents[dc
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("VDD"))
                    .unwrap()]
                .abs();
                let results = engine
                    .run_noise_with_input_source(
                        &netlist,
                        output,
                        None,
                        "VIN",
                        &[100.0, 10_000.0],
                        300.15,
                    )
                    .unwrap();
                for result in results {
                    let flicker = result
                        .contribution(
                            &crate::analysis::NoiseContributionProbe::parse("DNO(M1,FN)").unwrap(),
                        )
                        .unwrap();
                    let resistor = result
                        .contribution(
                            &crate::analysis::NoiseContributionProbe::parse("DNO(RL)").unwrap(),
                        )
                        .unwrap();
                    // Both Norton sources span AC ground and drain, so their
                    // output-PSD ratio cancels the circuit transfer impedance.
                    let actual = flicker / resistor
                        * (4.0 * crate::constants::K_BOLTZMANN * 300.15 / 1000.0);
                    let cox = 3.453e-13 / (0.03 * 1e-4);
                    let expected =
                        kf * current.powf(1.3) / (result.frequency * 0.5e-6 * 1e-6 * cox * cox);
                    if kf == 0.0 {
                        assert_eq!(actual, 0.0, "inactive FN stays in the contribution catalog");
                    } else {
                        assert!(
                            (actual - expected).abs() < expected * 2e-7,
                            "L{level} f={}: {actual:e} vs {expected:e}",
                            result.frequency
                        );
                    }
                }
            }
        }
    }

    /// Independent parallel devices must sum to the same output spectrum,
    /// including width-dependent channel equations and every flicker law.
    #[test]
    fn classic_mos_multiplicity_noise_matches_independent_parallel_devices() {
        for level in [1, 2, 3, 4, 5, 6, 9] {
            for nlev in [0, 1, 2, 3] {
                let geometry = match level {
                    2 | 3 | 9 => "TOX=30n DELTA=1",
                    4 => "TOX=0.03 VFB=-0.7 PHI=0.6 VDD=2 MUZ=400 MUS=500 WMUZ=20 WVFB=0.1",
                    5 => "TOX=0.03 VFB=-0.7 PHI=0.6 MU0=400 MUS0=500 WMU0=20 WVFB=0.1",
                    _ => "TOX=30n",
                };
                // LEVEL=5 is ngspice's BSIM2; the Best dialect runs it on EKV 2.6.
                let dialect = if level == 5 {
                    ".options rspice_dialect=ngspice\n"
                } else {
                    ""
                };
                let solve = |parallel| {
                    let mut deck = format!(
                        "MOS parallel noise\nVDD supply 0 2\nVIN gate 0 DC 1.5 AC 1\nRL supply drain 1k\n.model mm NMOS(LEVEL={level} VTO=0.5 KP=50u {geometry} NLEV={nlev} KF=1e-21 AF=1.3 RD=20 RS=10)\n.options RELTOL=1e-9 ABSTOL=1e-13 VNTOL=1e-11\n{dialect}"
                    );
                    for index in 0..if parallel { 3 } else { 1 } {
                        let m = if parallel { 1 } else { 3 };
                        deck.push_str(&format!("M{index} drain gate 0 0 mm L=1u W=0.5u M={m}\n"));
                    }
                    deck.push_str(".end\n");
                    let netlist = Netlist::parse(&deck).unwrap();
                    let engine = Engine::default().resolved_for_netlist(&netlist);
                    let circuit = engine.build_circuit(&netlist).unwrap();
                    let output = circuit.get_node_by_name("drain").unwrap();
                    engine
                        .run_noise_with_input_source(
                            &netlist,
                            output,
                            None,
                            "VIN",
                            &[1e2, 1e4, 1e6],
                            300.15,
                        )
                        .unwrap_or_else(|err| {
                            panic!("L{level} NLEV={nlev} parallel={parallel}: {err}")
                        })
                };
                let actual = solve(false);
                let expected = solve(true);
                for (a, b) in actual.iter().zip(&expected) {
                    let a = a.output_noise_rms();
                    let b = b.output_noise_rms();
                    assert!(b > 0.0);
                    assert!((a - b).abs() < b * 2e-6, "L{level} NLEV={nlev}: {a} vs {b}");
                }
            }
        }
    }

    /// Both default NLEV=2 and legacy NLEV=0 reproduce the official binary.
    #[test]
    fn mos_flicker_noise_matches_the_ngspice46_oracle() {
        assert_noise_matches_oracle(MOS_FLICKER_DECK, MOS_FLICKER_NLEV2_ORACLE, "nlev2");
        let nlev0_deck = MOS_FLICKER_DECK.replace("AF=1.2", "AF=1.2 NLEV=0");
        assert_ne!(nlev0_deck, MOS_FLICKER_DECK);
        assert_noise_matches_oracle(&nlev0_deck, MOS_FLICKER_NLEV0_ORACLE, "nlev0");
    }

    // LEVEL=260 runs on the generated `ekv_va`, which exports noise only with
    // the shared noise runtime compiled in.
    #[cfg(all(feature = "veriloga-model-ekv-va", feature = "veriloga-builtins-noise"))]
    #[test]
    fn ekv26_noise_sources_match_xyce26_equation_oracle() {
        let deck = "\
EKV26 noise source testbench

VD D 0 DC 1
VG G 0 DC 0.8
VS S 0 DC 0
VB B 0 DC 0
M1 D G S B N W=10u L=1u AS=0 AD=0 PS=0 PD=0

.OPTIONS TEMP=27 GMIN=0

.MODEL N NMOS (LEVEL=260 TNOM=27 COX=2e-3 XJ=300n VTO=0.5 TCV=0
+ GAMMA=0 PHI=0.5 KP=150u BEX=0 THETA=0 E0=0 UCRIT=2e6 UCEX=0
+ LAMBDA=0 DL=0 DW=0 WETA=0 LETA=0 Q0=0 LK=0.4u IBA=0
+ IBB=400Meg IBBT=0 IBN=1 RSH=0 HDIF=0 AVTO=1u AKP=1u AGAMMA=1u
+ KF=2e-22 AF=1.3)

.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        circuit.begin_veriloga_equilibrium_analysis(3).unwrap();
        circuit
            .prepare_veriloga_equilibrium_analysis_point(3, true, false)
            .unwrap();
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        engine
            .try_observe_dc_operating_point(&mut circuit, &mut matrix, &solution)
            .unwrap();
        circuit.accept_veriloga_analysis_point().unwrap();
        circuit
            .finish_veriloga_equilibrium_operating_point(3)
            .unwrap();
        circuit.update_nonlinear(&solution);

        // The generated module presents M1's noise as one grouped process per
        // noise call, which is what `.NOISE` reports it from, and names its
        // mechanisms in its own upper-cased labels. What has to agree with the
        // oracle is that M1 is the device, that it exports exactly one source
        // per physical mechanism between the drain and the source with the
        // oracle's density, and that every one of them names a mechanism.
        struct Exported {
            mechanism: String,
            kind: crate::analysis::NoiseSourceType,
            /// The pair of nodes the source reaches; one uncorrelated source
            /// has no orientation its density depends on.
            nodes: [usize; 2],
            exponent: Option<f64>,
            /// The density at 1 Hz and at 10 Hz.
            density: [f64; 2],
        }
        let exported = {
            let at = |frequency| {
                super::collect_noise_processes(&circuit, &solution, frequency)
                    .expect("EKV26 generated noise evaluates")
                    .into_iter()
                    .filter(|process| process.instance.eq_ignore_ascii_case("m1"))
                    .collect::<Vec<_>>()
            };
            let density = |process: &CollectedNoiseProcess, frequency| {
                Engine::collected_process_density(process, frequency).unwrap()
                    * process
                        .injections
                        .iter()
                        .map(|injection| injection.gain.norm_sqr())
                        .sum::<f64>()
            };
            let (at_1hz, at_10hz) = (at(1.0), at(10.0));
            assert_eq!(at_1hz.len(), at_10hz.len());
            at_1hz
                .iter()
                .zip(&at_10hz)
                .map(|(process, later)| {
                    assert_eq!(process.mechanism, later.mechanism);
                    let [injection] = process.injections.as_slice() else {
                        panic!("{} reaches one branch", process.mechanism);
                    };
                    // A direct contribution reaches its branch through a real
                    // transfer.
                    assert_eq!(injection.gain.im, 0.0);
                    Exported {
                        mechanism: process.mechanism.clone(),
                        kind: Engine::collected_process_noise_type(process),
                        nodes: [injection.node_pos, injection.node_neg],
                        exponent: match process.spectrum {
                            NoiseProcessSpectrum::Flicker { exponent } => Some(exponent),
                            _ => None,
                        },
                        density: [density(process, 1.0), density(later, 10.0)],
                    }
                })
                .collect::<Vec<_>>()
        };
        let exported_names = exported
            .iter()
            .map(|source| (source.mechanism.as_str(), source.kind))
            .collect::<Vec<_>>();
        assert_eq!(
            exported.len(),
            2,
            "EKV26 exports one thermal and one flicker source under M1; got {exported_names:?}"
        );
        let by_type = |kind: crate::analysis::NoiseSourceType| {
            let matching = exported
                .iter()
                .filter(|source| source.kind == kind)
                .collect::<Vec<_>>();
            assert_eq!(
                matching.len(),
                1,
                "M1 exports exactly one {kind:?} source; got {exported_names:?}"
            );
            matching[0]
        };
        let thermal = by_type(crate::analysis::NoiseSourceType::White);
        let flicker = by_type(crate::analysis::NoiseSourceType::Flicker);
        for (source, expected) in [
            (thermal, "WHITE_D_S_THERMAL"),
            (flicker, "FLICKER_D_S_FLICKER"),
        ] {
            let mechanism = source.mechanism.as_str();
            assert!(
                mechanism.eq_ignore_ascii_case(expected),
                "M1 must name its mechanism '{expected}', got '{mechanism}'"
            );
            assert!(
                crate::analysis::is_persistable_noise_mechanism(mechanism),
                "'{mechanism}' is a mechanism no saved result can be written with"
            );
        }
        // The per-device report lists a grouped process whether or not it is
        // active at the bias, so M1 keeps both of its rows.
        let reported = Engine::veriloga_noise_process_catalog(&circuit)
            .into_iter()
            .filter(|identity| identity.device.eq_ignore_ascii_case("m1"))
            .filter_map(|identity| identity.mechanism)
            .collect::<Vec<_>>();
        assert_eq!(reported.len(), 2, "M1's report rows: {reported:?}");
        for source in [thermal, flicker] {
            assert!(reported.contains(&source.mechanism), "{reported:?}");
        }

        let drain_source = [
            circuit.get_node_by_name("d").unwrap(),
            circuit.get_node_by_name("s").unwrap(),
        ];
        for source in [thermal, flicker] {
            let mut nodes = source.nodes;
            nodes.sort_unstable();
            let mut expected = drain_source;
            expected.sort_unstable();
            assert_eq!(
                nodes, expected,
                "{} reaches the drain and the source",
                source.mechanism
            );
        }
        assert_eq!(thermal.exponent, None);
        assert_eq!(flicker.exponent, Some(1.3));

        let expected_thermal = 3.426_240_019_709_936_4e-24;
        let expected_flicker_at_1hz = 8.503_778_042_345_18e-16;
        let thermal_rel = (thermal.density[0] - expected_thermal).abs() / expected_thermal;
        let flicker_rel =
            (flicker.density[0] - expected_flicker_at_1hz).abs() / expected_flicker_at_1hz;
        assert!(
            thermal_rel <= 2.0e-6,
            "EKV26 thermal PSD should follow Xyce Gn: got {:e}, want {:e}, rel {:.3e}",
            thermal.density[0],
            expected_thermal,
            thermal_rel
        );
        assert!(
            flicker_rel <= 2.0e-4,
            "EKV26 flicker 1Hz PSD should follow Xyce gm^2 formula: got {:e}, want {:e}, rel {:.3e}",
            flicker.density[0],
            expected_flicker_at_1hz,
            flicker_rel
        );
        let expected_10hz = 4.261_984_992_423_322e-17;
        let flicker_10hz = flicker.density[1];
        let flicker_10hz_rel = (flicker_10hz - expected_10hz).abs() / expected_10hz;
        assert!(
            flicker_10hz_rel <= 2.0e-4,
            "EKV26 AF exponent should be the frequency exponent: got {:e}, want {:e}, rel {:.3e}",
            flicker_10hz,
            expected_10hz,
            flicker_10hz_rel
        );
    }

    /// Output noise of a VBIC deck at each frequency: the total, and the part
    /// that comes from the `Q` devices.
    #[cfg(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    fn vbic_noise(deck: &str, output: &str, input: &str, frequencies: &[f64]) -> Vec<(f64, f64)> {
        let netlist = Netlist::parse(deck).unwrap();
        let engine = xyce_engine().resolved_for_netlist(&netlist);
        let circuit = engine.build_circuit(&netlist).unwrap();
        let output = circuit.get_node_by_name(output).unwrap();
        engine
            .run_noise_with_input_source(&netlist, output, None, input, frequencies, 300.15)
            .unwrap()
            .iter()
            .map(|point| {
                let device = point
                    .contributions
                    .iter()
                    .filter(|source| source.identity.device.to_ascii_lowercase().starts_with('q'))
                    .map(|source| source.output_contribution)
                    .sum();
                (point.output_noise_density, device)
            })
            .collect()
    }

    /// Checks the generated VBIC 1.3 noise of a deck whose `Q1` line carries
    /// `M=1` against Xyce 7.10, and the same deck with `M=3` against three
    /// parallel `M=1` copies of `Q1`.
    ///
    /// A device of multiplicity M is M devices in parallel. Xyce 7.10 scales
    /// most of the VBIC 1.3 noise power by M squared instead, so its numbers
    /// are the reference at `M=1` only.
    #[cfg(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    fn assert_vbic_noise_matches_xyce_and_parallel_copies(
        case: &str,
        deck: &str,
        (output, input): (&str, &str),
        frequencies: &[f64],
        (xyce_total, xyce_device): (&[f64], &[f64]),
    ) {
        let mut multiple_deck = String::new();
        let mut copies_deck = String::new();
        for line in deck.lines() {
            if line.starts_with("Q1 ") {
                assert!(line.contains(" M=1"), "{case}: Q1 must carry M=1");
                multiple_deck.push_str(&line.replacen(" M=1", " M=3", 1));
                multiple_deck.push('\n');
                for copy in 1..=3 {
                    copies_deck.push_str(&line.replacen("Q1 ", &format!("Q{copy} "), 1));
                    copies_deck.push('\n');
                }
            } else {
                for target in [&mut multiple_deck, &mut copies_deck] {
                    target.push_str(line);
                    target.push('\n');
                }
            }
        }
        let single = vbic_noise(deck, output, input, frequencies);
        let multiple = vbic_noise(&multiple_deck, output, input, frequencies);
        let copies = vbic_noise(&copies_deck, output, input, frequencies);
        for (index, frequency) in frequencies.iter().enumerate() {
            for (label, actual, expected, tolerance) in [
                (
                    "total against Xyce",
                    single[index].0,
                    xyce_total[index],
                    2e-6,
                ),
                (
                    "DNO(Q1) against Xyce",
                    single[index].1,
                    xyce_device[index],
                    2e-6,
                ),
                (
                    "M=3 total against three copies",
                    multiple[index].0,
                    copies[index].0,
                    1e-6,
                ),
                (
                    "M=3 device noise against three copies",
                    multiple[index].1,
                    copies[index].1,
                    1e-6,
                ),
            ] {
                assert!(
                    (actual - expected).abs() < tolerance * expected.abs().max(1e-30),
                    "{case} {label} at {frequency} Hz: {actual:e} != {expected:e}"
                );
            }
        }
    }

    /// The VBIC parasitic-resistance thermal sources and internal-node shot
    /// sources must reproduce the official binary on a deck designed to
    /// expose them.
    ///
    /// Under Xyce compatibility `LEVEL=11` and `LEVEL=12` select the generated
    /// VBIC 1.3 modules whenever the generated catalog is compiled in, and a
    /// build carrying the catalog without all three refuses these decks by
    /// design. This test and the two after it run where the three generated
    /// modules and their noise are compiled in.
    #[cfg(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    #[test]
    fn vbic13_noise_sources_match_xyce710_across_scaling_temperature_and_substrate() {
        // Total and Q1 noise from the Xyce 7.10 executable.
        for (case, deck, output_name, frequencies, total, device) in [
            (
                "11-NPN-bep",
                "* VBIC noise source qualification\nVcc vcc 0 0.1\nRc vcc c 1k\nVb drive 0 DC 0.7 AC 1\nRb drive b 1000\nVth th 0 0\nQ1 c b 0 th vm SW_ET=0 M=1\n.model vm NPN(LEVEL=11 IS=1e-40 IBEI=0 IBCI=0 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=50 RS=0 GMIN=0 IBEIP=1e-16 ISP=0 TNOM=27 KFN=1e-8 AFN=1.5 BFN=0.8)\n.temp 27\n.options gmin=0\n.noise V(c) Vb DEC 1 1 1000000.0\n.end\n",
                "c",
                [1.0, 1000000.0],
                [9.61119913e-12, 1.67965837e-16],
                [9.61118378e-12, 1.52623822e-16],
            ),
            (
                "12-NPN-clip",
                "* VBIC noise source qualification\nVcc vcc 0 5\nRc vcc c 1k\nVb drive 0 DC 0.78 AC 1\nRb drive b 0.001\nVs s 0 0\nVth th 0 74\nQ1 c b 0 s th vm SW_ET=0 M=1\n.model vm NPN(LEVEL=12 IS=1e-16 IBEI=1e-18 IBCI=2e-17 RCX=10 RCI=60 RBX=100 RBI=400 RE=2 RBP=40 RS=20 GMIN=0 IBEIP=0 ISP=0 TNOM=27 IBEN=5e-15 IBCN=5e-15 VEF=10 VER=4 IKF=2e-3 CJE=1e-13 CJC=2e-14 CJEP=1e-13 CJCP=4e-13 VO=2 GAMM=2e-11 HRCF=2 QCO=1e-12 TF=10e-12 TR=100e-12 RTH=1000 TMAXCLIP=100 XRCI=1.5)\n.temp 27\n.options gmin=0\n.noise V(c) Vb DEC 1 100000.0 10000000.0\n.end\n",
                "c",
                [100000.0, 10000000.0],
                [1.02687965e-14, 1.02304878e-14],
                [1.02537184e-14, 1.02154644e-14],
            ),
            (
                "12-PNP-substrate",
                "* VBIC noise source qualification\nVcc vcc 0 -0.1\nRc vcc c 1k\nVb drive 0 DC -0.7 AC 1\nRb drive b 1000\nVss supply 0 0.2\nRsub supply s 1k\nVth th 0 0\nQ1 c b 0 s th vm SW_ET=0 M=1\n.model vm PNP(LEVEL=12 IS=1e-40 IBEI=0 IBCI=0 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=30 RS=50 GMIN=0 IBEIP=0 ISP=1e-15 TNOM=27 WSP=0.6 IKP=1e-3 CJCP=1p)\n.temp 27\n.options gmin=0\n.noise V(s) Vb DEC 1 1000.0 10000000.0\n.end\n",
                "s",
                [1000.0, 10000000.0],
                [2.01322935e-17, 1.99131763e-17],
                [1.56914523e-18, 1.55364121e-18],
            ),
            (
                "11-PNP-reverse",
                "* VBIC noise source qualification\nVcc vcc 0 0.7\nRc vcc c 1k\nVb drive 0 DC 0 AC 1\nRb drive b 1000\nVth th 0 0\nQ1 c b 0 th vm SW_ET=0 M=1\n.model vm PNP(LEVEL=11 IS=1e-16 IBEI=0 IBCI=0 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 GMIN=0 IBEIP=0 ISP=0 TNOM=27)\n.temp 27\n.options gmin=0\n.noise V(c) Vb DEC 1 1000.0 10000000.0\n.end\n",
                "c",
                [1000.0, 10000000.0],
                [8.39380663e-18, 8.39380663e-18],
                [7.27204713e-20, 7.27204713e-20],
            ),
        ] {
            assert_vbic_noise_matches_xyce_and_parallel_copies(
                case,
                deck,
                (output_name, "Vb"),
                &frequencies,
                (&total, &device),
            );
        }
    }

    #[cfg(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    #[test]
    fn vbic_tnf_noise_temperature_counts_the_instance_offset_once() {
        // Total and Q1 noise from the Xyce 7.10 executable, at 1 Hz and 1 MHz.
        for (pnjmaxi, total, device) in [
            (
                1.0,
                [2.65403090e-15, 2.20170827e-17],
                [2.63745515e-15, 5.44132777e-18],
            ),
            (
                1e-9,
                [1.65846515e-17, 1.65846515e-17],
                [8.89661228e-21, 8.89656991e-21],
            ),
        ] {
            for level in [11, 12] {
                let substrate = if level == 12 { " 0" } else { "" };
                let deck = format!(
                    "VBIC local temperature noise\nVcc vcc 0 3\nRc vcc c 1k\nVb b 0 DC 0.7 AC 1\nVth th 0 20\nQ1 c b 0{substrate} th vm SW_ET=0 M=1 TRISE=20\n\
                     .model vm NPN(LEVEL={level} IS=1e-16 NF=1.1 NR=1.2 ISRR=0.7 TNF=0.001 PNJMAXI={pnjmaxi} XISR=1.8 DEAR=0.1 IBEI=1e-18 IBCI=1e-18 IBEIP=0 ISP=0 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 GMIN=0 TNOM=27 KFN=1e-8 AFN=1.5 BFN=0.8)\n.temp 27\n.options gmin=0\n.end\n"
                );
                assert_vbic_noise_matches_xyce_and_parallel_copies(
                    &format!("LEVEL={level} PNJMAXI={pnjmaxi}"),
                    &deck,
                    ("c", "Vb"),
                    &[1.0, 1e6],
                    (&total, &device),
                );
            }
        }
    }

    #[cfg(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    #[test]
    fn vbic13_reverse_transport_shot_noise_matches_xyce710() {
        for level in [11, 12] {
            let substrate = if level == 12 { " 0" } else { "" };
            for (kind, p) in [("NPN", 1.0), ("PNP", -1.0)] {
                let deck = format!(
                    "Signed reverse transport shot noise\nVcc vcc 0 {p}\nRc vcc c 1meg\nVb b 0 DC {} AC 1\nQ1 c b 0{substrate} vm SW_ET=0 M=1\n\
                     .model vm {kind}(LEVEL={level} IS=1e-8 IBEI=0 IBCI=0 IBEIP=0 ISP=0 RCX=1 RCI=1 RBX=1 RBI=1 RE=1 RBP=0 RS=0 GMIN=0 TNOM=27)\n.temp 27\n.options gmin=0\n.end\n",
                    -0.1 * p
                );
                // Xyce 7.10 gives the same total and Q1 noise for both
                // polarities, both levels and both frequencies.
                assert_vbic_noise_matches_xyce_and_parallel_copies(
                    &format!("LEVEL={level} {kind}"),
                    &deck,
                    ("c", "Vb"),
                    &[1e3, 1e6],
                    (&[1.97130421e-14; 2], &[3.13728753e-15; 2]),
                );
            }
        }
    }

    /// A device of multiplicity M stands for M independent copies (Verilog-AMS
    /// LRM 2.4 §6.3.6): it carries M times the current, and every noise
    /// process M times the power. Every generated module that declares no
    /// `m` of its own receives the instance multiplicity the same way, so one
    /// with white and flicker noise pins it for all of them. Every terminal is
    /// driven, so the copies share the single device's operating point, and
    /// both instances are evaluated at that one solution.
    #[cfg(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    #[test]
    fn generated_noise_power_scales_once_with_instance_multiplicity() {
        let build = |m: f64| {
            let netlist = Netlist::parse(&format!(
                "Generated noise multiplicity\nVc c 0 3\nVb b 0 0.7\nQ1 c b 0 vm SW_ET=0 M={m}\n\
                 .model vm NPN(LEVEL=11 IS=1e-16 IBEI=1e-18 IBCI=1e-18 IBEIP=0 ISP=0 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 GMIN=0 TNOM=27 KFN=1e-8 AFN=1.5 BFN=0.8)\n.temp 27\n.options gmin=0\n.end\n"
            ))
            .unwrap();
            let engine = xyce_engine().resolved_for_netlist(&netlist);
            let mut circuit = engine.build_circuit(&netlist).unwrap();
            circuit.begin_veriloga_equilibrium_analysis(3).unwrap();
            circuit
                .prepare_veriloga_equilibrium_analysis_point(3, true, false)
                .unwrap();
            let mut matrix = engine.build_matrix(&circuit).unwrap();
            circuit.link_indices(&matrix);
            let solution = engine
                .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
                .unwrap();
            engine
                .try_observe_dc_operating_point(&mut circuit, &mut matrix, &solution)
                .unwrap();
            circuit.accept_veriloga_analysis_point().unwrap();
            circuit
                .finish_veriloga_equilibrium_operating_point(3)
                .unwrap();
            (circuit, solution)
        };
        let (single, solution) = build(1.0);
        let m = 3.0;
        let (multiple, _) = build(m);
        for frequency in [1.0, 1e6] {
            let powers = |circuit: &crate::CircuitData| {
                super::collect_noise_processes(circuit, &solution, frequency)
                    .unwrap()
                    .into_iter()
                    .filter(|process| process.instance.eq_ignore_ascii_case("q1"))
                    .map(|process| {
                        let power = Engine::collected_process_density(&process, frequency).unwrap()
                            * process
                                .injections
                                .iter()
                                .map(|injection| injection.gain.norm_sqr())
                                .sum::<f64>();
                        (process.mechanism.clone(), process.spectrum.clone(), power)
                    })
                    .collect::<Vec<_>>()
            };
            let (reference, scaled) = (powers(&single), powers(&multiple));
            assert_eq!(reference.len(), scaled.len());
            for kind in ["white", "flicker"] {
                assert!(
                    reference.iter().any(|(_, spectrum, power)| *power > 0.0
                        && match spectrum {
                            NoiseProcessSpectrum::White => kind == "white",
                            NoiseProcessSpectrum::Flicker { .. } => kind == "flicker",
                            NoiseProcessSpectrum::Table { .. } => false,
                        }),
                    "the device carries active {kind} noise"
                );
            }
            let device = |powers: &[(String, NoiseProcessSpectrum, f64)]| {
                powers.iter().map(|(_, _, power)| power).sum::<f64>()
            };
            let pairs = reference
                .iter()
                .zip(&scaled)
                .map(|((mechanism, _, one), (other, _, many))| {
                    assert_eq!(mechanism, other);
                    (mechanism.as_str(), *one, *many)
                })
                .chain([("device", device(&reference), device(&scaled))]);
            for (mechanism, one, many) in pairs {
                let expected = m * one;
                assert!(
                    (many - expected).abs() <= 1e-12 * expected.abs(),
                    "{mechanism} at {frequency} Hz: M={m} gives {many:e}, want {m} x {one:e}"
                );
            }
        }
    }

    #[cfg(all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t",
        feature = "veriloga-builtins-noise"
    ))]
    #[test]
    fn vbic13_intrinsic_and_extrinsic_flicker_match_xyce710() {
        for (level, wbe, expected) in [
            (11, 0, 2.4510522096655873e-8),
            (11, 1, 2.4649264460771407e-8),
            (12, 0, 2.4510522097547368e-8),
            (12, 1, 2.4649264461667945e-8),
        ] {
            let substrate = if level == 12 { " 0" } else { "" };
            let netlist = Netlist::parse(&format!(
                "VBIC B-E flicker oracle\nVcc vcc 0 3\nRc vcc c 1k\nVb drive 0 DC 0.7 AC 1\nRb drive b 1k\nQ1 c b 0{substrate} vm SW_ET=0\n\
                 .model vm NPN(LEVEL={level} WBE={wbe} KFN=1e-8 AFN=1 BFN=1 IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 RBP=0 RS=0 GMIN=0 IBEIP=0 ISP=0 TNOM=27)\n.temp 27\n.options gmin=0\n.end\n"
            )).unwrap();
            let engine = Engine::default().resolved_for_netlist(&netlist);
            let circuit = engine.build_circuit(&netlist).unwrap();
            let output = circuit.get_node_by_name("c").unwrap();
            let result = engine
                .run_noise_with_input_source(&netlist, output, None, "Vb", &[1.0], 300.15)
                .unwrap();
            let actual = result[0].output_noise_density;
            assert!(
                (actual - expected).abs() < 2e-7 * expected,
                "{level} WBE={wbe}: {actual:e} != {expected:e}"
            );
        }
    }

    /// Gate on the VBIC rb decks against ngspice pre-master-48, total and
    /// RBP's own density alike. RBP misplaced on the RE nodes moves the
    /// totals by 1.1e-4 (rb) and 5.5e-4 (DTEMP), and RBP by four decades.
    const VBIC_RB_NGSPICE_GATE: f64 = 1e-5;

    /// Gate on the rb deck's total against Xyce's VBIC 1.3: 5e-6 apart with
    /// RBP across RBP, 1.05e-4 with it on the RE nodes.
    const VBIC_RB_XYCE_GATE: f64 = 2e-5;

    #[test]
    fn vbic_parasitic_resistance_noise_matches_xyce_and_ngspice_pre48() {
        assert_onoise_matches(
            RB_NOISE_DECK,
            RB_NOISE_XYCE_ORACLE,
            "c",
            "VIN",
            DEC5_100K_10MEG,
            VBIC_RB_XYCE_GATE,
            "VBIC parasitic resistance (Xyce 7.10)",
        );
        assert_onoise_matches(
            RB_NOISE_DECK,
            RB_NOISE_ORACLE,
            "c",
            "VIN",
            DEC5_100K_10MEG,
            VBIC_RB_NGSPICE_GATE,
            "VBIC parasitic resistance",
        );
        assert_mechanism_onoise_matches(
            RB_NOISE_DECK,
            RB_NOISE_ORACLE,
            2,
            "c",
            "VIN",
            DEC5_100K_10MEG,
            "DNO(q1,rbp)",
            VBIC_RB_NGSPICE_GATE,
            "VBIC parasitic resistance rbp",
        );
    }

    #[test]
    fn ngspice_vbic_flicker_keeps_its_current_floor_and_signed_exponents() {
        // vbicnoise.c: M*KFN*max(abs(I/M), 1e-38)^AFN/f^BFN.
        for (m, afn, kfn) in [
            (3.0, 0.0, 1e-20),
            (3.0, -1.0, 1e-100),
            (1e-300, 0.0, 1e300),
            (1e-300, -1.0, 1e280),
        ] {
            let sources = collected_noise_sources_for_deck(&format!(
                "VBIC zero-current flicker\nVc c 0 0\nVb b 0 0\nQ1 c b 0 0 vm M={m}\n\
                 .model vm NPN(LEVEL=4 KFN={kfn} AFN={afn} BFN=-0.5 IBEI=0 IBCI=0 IBEIP=0 ISP=0 RCX=1 RCI=1 RBX=1 RBI=1 RE=1 RS=1 RBP=1)\n.end\n"
            ));
            for name in ["FN", "FN_BEP"] {
                let source = sources
                    .iter()
                    .find(|source| source.identity.mechanism.as_deref() == Some(name))
                    .unwrap();
                let expected = m * kfn * (1e-38_f64).powf(afn) * 2.0;
                let actual = source.spectral_density(4.0, 300.15);
                assert!(
                    (actual - expected).abs() < 1e-12 * expected,
                    "{name}, M={m:e} AFN={afn}: {actual:e} != {expected:e}"
                );
            }
            assert!(
                !sources
                    .iter()
                    .any(|source| source.identity.mechanism.as_deref() == Some("FN_BEX"))
            );
        }
    }

    #[test]
    fn vbic_flicker_retains_multiplicity_range_at_frequency() {
        for (m, kfn, afn) in [
            (1e-20, 1e160, 20.0),
            (1e20, 1e160, 20.0),
            (1e20, 1e300, 20.0),
            (1e-20, 1e-300, -20.0),
        ] {
            let collect = |m| {
                collected_noise_sources_for_deck(&format!(
                    "VBIC noise range\nVc c 0 0\nVb b 0 0.7\nQ1 c b 0 0 vm M={m}\n\
                     .model vm NPN(LEVEL=4 IS=1e-40 IBEI=1e-18 IBCI=0 IBEIP=2e-18 ISP=0 WBE=0.5 RCX=0 RCI=0 RBX=0 RBI=0 RE=0 RBP=0 RS=0 GMIN=0 KFN={kfn} AFN={afn} BFN=1 TNOM=27)\n.end\n"
                ))
            };
            let reference = collect(1.0);
            let actual = collect(m);
            for name in ["FN", "FN_BEP"] {
                let expected = mechanism(&reference, "Q1", name).unwrap();
                let source = mechanism(&actual, "Q1", name).unwrap();
                // Independent copies add their spectra.
                for frequency in [1.0, 1e4] {
                    let expected = expected.spectral_density(frequency, 300.15) * m;
                    let actual = source.try_spectral_density(frequency, 300.15).unwrap();
                    assert!(expected.is_normal());
                    assert!(
                        (actual - expected).abs() < expected * 2e-10,
                        "LEVEL=4 {name} M={m:e} KFN={kfn:e} AFN={afn} f={frequency}: {actual:e} vs {expected:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn vbic_flicker_source_follows_vbicnoise_multiplicity_folding() {
        let deck = "\
VBIC flicker source construction

V1 VCC 0 3.3
VIN B 0 DC 0.8
RC VCC C 1k
RE E 0 100
Q1 C B E 0 N1 M=3

.MODEL N1 NPN LEVEL=4
+ IS=1e-16 IBEI=1e-18 IBEN=5e-15 IBCI=2e-17 IBCN=5e-15 RCX=10
+ RCI=60 RBX=10 RBI=40 RE=2 RS=20 RBP=40 VEF=10 VER=4 IKF=2e-3
+ CJE=1e-13 CJC=2e-14 TF=10e-12 TR=100e-12
+ KFN=2e-14 AFN=1.5 BFN=0.8

.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        circuit.update_nonlinear(&solution);

        let (sources, _) = Engine::collect_noise_sources(&circuit, &solution);
        let flicker = sources
            .iter()
            .find(|source| {
                source.identity.device.eq_ignore_ascii_case("q1")
                    && source
                        .identity
                        .mechanism
                        .as_deref()
                        .is_some_and(|mechanism| mechanism.eq_ignore_ascii_case("FN"))
            })
            .expect("VBIC KFN card must produce a flicker source under Q1");

        let m: f64 = 3.0;
        let kfn = 2e-14;
        let afn = 1.5;
        let bfn = 0.8;
        let expected_coefficient = kfn * m;
        assert!(
            (flicker.parameter - expected_coefficient).abs() <= 1e-9 * expected_coefficient,
            "coefficient must retain KFN*m with per-copy current: got {:e}, want {:e}",
            flicker.parameter,
            expected_coefficient,
        );
        assert_eq!(flicker.af, afn);
        assert_eq!(flicker.ef, bfn);
        assert!(
            flicker.current > 1e-12,
            "flicker rides the per-copy forward B-E junction current, got {:e}",
            flicker.current,
        );

        // Injection lands on the promoted internal base/emitter nodes, which
        // exist apart from the externals because RBI and RE are nonzero.
        let bjt = &circuit.bjts.devices[0];
        assert_eq!(flicker.node_pos, bjt.node_bi);
        assert_eq!(flicker.node_neg, bjt.node_ei);
        assert_ne!(flicker.node_pos, bjt.node_base);
        assert_ne!(flicker.node_neg, bjt.node_emitter);
    }

    /// An instance `TEMP=77` at 27 C runs the parasitic base resistance's
    /// thermal source at 350.15 K, the instance temperature. The references
    /// are the RB densities at 1 kHz (V/sqrt(Hz)) for these two decks: for
    /// Gummel-Poon QSPICE's `V(onoise_q1.rb)` (8.935797e-8; LTspice 26.1.1
    /// 8.935627e-8, ngspice-47 8.935851e-8), for VBIC LEVEL=4 LTspice's
    /// `v(Q1.rb)` (9.125759e-8; ngspice-47 9.125753e-8; QSPICE's VBIC has no
    /// noise). A source 27 K too hot reads sqrt(377.15/350.15) = 3.8 percent
    /// high.
    #[test]
    fn bjt_instance_temp_sets_the_parasitic_thermal_noise_temperature() {
        let cases = [
            (
                "* Gummel-Poon instance TEMP\nVcc vcc 0 5\nRc vcc c 2k\nVb bb 0 DC 0.72 AC 1\n\
                 Rb bb b 100\nQ1 c b 0 qn TEMP=77\n\
                 .model qn NPN(IS=1e-16 BF=100 RB=100 RC=10 RE=5 TRB1=0 TRC1=0 TRE1=0)\n\
                 .noise v(c) Vb lin 1 1k 1k\n.end\n",
                "DNO(q1,rb)",
                8.935797e-8,
            ),
            (
                "* VBIC LEVEL=4 instance TEMP\nVcc vcc 0 5\nRc vcc c 2k\nVb bb 0 DC 0.72 AC 1\n\
                 Rb bb b 100\nQ1 c b 0 0 qv TEMP=77\n\
                 .model qv NPN(LEVEL=4 IS=1e-16 IBEI=1e-18 NEI=1 IBCI=1e-17 NCI=1 RCX=10 \
                 RCI=10 RBX=100 RBI=20 RE=5 RBP=100 RS=0 ISP=0 IBEIP=0 CJE=0 CJC=0 KFN=0 \
                 XRBX=0 XRBI=0 XRE=0 XRCX=0 XRCI=0)\n\
                 .noise v(c) Vb lin 1 1k 1k\n.end\n",
                "DNO(q1,rbx)",
                9.125759e-8,
            ),
        ];
        for (deck, probe, reference) in cases {
            let parsed =
                crate::analysis::NoiseContributionProbe::parse(probe).expect("probe parses");
            let density_at = |deck: &str, ambient| {
                let netlist = Netlist::parse(deck).expect("deck parses");
                let engine = Engine::default().resolved_for_netlist(&netlist);
                let circuit = engine.build_circuit(&netlist).expect("circuit builds");
                let output = circuit.get_node_by_name("c").expect("output node");
                engine
                    .run_noise_with_input_source(&netlist, output, None, "Vb", &[1.0e3], ambient)
                    .expect("noise analysis runs")[0]
                    .contribution(&parsed)
                    .expect("mechanism is valid")
                    .sqrt()
            };
            let density = density_at(deck, 300.15);
            let relative = (density - reference).abs() / reference;
            assert!(
                relative < 1e-4,
                "{probe}: ours {density:.6e} vs oracle {reference:.6e} (rel {relative:.3e})"
            );
            // The bias ambient stays at 27 C. Only DTEMP follows the
            // independently selected thermal-noise ambient.
            assert_eq!(density_at(deck, 380.15), density);
            let relative = density_at(&deck.replace("TEMP=77", "DTEMP=50"), 380.15);
            assert!((relative / density - (430.15_f64 / 350.15).sqrt()).abs() < 1e-9);
            if probe == "DNO(q1,rb)" {
                let varying = deck.replace("RB=100", "RB=100 RBM=10 IRB=.1m");
                assert_eq!(density_at(&varying, 380.15), density_at(&varying, 300.15));
            }
        }
    }

    /// A self-heated LEVEL=4 VBIC runs its parasitic-resistance thermal
    /// sources at the junction temperature, ambient plus the thermal node's
    /// rise, as vbicnoise.c does since ngspice commit 5c4e9ab1d (ngspice-47
    /// left the rise out, reading 3.832e-9 here with its mirrored AC heat
    /// coupling). The reference is ngspice pre-master-48's `onoise_q1_rb` at
    /// 1 kHz (V/sqrt(Hz)): the density without the rise scaled by
    /// sqrt(1 + 4.2606/300.15), ngspice-47's thermal-node rise at this bias.
    /// Leaving the rise out reads 0.7 percent low. LTspice 26.1.1 ignores
    /// RTH, QSPICE's VBIC has no noise and Xyce runs only VBIC 1.3.
    #[test]
    fn vbic_self_heating_rise_heats_the_parasitic_thermal_noise() {
        let deck = "* VBIC LEVEL=4 self-heating noise temperature\n\
             Vcc vcc 0 6\nRc vcc c 50\nVb bb 0 DC 0.80 AC 1\nRb bb b 200\nQ1 c b 0 0 t qv\n\
             .model qv NPN(LEVEL=4 IS=1e-16 IBEI=1e-18 NEI=1 IBCI=1e-17 NCI=1 RCX=1 RCI=1 \
             RBX=100 RBI=10 RE=0.5 RBP=10 RS=0 ISP=0 IBEIP=0 CJE=0 CJC=0 KFN=0 RTH=300 \
             CTH=1e-9 XIS=3 XRE=0 XRBX=0 XRBI=0 XRCX=0 XRCI=0)\n\
             .noise v(c) Vb lin 1 1k 1k\n.end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let output = circuit.get_node_by_name("c").expect("output node");
        let result = engine
            .run_noise_with_input_source(&netlist, output, None, "Vb", &[1.0e3], 300.15)
            .expect("noise analysis runs")
            .into_iter()
            .next()
            .expect("one noise point");
        let probe =
            crate::analysis::NoiseContributionProbe::parse("DNO(q1,rbx)").expect("probe parses");
        let density = result
            .contribution(&probe)
            .expect("mechanism is valid")
            .sqrt();
        let reference = 5.327879e-9;
        let relative = (density - reference).abs() / reference;
        assert!(
            relative < 1e-4,
            "RBX: ours {density:.6e} vs ngspice pre-master-48 {reference:.6e} (rel {relative:.3e})"
        );
    }

    /// RBP's thermal noise sits across RBP, branch (bp, cx), at every native
    /// VBIC level: ngspice moved the LEVEL=4/9 source there from the RE nodes
    /// (ei, e) in commit 5c4e9ab1d.
    #[test]
    fn vbic_rbp_thermal_noise_sits_across_rbp_at_every_level() {
        for level in [4, 9, 13] {
            let deck = format!(
                "VBIC RBP noise placement\n\
                 Vcc vcc 0 5\n\
                 Rc vcc c 2k\n\
                 Vb b 0 0.78\n\
                 Q1 c b 0 0 qv\n\
                 .model qv NPN(LEVEL={level} IS=1e-16 IBEI=1e-18 IBCI=1e-17 RCX=10 RCI=10 \
                 RBX=10 RBI=20 RE=5 RBP=100 RS=0 ISP=0 IBEIP=0)\n\
                 .end\n"
            );
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let engine = Engine::default().resolved_for_netlist(&netlist);
            let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
            let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
            circuit.link_indices(&matrix);
            let solution = engine
                .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
                .expect("operating point converges");
            circuit.update_nonlinear(&solution);

            let (sources, _) = Engine::collect_noise_sources(&circuit, &solution);
            let rbp = sources
                .iter()
                .find(|source| {
                    source.identity.device.eq_ignore_ascii_case("q1")
                        && source
                            .identity
                            .mechanism
                            .as_deref()
                            .is_some_and(|mechanism| mechanism.eq_ignore_ascii_case("RBP"))
                })
                .unwrap_or_else(|| panic!("LEVEL={level}: Q1 exports an RBP thermal source"));
            let bjt = &circuit.bjts.devices[0];
            assert_ne!(bjt.node_bp, bjt.node_cx, "LEVEL={level}: RBP>0 keeps bp");
            assert_eq!(
                (rbp.node_pos, rbp.node_neg),
                (bjt.node_bp, bjt.node_cx),
                "LEVEL={level}: RBP noise belongs on (bp, cx)"
            );
        }
    }

    /// An analysis that reads the conductance of a resistor whose value is
    /// an expression prepares it first. With that preparation skipped, AC,
    /// noise and transient noise each stop with an error naming the resistor,
    /// on a build that compiles expressions and on one that does not.
    #[test]
    fn an_analysis_that_skips_preparing_a_conductance_is_refused() {
        use crate::abort_signal::NoAbort;
        use crate::engine::SimulationError;
        use crate::engine::small_signal_bias::SKIP_CONDUCTANCES;
        type Run<'a> = &'a dyn Fn() -> Result<(), SimulationError>;
        let deck = |body: &str| {
            Netlist::parse(&format!(
                "* follows its nodes\nV1 in 0 0.7 AC 1\n{body}C1 out 0 1p\n.end\n"
            ))
            .expect("deck parses")
        };
        let kept_partials = deck("RS in out 1k\nR1 out 0 {1k*(1+v(out)^2)} AC=2k\n");
        let thermal = deck("RS in out 1k\nR1 out 0 {1k*(1+v(out)^2)}\n");
        let in_time = deck(
            "RS in out 1k\nR1 out 0 {1k*(1+v(out)^2)}\n.tran 1n 100n NOISEFMAX=100meg NOISESEED=7\n",
        );
        let runs: [(&str, Run<'_>); 3] = [
            ("AC", &|| {
                Engine::default().run_ac(&kept_partials, &[1e3]).map(drop)
            }),
            ("noise", &|| {
                Engine::default()
                    .run_noise_named_with_input_source_and_abort(
                        &thermal,
                        "out",
                        None,
                        "V1",
                        &[1e3],
                        300.15,
                        &NoAbort,
                    )
                    .map(drop)
            }),
            ("transient noise", &|| {
                Engine::default().run_tran(&in_time, 1e-7, 1e-9).map(drop)
            }),
        ];
        for (analysis, run) in runs {
            run().unwrap_or_else(|error| panic!("{analysis}: {error}"));
            SKIP_CONDUCTANCES.with(|skip| skip.set(true));
            let refused = run();
            SKIP_CONDUCTANCES.with(|skip| skip.set(false));
            let error = refused.expect_err(analysis).to_string();
            assert!(
                error.contains("resistor 'R1' before preparing it"),
                "{analysis}: {error}"
            );
        }
    }
}
