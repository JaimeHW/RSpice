//! Noise Analysis Module
//!
//! Computes noise spectral density as a function of frequency.
//!
//! Supports:
//! - **Thermal noise**: Johnson-Nyquist noise from resistors (4kTR)
//! - **Shot noise**: From PN junctions in diodes and BJTs (2qI)
//! - **Flicker noise**: 1/f^EF noise in semiconductors (KF * I^AF / f^EF)
//!
//! # Algorithm
//! 1. Compute small-signal AC solution at each frequency
//! 2. For each noise source, compute noise current spectral density
//! 3. Use transfer function to compute output voltage noise contribution
//! 4. Sum all contributions (in mean-square) for total output noise
//!
//! # Example
//! ```ignore
//! .NOISE V(out) Vin DEC 10 1Hz 100kHz
//! ```
//! This computes noise at output node referenced to input source Vin.

pub use crate::constants::PhysicalConstants;
pub(crate) mod correlated;
mod line;
use crate::{Complex64, Value};
pub use correlated::{Bsim4CorrelatedNoiseSample, Bsim4CorrelatedNoiseWaveform};
pub use line::LineNoise;
use std::sync::Arc;

//=============================================================================
// Constants
//=============================================================================

/// Default temperature (K): 27°C = 300.15K (SPICE convention, ngspice REFTEMP)
pub const T_NOMINAL: Value = 300.15;

#[derive(Clone, Copy, Default)]
pub(crate) struct CompensatedComplex {
    sum: Complex64,
    correction: Complex64,
}

impl CompensatedComplex {
    pub(crate) fn add(&mut self, value: Complex64) {
        crate::numerics::compensated_add(&mut self.sum.re, &mut self.correction.re, value.re);
        crate::numerics::compensated_add(&mut self.sum.im, &mut self.correction.im, value.im);
    }

    pub(crate) fn total(self) -> Complex64 {
        self.sum + self.correction
    }

    /// Sum the coherent terms of a single noise factor before squaring.
    /// Two terms need only one rounded addition per component.
    pub(crate) fn sum(terms: impl ExactSizeIterator<Item = Complex64>) -> Complex64 {
        if terms.len() <= 2 {
            return terms.sum();
        }
        let mut sum = Self::default();
        for term in terms {
            sum.add(term);
        }
        sum.total()
    }
}

/// Complex short-circuit port-current noise correlation at one frequency.
///
/// `current_correlation[i][j]` is
/// `E[I_noise(i) * conj(I_noise(j))]` in A²/Hz. The port currents use the
/// same into-the-network sign convention as an admittance matrix. The matrix
/// is Hermitian and positive semidefinite up to floating-point roundoff.
#[derive(Debug, Clone)]
pub struct PortNoiseCorrelationResult {
    /// Analysis frequency in hertz.
    pub frequency: Value,
    /// Dense `N x N` complex current-noise covariance matrix in A²/Hz.
    pub current_correlation: Vec<Vec<Complex64>>,
}

const BSIM4_MIN_LOG_ARG: Value = 1.0e-38;
const BSIM3_MIN_LOG_ARG: Value = 1.0e-38;
const BSIM3_K_OVER_Q: Value = 8.62e-5;

//=============================================================================
// Noise Source Types
//=============================================================================

/// Bias snapshot for the BSIM4 physical 1/f noise model (`fnoiMod=1`).
#[derive(Debug, Clone)]
pub struct Bsim4FlickerNoise {
    pub multiplier: Value,
    pub cd: Value,
    pub vds: Value,
    pub vdseff: Value,
    pub vsattemp: Value,
    pub ueff: Value,
    pub abulk: Value,
    pub ab_ov_vgst2vtm: Value,
    pub vgsteff: Value,
    pub nstar: Value,
    pub leff: Value,
    pub leff_noise: Value,
    pub litl: Value,
    pub weff: Value,
    pub nf: Value,
    pub coxe: Value,
    pub oxide_trap_density_a: Value,
    pub oxide_trap_density_b: Value,
    pub oxide_trap_density_c: Value,
    pub em: Value,
    pub ef: Value,
}

impl Bsim4FlickerNoise {
    /// Evaluate b4noi.c's physical BSIM4 1/f channel-current PSD with the
    /// dialect's Boltzmann constant and electron charge.
    pub fn spectral_density(
        &self,
        frequency: Value,
        temperature: Value,
        constants: PhysicalConstants,
    ) -> Value {
        let PhysicalConstants {
            boltzmann,
            electron_charge,
            ..
        } = constants;
        if frequency < 0.0
            || (frequency == 0.0 && self.ef != 0.0)
            || self.cd == 0.0
            || self.leff <= 0.0
            || self.leff_noise <= 0.0
            || self.weff <= 0.0
            || self.nf <= 0.0
            || self.coxe <= 0.0
            || self.ueff <= 0.0
            || self.abulk <= 0.0
            || self.nstar == 0.0
        {
            return 0.0;
        }

        let cd = self.cd.abs();
        let leff_sq = self.leff_noise * self.leff_noise;
        let esat = 2.0 * self.vsattemp / self.ueff;
        let del_clm = if self.em <= 0.0 || self.litl <= 0.0 || esat <= 0.0 {
            0.0
        } else {
            let arg = ((((self.vds.abs() - self.vdseff) / self.litl) + self.em) / esat)
                .max(BSIM4_MIN_LOG_ARG);
            (self.litl * arg.ln()).max(0.0)
        };
        let eff_freq = frequency.powf(self.ef);
        if eff_freq <= 0.0 || !eff_freq.is_finite() {
            return 0.0;
        }

        let n0 = self.coxe * self.vgsteff / electron_charge;
        let nl =
            self.coxe * self.vgsteff * (1.0 - self.ab_ov_vgst2vtm * self.vdseff) / electron_charge;
        let n0_star = (n0 + self.nstar).max(BSIM4_MIN_LOG_ARG);
        let nl_star = (nl + self.nstar).max(BSIM4_MIN_LOG_ARG);
        let t3 = self.oxide_trap_density_a * (n0_star / nl_star).max(BSIM4_MIN_LOG_ARG).ln();
        let t4 = self.oxide_trap_density_b * (n0 - nl);
        let t5 = self.oxide_trap_density_c * 0.5 * (n0 * n0 - nl * nl);

        let denom_ssi = 1.0e10 * eff_freq * self.abulk * self.coxe * leff_sq;
        let term_ssi = if denom_ssi > 0.0 {
            electron_charge * electron_charge * boltzmann * cd * temperature * self.ueff / denom_ssi
                * (t3 + t4 + t5)
        } else {
            0.0
        };

        let t8 = self.oxide_trap_density_a
            + self.oxide_trap_density_b * nl
            + self.oxide_trap_density_c * nl * nl;
        let t9 = nl_star * nl_star;
        let denom_clm = 1.0e10 * eff_freq * leff_sq * self.weff * self.nf;
        let clm = if denom_clm > 0.0 && t9 > 0.0 {
            boltzmann * temperature * cd * cd / denom_clm * del_clm * t8 / t9
        } else {
            0.0
        };
        let ssi = term_ssi + clm;

        let denom_swi =
            self.weff * self.nf * self.leff * eff_freq * 1.0e10 * self.nstar * self.nstar;
        let swi = if denom_swi > 0.0 {
            self.oxide_trap_density_a * boltzmann * temperature / denom_swi * cd * cd
        } else {
            0.0
        };

        let total = ssi + swi;
        if total > 0.0 && total.is_finite() {
            (self.multiplier * (ssi * swi) / total).max(0.0)
        } else {
            0.0
        }
    }
}

/// Bias snapshot for the BSIM3 physical 1/f noise model (`noiMod=2/3/6`).
#[derive(Debug, Clone)]
pub struct Bsim3FlickerNoise {
    pub multiplier: Value,
    pub cd: Value,
    pub vds: Value,
    pub vdseff: Value,
    pub vsattemp: Value,
    pub ueff: Value,
    pub abulk: Value,
    pub ab_ov_vgst2vtm: Value,
    pub vgsteff: Value,
    pub leff: Value,
    pub leff_noise: Value,
    pub litl: Value,
    pub weff: Value,
    pub cox: Value,
    pub oxide_trap_density_a: Value,
    pub oxide_trap_density_b: Value,
    pub oxide_trap_density_c: Value,
    pub em: Value,
    pub ef: Value,
}

impl Bsim3FlickerNoise {
    /// Evaluate b3noi.c's strong-inversion BSIM3 1/f channel-current PSD with
    /// the dialect's electron charge. Its k/q of 8.62e-5 belongs to the model.
    pub fn spectral_density(
        &self,
        frequency: Value,
        temperature: Value,
        constants: PhysicalConstants,
    ) -> Value {
        let electron_charge = constants.electron_charge;
        if frequency < 0.0
            || (frequency == 0.0 && self.ef != 0.0)
            || self.cd == 0.0
            || self.leff <= 0.0
            || self.leff_noise <= 0.0
            || self.weff <= 0.0
            || self.cox <= 0.0
            || self.ueff <= 0.0
            || self.abulk <= 0.0
        {
            return 0.0;
        }

        let cd = self.cd.abs();
        let leff_sq = self.leff_noise * self.leff_noise;
        let esat = 2.0 * self.vsattemp / self.ueff;
        let del_clm = if self.em <= 0.0 || self.litl <= 0.0 || esat <= 0.0 {
            0.0
        } else {
            let arg = ((((self.vds.abs() - self.vdseff) / self.litl) + self.em) / esat)
                .max(BSIM3_MIN_LOG_ARG);
            (self.litl * arg.ln()).max(0.0)
        };
        let eff_freq = frequency.powf(self.ef);
        if eff_freq <= 0.0 || !eff_freq.is_finite() {
            return 0.0;
        }

        let n0 = self.cox * self.vgsteff / electron_charge;
        let nl =
            self.cox * self.vgsteff * (1.0 - self.ab_ov_vgst2vtm * self.vdseff) / electron_charge;
        let n0_star = n0 + 2.0e14;
        let nl_star = nl + 2.0e14;
        let ratio = if nl_star != 0.0 {
            (n0_star / nl_star).max(BSIM3_MIN_LOG_ARG)
        } else {
            BSIM3_MIN_LOG_ARG
        };
        let t3 = self.oxide_trap_density_a * ratio.ln();
        let t4 = self.oxide_trap_density_b * (n0 - nl);
        let t5 = self.oxide_trap_density_c * 0.5 * (n0 * n0 - nl * nl);

        let denom_ssi = 1.0e8 * eff_freq * self.abulk * self.cox * leff_sq;
        let term_ssi = if denom_ssi > 0.0 {
            electron_charge * electron_charge * BSIM3_K_OVER_Q * cd * temperature * self.ueff
                / denom_ssi
                * (t3 + t4 + t5)
        } else {
            0.0
        };

        let t8 = self.oxide_trap_density_a
            + self.oxide_trap_density_b * nl
            + self.oxide_trap_density_c * nl * nl;
        let t9 = nl_star * nl_star;
        let denom_clm = 1.0e8 * eff_freq * leff_sq * self.weff;
        let clm = if denom_clm > 0.0 && t9 > 0.0 {
            BSIM3_K_OVER_Q * temperature * cd * cd / denom_clm * del_clm * t8 / t9
        } else {
            0.0
        };
        let ssi = term_ssi + clm;

        let denom_swi = self.weff * self.leff * eff_freq * 4.0e36;
        let swi = if denom_swi > 0.0 {
            self.oxide_trap_density_a * BSIM3_K_OVER_Q * temperature / denom_swi * cd * cd
        } else {
            0.0
        };

        let total = ssi + swi;
        if total > 0.0 && total.is_finite() {
            (self.multiplier * (ssi * swi) / total).max(0.0)
        } else {
            0.0
        }
    }
}

/// One current-injection port used by a correlated noise source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoisePort {
    pub node_pos: usize,
    pub node_neg: usize,
}

/// Per-frequency spectral-density amplitudes for two fully correlated
/// current-noise ports.
#[derive(Debug, Clone, Copy)]
pub struct CorrelatedNoiseDensities {
    pub first_psd: Value,
    pub second_psd: Value,
    pub phase_rad: Value,
}

/// Failure to evaluate a device-noise source into physical PSD evidence.
#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq)]
pub(crate) enum NoiseEvaluationError {
    /// Source parameters or analysis conditions cannot describe a physical
    /// noise density.
    #[error("invalid noise-source state: {0}")]
    InvalidSource(&'static str),
    /// Evaluation overflowed or otherwise produced NaN/Inf.
    #[error("noise spectral density is non-finite")]
    NonFiniteDensity,
    /// A PSD must be nonnegative by definition.
    #[error("noise spectral density is negative ({0})")]
    NegativeDensity(Value),
}

#[derive(Debug, Clone)]
enum CorrelatedNoisePairModel {
    Bsim4Tnoi2 {
        gamma_gd0: Value,
        ctnoi: Value,
        sigrat: Value,
        multiplier: Value,
    },
}

/// Two fully correlated current-noise ports evaluated as a single
/// covariance contribution.
#[derive(Debug, Clone)]
pub struct CorrelatedNoisePair {
    /// Device and canonical mechanism generating this pair.
    pub identity: NoiseSourceIdentity,
    /// Summary-table mechanism label.
    pub noise_type: NoiseSourceType,
    /// First injection port.
    pub first: NoisePort,
    /// Second injection port.
    pub second: NoisePort,
    /// Thermal-noise temperature offset in kelvin.
    pub temperature_offset: Value,
    /// Instance TEMP overrides the ambient argument even for a correlated pair.
    pub(crate) absolute_temperature: Option<Value>,
    /// Physical constants selected by the simulator compatibility policy.
    pub physical_constants: PhysicalConstants,
    model: CorrelatedNoisePairModel,
}

impl CorrelatedNoisePair {
    /// Native factorization parameters, retained until a signed translated
    /// frequency is known. Consumers validate them before sampling an orbit.
    pub(crate) fn bsim4_factor_parameters(&self) -> [Value; 4] {
        match self.model {
            CorrelatedNoisePairModel::Bsim4Tnoi2 {
                gamma_gd0,
                ctnoi,
                sigrat,
                multiplier,
            } => [gamma_gd0, ctnoi, sigrat, multiplier],
        }
    }

    /// Create a BSIM4 `tnoiMod=2` correlated channel/gate thermal source.
    pub fn bsim4_tnoi2(
        identity: NoiseSourceIdentity,
        first: NoisePort,
        second: NoisePort,
        gamma_gd0: Value,
        ctnoi: Value,
        sigrat: Value,
        multiplier: Value,
    ) -> Self {
        Self {
            identity,
            noise_type: NoiseSourceType::Bsim4CorrelatedThermal,
            first,
            second,
            temperature_offset: 0.0,
            absolute_temperature: None,
            physical_constants: PhysicalConstants::CODATA_2018,
            model: CorrelatedNoisePairModel::Bsim4Tnoi2 {
                gamma_gd0,
                ctnoi,
                sigrat,
                multiplier,
            },
        }
    }

    /// Select the physical constants used to evaluate this source.
    pub fn with_physical_constants(mut self, constants: PhysicalConstants) -> Self {
        self.physical_constants = constants;
        self
    }

    /// Current-noise PSDs (A²/Hz) and relative phase at `frequency`.
    pub fn spectral_densities(
        &self,
        frequency: Value,
        temperature: Value,
    ) -> Option<CorrelatedNoiseDensities> {
        match self.model {
            CorrelatedNoisePairModel::Bsim4Tnoi2 {
                gamma_gd0,
                ctnoi,
                sigrat,
                multiplier,
            } => {
                if frequency < 0.0
                    || gamma_gd0 <= 0.0
                    || multiplier <= 0.0
                    || !gamma_gd0.is_finite()
                    || !ctnoi.is_finite()
                    || !sigrat.is_finite()
                    || !multiplier.is_finite()
                {
                    return None;
                }

                let ctnoi_sq = (ctnoi.clamp(0.0, 1.0)).powi(2);
                let gate_fraction = correlated::induced_gate_factor(frequency, sigrat).powi(2);
                let first_g = gamma_gd0 * ctnoi_sq * multiplier;
                let second_g = gamma_gd0 * gate_fraction * multiplier;
                let scale = 4.0
                    * self.physical_constants.boltzmann
                    * (self.absolute_temperature.unwrap_or(temperature) + self.temperature_offset);
                let first_psd = scale * first_g;
                let second_psd = scale * second_g;
                if first_psd <= 0.0 && second_psd <= 0.0 {
                    return None;
                }
                Some(CorrelatedNoiseDensities {
                    first_psd,
                    second_psd,
                    phase_rad: std::f64::consts::FRAC_PI_2,
                })
            }
        }
    }

    /// Evaluate and validate correlated PSD evidence without converting an
    /// invalid device state into an inactive source.
    pub(crate) fn try_spectral_densities(
        &self,
        frequency: Value,
        temperature: Value,
    ) -> Result<Option<CorrelatedNoiseDensities>, NoiseEvaluationError> {
        if !frequency.is_finite() || frequency < 0.0 {
            return Err(NoiseEvaluationError::InvalidSource(
                "frequency must be finite and nonnegative",
            ));
        }
        let source_temperature =
            self.absolute_temperature.unwrap_or(temperature) + self.temperature_offset;
        if !temperature.is_finite()
            || !self.temperature_offset.is_finite()
            || !source_temperature.is_finite()
            || source_temperature <= 0.0
        {
            return Err(NoiseEvaluationError::InvalidSource(
                "absolute source temperature must be finite and positive",
            ));
        }
        if !self.physical_constants.boltzmann.is_finite()
            || self.physical_constants.boltzmann <= 0.0
        {
            return Err(NoiseEvaluationError::InvalidSource(
                "Boltzmann constant must be finite and positive",
            ));
        }

        match self.model {
            CorrelatedNoisePairModel::Bsim4Tnoi2 {
                gamma_gd0,
                ctnoi,
                sigrat,
                multiplier,
            } => {
                if !gamma_gd0.is_finite()
                    || !ctnoi.is_finite()
                    || !sigrat.is_finite()
                    || !multiplier.is_finite()
                {
                    return Err(NoiseEvaluationError::InvalidSource(
                        "BSIM4 correlated-noise parameters must be finite",
                    ));
                }
                if gamma_gd0 < 0.0 || multiplier < 0.0 {
                    return Err(NoiseEvaluationError::InvalidSource(
                        "BSIM4 correlated-noise conductance and multiplier must be nonnegative",
                    ));
                }
                if gamma_gd0 == 0.0 || multiplier == 0.0 {
                    return Ok(None);
                }
            }
        }

        let Some(densities) = self.spectral_densities(frequency, temperature) else {
            return Ok(None);
        };
        if !densities.first_psd.is_finite()
            || !densities.second_psd.is_finite()
            || !densities.phase_rad.is_finite()
        {
            return Err(NoiseEvaluationError::NonFiniteDensity);
        }
        if densities.first_psd < 0.0 {
            return Err(NoiseEvaluationError::NegativeDensity(densities.first_psd));
        }
        if densities.second_psd < 0.0 {
            return Err(NoiseEvaluationError::NegativeDensity(densities.second_psd));
        }
        Ok(Some(densities))
    }
}

/// Types of noise sources in the circuit
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoiseSourceType {
    /// Thermal (Johnson-Nyquist) noise: 4kTR
    Thermal,
    /// Shot noise: 2qI
    Shot,
    /// Flicker (1/f) noise: KF * I^AF / f
    Flicker,
    /// Burst (popcorn) noise: KB * I^AB / (1 + (f/FB)^2)
    /// Lorentzian spectrum with corner frequency FB
    Burst,
    /// Frequency-flat source with an explicitly given spectral density
    /// (Verilog-A `white_noise(pwr)`): Si = pwr, temperature-independent
    White,
    /// Frequency-interpolated spectral density (Verilog-A `noise_table` /
    /// `noise_table_log`)
    Table,
    /// BSIM4 physical channel flicker (`fnoiMod=1`).
    Bsim4Flicker,
    /// BSIM3 physical channel flicker (`noiMod=2/3/6`).
    Bsim3Flicker,
    /// BSIM4 correlated channel/gate thermal noise (`tnoiMod=2`).
    Bsim4CorrelatedThermal,
    /// A density written as an expression of frequency and the operating
    /// point (an LTspice OTA's `en=` that reads `freq`), evaluated at each
    /// analysis frequency.
    Spectral,
}

/// Shared tabulated noise PSD: sorted `(frequency, power)` points plus a log-log
/// interpolation flag.
pub type NoiseTable = std::sync::Arc<(Vec<(Value, Value)>, bool)>;

/// The longest mechanism name a persisted noise summary may carry.
///
/// A mechanism names one noise source inside one device model, so it is short
/// by nature: the longest the compiled Verilog-A catalog produces is 50 bytes.
/// The limit is set well above that because its job is to stop a corrupt or
/// hostile project file from carrying unbounded text into a table cell, not to
/// police how a model author names a source.
pub const NOISE_MECHANISM_MAX_BYTES: usize = 128;

/// The `rspice-core` feature that compiles the generated Verilog-A catalog's
/// noise schedules. They are separable from the models because they are more
/// than half of the checked-in generated source, so a build can carry the
/// catalog and still answer no noise question about it. Naming the feature is
/// what turns that into a diagnosis rather than a device that went missing.
pub(crate) const MISSING_GENERATED_NOISE_FEATURE: &str = "veriloga-builtins-noise";

/// Whether `text` is shaped like a mechanism a noise summary may be written
/// with.
///
/// The ranked contributor table a frontend persists names each row's mechanism
/// with this text, so a reader has to agree with the emitter about what it may
/// contain. Enumerating it is not open to us: half the mechanisms are composed
/// by the Verilog-A code generator out of a model's own node and label names,
/// and the compiled catalog exposes them only through a live instance, so no
/// build can list them. The agreement is therefore a shape rather than a set —
/// ASCII, bounded, and drawn from the characters the generator and the fixed
/// mechanisms actually use — which every emitter satisfies by construction and
/// which stays the same in every build.
pub fn is_persistable_noise_mechanism(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= NOISE_MECHANISM_MAX_BYTES
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'#'))
}

/// Stable identity of one elementary device-noise mechanism.
///
/// Several elementary sources may intentionally share an identity.  Xyce's
/// `DNO(device, mechanism)`/`DNI(device, mechanism)` semantics sum those
/// duplicate sources rather than selecting only the first one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NoiseSourceIdentity {
    /// Device instance name, including any hierarchical prefix.
    pub device: String,
    /// Canonical device mechanism name.  `None` denotes a device whose model
    /// exposes only its whole-device contribution (for example a resistor).
    pub mechanism: Option<String>,
}

impl std::fmt::Display for NoiseSourceIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.device)?;
        if let Some(mechanism) = &self.mechanism {
            write!(f, ":{mechanism}")?;
        }
        Ok(())
    }
}

impl NoiseSourceIdentity {
    pub fn device(device: impl Into<String>) -> Self {
        Self {
            device: device.into(),
            mechanism: None,
        }
    }

    pub fn mechanism(device: impl Into<String>, mechanism: impl Into<String>) -> Self {
        Self {
            device: device.into(),
            mechanism: Some(mechanism.into()),
        }
    }
}

/// Resistor noise that depends on the AC formulation or active frequency.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ResistorAcNoise {
    /// One-based AC constitutive equation and its RHS scale per ampere
    /// for branch-form resistors and switches. The spectrum stays in
    /// current units even when the scaled equation has voltage units.
    Series(usize, Value),
    /// Index of the conductance law to sample at the active frequency.
    FrequencyDependent(usize),
}

/// A noise source in the circuit
#[derive(Debug, Clone)]
pub struct NoiseSource {
    /// Device and canonical mechanism generating this noise.
    pub identity: NoiseSourceIdentity,
    /// Type of noise
    pub noise_type: NoiseSourceType,
    /// Node where noise current is injected (+)
    pub node_pos: usize,
    /// Node where noise current is injected (-)
    pub node_neg: usize,
    pub(crate) ac_resistor: Option<ResistorAcNoise>,
    /// Spectral parameter: R for thermal, I for shot, or the flicker
    /// coefficient before applying `parameter_exponent`.
    pub parameter: Value,
    /// Binary scale of the flicker coefficient: KF = parameter * 2^parameter_exponent.
    /// Zero for ordinary coefficients. Other noise types do not use this field.
    pub parameter_exponent: i32,
    /// Flicker noise exponent (AF, typically 1.0)
    pub af: Value,
    /// Flicker frequency exponent (EF, typically 1.0)
    pub ef: Value,
    /// Current for flicker/burst noise
    pub current: Value,
    /// Corner frequency for burst noise (FB, Hz)
    pub corner_freq: Value,
    /// Thermal and physical BSIM flicker temperature offset in kelvin: ngspice `dtemp`
    /// semantics, where the source runs at the analysis temperature plus
    /// this per-instance offset (nevalsrc.c THERMNOISE).
    pub temperature_offset: Value,
    /// Physical constants selected by the simulator compatibility policy.
    pub physical_constants: PhysicalConstants,
    /// Tabulated PSD for [`NoiseSourceType::Table`]: sorted (f, p) points
    /// and the log-log interpolation flag, scaled by `parameter`
    pub table: Option<NoiseTable>,
    /// BSIM4 `fnoiMod=1` physical flicker-noise state.
    pub bsim4_flicker: Option<std::sync::Arc<Bsim4FlickerNoise>>,
    /// BSIM3 `noiMod=2/3/6` physical flicker-noise state.
    pub bsim3_flicker: Option<std::sync::Arc<Bsim3FlickerNoise>>,
    /// The density of a [`NoiseSourceType::Spectral`] source.
    pub(crate) spectrum: Option<std::sync::Arc<SpectralDensity>>,
}

/// A noise density `scale · s(f)² · (1 + corner / f)`, with `s` an expression
/// of the frequency `f` and of node voltages held at the operating point.
#[derive(Clone, Debug)]
pub(crate) struct SpectralDensity {
    pub(crate) expression: crate::expr::CompiledExpr,
    /// The operating-point voltage of each node the expression reads, by the
    /// expression's own node index.
    pub(crate) voltages: Vec<Value>,
    /// The operating-point current of each branch it reads, likewise.
    pub(crate) currents: Vec<Value>,
    pub(crate) scale: Value,
    /// Flicker corner (Hz); zero for none.
    pub(crate) corner: Value,
}

impl SpectralDensity {
    fn at(&self, frequency: Value, temperature: Value) -> Value {
        let context = crate::expr::Context::dc(&self.voltages, &self.currents)
            .with_frequency(frequency)
            .with_temperature(crate::constants::kelvin_to_celsius(temperature));
        let amplitude = crate::expr::Vm::new().execute(&self.expression, &context);
        let flicker = if self.corner > 0.0 && frequency > 0.0 {
            self.corner / frequency
        } else {
            0.0
        };
        self.scale * amplitude * amplitude * (1.0 + flicker)
    }
}

/// KF * |I|^AF / f^EF evaluation, including a retained coefficient scale.
/// Callers choose their zero-frequency convention before using this function.
fn flicker_density(
    coefficient: Value,
    binary_scale: i32,
    current: Value,
    af: Value,
    ef: Value,
    frequency: Value,
) -> Value {
    let current_power = current.abs().powf(af);
    let frequency_power = frequency.powf(ef);
    let numerator = coefficient * current_power;
    let direct = numerator / frequency_power;
    if binary_scale == 0
        && current_power.is_normal()
        && frequency_power.is_normal()
        && numerator.is_normal()
        && direct.is_normal()
    {
        return direct;
    }
    // Retain powf accuracy when only the product loses range; use the wider
    // logarithm only when a power overflows, underflows or becomes subnormal.
    let current = current.abs();
    if !coefficient.is_finite()
        || coefficient <= 0.0
        || !current.is_finite()
        || !frequency.is_finite()
        || !af.is_finite()
        || !ef.is_finite()
    {
        return direct;
    }
    if current_power.is_normal() && frequency_power.is_normal() {
        return crate::numerics::scaled_exp_product_with_binary_scale(
            &[coefficient, current_power],
            &[frequency_power],
            0.0,
            binary_scale,
        );
    }
    if current == 0.0 {
        return if af > 0.0 {
            0.0
        } else if af < 0.0 {
            Value::INFINITY
        } else {
            crate::numerics::scaled_power_law(coefficient, binary_scale, 1.0, 0.0, frequency, ef)
        };
    }
    crate::numerics::scaled_power_law(coefficient, binary_scale, current, af, frequency, ef)
}

impl NoiseSource {
    /// Assign the canonical identity exported by the owning device model.
    pub fn with_identity(mut self, identity: NoiseSourceIdentity) -> Self {
        self.identity = identity;
        self
    }

    /// Select the physical constants used to evaluate primitive thermal and
    /// shot noise. Explicit PSD sources are unaffected.
    pub fn with_physical_constants(mut self, constants: PhysicalConstants) -> Self {
        self.physical_constants = constants;
        self
    }

    /// Create a thermal noise source (resistor)
    pub fn thermal(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        resistance: Value,
    ) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::Thermal,
            node_pos,
            node_neg,
            parameter: resistance,
            parameter_exponent: 0,
            af: 1.0,
            ef: 1.0,
            current: 0.0,
            corner_freq: 1.0,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: None,
            bsim4_flicker: None,
            bsim3_flicker: None,
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Create a shot noise source (diode/BJT junction)
    pub fn shot(device_name: String, node_pos: usize, node_neg: usize, current: Value) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::Shot,
            node_pos,
            node_neg,
            parameter: current.abs(),
            parameter_exponent: 0,
            af: 1.0,
            ef: 1.0,
            current: 0.0,
            corner_freq: 1.0,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: None,
            bsim4_flicker: None,
            bsim3_flicker: None,
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Create a flicker (1/f) noise source
    pub fn flicker(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        kf: Value,
        af: Value,
        current: Value,
    ) -> Self {
        Self::flicker_with_frequency_exponent(device_name, node_pos, node_neg, kf, af, 1.0, current)
    }

    /// Create a flicker (1/f^EF) noise source
    pub fn flicker_with_frequency_exponent(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        kf: Value,
        af: Value,
        ef: Value,
        current: Value,
    ) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::Flicker,
            node_pos,
            node_neg,
            parameter: kf,
            parameter_exponent: 0,
            af,
            ef,
            current,
            corner_freq: 1.0,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: None,
            bsim4_flicker: None,
            bsim3_flicker: None,
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Create a frequency-flat source from an explicit spectral density
    /// (A²/Hz for current injection, V²/Hz when injected at a branch row)
    pub fn white(device_name: String, node_pos: usize, node_neg: usize, psd: Value) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::White,
            node_pos,
            node_neg,
            parameter: psd,
            parameter_exponent: 0,
            af: 1.0,
            ef: 1.0,
            current: 0.0,
            corner_freq: 1.0,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: None,
            bsim4_flicker: None,
            bsim3_flicker: None,
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Create a source whose density is an expression of frequency.
    pub(crate) fn spectral(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        spectrum: SpectralDensity,
    ) -> Self {
        Self {
            noise_type: NoiseSourceType::Spectral,
            spectrum: Some(std::sync::Arc::new(spectrum)),
            ..Self::white(device_name, node_pos, node_neg, 1.0)
        }
    }

    /// Create a 1/f^EF source from an explicit spectral density at 1 Hz:
    /// Si(f) = psd / f^ef (Verilog-A `flicker_noise(pwr, exp)`)
    pub fn flicker_psd(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        psd: Value,
        ef: Value,
    ) -> Self {
        Self::flicker_with_frequency_exponent(device_name, node_pos, node_neg, psd, 1.0, ef, 1.0)
    }

    /// Create a frequency-interpolated source from sorted (f, p) points
    /// (Verilog-A `noise_table` / `noise_table_log`), scaled by `scale`
    pub fn tabulated(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        scale: Value,
        points: Vec<(Value, Value)>,
        log_interp: bool,
    ) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::Table,
            node_pos,
            node_neg,
            parameter: scale,
            parameter_exponent: 0,
            af: 1.0,
            ef: 1.0,
            current: 0.0,
            corner_freq: 1.0,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: Some(std::sync::Arc::new((points, log_interp))),
            bsim4_flicker: None,
            bsim3_flicker: None,
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Create a BSIM4 physical channel flicker source (`fnoiMod=1`).
    pub fn bsim4_flicker(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        model: Bsim4FlickerNoise,
    ) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::Bsim4Flicker,
            node_pos,
            node_neg,
            parameter: 0.0,
            parameter_exponent: 0,
            af: 1.0,
            ef: model.ef,
            current: model.cd,
            corner_freq: 1.0,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: None,
            bsim4_flicker: Some(std::sync::Arc::new(model)),
            bsim3_flicker: None,
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Create a BSIM3 physical channel flicker source (`noiMod=2/3/6`).
    pub fn bsim3_flicker(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        model: Bsim3FlickerNoise,
    ) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::Bsim3Flicker,
            node_pos,
            node_neg,
            parameter: 0.0,
            parameter_exponent: 0,
            af: 1.0,
            ef: model.ef,
            current: model.cd,
            corner_freq: 1.0,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: None,
            bsim4_flicker: None,
            bsim3_flicker: Some(std::sync::Arc::new(model)),
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Create a burst (popcorn) noise source
    ///
    /// Burst noise has a Lorentzian spectrum: Si = KB * I^AB / (1 + (f/FB)^2)
    /// where KB is the burst noise coefficient, AB is the exponent (typically 2),
    /// and FB is the corner frequency.
    pub fn burst(
        device_name: String,
        node_pos: usize,
        node_neg: usize,
        kb: Value,
        ab: Value,
        current: Value,
        corner_freq: Value,
    ) -> Self {
        Self {
            identity: NoiseSourceIdentity::device(device_name),
            noise_type: NoiseSourceType::Burst,
            node_pos,
            node_neg,
            parameter: kb,
            parameter_exponent: 0,
            af: ab, // Reuse af field for AB exponent
            ef: 1.0,
            current,
            corner_freq,
            temperature_offset: 0.0,
            physical_constants: PhysicalConstants::CODATA_2018,
            table: None,
            bsim4_flicker: None,
            bsim3_flicker: None,
            spectrum: None,
            ac_resistor: None,
        }
    }

    /// Compute current noise spectral density (A²/Hz) at given frequency.
    ///
    /// Invalid source state is represented by NaN. Production analyses use
    /// `Self::try_spectral_density` so it becomes a typed failure rather
    /// than an apparently inactive source.
    pub fn spectral_density(&self, frequency: Value, temperature: Value) -> Value {
        self.density_at(frequency, temperature, self.parameter)
    }

    // For a resistor whose expression reads FREQ, the caller supplies
    // the resistance at this point. All other laws use their held state.
    fn density_at(&self, frequency: Value, temperature: Value, resistance: Value) -> Value {
        let source_temperature = temperature + self.temperature_offset;
        match self.noise_type {
            NoiseSourceType::Thermal => {
                // Thermal noise: Si = 4kT/R (current noise spectral density)
                // at the instance temperature, ngspice nevalsrc.c THERMNOISE:
                // 4k·(CKTtemp + dtemp)·g.
                if resistance > 0.0 {
                    4.0 * self.physical_constants.boltzmann * source_temperature / resistance
                } else {
                    Value::NAN
                }
            }
            NoiseSourceType::Shot => {
                // Shot noise: Si = 2qI (A²/Hz)
                2.0 * self.physical_constants.electron_charge * self.parameter
            }
            NoiseSourceType::Flicker => {
                // EF=0 is white even at DC. Use 1 Hz there so the scaled
                // power-law fallback never needs to take log(0).
                if frequency > 0.0 || (frequency == 0.0 && self.ef == 0.0) {
                    flicker_density(
                        self.parameter,
                        self.parameter_exponent,
                        self.current,
                        self.af,
                        self.ef,
                        if self.ef == 0.0 { 1.0 } else { frequency },
                    )
                } else {
                    0.0 // Avoid division by zero
                }
            }
            NoiseSourceType::Burst => {
                // Burst (popcorn) noise: Si = KB * I^AB / (1 + (f/FB)^2)
                // Lorentzian spectrum with corner frequency FB
                let kb = self.parameter;
                let ab = self.af;
                let fb = self.corner_freq;
                let f_ratio = frequency / fb;
                kb * self.current.abs().powf(ab) / (1.0 + f_ratio * f_ratio)
            }
            // Explicit spectral density evaluated at the operating point
            NoiseSourceType::White => self.parameter,
            // Interpolated table, clamped to the endpoints outside the
            // covered range; log-log when flagged
            NoiseSourceType::Table => {
                let Some(table) = &self.table else {
                    return Value::NAN;
                };
                let (points, log_interp) = (&table.0, table.1);
                self.parameter * Self::interpolate_table(points, log_interp, frequency)
            }
            NoiseSourceType::Bsim4Flicker => self
                .bsim4_flicker
                .as_ref()
                .map(|model| {
                    model.spectral_density(frequency, source_temperature, self.physical_constants)
                })
                .unwrap_or(Value::NAN),
            NoiseSourceType::Bsim3Flicker => self
                .bsim3_flicker
                .as_ref()
                .map(|model| {
                    model.spectral_density(frequency, source_temperature, self.physical_constants)
                })
                .unwrap_or(Value::NAN),
            NoiseSourceType::Bsim4CorrelatedThermal => 0.0,
            NoiseSourceType::Spectral => self
                .spectrum
                .as_ref()
                .map(|spectrum| spectrum.at(frequency, temperature))
                .unwrap_or(Value::NAN),
        }
    }

    /// Evaluate a source and require finite, nonnegative PSD evidence.
    pub(crate) fn try_spectral_density(
        &self,
        frequency: Value,
        temperature: Value,
    ) -> Result<Value, NoiseEvaluationError> {
        self.try_density_at(frequency, temperature, self.parameter)
    }

    pub(crate) fn try_density_at(
        &self,
        frequency: Value,
        temperature: Value,
        resistance: Value,
    ) -> Result<Value, NoiseEvaluationError> {
        if matches!(
            self.noise_type,
            NoiseSourceType::Thermal
                | NoiseSourceType::Bsim3Flicker
                | NoiseSourceType::Bsim4Flicker
        ) {
            let source_temperature = temperature + self.temperature_offset;
            if !temperature.is_finite()
                || !self.temperature_offset.is_finite()
                || !source_temperature.is_finite()
                || source_temperature <= 0.0
            {
                return Err(NoiseEvaluationError::InvalidSource(
                    "absolute source temperature must be finite and positive",
                ));
            }
        }
        let density = self.density_at(frequency, temperature, resistance);
        if !density.is_finite() {
            return Err(NoiseEvaluationError::NonFiniteDensity);
        }
        if density < 0.0 {
            return Err(NoiseEvaluationError::NegativeDensity(density));
        }
        Ok(density)
    }

    /// Interpolate a sorted (f, p) table at `frequency`, clamping to the
    /// endpoints outside the covered range
    pub(crate) fn interpolate_table(
        points: &[(Value, Value)],
        log_interp: bool,
        frequency: Value,
    ) -> Value {
        match points {
            [] => return 0.0,
            [only] => return only.1,
            _ => {}
        }
        let first = points[0];
        let last = points[points.len() - 1];
        if frequency <= first.0 {
            return first.1;
        }
        if frequency >= last.0 {
            return last.1;
        }
        let upper = points.partition_point(|&(f, _)| f < frequency);
        let (f0, p0) = points[upper - 1];
        let (f1, p1) = points[upper];
        if f1 == f0 {
            return p0;
        }
        if log_interp {
            // Strict positivity was validated at compile time
            let t = (frequency.ln() - f0.ln()) / (f1.ln() - f0.ln());
            (p0.ln() + t * (p1.ln() - p0.ln())).exp()
        } else {
            let t = (frequency - f0) / (f1 - f0);
            p0 + t * (p1 - p0)
        }
    }
}

//=============================================================================
// Noise Result
//=============================================================================

/// Physical input quantity used to normalize a voltage-noise spectrum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NoiseInputQuantity {
    Voltage,
    Current,
}

impl NoiseInputQuantity {
    /// Unit of an amplitude spectral density (the square root of power density).
    pub const fn amplitude_density_unit(self) -> &'static str {
        match self {
            Self::Voltage => "V/sqrt(Hz)",
            Self::Current => "A/sqrt(Hz)",
        }
    }

    /// SI unit of the integrated input-referred RMS noise.
    pub const fn rms_unit(self) -> &'static str {
        match self {
            Self::Voltage => "V rms",
            Self::Current => "A rms",
        }
    }

    /// SI power spectral-density unit of the input-referred spectrum.
    pub const fn density_unit(self) -> &'static str {
        match self {
            Self::Voltage => "V²/Hz",
            Self::Current => "A²/Hz",
        }
    }
}

/// Output and input-referred spectra without per-frequency AC traces or
/// contributor detail. The band totals are computed before dropping each
/// point's sources and use the same convention as
/// [IntegratedNoise::spice_band_totals].
#[derive(Debug)]
pub struct NoiseTotals {
    /// Frequency, total densities, gain and input quantity. AC vectors and
    /// contributor metadata are empty. Use a full sweep for source probes.
    pub points: Vec<NoiseResult>,
    /// Band-integrated RMS noise (output, input). Integrating just the
    /// retained total densities would not reconstruct these quantities.
    /// The input total is NaN if any point has no finite referral.
    pub spice_band_totals: (Value, Value),
}

/// Noise analysis result at a single frequency.
///
/// The sweep shares its immutable metadata across frequencies. When constructing
/// a point directly, convert name and catalog vectors with `.into()`.
#[derive(Debug, Clone)]
pub struct NoiseResult {
    /// Selected independent source quantity; absent for output-only execution.
    pub input_quantity: Option<NoiseInputQuantity>,
    /// Frequency (Hz)
    pub frequency: Value,
    /// Stable node names aligned with `voltages`.
    pub node_names: Arc<[String]>,
    /// Stable branch names aligned with `currents`.
    pub branch_names: Arc<[String]>,
    /// Ordinary complex small-signal node voltages at this frequency.
    pub voltages: Vec<Complex64>,
    /// Ordinary complex small-signal branch currents at this frequency.
    pub currents: Vec<Complex64>,
    /// Total output voltage noise spectral density (V²/Hz)
    pub output_noise_density: Value,
    /// Physical magnitude of the selected transfer, before compatibility limiting.
    pub input_gain_magnitude: Value,
    /// Input-referred density in squared volts or amperes per Hz. Read only when
    /// [Self::input_referral_available] is true. Unavailable slots hold zero.
    pub input_referred_density: Value,
    /// Squared small-signal gain used to refer output noise to the input.
    /// BestAvailable and Ngspice use the selected source's unit transfer;
    /// Xyce uses the differential output from the full authored AC excitation.
    /// The ngspice and Xyce compatibility dialects retain their shared
    /// `N_MINGAIN=1e-20` floor. The native best-available dialect reports the
    /// physical gain. A transfer null with positive output noise has no referral.
    pub input_gain_squared: Value,
    /// Valid contribution identities exported by the device models.  This
    /// catalog is independent of operating-point activation so a valid zero
    /// mechanism remains distinguishable from an unknown mechanism.
    pub contribution_catalog: Arc<[NoiseSourceIdentity]>,
    /// Generated Verilog-A instances this build compiled without their noise
    /// schedules.  Such an instance contributes nothing and exports no
    /// mechanism, which is a build configuration rather than a deck the
    /// simulator does not understand, so a probe against one is answered with
    /// [`NoiseContributionProbeError::MechanismsUnavailable`] instead of being
    /// mistaken for a device the netlist does not contain.
    pub mechanisms_unavailable: Arc<[String]>,
    /// Individual noise contributions from each source
    pub contributions: Vec<NoiseContribution>,
}

/// Contribution from a single noise source
#[derive(Debug, Clone)]
pub struct NoiseContribution {
    /// Device and canonical mechanism identity.
    pub identity: NoiseSourceIdentity,
    /// Noise type
    pub noise_type: NoiseSourceType,
    /// Contribution to output noise (V²/Hz)
    pub output_contribution: Value,
    /// Contribution referred to the input (V²/Hz or A²/Hz, per result input quantity).
    /// Only meaningful when [NoiseResult::input_referral_available] is true.
    pub input_contribution: Value,
    /// Percentage of total noise
    pub percentage: Value,
}

/// Output- or input-referred device-noise contribution query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseContributionKind {
    Output,
    Input,
}

/// Typed representation of `DNO(device[, mechanism])` and
/// `DNI(device[, mechanism])`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoiseContributionProbe {
    pub kind: NoiseContributionKind,
    pub device: String,
    pub mechanism: Option<String>,
}

/// Error produced while parsing or resolving a device-noise probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoiseContributionProbeError {
    InvalidSyntax(String),
    InvalidArity(usize),
    /// Positive output noise cannot be referred through a zero transfer.
    InputReferralUnavailable,
    UnknownDevice(String),
    UnknownMechanism {
        device: String,
        mechanism: String,
    },
    /// The deck contains this device, but the build compiled its model without
    /// the noise schedules, so it exports no mechanism to probe.
    MechanismsUnavailable {
        device: String,
        feature: &'static str,
    },
}

impl std::fmt::Display for NoiseContributionProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSyntax(probe) => {
                write!(formatter, "invalid noise contribution probe '{probe}'")
            }
            Self::InvalidArity(count) => {
                write!(
                    formatter,
                    "DNO/DNI requires one or two arguments, got {count}"
                )
            }
            Self::InputReferralUnavailable => {
                formatter.write_str("input noise is undefined at a transfer null")
            }
            Self::UnknownDevice(device) => {
                write!(formatter, "noise device '{device}' was not found")
            }
            Self::UnknownMechanism { device, mechanism } => write!(
                formatter,
                "noise mechanism '{mechanism}' was not found for device '{device}'"
            ),
            Self::MechanismsUnavailable { device, feature } => write!(
                formatter,
                "noise device '{device}' is a generated Verilog-A instance this build                  compiled without its noise schedules; rebuild with the '{feature}' feature"
            ),
        }
    }
}

impl std::error::Error for NoiseContributionProbeError {}

impl NoiseContributionProbe {
    pub fn parse(probe: &str) -> Result<Self, NoiseContributionProbeError> {
        let trimmed = probe.trim();
        let open = trimmed
            .find('(')
            .ok_or_else(|| NoiseContributionProbeError::InvalidSyntax(trimmed.to_string()))?;
        if !trimmed.ends_with(')') {
            return Err(NoiseContributionProbeError::InvalidSyntax(
                trimmed.to_string(),
            ));
        }
        let kind = match trimmed[..open].trim().to_ascii_lowercase().as_str() {
            "dno" => NoiseContributionKind::Output,
            "dni" => NoiseContributionKind::Input,
            _ => {
                return Err(NoiseContributionProbeError::InvalidSyntax(
                    trimmed.to_string(),
                ));
            }
        };
        let arguments = trimmed[open + 1..trimmed.len() - 1]
            .split(',')
            .map(str::trim)
            .collect::<Vec<_>>();
        if !(1..=2).contains(&arguments.len()) {
            return Err(NoiseContributionProbeError::InvalidArity(arguments.len()));
        }
        if arguments.iter().enumerate().any(|(index, argument)| {
            argument.is_empty()
                || (index == 0
                    && !argument
                        .chars()
                        .next()
                        .is_some_and(|character| character.is_ascii_alphabetic()))
                || !argument
                    .chars()
                    .all(crate::netlist::lexer::is_xyce_device_name_char)
        }) {
            return Err(NoiseContributionProbeError::InvalidSyntax(
                trimmed.to_string(),
            ));
        }
        Ok(Self {
            kind,
            device: arguments[0].to_string(),
            mechanism: arguments.get(1).map(|argument| (*argument).to_string()),
        })
    }
}

impl NoiseSourceType {
    /// Short human-readable mechanism label for summary tables.
    pub fn label(&self) -> &'static str {
        match self {
            NoiseSourceType::Thermal => "thermal",
            NoiseSourceType::Shot => "shot",
            NoiseSourceType::Flicker => "flicker",
            NoiseSourceType::Burst => "burst",
            NoiseSourceType::White => "white",
            NoiseSourceType::Table => "table",
            NoiseSourceType::Bsim4Flicker => "bsim4-flicker",
            NoiseSourceType::Bsim3Flicker => "bsim3-flicker",
            NoiseSourceType::Bsim4CorrelatedThermal => "bsim4-correlated-thermal",
            NoiseSourceType::Spectral => "spectral",
        }
    }
}

/// Band-integrated contribution of one device/mechanism pair — one row of
/// the classic ranked noise-summary table.
#[derive(Debug, Clone)]
pub struct IntegratedContribution {
    /// Device instance name.
    pub device_name: String,
    /// Canonical device-model mechanism name, falling back to the broad
    /// source type only when the model did not declare a mechanism identity.
    pub mechanism: String,
    /// Whether the device declared `mechanism` (a built-in model's mechanism
    /// or a Verilog-A module's label, even one that reads like its type),
    /// rather than `mechanism` being the broad source type's label.
    pub mechanism_declared: bool,
    /// Broad physical noise class.
    pub noise_type: NoiseSourceType,
    /// Output-referred noise power integrated over the band (V²). Positive
    /// overflow is infinity; invalid data or positive underflow rounding to
    /// zero is NaN. Contributor ordering and percentages retain the scaled
    /// power even when this field cannot represent it.
    pub integrated_power: Value,
    /// Share of total integrated output noise (percent).
    pub percentage: Value,
}

impl NoiseResult {
    /// Frequency, two densities, physical magnitude and effective squared gain.
    pub(crate) const SCALARS_PER_POINT: usize = 5;

    /// A transfer null cannot refer positive noise to a finite input.
    pub fn input_referral_available(&self) -> bool {
        self.input_gain_squared > 0.0
            || self.input_gain_magnitude > 0.0
            || self.output_noise_density == 0.0
    }

    /// True only when the compatibility floor actually changed this divisor.
    pub fn input_referral_capped(&self) -> bool {
        self.input_gain_squared > self.input_gain_magnitude * self.input_gain_magnitude
    }

    /// Number of retained numeric values, including complex AC samples and
    /// the three scalars per noise contribution. Identity strings are not values.
    pub fn retained_value_count(&self) -> usize {
        self.voltages
            .len()
            .saturating_add(self.currents.len())
            .saturating_mul(2)
            .saturating_add(Self::SCALARS_PER_POINT)
            .saturating_add(self.contributions.len().saturating_mul(3))
    }

    /// Resolve a device contribution with Xyce-compatible case-insensitive
    /// matching and duplicate-mechanism summation.
    pub fn contribution(
        &self,
        probe: &NoiseContributionProbe,
    ) -> Result<Value, NoiseContributionProbeError> {
        let matching_device = self
            .contribution_catalog
            .iter()
            .filter(|identity| identity.device.eq_ignore_ascii_case(&probe.device))
            .collect::<Vec<_>>();
        if matching_device.is_empty() {
            if self
                .mechanisms_unavailable
                .iter()
                .any(|device| device.eq_ignore_ascii_case(&probe.device))
            {
                return Err(NoiseContributionProbeError::MechanismsUnavailable {
                    device: probe.device.clone(),
                    feature: MISSING_GENERATED_NOISE_FEATURE,
                });
            }
            return Err(NoiseContributionProbeError::UnknownDevice(
                probe.device.clone(),
            ));
        }
        let matching_catalog = matching_device
            .into_iter()
            .filter(|identity| match &probe.mechanism {
                None => true,
                Some(mechanism) => identity
                    .mechanism
                    .as_deref()
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(mechanism)),
            })
            .collect::<Vec<_>>();
        if matching_catalog.is_empty() {
            return Err(NoiseContributionProbeError::UnknownMechanism {
                device: probe.device.clone(),
                mechanism: probe.mechanism.clone().unwrap_or_default(),
            });
        }
        if probe.kind == NoiseContributionKind::Input && !self.input_referral_available() {
            return Err(NoiseContributionProbeError::InputReferralUnavailable);
        }
        let mut sum = 0.0;
        let mut compensation = 0.0;
        for value in self
            .contributions
            .iter()
            .filter(|entry| {
                entry.identity.device.eq_ignore_ascii_case(&probe.device)
                    && match &probe.mechanism {
                        None => true,
                        Some(mechanism) => entry
                            .identity
                            .mechanism
                            .as_deref()
                            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(mechanism)),
                    }
            })
            .map(|entry| match probe.kind {
                NoiseContributionKind::Output => entry.output_contribution,
                NoiseContributionKind::Input => entry.input_contribution,
            })
        {
            let updated = sum + value;
            compensation += if sum.abs() >= value.abs() {
                (sum - updated) + value
            } else {
                (value - updated) + sum
            };
            sum = updated;
        }
        Ok(sum + compensation)
    }

    /// Get total output noise in V/√Hz (RMS voltage noise density)
    pub fn output_noise_rms(&self) -> Value {
        self.output_noise_density.sqrt()
    }

    /// Get input-referred noise in V/√Hz or A/√Hz, or NaN at an
    /// unavailable transfer null. The stored density remains finite for
    /// consumers that carry their own missing-sample mask.
    pub fn input_referred_rms(&self) -> Value {
        if self.input_referral_available() {
            self.input_referred_density.sqrt()
        } else {
            Value::NAN
        }
    }
}

//=============================================================================
// Integrated Noise Calculator
//=============================================================================

/// Calculator for integrated noise over a frequency band
#[derive(Debug)]
pub struct IntegratedNoise<R = Vec<NoiseResult>> {
    /// Results at each frequency point
    results: R,
}

/// Nonnegative sum with a shared binary exponent. Products are admitted as
/// separate factors, so a representable integrated RMS is never lost merely
/// because its mean-square power is smaller than the `f64` subnormal range.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScaledPositiveSum {
    significand: Value,
    compensation: Value,
    exponent: i32,
    populated: bool,
}

impl ScaledPositiveSum {
    fn binary_power(exponent: i32) -> Value {
        debug_assert!((-1074..=1023).contains(&exponent));
        if exponent >= -1022 {
            Value::from_bits(((exponent + 1023) as u64) << 52)
        } else {
            Value::from_bits(1_u64 << (exponent + 1074))
        }
    }

    fn decompose(value: Value) -> (Value, i32) {
        debug_assert!(value.is_finite() && value > 0.0);
        let bits = value.to_bits();
        let encoded_exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = bits & ((1_u64 << 52) - 1);
        if encoded_exponent != 0 {
            (
                Value::from_bits((1023_u64 << 52) | fraction),
                encoded_exponent - 1023,
            )
        } else {
            let leading_bit = 63_i32 - fraction.leading_zeros() as i32;
            (
                fraction as Value / (1_u64 << leading_bit) as Value,
                leading_bit - 1074,
            )
        }
    }

    fn normalized(mut significand: Value, mut exponent: i32) -> (Value, i32) {
        debug_assert!(significand.is_finite() && significand > 0.0);
        let (_, adjustment) = Self::decompose(significand);
        significand /= Self::binary_power(adjustment);
        exponent = exponent
            .checked_add(adjustment)
            .expect("scaled integration exponent is bounded by f64 input exponents");
        (significand, exponent)
    }

    fn add_scaled(&mut self, mut significand: Value, mut exponent: i32) {
        (significand, exponent) = Self::normalized(significand, exponent);
        if !self.populated {
            self.significand = significand;
            self.exponent = exponent;
            self.populated = true;
            return;
        }
        if exponent > self.exponent {
            let difference = i64::from(exponent) - i64::from(self.exponent);
            let scale = if difference > 1074 {
                0.0
            } else {
                Self::binary_power(-difference as i32)
            };
            self.significand *= scale;
            self.compensation *= scale;
            self.exponent = exponent;
        } else {
            let difference = i64::from(self.exponent) - i64::from(exponent);
            significand *= if difference > 1074 {
                0.0
            } else {
                Self::binary_power(-difference as i32)
            };
        }
        let updated = self.significand + significand;
        self.compensation += if self.significand.abs() >= significand.abs() {
            (self.significand - updated) + significand
        } else {
            (significand - updated) + self.significand
        };
        self.significand = updated;
        let (_, adjustment) = Self::decompose(self.significand);
        if adjustment != 0 {
            let scale = Self::binary_power(adjustment);
            self.significand /= scale;
            self.compensation /= scale;
            self.exponent = self
                .exponent
                .checked_add(adjustment)
                .expect("scaled integration exponent is bounded by the result count");
        }
    }

    /// Add a positive mantissa with its binary scale without materializing it.
    pub(crate) fn add_binary(&mut self, mantissa: Value, exponent: i32) {
        self.add_scaled(mantissa, exponent);
    }

    pub(crate) fn add_product(&mut self, left: Value, right: Value, multiplier: Value) {
        debug_assert!(left.is_finite() && left >= 0.0);
        debug_assert!(right.is_finite() && right >= 0.0);
        debug_assert!(multiplier.is_finite() && multiplier > 0.0);
        if left == 0.0 || right == 0.0 {
            return;
        }
        let (left_mantissa, left_exponent) = Self::decompose(left);
        let (right_mantissa, right_exponent) = Self::decompose(right);
        let exponent = left_exponent
            .checked_add(right_exponent)
            .expect("a product of two f64 exponents fits in i32");
        self.add_scaled(left_mantissa * right_mantissa * multiplier, exponent);
    }

    pub(crate) fn parts(self) -> Option<(Value, i32)> {
        if !self.populated {
            return None;
        }
        Some(Self::normalized(
            self.significand + self.compensation,
            self.exponent,
        ))
    }

    pub(crate) fn value(self) -> Value {
        let Some((significand, exponent)) = self.parts() else {
            return 0.0;
        };
        Self::rounded_value(significand, exponent)
    }

    /// Materialize one normalized positive value, distinguishing exact zero
    /// from a positive value whose correctly rounded result would be zero.
    fn rounded_value(significand: Value, exponent: i32) -> Value {
        if exponent > 1023 {
            return Value::INFINITY;
        }
        if exponent < -1075 {
            return Value::NAN;
        }
        let rounded = if exponent == -1075 {
            (significand * 0.5) * Value::from_bits(1)
        } else {
            significand * Self::binary_power(exponent)
        };
        if rounded == 0.0 { Value::NAN } else { rounded }
    }

    pub(crate) fn square_root(self) -> Value {
        let Some((significand, exponent)) = self.parts() else {
            return 0.0;
        };
        let odd = exponent.rem_euclid(2);
        let root_significand = (significand * if odd == 0 { 1.0 } else { 2.0 }).sqrt();
        let root_exponent = exponent.div_euclid(2);
        let (root_significand, root_exponent) = Self::normalized(root_significand, root_exponent);
        Self::rounded_value(root_significand, root_exponent)
    }

    pub(crate) fn compare_power(self, other: Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self.parts(), other.parts()) {
            (Some((left, left_exponent)), Some((right, right_exponent))) => left_exponent
                .cmp(&right_exponent)
                .then_with(|| left.total_cmp(&right)),
            (Some(_), None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (None, None) => Ordering::Equal,
        }
    }

    /// This power's share of `total`, which holds it: at most 100 %, where the
    /// quotient of two equal powers can round a hair above.
    fn percentage_of(self, total: Self) -> Value {
        let (Some((numerator, numerator_exponent)), Some((denominator, denominator_exponent))) =
            (self.parts(), total.parts())
        else {
            return 0.0;
        };
        let exponent = numerator_exponent - denominator_exponent;
        let (significand, exponent) = Self::normalized(100.0 * numerator / denominator, exponent);
        Self {
            significand,
            compensation: 0.0,
            exponent,
            populated: true,
        }
        .value()
        .min(100.0)
    }
}

/// Slope, in decades of density per decade of frequency, below which a step
/// is flat (ngspice `N_INTFTHRESH`).
const FLAT_NOISE_SLOPE: Value = 1e-10;

/// Add one frequency step's band power to `total`.
///
/// Between two positive frequencies a density is taken to follow the power
/// law through its two ends, `S(f) = S1 (f/f1)^e`, which integrates exactly
/// to `(S2 f2 - S1 f1) / (e + 1)`, or to `S1 f1 ln(f2/f1)` for 1/f noise. That
/// is the SPICE rule (ngspice's `Nintegrate`): it is exact for white noise,
/// 1/f noise and any single-slope segment, where the trapezoid rule
/// overstates a falling spectrum on a sparse logarithmic sweep. A flat step,
/// a step from 0 Hz and a step with a zero density at either end have no
/// slope to fit and take the trapezoid rule.
fn add_noise_step(total: &mut ScaledPositiveSum, left: (Value, Value), right: (Value, Value)) {
    noise_step_products(left, right, |a, b, c| total.add_product(a, b, c));
}

fn noise_step_products(
    left: (Value, Value),
    right: (Value, Value),
    mut add: impl FnMut(Value, Value, Value),
) {
    let ((left_frequency, left_density), (right_frequency, right_density)) = (left, right);
    let width = right_frequency - left_frequency;
    if left_density == right_density {
        add(left_density, width, 1.0);
        return;
    }
    if width > 0.0 && left_frequency > 0.0 && left_density > 0.0 && right_density > 0.0 {
        let (density, frequency, multiplier) = power_law_product(
            left,
            right,
            positive_log_ratio(left_frequency, right_frequency),
            positive_log_ratio(left_density, right_density),
        );
        add(density, frequency, multiplier);
        return;
    }
    add(left_density, width, 0.5);
    add(right_density, width, 0.5);
}

/// ln(b/a) for positive finite endpoints. Subtracting logs can lose
/// the whole interval at close endpoints, and b/a itself can overflow.
fn positive_log_ratio(a: Value, b: Value) -> Value {
    let (small, large) = if b >= a { (a, b) } else { (b, a) };
    let delta = (large - small) / small;
    let span = if delta.is_finite() {
        delta.ln_1p()
    } else {
        large.ln() - small.ln()
    };
    if b >= a { span } else { -span }
}

/// Return the larger endpoint product S f and its bounded weight.
/// For L = ln(f2/f1) and x = ln(S2 f2 / (S1 f1)) the weight is
/// L (1 - exp(-|x|)) / |x|, continuous through 1/f noise (x = 0).
fn power_law_product(
    left: (Value, Value),
    right: (Value, Value),
    log_width: Value,
    log_rise: Value,
) -> (Value, Value, Value) {
    let x = log_rise + log_width;
    let (frequency, density) = if x >= 0.0 { right } else { left };
    let shape = if x == 0.0 {
        1.0
    } else {
        -(-x.abs()).exp_m1() / x.abs()
    };
    (density, frequency, log_width * shape)
}

/// Hand each elementary source's `density` at both ends of one frequency step
/// to `step`: the k-th source of an identity at the left frequency meets the
/// k-th of the same identity at the right, and a source present at one end
/// only meets zero at the other.
fn for_each_source_step<'a>(
    left: &'a NoiseResult,
    right: &'a NoiseResult,
    density: impl Fn(&NoiseContribution) -> Value,
    mut step: impl FnMut(&'a NoiseContribution, Value, Value),
) {
    for_each_source_pair(
        &left.contributions,
        &right.contributions,
        |first, second| {
            if let Some(source) = first.or(second) {
                step(
                    source,
                    first.map_or(0.0, &density),
                    second.map_or(0.0, &density),
                );
            }
        },
    );
}

// Preserve occurrence order even if a sparse mechanism changes position.
// The common, aligned case requires neither a lookup nor an allocation.
fn for_each_source_pair<'a>(
    left: &'a [NoiseContribution],
    right: &'a [NoiseContribution],
    mut step: impl FnMut(Option<&'a NoiseContribution>, Option<&'a NoiseContribution>),
) {
    use std::collections::HashMap;

    let aligned = left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.identity == right.identity);
    if aligned {
        for (left, right) in left.iter().zip(right) {
            step(Some(left), Some(right));
        }
        return;
    }
    let mut right_by_identity: HashMap<&NoiseSourceIdentity, Vec<&NoiseContribution>> =
        HashMap::new();
    for contribution in right {
        right_by_identity
            .entry(&contribution.identity)
            .or_default()
            .push(contribution);
    }
    let mut left_seen: HashMap<&NoiseSourceIdentity, usize> = HashMap::new();
    for contribution in left {
        let seen = left_seen.entry(&contribution.identity).or_default();
        let partner = right_by_identity
            .get(&contribution.identity)
            .and_then(|partners| partners.get(*seen));
        *seen += 1;
        step(Some(contribution), partner.copied());
    }
    let mut right_seen: HashMap<&NoiseSourceIdentity, usize> = HashMap::new();
    for contribution in right {
        let seen = right_seen.entry(&contribution.identity).or_default();
        if *seen >= left_seen.get(&contribution.identity).copied().unwrap_or(0) {
            step(None, Some(contribution));
        }
        *seen += 1;
    }
}

/// Integrate a strictly increasing, nonnegative-frequency linear PSD without
/// materializing endpoint sums or mean-square power, one [`add_noise_step`]
/// per step. No band means `None`; malformed data is an error even for a
/// single sample.
pub(crate) fn integrate_noise_density(
    points: impl IntoIterator<Item = (Value, Value)>,
) -> Result<Option<ScaledPositiveSum>, &'static str> {
    let mut previous = None;
    let mut total = ScaledPositiveSum::default();
    let mut has_band = false;
    for (frequency, density) in points {
        if !frequency.is_finite() || frequency < 0.0 {
            return Err("noise frequencies must be finite and nonnegative");
        }
        if !density.is_finite() || density < 0.0 {
            return Err("noise densities must be finite and nonnegative");
        }
        if let Some((left_frequency, left_density)) = previous {
            if frequency <= left_frequency {
                return Err("noise frequencies must be strictly increasing");
            }
            add_noise_step(
                &mut total,
                (left_frequency, left_density),
                (frequency, density),
            );
            has_band = true;
        }
        previous = Some((frequency, density));
    }
    Ok(has_band.then_some(total))
}

/// A linear-PSD integral normalized to a finite reference density in dB.
/// Keeping that reference separate also permits dB results whose linear
/// powers cannot be represented, without another accumulator or allocation.
#[cfg(test)]
pub(crate) struct DecibelNoiseIntegral {
    reference_db: Value,
    power: ScaledPositiveSum,
}

#[cfg(test)]
impl DecibelNoiseIntegral {
    pub(crate) fn phase_rms(self) -> Value {
        let Some((significand, exponent)) = self.power.parts() else {
            return 0.0;
        };
        // Both sidebands contribute. Apply their factor of two in the
        // exponent before taking the root, never by squaring an RMS.
        let binary_reference = (self.reference_db / 10.0) * std::f64::consts::LOG2_10;
        let binary_power = binary_reference + Value::from(exponent) + 1.0;
        if binary_power > 2048.0 {
            return Value::INFINITY;
        }
        if binary_power < -2152.0 {
            return Value::NAN;
        }
        let mut total = ScaledPositiveSum::default();
        total.add_scaled(
            significand * (binary_power - binary_power.floor()).exp2(),
            binary_power.floor() as i32,
        );
        total.square_root()
    }
}

/// Integrate the piecewise-linear PSD represented by dB samples, optionally
/// clipped to a band. Frequencies must be finite, nonnegative and increasing;
/// densities must be finite dB or negative infinity (exact zero). `None`
/// denotes no positive-width overlap. The whole supplied series is validated.
#[cfg(test)]
pub(crate) fn integrate_decibel_noise(
    points: impl Iterator<Item = (Value, Value)> + Clone,
    band: Option<(Value, Value)>,
) -> Result<Option<DecibelNoiseIntegral>, &'static str> {
    let (start, stop) = band.unwrap_or((0.0, Value::MAX));
    if !start.is_finite() || start < 0.0 || !stop.is_finite() || stop <= start {
        return Err("noise integration bounds must be finite, nonnegative and increasing");
    }
    let mut previous = None;
    let mut reference_db = Value::NEG_INFINITY;
    let mut has_band = false;
    for (frequency, density) in points.clone() {
        if !frequency.is_finite() || frequency < 0.0 {
            return Err("noise frequencies must be finite and nonnegative");
        }
        if !density.is_finite() && density != Value::NEG_INFINITY {
            return Err("noise densities must be finite dB or negative infinity");
        }
        if let Some((left_frequency, left_density)) = previous {
            if frequency <= left_frequency {
                return Err("noise frequencies must be strictly increasing");
            }
            if frequency.min(stop) > left_frequency.max(start) {
                reference_db = reference_db.max(left_density).max(density);
                has_band = true;
            }
        }
        previous = Some((frequency, density));
    }
    if !has_band {
        return Ok(None);
    }
    let mut power = ScaledPositiveSum::default();
    for ((f0, d0), (f1, d1)) in points.clone().zip(points.skip(1)) {
        let lower = f0.max(start);
        let upper = f1.min(stop);
        if upper <= lower {
            continue;
        }
        let (width, width_exponent) = ScaledPositiveSum::decompose(upper - lower);
        let (span, span_exponent) = ScaledPositiveSum::decompose(f1 - f0);
        // Clipping a linear PSD gives four nonnegative endpoint terms:
        // width/2 * [d0*((f1-lower)+(f1-upper))/span
        //          + d1*((lower-f0)+(upper-f0))/span]. Keep every factor
        // separate so even a subnormal interpolation weight can contribute.
        for (density, distances) in [
            (d0, [f1 - lower, f1 - upper]),
            (d1, [lower - f0, upper - f0]),
        ] {
            if density == Value::NEG_INFINITY {
                continue;
            }
            let binary_density = ((density - reference_db) / 10.0) * std::f64::consts::LOG2_10;
            // The reference has a nonzero weight. Finite f64 segment factors
            // can shift exponents by only a few thousand bits, so a relative
            // exponent outside i32 cannot affect even its subnormal rounding.
            if binary_density < Value::from(i32::MIN) + 4096.0 {
                continue;
            }
            let density_exponent = binary_density.floor() as i32;
            let density = (binary_density - binary_density.floor()).exp2();
            for distance in distances {
                if distance == 0.0 {
                    continue;
                }
                let (distance, distance_exponent) = ScaledPositiveSum::decompose(distance);
                power.add_scaled(
                    density * width * distance / span,
                    density_exponent + width_exponent + distance_exponent - span_exponent - 1,
                );
            }
        }
    }
    Ok(Some(DecibelNoiseIntegral {
        reference_db,
        power,
    }))
}

impl IntegratedNoise {
    /// Create from a vector of noise results
    pub fn new(results: Vec<NoiseResult>) -> Self {
        Self { results }
    }

    /// Integrate an existing sweep without copying the AC traces or sources.
    pub fn from_slice(results: &[NoiseResult]) -> IntegratedNoise<&[NoiseResult]> {
        IntegratedNoise { results }
    }
}

impl<R: std::ops::Deref<Target = [NoiseResult]>> IntegratedNoise<R> {
    /// Integration needs a strictly increasing frequency axis with at
    /// least two samples. A spot measurement has no bandwidth.
    pub fn spans_band(&self) -> bool {
        self.results.len() >= 2
            && self.results[0].frequency >= 0.
            && self
                .results
                .windows(2)
                .all(|pair| pair[1].frequency.is_finite() && pair[1].frequency > pair[0].frequency)
    }

    /// Calculate total integrated output noise over the frequency band (V RMS)
    ///
    /// Each source's output density is integrated over every step on its own
    /// (see [`add_noise_step`]) and the band powers are summed, as SPICE sums
    /// them: a source's own spectrum follows one power law far better than a
    /// sum of white and 1/f sources does. A series that does not name its
    /// sources at every frequency integrates its total density instead.
    /// Returns NaN when the supplied result series contains non-finite or
    /// negative densities or frequencies, or frequencies that are not strictly
    /// increasing.
    pub fn total_output_noise(&self) -> Value {
        self.band_rms(
            |result| result.output_noise_density,
            |contribution| contribution.output_contribution,
        )
    }

    /// The RMS of a band integral: each source's `source` density integrated
    /// on its own and summed when every result names its sources, the
    /// results' `total` density otherwise, and NaN for an invalid series.
    fn band_rms(
        &self,
        total: impl Fn(&NoiseResult) -> Value,
        source: impl Fn(&NoiseContribution) -> Value + Copy,
    ) -> Value {
        let total = integrate_noise_density(
            self.results
                .iter()
                .map(|result| (result.frequency, total(result))),
        );
        let Ok(total) = total else {
            return Value::NAN;
        };
        if self
            .results
            .iter()
            .any(|result| result.contributions.is_empty())
        {
            return total.unwrap_or_default().square_root();
        }
        let invalid = self
            .results
            .iter()
            .flat_map(|result| &result.contributions)
            .map(source)
            .any(|density| !density.is_finite() || density < 0.0);
        if invalid {
            return Value::NAN;
        }
        let mut power = ScaledPositiveSum::default();
        for window in self.results.windows(2) {
            let (left, right) = (&window[0], &window[1]);
            for_each_source_step(left, right, source, |_, left_density, right_density| {
                add_noise_step(
                    &mut power,
                    (left.frequency, left_density),
                    (right.frequency, right_density),
                );
            });
        }
        power.square_root()
    }

    /// Per-device, per-mechanism output-noise contributions integrated over
    /// the analysis band (source by source, matching `total_output_noise`),
    /// ranked descending by integrated power — the ranked noise-summary
    /// table analog designers read first.
    pub fn contribution_summary(&self) -> Vec<IntegratedContribution> {
        self.contribution_summary_with_total().0
    }

    /// Return the ranked contributions and the same RMS as
    /// [Self::total_output_noise], sharing the per-source integrations.
    pub fn contribution_summary_with_total(&self) -> (Vec<IntegratedContribution>, Value) {
        use std::collections::HashMap;

        fn contribution_mechanism(contribution: &NoiseContribution) -> &str {
            contribution
                .identity
                .mechanism
                .as_deref()
                .unwrap_or_else(|| contribution.noise_type.label())
        }
        fn compare_identity(left: (&str, &str), right: (&str, &str)) -> std::cmp::Ordering {
            fn folded_cmp(left: &str, right: &str) -> std::cmp::Ordering {
                left.bytes()
                    .map(|byte| byte.to_ascii_lowercase())
                    .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
            }
            folded_cmp(left.0, right.0)
                .then_with(|| folded_cmp(left.1, right.1))
                .then_with(|| left.cmp(&right))
        }
        let invalid_series = self.results.windows(2).any(|window| {
            let left = &window[0];
            let right = &window[1];
            left.frequency < 0.0
                || !left.frequency.is_finite()
                || !right.frequency.is_finite()
                || right.frequency <= left.frequency
                || left.contributions.iter().any(|contribution| {
                    !contribution.output_contribution.is_finite()
                        || contribution.output_contribution < 0.0
                })
                || right.contributions.iter().any(|contribution| {
                    !contribution.output_contribution.is_finite()
                        || contribution.output_contribution < 0.0
                })
        });
        if invalid_series {
            let mut invalid = HashMap::new();
            for result in self.results.iter() {
                for contribution in &result.contributions {
                    invalid
                        .entry((
                            contribution.identity.device.as_str(),
                            contribution_mechanism(contribution),
                        ))
                        .or_insert((
                            contribution.noise_type,
                            contribution.identity.mechanism.is_some(),
                        ));
                }
            }
            let mut invalid = invalid
                .into_iter()
                .map(
                    |((device_name, mechanism), (noise_type, mechanism_declared))| {
                        IntegratedContribution {
                            device_name: device_name.to_owned(),
                            mechanism: mechanism.to_owned(),
                            mechanism_declared,
                            noise_type,
                            integrated_power: Value::NAN,
                            percentage: Value::NAN,
                        }
                    },
                )
                .collect::<Vec<_>>();
            invalid.sort_by(|left, right| {
                compare_identity(
                    (&left.device_name, &left.mechanism),
                    (&right.device_name, &right.mechanism),
                )
            });
            return (invalid, self.total_output_noise());
        }
        let mut power = ScaledPositiveSum::default();
        let mut totals: HashMap<(&str, &str), (NoiseSourceType, bool, ScaledPositiveSum)> =
            HashMap::new();

        for window in self.results.windows(2) {
            let (a, b) = (&window[0], &window[1]);
            // Integrating every elementary source on its own makes an absent
            // sparse mechanism exactly zero at that edge, preserves right-only
            // onsets, and avoids materializing a duplicate-identity endpoint
            // sum that may overflow before multiplication by a narrow band.
            let output = |contribution: &NoiseContribution| contribution.output_contribution;
            for_each_source_step(a, b, output, |contribution, left_density, right_density| {
                let entry = totals
                    .entry((
                        contribution.identity.device.as_str(),
                        contribution_mechanism(contribution),
                    ))
                    .or_insert((
                        contribution.noise_type,
                        contribution.identity.mechanism.is_some(),
                        ScaledPositiveSum::default(),
                    ));
                noise_step_products(
                    (a.frequency, left_density),
                    (b.frequency, right_density),
                    |density, frequency, factor| {
                        entry.2.add_product(density, frequency, factor);
                        power.add_product(density, frequency, factor);
                    },
                );
            });
        }

        // Rank before rounding powers to f64: distinct tiny or huge powers
        // can materialize as the same subnormal, NaN or infinity. Stable
        // identity tie-breaking also makes the percentage sum deterministic.
        let mut totals = totals.into_iter().collect::<Vec<_>>();
        totals.sort_by(
            |(left_name, (_, _, left_power)), (right_name, (_, _, right_power))| {
                right_power
                    .compare_power(*left_power)
                    .then_with(|| compare_identity(*left_name, *right_name))
            },
        );
        let mut total_scaled = ScaledPositiveSum::default();
        for (_, (_, _, power)) in &totals {
            if let Some((significand, exponent)) = power.parts() {
                total_scaled.add_scaled(significand, exponent);
            }
        }
        let output = if self.results.iter().any(|result| {
            result.contributions.is_empty()
                || !result.output_noise_density.is_finite()
                || result.output_noise_density < 0.0
                || !result.frequency.is_finite()
                || result.frequency < 0.0
        }) {
            self.total_output_noise()
        } else {
            power.square_root()
        };
        let summary = totals
            .into_iter()
            .map(
                |((device_name, mechanism), (noise_type, mechanism_declared, power))| {
                    IntegratedContribution {
                        device_name: device_name.to_owned(),
                        mechanism: mechanism.to_owned(),
                        mechanism_declared,
                        noise_type,
                        integrated_power: power.value(),
                        percentage: power.percentage_of(total_scaled),
                    }
                },
            )
            .collect();
        (summary, output)
    }

    /// Calculate integrated input-referred noise (V or A RMS)
    ///
    /// Integrated source by source like [`Self::total_output_noise`], and NaN
    /// under the same invalid-series contract or when any point is
    /// unavailable. A missing input sample cannot close a band interval.
    pub fn total_input_referred_noise(&self) -> Value {
        if self.results.iter().any(|p| !p.input_referral_available()) {
            return Value::NAN;
        }
        self.band_rms(
            |result| result.input_referred_density,
            |contribution| contribution.input_contribution,
        )
    }

    /// The totals SPICE's "Integrated Noise" plot reports, in RMS: each
    /// source's output density is integrated over every frequency step as a
    /// power law between its ends, and the input-referred part divides each
    /// step's output by the gain at the step's upper frequency (ngspice
    /// noisean.c, each device's INT_NOIZ pass; cktnoise.c:121 takes the root
    /// unless `sqrnoise` is set). Returns `(output, input)`, with a NaN
    /// input total if any input sample is unavailable. A nonzero spectrum
    /// without its individual sources cannot reconstruct this plot. Use
    /// [NoiseTotals::spice_band_totals] for that compact representation.
    pub fn spice_band_totals(&self) -> (Value, Value) {
        if self.results.len() > 1
            && self.results.iter().any(|point| {
                point.contributions.is_empty()
                    && (point.output_noise_density != 0. || point.input_referred_density != 0.)
            })
        {
            return (Value::NAN, Value::NAN);
        }
        let mut band = SpiceNoiseBand::default();
        for pair in self.results.windows(2) {
            band.add_step(&pair[0], &pair[1]);
        }
        band.totals(&self.results)
    }

    /// Get all results
    pub fn results(&self) -> &[NoiseResult] {
        &self.results
    }
}

/// In-order accumulation for the rawfile's "Integrated Noise" plot.
#[derive(Default)]
pub(crate) struct SpiceNoiseBand {
    output: Value,
    input: Value,
    // Keep the ordinary SPICE summation order. Only exceptional steps need
    // an exponent beyond binary64 before the RMS square root is taken.
    scaled_output: ScaledPositiveSum,
    scaled_input: ScaledPositiveSum,
}

impl SpiceNoiseBand {
    pub(crate) fn add_step(&mut self, last: &NoiseResult, point: &NoiseResult) {
        let width = point.frequency - last.frequency;
        if last.frequency < 0. || !width.is_finite() || width <= 0. {
            self.output = Value::NAN;
            self.input = Value::NAN;
            return;
        }
        // The raw SPICE plot applies N_MINLOG to the density when
        // fitting a slope, but integrates the actual density on flat steps.
        const MIN_LOG: Value = 1e-38;
        let start = if last.frequency == 0. {
            MIN_LOG.min(point.frequency)
        } else {
            last.frequency
        };
        let log_width = positive_log_ratio(start, point.frequency);
        // Iterate in the upper point's order as SPICE does, integrating
        // only those elementary sources that exist at both endpoints.
        for_each_source_pair(
            &point.contributions,
            &last.contributions,
            |source, previous| {
                let (Some(source), Some(previous)) = (source, previous) else {
                    return;
                };
                let density = source.output_contribution;
                let prior = previous.output_contribution;
                if !density.is_finite() || density < 0. || !prior.is_finite() || prior < 0. {
                    self.output = Value::NAN;
                    self.input = Value::NAN;
                    return;
                }
                let low = prior.max(MIN_LOG);
                let high = density.max(MIN_LOG);
                let rise = if low == high {
                    0.
                } else {
                    positive_log_ratio(low, high)
                };
                let flat =
                    rise == 0. || log_width == 0. || rise.abs() < FLAT_NOISE_SLOPE * log_width;
                let product = if flat {
                    (density, width, 1.)
                } else {
                    power_law_product((start, low), (point.frequency, high), log_width, rise)
                };
                let recover = flat
                    && density < Value::MIN_POSITIVE
                    && point.input_gain_squared < 1.
                    && source.input_contribution > 0.;
                let (level, span, weight) = product;
                let scale = level * span;
                if !recover && (scale >= Value::MIN_POSITIVE || (flat && density == 0.)) {
                    let output = scale * weight;
                    let input = if point.input_gain_squared >= Value::MIN_POSITIVE {
                        output / point.input_gain_squared
                    } else if point.input_gain_magnitude > 0.0 {
                        output / point.input_gain_magnitude / point.input_gain_magnitude
                    } else {
                        0.
                    };
                    let next_output = self.output + output;
                    let next_input = self.input + input;
                    if next_output.is_finite()
                        && next_input.is_finite()
                        && ((flat && output == 0. && density == 0.)
                            || (output >= Value::MIN_POSITIVE
                                && (input >= Value::MIN_POSITIVE
                                    || !point.input_referral_available())))
                    {
                        self.output = next_output;
                        self.input = next_input;
                        return;
                    }
                }
                self.add_scaled_step(point, source, product, recover);
            },
        );
    }

    /// Divide the step's power by the upper gain, keeping both exponents
    /// until after the root. Preserve N_MINLOG for the power-law slope and
    /// the actual upper density for a flat step.
    #[cold]
    fn add_scaled_step(
        &mut self,
        point: &NoiseResult,
        source: &NoiseContribution,
        (level, span, weight): (Value, Value, Value),
        recover: bool,
    ) {
        if !source.input_contribution.is_finite()
            || !point.input_gain_squared.is_finite()
            || !point.input_gain_magnitude.is_finite()
        {
            self.output = Value::NAN;
            self.input = Value::NAN;
            return;
        }
        let gain = if point.input_gain_squared >= Value::MIN_POSITIVE {
            Some(ScaledPositiveSum::decompose(point.input_gain_squared))
        } else if point.input_gain_magnitude > 0. {
            let (m, e) = ScaledPositiveSum::decompose(point.input_gain_magnitude);
            Some((m * m, 2 * e))
        } else {
            None
        };
        let mut power = ScaledPositiveSum::default();
        if recover && let Some((m, e)) = gain {
            // The upper output itself rounded away. Its input-side
            // equivalent still carries the signal before attenuation.
            // Recovery applies only to a flat step, whose second factor is the bandwidth.
            power.add_product(source.input_contribution, span, 1.);
            if let Some((value, exponent)) = power.parts() {
                self.scaled_input.add_binary(value, exponent);
                self.scaled_output.add_binary(value * m, exponent + e);
            }
            return;
        }
        power.add_product(level, span, weight);
        if let Some((value, exponent)) = power.parts() {
            self.scaled_output.add_binary(value, exponent);
            if let Some((m, e)) = gain {
                self.scaled_input.add_binary(value / m, exponent - e);
            }
        }
    }

    pub(crate) fn totals(&self, points: &[NoiseResult]) -> (Value, Value) {
        let rms = |sum: Value, mut scaled: ScaledPositiveSum| {
            if scaled.populated && sum.is_finite() {
                scaled.add_product(sum, 1., 1.);
                scaled.square_root()
            } else {
                sum.sqrt()
            }
        };
        // This check also covers a null at the first frequency, which
        // never supplies the upper endpoint divisor of a SPICE step.
        let input = if points.iter().all(NoiseResult::input_referral_available) {
            rms(self.input, self.scaled_input)
        } else {
            Value::NAN
        };
        (rms(self.output, self.scaled_output), input)
    }
}

//=============================================================================
// Helper Functions
//=============================================================================

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod mechanism_tests {
    use super::*;

    #[test]
    fn flicker_density_preserves_representable_extreme_powers_and_products() {
        for (kf, current, af, frequency, ef, expected) in [
            (1e-200, 1e-38, -10.0, 1.0, 1.0, 1e180),
            (1e200, 1e-200, 2.0, 1.0, 1.0, 1e-200),
            (1e-200, 1e200, 2.0, 1.0, 1.0, 1e200),
            (1e308, 2.0, 1.0, 1e308, 1.0, 2.0),
            (1e-300, 1e-30, 1.0, 1e-200, 1.0, 1e-130),
            (1.0, 1e-200, -2.0, 1e200, 1.0, 1e200),
            (1.0, 1e200, 2.0, 1e200, 2.0, 1.0),
            (1e-200, 1e-200, 1.0, 1e-200, 1.0, 1e-200),
            (1e200, 1e200, 1.0, 1e200, 1.0, 1e200),
            (1e200, 1.0, 1.0, 1e200, 2.0, 1e-200),
            (1e-200, 1.0, 1.0, 1e-200, 2.0, 1e200),
            (1e100, 1e-160, 2.0, 1.0, 1.0, 1e-220),
            (1e-100, 1.0, 1.0, 1e-160, 2.0, 1e220),
            (1e-300, 1e-200, -3.0, 1e200, 2.0, 1e-100),
            (1e300, 1e-200, 3.0, 1e200, -2.0, 1e100),
            (1.0, 1e100, 4.0, 1e100, 3.0, 1e100),
            (1e-300, 1e100, 1e300, 1e100, 1e300, 1e-300),
            (1e-200, 1e-100, 1.0, 1e20, 1.0, 1e-320),
        ] {
            for current in [current, -current] {
                let source = NoiseSource::flicker_with_frequency_exponent(
                    "range".into(),
                    1,
                    0,
                    kf,
                    af,
                    ef,
                    current,
                );
                let actual = source.try_spectral_density(frequency, 300.15).unwrap();
                assert!(
                    (actual - expected).abs() <= (expected * 3e-13).max(Value::from_bits(1)),
                    "KF={kf:e} I={current:e} AF={af} f={frequency:e} EF={ef}: {actual:e} vs {expected:e}"
                );
            }
        }
        let underflow = NoiseSource::flicker_with_frequency_exponent(
            "underflow".into(),
            1,
            0,
            1.0,
            1.0,
            1e308,
            1.0,
        );
        assert_eq!(underflow.try_spectral_density(1e308, 300.15), Ok(0.0));
        let overflow = NoiseSource::flicker_with_frequency_exponent(
            "overflow".into(),
            1,
            0,
            1.0,
            1.0,
            -1e308,
            1.0,
        );
        assert!(overflow.try_spectral_density(1e308, 300.15).is_err());
        // Adjacent bases must not cancel merely because their logarithms round
        // to the same float before multiplying a large exponent.
        let source = NoiseSource::flicker_with_frequency_exponent(
            "nearby".into(),
            1,
            0,
            1.0,
            1e15,
            1e15,
            2.0_f64.next_up(),
        );
        let expected = 1.248627071539086_f64;
        assert!((source.spectral_density(2.0, 300.15) - expected).abs() < expected * 2e-15);
    }

    #[test]
    fn flicker_density_preserves_logarithmic_cancellation() {
        let large = libm::scalbn(1.0, 1000);
        let tiny = Value::from_bits(1);
        // Independent 400-decimal-digit evaluations of the exact binary64
        // inputs, including nonbinary powers and coefficient/exponent cancellation.
        for (kf, current, af, frequency, ef, binary_scale, expected) in [
            (1.0, 16.0, 1e308, 256.0, 5e307, 0, 1.0),
            (1.0, 0.1, 1e16, 0.01, 5e15, 0, 1.5699254022704847),
            (1.0, 0.1, -1e16, 0.01, -5e15, 0, 0.6369729405956249),
            (1.0, 0.1, 1e308, 0.01, 5e307, 0, Value::INFINITY),
            (1.0, 0.1, -1e308, 0.01, -5e307, 0, 0.0),
            (1e-300, 9.0, 3.0 * large, 27.0, 2.0 * large, 0, 1e-300),
            (
                Value::MAX,
                9.0,
                -3.0 * large,
                27.0,
                -2.0 * large,
                0,
                Value::MAX,
            ),
            (tiny, 9.0, 3.0 * large, 27.0, 2.0 * large, 0, tiny),
            (1.5, 2.0, 2147483647.0, 1.0, 0.0, -2147483647, 1.5),
            (0.75, 4.0, 1073741824.0, 1.0, 0.0, i32::MIN, 0.75),
            (3.0, tiny, 1.0, 1.0, 0.0, 1074, 3.0),
            (0.75, 0.0, 0.0, 2.0, 2147483647.0, i32::MAX, 0.75),
            (
                1e-300,
                2.4481220814345573e-241,
                -235746844.7501831,
                8.22336454506049e78,
                718789682.6210938,
                997,
                1.3393986018581956,
            ),
        ] {
            let mut source = NoiseSource::flicker_with_frequency_exponent(
                "cancellation".into(),
                1,
                0,
                kf,
                af,
                ef,
                current,
            );
            source.parameter_exponent = binary_scale;
            let actual = source.spectral_density(frequency, 300.15);
            if expected == 0.0 || expected.is_infinite() {
                assert_eq!(actual, expected);
            } else {
                assert!(
                    actual > 0.0,
                    "a representable positive density must survive"
                );
                assert!(
                    (actual - expected).abs() <= (expected * Value::EPSILON * 4.0).max(tiny),
                    "KF={kf:e} I={current:e} AF={af:e} f={frequency:e} EF={ef:e} scale={binary_scale}: {actual:e} vs {expected:e}"
                );
            }
        }
    }

    #[test]
    fn flicker_binary_scale_preserves_in_band_density() {
        let high = libm::scalbn(1.0, 500);
        let low = libm::scalbn(1.0, -500);
        for (binary_scale, current, af, frequency, ef) in [
            (2000, high, -2.0, high, 2.0),
            (-2000, high, 2.0, low, 2.0),
            (2000, 1.0, 1.0, high, 4.0),
            (-2000, 1.0, 1.0, low, 4.0),
            (2000, 0.0, 0.0, high, 4.0),
        ] {
            let mut source = NoiseSource::flicker_with_frequency_exponent(
                "scaled".into(),
                1,
                0,
                1.5,
                af,
                ef,
                current,
            );
            source.parameter_exponent = binary_scale;
            let actual = source.try_spectral_density(frequency, 300.15).unwrap();
            assert!(
                (actual - 1.5).abs() < 2e-12,
                "scale={binary_scale} I={current:e} AF={af} f={frequency:e} EF={ef}: {actual}"
            );
        }
        for (scale, expected) in [(i32::MIN, 0.0), (i32::MAX, Value::INFINITY)] {
            let mut source = NoiseSource::flicker("limit".into(), 1, 0, 1.0, 1.0, 1.0);
            source.parameter_exponent = scale;
            assert_eq!(source.spectral_density(1.0, 300.15), expected);
        }
    }

    #[test]
    fn invalid_elementary_psd_evidence_is_not_converted_to_zero() {
        for invalid in [Value::NAN, Value::INFINITY, -1.0] {
            let source = NoiseSource::white("B1".to_string(), 1, 0, invalid);
            assert!(source.try_spectral_density(1.0e3, 300.15).is_err());
        }

        let missing_table = NoiseSource {
            table: None,
            ..NoiseSource::tabulated("B2".to_string(), 1, 0, 1.0, vec![(1.0, 1.0)], false)
        };
        assert!(missing_table.try_spectral_density(1.0e3, 300.15).is_err());

        let inactive = NoiseSource::white("B3".to_string(), 1, 0, 0.0);
        assert_eq!(inactive.try_spectral_density(1.0e3, 300.15), Ok(0.0));
    }

    #[test]
    fn invalid_correlated_psd_evidence_is_not_reported_as_inactive() {
        let source = CorrelatedNoisePair::bsim4_tnoi2(
            NoiseSourceIdentity::mechanism("M1", "CORL"),
            NoisePort {
                node_pos: 1,
                node_neg: 0,
            },
            NoisePort {
                node_pos: 2,
                node_neg: 0,
            },
            Value::NAN,
            0.5,
            1.0e-12,
            1.0,
        );
        assert!(source.try_spectral_densities(1.0e3, 300.15).is_err());

        let inactive = CorrelatedNoisePair::bsim4_tnoi2(
            NoiseSourceIdentity::mechanism("M2", "CORL"),
            NoisePort {
                node_pos: 1,
                node_neg: 0,
            },
            NoisePort {
                node_pos: 2,
                node_neg: 0,
            },
            0.0,
            0.5,
            1.0e-12,
            1.0,
        );
        assert!(matches!(
            inactive.try_spectral_densities(1.0e3, 300.15),
            Ok(None)
        ));
    }

    /// A contribution with no mechanism identity is named after its broad
    /// source type instead, so those labels are persisted on the same terms.
    #[test]
    fn every_source_type_label_is_persistable() {
        for noise_type in [
            NoiseSourceType::Thermal,
            NoiseSourceType::Shot,
            NoiseSourceType::Flicker,
            NoiseSourceType::Burst,
            NoiseSourceType::White,
            NoiseSourceType::Table,
            NoiseSourceType::Bsim4Flicker,
            NoiseSourceType::Bsim3Flicker,
            NoiseSourceType::Bsim4CorrelatedThermal,
            NoiseSourceType::Spectral,
        ] {
            // Listing the variants is only sound while the list is complete,
            // and this match is what makes adding one a compile error here.
            match noise_type {
                NoiseSourceType::Thermal
                | NoiseSourceType::Shot
                | NoiseSourceType::Flicker
                | NoiseSourceType::Burst
                | NoiseSourceType::White
                | NoiseSourceType::Table
                | NoiseSourceType::Bsim4Flicker
                | NoiseSourceType::Bsim3Flicker
                | NoiseSourceType::Bsim4CorrelatedThermal
                | NoiseSourceType::Spectral => {}
            }
            let label = noise_type.label();
            assert!(
                is_persistable_noise_mechanism(label),
                "{noise_type:?} is summarized as '{label}', which no result can be written with"
            );
        }
    }

    #[test]
    fn the_shape_admits_what_the_emitters_produce() {
        for mechanism in [
            "ID",
            "FN",
            "RD",
            "RS",
            "IC",
            "IB",
            "RC",
            "RB",
            "RE",
            // Composed by the Verilog-A code generator from a model's own
            // node and label names.
            "WHITE_A_AIK_SHOT",
            "FLICKER_A_AIK_FLICKER",
            "WHITE_BX_SI_PARASITIC_TRANSPORT_CURRENT_SHOT_NOISE",
            "WHITE_N1_I1_END_1_RESISTANCE_THERMAL_NOISE",
            // Sanitized internal-node names keep `#`.
            "WHITE_D#INT_S_THERMAL",
        ] {
            assert!(
                is_persistable_noise_mechanism(mechanism),
                "{mechanism} is emitted but not persistable"
            );
        }
    }

    #[test]
    fn the_shape_refuses_unbounded_and_free_text() {
        assert!(!is_persistable_noise_mechanism(""));
        assert!(!is_persistable_noise_mechanism("channel thermal"));
        assert!(!is_persistable_noise_mechanism("<analog loop>"));
        assert!(!is_persistable_noise_mechanism("id\nrd"));
        assert!(!is_persistable_noise_mechanism("naïve"));
        assert!(is_persistable_noise_mechanism(
            &"A".repeat(NOISE_MECHANISM_MAX_BYTES)
        ));
        assert!(!is_persistable_noise_mechanism(
            &"A".repeat(NOISE_MECHANISM_MAX_BYTES + 1)
        ));
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    fn custom_result(
        frequency: Value,
        output_noise_density: Value,
        input_referred_density: Value,
        contributions: Vec<NoiseContribution>,
    ) -> NoiseResult {
        NoiseResult {
            input_quantity: None,
            frequency,
            node_names: Default::default(),
            branch_names: Default::default(),
            voltages: Vec::new(),
            currents: Vec::new(),
            output_noise_density,
            input_referred_density,
            input_gain_magnitude: 1.0,
            input_gain_squared: 1.0,
            contribution_catalog: contributions
                .iter()
                .map(|contribution| contribution.identity.clone())
                .collect(),
            mechanisms_unavailable: Default::default(),
            contributions,
        }
    }

    fn result_at(frequency: Value, r1: Value, d1: Value) -> NoiseResult {
        NoiseResult {
            input_quantity: None,
            frequency,
            node_names: Default::default(),
            branch_names: Default::default(),
            voltages: Vec::new(),
            currents: Vec::new(),
            output_noise_density: r1 + d1,
            input_referred_density: r1 + d1,
            input_gain_magnitude: 1.0,
            input_gain_squared: 1.0,
            contribution_catalog: vec![
                NoiseSourceIdentity::device("r1"),
                NoiseSourceIdentity::device("d1"),
            ]
            .into(),
            mechanisms_unavailable: Default::default(),
            contributions: vec![
                NoiseContribution {
                    identity: NoiseSourceIdentity::device("r1"),
                    noise_type: NoiseSourceType::Thermal,
                    output_contribution: r1,
                    input_contribution: r1,
                    percentage: 0.0,
                },
                NoiseContribution {
                    identity: NoiseSourceIdentity::device("d1"),
                    noise_type: NoiseSourceType::Shot,
                    output_contribution: d1,
                    input_contribution: d1,
                    percentage: 0.0,
                },
            ],
        }
    }

    #[test]
    fn contribution_report_rounds_positive_subnormal_power() {
        let minimum = Value::from_bits(1);
        for (units, expected_units) in [
            (3_u64, Some(1)),
            (5, Some(1)),
            (7, Some(2)),
            (2, None),
            (0, Some(0)),
        ] {
            let density = Value::from_bits(units);
            let source = NoiseContribution {
                identity: NoiseSourceIdentity::device("R1"),
                noise_type: NoiseSourceType::Thermal,
                output_contribution: density,
                input_contribution: density,
                percentage: 100.0,
            };
            // A triangular PSD over 0.5 Hz has power density/4. In
            // particular, 3*minimum/4 rounds to minimum, not zero or NaN.
            let summary = IntegratedNoise::new(vec![
                custom_result(0.0, density, density, vec![source]),
                custom_result(0.5, 0.0, 0.0, Vec::new()),
            ])
            .contribution_summary();
            let power = summary[0].integrated_power;
            if let Some(expected_units) = expected_units {
                assert_eq!(power, expected_units as Value * minimum);
            } else {
                assert!(
                    power.is_nan(),
                    "a positive power rounding to zero stays explicit"
                );
            }
            assert_eq!(summary[0].percentage, if units == 0 { 0.0 } else { 100.0 });
        }
    }

    #[test]
    fn contribution_report_ranks_before_materializing_power() {
        for (small, large, width) in [
            (1e300, 2e300, 1e100),
            (1e-300, 2e-300, 1e-300),
            (Value::from_bits(3), Value::from_bits(4), 0.25),
            (1e-300, 1e100, 1e-100),
        ] {
            let sources = [("A", small), ("Z", large)].map(|(name, density)| NoiseContribution {
                identity: NoiseSourceIdentity::device(name),
                noise_type: NoiseSourceType::Thermal,
                output_contribution: density,
                input_contribution: density,
                percentage: 0.0,
            });
            let total_density = small + large;
            let summary = IntegratedNoise::new(vec![
                custom_result(0.0, total_density, total_density, sources.to_vec()),
                custom_result(width, total_density, total_density, sources.to_vec()),
            ])
            .contribution_summary();
            assert_eq!(
                summary
                    .iter()
                    .map(|row| row.device_name.as_str())
                    .collect::<Vec<_>>(),
                ["Z", "A"],
                "{small:e}, {large:e} over {width:e}"
            );
            let expected_share = 100.0 / (1.0 + small / large);
            assert!((summary[0].percentage - expected_share).abs() < 3e-14);
        }
    }

    #[test]
    fn a_lone_contributor_holds_exactly_the_whole() {
        // Powers for which 100 x / x rounds above and below 100.
        for step in 1..200 {
            let density = 1e-18 * (1.0 + step as Value * 0.007);
            let summary = IntegratedNoise::new(vec![
                result_at(100.0, density, 0.0),
                result_at(200.0, density, 0.0),
            ])
            .contribution_summary();
            assert!(
                summary[0].percentage <= 100.0 && summary[0].percentage > 100.0 - 1e-12,
                "{density:e} V^2/Hz holds {} %",
                summary[0].percentage
            );
        }
    }

    #[test]
    fn contribution_summary_integrates_ranks_and_normalizes() {
        // Flat densities over a 100 Hz band: powers integrate exactly.
        let integrated = IntegratedNoise::new(vec![
            result_at(100.0, 4e-18, 1e-18),
            result_at(200.0, 4e-18, 1e-18),
        ]);

        let summary = integrated.contribution_summary();
        assert_eq!(summary.len(), 2);

        // Ranked descending: the resistor dominates.
        assert_eq!(summary[0].device_name, "r1");
        assert!((summary[0].integrated_power - 4e-16).abs() < 1e-28);
        assert_eq!(summary[1].device_name, "d1");
        assert!((summary[1].integrated_power - 1e-16).abs() < 1e-28);

        // Percentages cover the whole and match the 4:1 split.
        assert!((summary[0].percentage - 80.0).abs() < 1e-9);
        assert!((summary[1].percentage - 20.0).abs() < 1e-9);

        // Band total agrees with the per-contributor sum.
        let total_v = integrated.total_output_noise();
        assert!(((total_v * total_v) - 5e-16).abs() < 1e-27);
    }

    #[test]
    fn contribution_summary_preserves_distinct_same_type_mechanisms() {
        let make_result = |frequency| NoiseResult {
            input_quantity: None,
            frequency,
            node_names: Default::default(),
            branch_names: Default::default(),
            voltages: Vec::new(),
            currents: Vec::new(),
            output_noise_density: 4.0,
            input_referred_density: 4.0,
            input_gain_magnitude: 1.0,
            input_gain_squared: 1.0,
            contribution_catalog: vec![
                NoiseSourceIdentity::mechanism("M1", "rd"),
                NoiseSourceIdentity::mechanism("M1", "rs"),
            ]
            .into(),
            mechanisms_unavailable: Default::default(),
            contributions: vec![
                NoiseContribution {
                    identity: NoiseSourceIdentity::mechanism("M1", "rd"),
                    noise_type: NoiseSourceType::Thermal,
                    output_contribution: 3.0,
                    input_contribution: 3.0,
                    percentage: 0.0,
                },
                NoiseContribution {
                    identity: NoiseSourceIdentity::mechanism("M1", "rs"),
                    noise_type: NoiseSourceType::Thermal,
                    output_contribution: 1.0,
                    input_contribution: 1.0,
                    percentage: 0.0,
                },
            ],
        };
        let summary = IntegratedNoise::new(vec![make_result(100.0), make_result(200.0)])
            .contribution_summary();

        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].device_name, "M1");
        assert_eq!(summary[0].mechanism, "rd");
        assert_eq!(summary[1].device_name, "M1");
        assert_eq!(summary[1].mechanism, "rs");
        assert!((summary[0].percentage - 75.0).abs() < 1.0e-12);
        assert!((summary[1].percentage - 25.0).abs() < 1.0e-12);
    }

    #[test]
    fn missing_referral_invalidates_only_the_input_band_and_input_probes() {
        for gap in 0..3 {
            let mut points = vec![
                result_at(1.0, 3.0, 1.0),
                result_at(2.0, 3.0, 1.0),
                result_at(3.0, 3.0, 1.0),
            ];
            let point = &mut points[gap];
            point.input_gain_magnitude = 0.0;
            point.input_gain_squared = 0.0;
            point.input_referred_density = 0.0;
            for source in &mut point.contributions {
                source.input_contribution = 0.0;
            }
            assert!(point.input_referred_rms().is_nan());
            assert_eq!(
                point.contribution(&NoiseContributionProbe::parse("DNO(r1)").unwrap()),
                Ok(3.0)
            );
            assert_eq!(
                point.contribution(&NoiseContributionProbe::parse("DNI(r1)").unwrap()),
                Err(NoiseContributionProbeError::InputReferralUnavailable)
            );
            let band = IntegratedNoise::from_slice(&points);
            assert!(band.total_input_referred_noise().is_nan());
            assert!(band.spice_band_totals().1.is_nan());
            assert!((band.total_output_noise() - 8.0_f64.sqrt()).abs() < 1e-14);
            assert!((band.spice_band_totals().0 - 8.0_f64.sqrt()).abs() < 1e-14);
        }
    }

    #[test]
    fn scaled_trapezoids_preserve_extreme_rms_values() {
        let maximum = f64::MAX;
        let wide = IntegratedNoise::new(vec![
            custom_result(1.0, maximum, maximum, Vec::new()),
            custom_result(1.5, maximum, maximum, Vec::new()),
        ]);
        let expected = (maximum * 0.5).sqrt();
        assert_eq!(wide.total_output_noise(), expected);
        assert_eq!(wide.total_input_referred_noise(), expected);

        let minimum = f64::from_bits(1);
        let narrow = IntegratedNoise::new(vec![
            custom_result(minimum, minimum, minimum, Vec::new()),
            custom_result(2.0 * minimum, minimum, minimum, Vec::new()),
        ]);
        assert_eq!(
            narrow.total_output_noise(),
            minimum,
            "mean-square power below the f64 range still has a representable RMS"
        );
        assert_eq!(narrow.total_input_referred_noise(), minimum);
    }

    /// A power-law spectrum integrates exactly however sparse the sweep:
    /// white noise over the band, 1/f noise to K ln(f2/f1) and 1/f^2 noise to
    /// K (1/f1 - 1/f2), on four points a decade apart. Sources integrate one
    /// by one, so a white and a 1/f source together are exact too, which a
    /// power law through their sum is not.
    #[test]
    fn power_law_spectra_integrate_exactly_on_a_sparse_logarithmic_sweep() {
        let frequencies: [Value; 4] = [1e3, 1e4, 1e5, 1e6];
        let source = |name: &str, density: Value| NoiseContribution {
            identity: NoiseSourceIdentity::mechanism("X1", name),
            noise_type: NoiseSourceType::White,
            output_contribution: density,
            input_contribution: density,
            percentage: 0.0,
        };
        // Each source is (name, K, n) with density K / f^n.
        let band = |spectra: &[(&str, Value, i32)]| {
            IntegratedNoise::new(
                frequencies
                    .iter()
                    .map(|&frequency| {
                        let sources = spectra
                            .iter()
                            .map(|&(name, k, n)| source(name, k / frequency.powi(n)))
                            .collect::<Vec<_>>();
                        let total = sources.iter().map(|s| s.output_contribution).sum();
                        custom_result(frequency, total, total, sources)
                    })
                    .collect(),
            )
        };
        let (white, flicker, brown) = (4e-18, 2e-12, 3e-6);
        let white_power = white * (1e6 - 1e3);
        let flicker_power = flicker * 1000.0_f64.ln();
        let brown_power = brown * (1.0 / 1e3 - 1.0 / 1e6);
        for (spectra, expected) in [
            (vec![("w", white, 0)], white_power),
            (vec![("f", flicker, 1)], flicker_power),
            (vec![("b", brown, 2)], brown_power),
            (
                vec![("w", white, 0), ("f", flicker, 1)],
                white_power + flicker_power,
            ),
        ] {
            let integrated = band(&spectra);
            let total = integrated.total_output_noise();
            assert!(
                (total * total / expected - 1.0).abs() < 1e-12,
                "{:?}: {:e} against {expected:e}",
                spectra.iter().map(|(name, ..)| *name).collect::<Vec<_>>(),
                total * total
            );
            let summary_power: Value = integrated
                .contribution_summary()
                .iter()
                .map(|row| row.integrated_power)
                .sum();
            assert!((summary_power / expected - 1.0).abs() < 1e-12);
            let input = integrated.total_input_referred_noise();
            assert!((input * input / expected - 1.0).abs() < 1e-12);
        }

        // The total density alone is integrated with the same rule.
        let alone = IntegratedNoise::new(
            frequencies
                .iter()
                .map(|&f| custom_result(f, flicker / f, flicker / f, Vec::new()))
                .collect(),
        )
        .total_output_noise();
        assert!((alone * alone / flicker_power - 1.0).abs() < 1e-12);
    }

    #[test]
    fn power_law_noise_does_not_require_a_representable_frequency_ratio() {
        let expected = 400. * 10_f64.ln();
        let band = IntegratedNoise::new(vec![
            result_at(1e-200, 1e200, 0.),
            result_at(1e200, 1e-200, 0.),
        ]);
        let (summary, rms) = band.contribution_summary_with_total();
        assert!((rms.powi(2) / expected - 1.).abs() < 2e-13);
        assert!((summary[0].integrated_power / expected - 1.).abs() < 2e-13);
        assert!((band.total_output_noise().powi(2) / expected - 1.).abs() < 2e-13);
    }

    #[test]
    fn integrated_noise_marks_invalid_series_instead_of_skipping_them() {
        let descending = IntegratedNoise::new(vec![
            custom_result(2.0, 1.0, 1.0, Vec::new()),
            custom_result(1.0, 1.0, 1.0, Vec::new()),
        ]);
        assert!(descending.total_output_noise().is_nan());
        assert!(descending.total_input_referred_noise().is_nan());
        assert!(descending.spice_band_totals().0.is_nan());

        let negative = IntegratedNoise::new(vec![
            custom_result(1.0, -1.0, -1.0, Vec::new()),
            custom_result(2.0, 1.0, 1.0, Vec::new()),
        ]);
        assert!(negative.total_output_noise().is_nan());
        assert!(negative.total_input_referred_noise().is_nan());
    }

    #[test]
    fn borrowed_band_pairs_reordered_duplicate_sources_by_occurrence() {
        let contribution = |device: &str, density| NoiseContribution {
            identity: NoiseSourceIdentity::device(device),
            noise_type: NoiseSourceType::White,
            output_contribution: density,
            input_contribution: density,
            percentage: 0.0,
        };
        let points = [
            custom_result(
                1.,
                14.,
                14.,
                vec![
                    contribution("A", 1.),
                    contribution("A", 9.),
                    contribution("B", 4.),
                ],
            ),
            custom_result(
                2.,
                14.,
                14.,
                vec![
                    contribution("B", 4.),
                    contribution("A", 1.),
                    contribution("A", 9.),
                ],
            ),
        ];
        let band = IntegratedNoise::from_slice(&points);
        assert!(std::ptr::eq(band.results(), &points[..]));
        let (summary, rms) = band.contribution_summary_with_total();
        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].device_name, "A");
        assert_eq!(summary[0].integrated_power, 10.);
        assert_eq!(rms, band.total_output_noise());
        assert_eq!(band.spice_band_totals(), (14_f64.sqrt(), 14_f64.sqrt()));
    }

    #[test]
    fn spice_noise_preserves_narrow_bands_and_upper_endpoint_gain() {
        for (start, width) in [(1e9_f64, 1.), (1e6, 1e-7), (1e6, 1e-10)] {
            let stop = start + width;
            let expected = (1e-9 * ((stop - start) / start).ln_1p()).sqrt();
            let mut upper = result_at(stop, 1e-9 / stop, 0.);
            upper.input_gain_magnitude = 2.;
            upper.input_gain_squared = 4.;
            let samples = [result_at(start, 1e-9 / start, 0.), upper];
            let (output, input) = IntegratedNoise::from_slice(&samples).spice_band_totals();
            assert!((output / expected - 1.).abs() < 1e-13, "{output:e}");
            assert_eq!(input, output * 0.5);
        }
    }

    #[test]
    fn spice_band_does_not_round_power_before_referral_and_square_root() {
        for (start, stop, first, last, gain, expected) in [
            (1., 1e20, 1e291, 1e291, 1e154, 1e155 * 10_f64.sqrt()),
            // 1/f through a range where the implied 1 Hz coefficient is > f64::MAX.
            (1e20, 2e20, 1e290, 5e289, 1e154, 1e155 * 2_f64.ln().sqrt()),
            (1e20, 2e20, 1e290, 2e290, 1e154, 1e155 * 1.5_f64.sqrt()),
            (1e-20, 2e-20, 1e-307, 1e-307, 1e-150, 1e-164 * 10_f64.sqrt()),
            (1e-20, 2e-20, 1e-307, 1e-307, 1., 1e-164 * 10_f64.sqrt()),
            (1e20, 1e20_f64.next_up(), 1e-100, 1e-100, 1., 1.28e-48),
        ] {
            let point = |frequency: f64, output: f64| {
                let mut row = result_at(frequency, output, 0.);
                row.input_gain_squared = gain * gain;
                row.input_gain_magnitude = gain;
                row.input_referred_density = output / gain / gain;
                row.contributions[0].input_contribution = row.input_referred_density;
                row
            };
            let points = [point(start, first), point(stop, last)];
            let band = IntegratedNoise::from_slice(&points);
            let (out, input) = band.spice_band_totals();
            assert!(
                (out / expected - 1.).abs() < 1e-12,
                "{out:e} != {expected:e}"
            );
            assert!(
                (input / (expected / gain) - 1.).abs() < 1e-12,
                "{input:e} at gain {gain:e}"
            );
        }
    }

    #[test]
    fn contribution_summary_integrates_sparse_onsets_and_duplicate_identities() {
        let identity = NoiseSourceIdentity::mechanism("M1", "CORL");
        let contribution = |density| NoiseContribution {
            identity: identity.clone(),
            noise_type: NoiseSourceType::Bsim4CorrelatedThermal,
            output_contribution: density,
            input_contribution: density,
            percentage: 0.0,
        };
        let onset = IntegratedNoise::new(vec![
            custom_result(1.0, 0.0, 0.0, Vec::new()),
            custom_result(11.0, 2.0, 2.0, vec![contribution(2.0)]),
        ])
        .contribution_summary();
        assert_eq!(onset.len(), 1);
        assert_eq!(onset[0].integrated_power, 10.0);

        let maximum = f64::MAX;
        let duplicates = IntegratedNoise::new(vec![
            custom_result(
                1.0,
                maximum,
                maximum,
                vec![contribution(maximum), contribution(maximum)],
            ),
            custom_result(
                1.25,
                maximum,
                maximum,
                vec![contribution(maximum), contribution(maximum)],
            ),
        ])
        .contribution_summary();
        assert_eq!(duplicates.len(), 1);
        assert!((duplicates[0].integrated_power / (maximum * 0.5) - 1.0).abs() < 2.0e-15);
        assert_eq!(duplicates[0].percentage, 100.0);
    }

    #[test]
    fn contribution_percentages_survive_unrepresentable_total_power() {
        let contribution = |device: &str| NoiseContribution {
            identity: NoiseSourceIdentity::device(device),
            noise_type: NoiseSourceType::White,
            output_contribution: f64::MAX,
            input_contribution: f64::MAX,
            percentage: 0.0,
        };
        let integrated = IntegratedNoise::new(vec![
            custom_result(
                1.0,
                f64::MAX,
                f64::MAX,
                vec![contribution("A"), contribution("B")],
            ),
            custom_result(
                2.0,
                f64::MAX,
                f64::MAX,
                vec![contribution("A"), contribution("B")],
            ),
        ]);
        let summary = integrated.contribution_summary();
        assert_eq!(summary.len(), 2);
        assert!(summary.iter().all(|row| row.integrated_power == f64::MAX));
        assert!(
            summary
                .iter()
                .all(|row| (row.percentage - 50.0).abs() < 2.0e-14)
        );
    }

    #[test]
    fn contribution_probe_parses_case_and_hierarchical_names() {
        assert_eq!(
            NoiseContributionProbe::parse("dNi(XTOP:M1, Fn)"),
            Ok(NoiseContributionProbe {
                kind: NoiseContributionKind::Input,
                device: "XTOP:M1".to_string(),
                mechanism: Some("Fn".to_string()),
            })
        );
        assert_eq!(
            NoiseContributionProbe::parse("DNO(R1)"),
            Ok(NoiseContributionProbe {
                kind: NoiseContributionKind::Output,
                device: "R1".to_string(),
                mechanism: None,
            })
        );
        assert_eq!(
            NoiseContributionProbe::parse("DNO(R+)").map(|probe| probe.device),
            Ok("R+".to_string())
        );
        assert_eq!(
            NoiseContributionProbe::parse("DNO()"),
            Err(NoiseContributionProbeError::InvalidSyntax(
                "DNO()".to_string()
            ))
        );
        assert_eq!(
            NoiseContributionProbe::parse("DNO(M1,id,extra)"),
            Err(NoiseContributionProbeError::InvalidArity(3))
        );
    }

    #[test]
    fn contribution_probe_sums_duplicates_and_retains_valid_zero_mechanisms() {
        let mut result = result_at(1.0, 0.0, 0.0);
        result.contributions = vec![
            NoiseContribution {
                identity: NoiseSourceIdentity::mechanism("M1", "id"),
                noise_type: NoiseSourceType::Thermal,
                output_contribution: 2.0,
                input_contribution: 0.5,
                percentage: 0.0,
            },
            NoiseContribution {
                identity: NoiseSourceIdentity::mechanism("m1", "ID"),
                noise_type: NoiseSourceType::Thermal,
                output_contribution: 3.0,
                input_contribution: 0.75,
                percentage: 0.0,
            },
            NoiseContribution {
                identity: NoiseSourceIdentity::mechanism("M1", "fn"),
                noise_type: NoiseSourceType::Flicker,
                output_contribution: 0.0,
                input_contribution: 0.0,
                percentage: 0.0,
            },
        ];
        result.contribution_catalog = result
            .contributions
            .iter()
            .map(|entry| entry.identity.clone())
            .collect();

        let output = NoiseContributionProbe::parse("DNO(m1,Id)").unwrap();
        let input = NoiseContributionProbe::parse("DNI(M1)").unwrap();
        let zero = NoiseContributionProbe::parse("DNO(m1,FN)").unwrap();
        assert_eq!(result.contribution(&output), Ok(5.0));
        assert_eq!(result.contribution(&input), Ok(1.25));
        assert_eq!(result.contribution(&zero), Ok(0.0));
        assert!(matches!(
            result.contribution(&NoiseContributionProbe::parse("DNO(M1,rs)").unwrap()),
            Err(NoiseContributionProbeError::UnknownMechanism { .. })
        ));
        assert!(matches!(
            result.contribution(&NoiseContributionProbe::parse("DNO(M2)").unwrap()),
            Err(NoiseContributionProbeError::UnknownDevice(_))
        ));
    }
}
