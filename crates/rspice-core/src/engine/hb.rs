//! Harmonic Balance (HB) Analysis Engine Integration
//!
//! This module provides Harmonic Balance analysis for finding
//! periodic steady-state solutions in the frequency domain.
//!
//! # Overview
//!
//! HB solves directly for the Fourier coefficients of node voltages, making it
//! ideal for RF/MW circuits with slow time constants where transient would be
//! prohibitively slow.
//!
//! # Algorithm
//!
//! 1. **Circuit setup**: Build admittance matrices G (conductance) and C (capacitance)
//! 2. **Source stamping**: Extract DC and AC source spectra
//! 3. **Newton iteration**: Solve for spectral coefficients via Newton-Raphson
//!    - Linear part: (G + jω*C) * X
//!    - Nonlinear part: FFT ↔ time-domain evaluation ↔ IFFT
//! 4. **Result construction**: Build HbResult with spectral voltages and harmonics

use super::{Engine, SimulationError};
#[cfg(test)]
use crate::SpiceDialect;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::harmonic_balance::{ExactPeriodicNetwork, HbDcSeedPolicy, HbFft};
use crate::analysis::{HbConfig, HbResult, HbSolver, HbSolverState};
use crate::circuit::CircuitData;
use crate::engine::periodic_capability;
use crate::engine::transient::netlist_checkpoint_identity;
use crate::netlist::SourceSpec;
use crate::{Netlist, Value};
use num_complex::Complex64;
use std::collections::BTreeSet;

mod currents;
mod drive;
mod envelope_result;
mod hbxf;
mod integral_seed;
#[cfg(feature = "veriloga")]
mod mixed;
mod multi_tone;
mod noise_figure;
#[cfg(test)]
mod op_seed_tests;
mod pac;
mod periodic_ac;
mod pnoise;
mod psp;
mod quasi_periodic;
#[cfg(test)]
mod retained_auth_tests;
mod stamping;
mod start;
use stamping::BehavioralBasis;
mod state;
mod stb;
mod switching;

pub use envelope_result::EnvelopeResult;
pub use multi_tone::MultiToneSources;
pub use noise_figure::{
    HbNoiseFigureRequest, PeriodicNoiseFigureResult, PeriodicNoiseFigureSpectrum,
};
pub use pac::PacAnalysisResult;
pub use pnoise::{
    PeriodicNoiseEdge, PeriodicNoiseEdgeDirection, PeriodicNoiseRequest, PeriodicNoiseSamplePoint,
    PeriodicNoiseSampling, PeriodicNoiseSamplingEvidence, PeriodicNoiseSidebands,
    PnoiseAnalysisResult,
};
pub use psp::{PreparedPsp, PspAnalysisResult, PspNoiseCorrelation, PspNoiseParameters};
pub use quasi_periodic::{
    EnvelopeCarrierBasis, EnvelopeEventTolerances, EnvelopeSourceEvent, EnvelopeSourceSide,
    NetlistEnvelopeAdvance, NetlistEnvelopeEvent, NetlistEnvelopeMission, NetlistEnvelopeSample,
    NetlistEnvelopeState, NetlistEnvelopeTransition, PreparedSpectralEnvelope, QpacAnalysisResult,
    QpacInputQuantity, QpacLatticeBounds, QpacOutput, QpacRequest, QpacResultMetadata,
    QpnoiseAnalysisResult, QpnoiseContributor, QpnoiseContributorRank, QpnoiseFrequencyAxis,
    QpnoiseInput, QpnoiseIntegrated, QpnoiseIntegration, QpnoiseIntegrationMethod, QpnoiseLattices,
    QpnoiseNoiseFigure, QpnoiseObservation, QpnoiseOutput, QpnoiseOutputSpectrum, QpnoiseQuantity,
    QpnoiseReference, QpnoiseRequest, QpnoiseResultMetadata, QpnoiseSourceLayout, QpnoiseSources,
    QpnoiseSpectrumLayout, QpnoiseTransferMetadata, QpnoiseUnavailable, QpnoiseValue,
    QpspAnalysisResult, QpspLattices, QpspNoiseParameters, QpspNoiseReference, QpspPort,
    QpspRequest, QpssConfig, QpssInitialState, QpssOperatingPoint, QpssOperatingPointMetadata,
    QpssOscillator, QpssOscillatorSeed, QpssSourceTone, QpxfAnalysisResult, QpxfFrequencyAxis,
    QpxfGroupDelay, QpxfInputLattices, QpxfInputSource, QpxfOutput, QpxfQuantity, QpxfRequest,
    QpxfResultMetadata, QpxfSources, QpxfTransfer, SpectralEnvelopeConfig,
    SpectralEnvelopeMissionConfig, SpectralEnvelopeStepping,
};
pub use state::{HbEnvelopeContinuationState, HbEnvelopeStateGuarantee};

const HB_OPERATING_POINT_IDENTITY_VERSION: u32 = 44;

fn hb_identity_field(hasher: &mut blake3::Hasher, name: &str, bytes: &[u8]) {
    hasher.update(&(name.len() as u64).to_le_bytes());
    hasher.update(name.as_bytes());
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hb_config_identity(config: &HbConfig) -> String {
    let mut hasher = blake3::Hasher::new();
    // Version 2 authenticates the dialect-selected source projection. The
    // preceding contract produced analytic PULSE coefficients in every
    // dialect, while Xyce APFT now projects single-tone sources on its finite
    // collocation grid. Retained states from those transforms are not
    // interchangeable even when every authored HbConfig field is identical.
    hasher.update(b"rspice-hb-source-transform-config-v2\0");
    hb_identity_field(
        &mut hasher,
        "fundamental_freq",
        &config.fundamental_freq.to_bits().to_le_bytes(),
    );
    hb_identity_field(
        &mut hasher,
        "num_harmonics",
        &(config.num_harmonics as u64).to_le_bytes(),
    );
    hb_identity_field(
        &mut hasher,
        "tone_count",
        &(config.tones.len() as u64).to_le_bytes(),
    );
    for (index, tone) in config.tones.iter().enumerate() {
        hb_identity_field(
            &mut hasher,
            &format!("tone[{index}].frequency"),
            &tone.frequency.to_bits().to_le_bytes(),
        );
        hb_identity_field(
            &mut hasher,
            &format!("tone[{index}].num_harmonics"),
            &(tone.num_harmonics as u64).to_le_bytes(),
        );
        hb_identity_field(
            &mut hasher,
            &format!("tone[{index}].name"),
            tone.name.as_bytes(),
        );
        hb_identity_field(
            &mut hasher,
            &format!("tone[{index}].source_name"),
            tone.source_name.as_deref().unwrap_or("<none>").as_bytes(),
        );
    }
    for (name, value) in [
        ("tolerance", config.tolerance),
        ("abstol", config.abstol),
        ("damping", config.damping),
        ("min_damping", config.min_damping),
    ] {
        hb_identity_field(&mut hasher, name, &value.to_bits().to_le_bytes());
    }
    for (name, value) in [
        ("max_iterations", config.max_iterations),
        ("oversample_factor", config.oversample_factor),
        ("max_mixing_order", config.max_mixing_order),
        ("gmres_restart", config.gmres_restart),
    ] {
        hb_identity_field(&mut hasher, name, &(value as u64).to_le_bytes());
    }
    hb_identity_field(
        &mut hasher,
        "collocation_points",
        &(config
            .collocation_points
            .map(|value| value as u64)
            .unwrap_or(u64::MAX))
        .to_le_bytes(),
    );
    for (name, value) in [
        ("use_krylov", config.use_krylov),
        ("source_stepping", config.source_stepping),
        ("use_exact_jacobian", config.use_exact_jacobian),
        ("verbose", config.verbose),
    ] {
        hb_identity_field(&mut hasher, name, &[u8::from(value)]);
    }
    hasher.finalize().to_hex().to_string()
}

#[allow(clippy::too_many_arguments)]
fn hb_retained_state_identity(
    config: &HbConfig,
    node_names: &[String],
    spectral_state: &[Vec<Complex64>],
    mna_branch_names: &[String],
    mna_branch_spectral_state: &[Vec<Complex64>],
    integral_spectra: &[HbIntegralSpectrum],
    iterations: usize,
    residual_norm: Value,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rspice-hb-retained-state-v1\0");
    hb_identity_field(
        &mut hasher,
        "hb_config_identity",
        hb_config_identity(config).as_bytes(),
    );
    hb_identity_field(
        &mut hasher,
        "iterations",
        &(iterations as u64).to_le_bytes(),
    );
    hb_identity_field(
        &mut hasher,
        "residual_norm",
        &residual_norm.to_bits().to_le_bytes(),
    );
    hb_identity_field(
        &mut hasher,
        "node_count",
        &(node_names.len() as u64).to_le_bytes(),
    );
    for (index, (node, spectrum)) in node_names.iter().zip(spectral_state).enumerate() {
        hb_identity_field(&mut hasher, &format!("node[{index}].name"), node.as_bytes());
        hb_identity_field(
            &mut hasher,
            &format!("node[{index}].coefficient_count"),
            &(spectrum.len() as u64).to_le_bytes(),
        );
        for (harmonic, value) in spectrum.iter().enumerate() {
            hb_identity_field(
                &mut hasher,
                &format!("node[{index}].coefficient[{harmonic}].real"),
                &value.re.to_bits().to_le_bytes(),
            );
            hb_identity_field(
                &mut hasher,
                &format!("node[{index}].coefficient[{harmonic}].imaginary"),
                &value.im.to_bits().to_le_bytes(),
            );
        }
    }
    hb_identity_field(
        &mut hasher,
        "mna_branch_count",
        &(mna_branch_names.len() as u64).to_le_bytes(),
    );
    for (index, (branch, spectrum)) in mna_branch_names
        .iter()
        .zip(mna_branch_spectral_state)
        .enumerate()
    {
        hb_identity_field(
            &mut hasher,
            &format!("mna_branch[{index}].name"),
            branch.as_bytes(),
        );
        hb_identity_field(
            &mut hasher,
            &format!("mna_branch[{index}].coefficient_count"),
            &(spectrum.len() as u64).to_le_bytes(),
        );
        for (harmonic, value) in spectrum.iter().enumerate() {
            hb_identity_field(
                &mut hasher,
                &format!("mna_branch[{index}].coefficient[{harmonic}].real"),
                &value.re.to_bits().to_le_bytes(),
            );
            hb_identity_field(
                &mut hasher,
                &format!("mna_branch[{index}].coefficient[{harmonic}].imaginary"),
                &value.im.to_bits().to_le_bytes(),
            );
        }
    }
    // Preserve authenticated artifacts that predate integral coordinates. A
    // nonempty integral section is explicitly typed and cannot be omitted or
    // substituted for a physical branch without changing the identity.
    if !integral_spectra.is_empty() {
        hb_identity_field(&mut hasher, "integral_state_kind", b"behavioral-sdt/v1");
        hb_identity_field(
            &mut hasher,
            "integral_count",
            &(integral_spectra.len() as u64).to_le_bytes(),
        );
        for (index, spectrum) in integral_spectra.iter().enumerate() {
            hb_identity_field(
                &mut hasher,
                &format!("integral[{index}].name"),
                spectrum.name.as_bytes(),
            );
            hb_identity_field(
                &mut hasher,
                &format!("integral[{index}].coefficient_count"),
                &(spectrum.coefficients.len() as u64).to_le_bytes(),
            );
            for (harmonic, value) in spectrum.coefficients.iter().enumerate() {
                hb_identity_field(
                    &mut hasher,
                    &format!("integral[{index}].coefficient[{harmonic}].real"),
                    &value.re.to_bits().to_le_bytes(),
                );
                hb_identity_field(
                    &mut hasher,
                    &format!("integral[{index}].coefficient[{harmonic}].imaginary"),
                    &value.im.to_bits().to_le_bytes(),
                );
            }
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn hb_resolved_simulation_identity(config: &super::SimulationConfig) -> String {
    let mut hasher = blake3::Hasher::new();
    // v3 uses shared SI constants in native and Verilog-A equations.
    // Carriers built with the previous device equations cannot seed HB or QPSS.
    hasher.update(b"rspice-hb-resolved-simulation-config-v3\0");
    hb_identity_field(
        &mut hasher,
        "diode_constants",
        &[config.diode_constants as u8],
    );
    if config.gp_constants != crate::config::JunctionConstants::Si {
        hb_identity_field(&mut hasher, "gp_constants", &[config.gp_constants as u8]);
    }
    for (name, value) in [
        ("tolerance", config.tolerance),
        ("temperature", config.temperature),
        ("matrix_pivot_tolerance", config.matrix_pivot_tolerance),
        (
            "matrix_absolute_pivot_tolerance",
            config.matrix_absolute_pivot_tolerance,
        ),
    ] {
        hb_identity_field(&mut hasher, name, &value.to_bits().to_le_bytes());
    }
    hb_identity_field(
        &mut hasher,
        "max_iterations",
        &(config.max_iterations as u64).to_le_bytes(),
    );
    for (name, value) in [
        ("b3soi_gmin_scaling", config.b3soi_gmin_scaling),
        ("device_voltage_limiting", config.device_voltage_limiting),
        ("bypass.enabled", config.bypass_config.enabled),
    ] {
        hb_identity_field(&mut hasher, name, &[u8::from(value)]);
    }
    for (name, value) in [("rshunt", config.rshunt), ("cshunt", config.cshunt)] {
        hb_identity_field(
            &mut hasher,
            name,
            &value.map(Value::to_bits).unwrap_or(u64::MAX).to_le_bytes(),
        );
    }
    for (name, value) in [
        ("bypass.reltol", config.bypass_config.reltol),
        ("bypass.abstol", config.bypass_config.abstol),
        ("gmin_initial", config.convergence_config.gmin_initial),
        ("gmin_target", config.convergence_config.gmin_target),
        (
            "junction_gmin_target",
            config.convergence_config.junction_gmin_target,
        ),
        ("voltage_reltol", config.convergence_config.voltage_reltol),
        ("voltage_abstol", config.convergence_config.voltage_abstol),
        ("current_abstol", config.convergence_config.current_abstol),
        ("charge_abstol", config.convergence_config.charge_abstol),
        ("residual_reltol", config.convergence_config.residual_reltol),
    ] {
        hb_identity_field(&mut hasher, name, &value.to_bits().to_le_bytes());
    }
    for (name, value) in [
        ("gmin_stepping", config.convergence_config.gmin_stepping),
        ("source_stepping", config.convergence_config.source_stepping),
        (
            "pseudo_transient",
            config.convergence_config.pseudo_transient,
        ),
        ("arc_length", config.convergence_config.arc_length),
    ] {
        hb_identity_field(&mut hasher, name, &[u8::from(value)]);
    }
    for (name, value) in [
        ("spice_dialect", format!("{:?}", config.spice_dialect)),
        (
            "jfet_level2_model",
            format!("{:?}", config.resolved_jfet_level2_model()),
        ),
        ("matrix_solver", format!("{:?}", config.matrix_solver)),
        (
            "nonlinear_continuation",
            format!("{:?}", config.convergence_config.nonlinear_continuation),
        ),
        (
            "damping_strategy",
            format!("{:?}", config.convergence_config.damping_strategy),
        ),
    ] {
        hb_identity_field(&mut hasher, name, value.as_bytes());
    }
    hb_identity_field(
        &mut hasher,
        "classic_mos_model",
        &[config.classic_mos_model as u8],
    );
    let policy = config.resolved_numerical_policy();
    hb_identity_field(
        &mut hasher,
        "numerical_policy",
        format!("{policy:?}").as_bytes(),
    );
    let transient_policy = config.resolved_transient_numerical_policy();
    if transient_policy != policy {
        hb_identity_field(
            &mut hasher,
            "transient_numerical_policy",
            format!("{transient_policy:?}").as_bytes(),
        );
    }
    hasher.finalize().to_hex().to_string()
}

fn is_canonical_blake3_identity(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Versioned semantic producer identity for a retained HB operating point.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "veriloga", derive(serde::Serialize, serde::Deserialize))]
pub struct HbOperatingPointIdentity {
    version: u32,
    semantic_netlist_identity: String,
    resolved_simulation_identity: String,
    hb_source_transform_identity: String,
    #[cfg_attr(feature = "veriloga", serde(default))]
    retained_state_identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HbOperatingPointProducerInputs {
    semantic_netlist_identity: String,
    resolved_simulation_identity: String,
    hb_source_transform_identity: String,
}

impl HbOperatingPointIdentity {
    /// Identity schema version.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Fully elaborated semantic netlist identity.
    pub fn semantic_netlist_identity(&self) -> &str {
        &self.semantic_netlist_identity
    }

    /// Resolved HB-relevant simulation configuration identity.
    pub fn resolved_simulation_identity(&self) -> &str {
        &self.resolved_simulation_identity
    }

    /// Exact HB basis and source-transform configuration identity.
    pub fn hb_source_transform_identity(&self) -> &str {
        &self.hb_source_transform_identity
    }

    /// Canonical identity of the exact retained numerical payload.
    pub fn retained_state_identity(&self) -> &str {
        &self.retained_state_identity
    }

    fn capture(
        netlist: &Netlist,
        simulation_config: &super::SimulationConfig,
        hb_config: &HbConfig,
    ) -> Result<HbOperatingPointProducerInputs, SimulationError> {
        // Startup chooses how to find the retained orbit; it does not change
        // the circuit a dependent analysis linearizes about. The exact orbit
        // and its resolved solver/source-transform configuration remain bound.
        let semantic_netlist = if netlist.options.hb_time_domain_mode.is_some()
            || netlist.options.nonlin_hb_maxstep.is_some()
        {
            let mut normalized = netlist.clone();
            normalized.options.hb_time_domain_mode = None;
            // The effective iteration budget is authenticated by HbConfig. It
            // does not alter the circuit a consumer linearizes about.
            normalized.options.nonlin_hb_maxstep = None;
            std::borrow::Cow::Owned(normalized)
        } else {
            std::borrow::Cow::Borrowed(netlist)
        };
        let semantic_netlist_identity = netlist_checkpoint_identity(&semantic_netlist);
        Ok(HbOperatingPointProducerInputs {
            semantic_netlist_identity,
            resolved_simulation_identity: hb_resolved_simulation_identity(simulation_config),
            hb_source_transform_identity: hb_config_identity(hb_config),
        })
    }

    /// The producer's identity, bound to the digest of the payload it
    /// produced.
    fn bind(producer: HbOperatingPointProducerInputs, retained_state_identity: String) -> Self {
        Self {
            version: HB_OPERATING_POINT_IDENTITY_VERSION,
            semantic_netlist_identity: producer.semantic_netlist_identity,
            resolved_simulation_identity: producer.resolved_simulation_identity,
            hb_source_transform_identity: producer.hb_source_transform_identity,
            retained_state_identity,
        }
    }

    fn validate(&self) -> Result<(), SimulationError> {
        if self.version != HB_OPERATING_POINT_IDENTITY_VERSION {
            return Err(SimulationError::Circuit(format!(
                "retained HB producer identity version {} is unsupported; expected {}",
                self.version, HB_OPERATING_POINT_IDENTITY_VERSION
            )));
        }
        for (name, value) in [
            ("semantic netlist", &self.semantic_netlist_identity),
            ("resolved simulation", &self.resolved_simulation_identity),
            ("HB source-transform", &self.hb_source_transform_identity),
            ("retained state", &self.retained_state_identity),
        ] {
            if !is_canonical_blake3_identity(value) {
                return Err(SimulationError::Circuit(format!(
                    "retained HB {name} identity is not a canonical BLAKE3 digest"
                )));
            }
        }
        Ok(())
    }
}

/// One auxiliary descriptor coordinate, separate from electrical currents.
/// SDT coordinates retain integrand-times-seconds units and their solved DC
/// constant. An `idtmod` phase leaves out its whole turns, whose mean rate is
/// the DC term of `B:<source>:idtmod:<n>:input`. `C:<instance>:voltage_rate`
/// holds dV/dt divided by the carrier frequency, in volts. The type name is
/// retained for payload compatibility.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "veriloga", derive(serde::Serialize, serde::Deserialize))]
pub struct HbIntegralSpectrum {
    /// Canonical SDT occurrence or capacitor voltage-rate identity.
    pub name: String,
    /// Complex Fourier coefficients, indexed by nonnegative harmonic.
    pub coefficients: Vec<Complex64>,
}

/// The refusal of a retained payload its producer identity does not bind.
fn retained_payload_mismatch() -> SimulationError {
    SimulationError::Circuit(
        "retained HB numerical payload does not match its authenticated producer identity"
            .to_owned(),
    )
}

/// Exact converged harmonic-balance numerical state retained for dependent
/// periodic small-signal analyses.
///
/// Display spectra are not an execution contract: they may be filtered or
/// converted to magnitude/phase. This payload keeps the frozen HB basis and
/// the solver's complex Fourier coefficients in canonical node order so a
/// dependent analysis never has to re-solve or infer the large-signal state.
///
/// Every point is built by one validating constructor, deserialization
/// included, which checks the parts and binds or verifies the retained-state
/// digest once. The fields are private and no method takes `&mut self`, so a
/// point's state is the state its digest was taken from for as long as the
/// point lives.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "veriloga", derive(serde::Serialize))]
pub struct HbOperatingPoint {
    config: HbConfig,
    node_names: Vec<String>,
    spectral_state: Vec<Vec<Complex64>>,
    /// Canonical circuit-MNA branch order authenticated alongside
    /// `mna_branch_spectral_state`. An empty pair is the legacy node-only
    /// representation and is never accepted for a circuit that has branches.
    #[cfg_attr(feature = "veriloga", serde(default))]
    mna_branch_names: Vec<String>,
    #[cfg_attr(feature = "veriloga", serde(default))]
    mna_branch_spectral_state: Vec<Vec<Complex64>>,
    #[cfg_attr(feature = "veriloga", serde(default))]
    integral_spectra: Vec<HbIntegralSpectrum>,
    /// Versioned semantic producer authentication. `None` is a parseable
    /// legacy artifact that must never enter a dependent numerical solve.
    #[cfg_attr(feature = "veriloga", serde(default))]
    producer_identity: Option<HbOperatingPointIdentity>,
    iterations: usize,
    residual_norm: Value,
}

/// A [`HbOperatingPoint`]'s serialized fields, read before its constructor
/// checks them.
#[cfg(feature = "veriloga")]
#[derive(serde::Deserialize)]
struct HbOperatingPointParts {
    config: HbConfig,
    node_names: Vec<String>,
    spectral_state: Vec<Vec<Complex64>>,
    #[serde(default)]
    mna_branch_names: Vec<String>,
    #[serde(default)]
    mna_branch_spectral_state: Vec<Vec<Complex64>>,
    #[serde(default)]
    integral_spectra: Vec<HbIntegralSpectrum>,
    #[serde(default)]
    producer_identity: Option<HbOperatingPointIdentity>,
    iterations: usize,
    residual_norm: Value,
}

#[cfg(feature = "veriloga")]
impl<'de> serde::Deserialize<'de> for HbOperatingPoint {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let parts = <HbOperatingPointParts as serde::Deserialize>::deserialize(deserializer)?;
        let identity = match parts.producer_identity {
            Some(identity) => RetainedIdentity::Claimed(identity),
            None => RetainedIdentity::Absent,
        };
        Self::from_retained_parts(
            parts.config,
            parts.node_names,
            parts.spectral_state,
            parts.mna_branch_names,
            parts.mna_branch_spectral_state,
            parts.integral_spectra,
            parts.iterations,
            parts.residual_norm,
            identity,
        )
        .map_err(serde::de::Error::custom)
    }
}

/// Where a retained point's producer identity comes from.
enum RetainedIdentity {
    /// A legacy or caller-assembled identityless artifact.
    Absent,
    /// A transported identity, whose digest must match the parts.
    Claimed(HbOperatingPointIdentity),
    /// The producer of parts the solver just converged, bound to them here.
    Produced(HbOperatingPointProducerInputs),
}

impl HbOperatingPoint {
    /// Frozen HB configuration that produced this state.
    pub fn config(&self) -> &HbConfig {
        &self.config
    }

    /// Canonical non-ground node order used by every spectral row.
    pub fn node_names(&self) -> &[String] {
        &self.node_names
    }

    /// Solver Fourier coefficients indexed `[node][harmonic]`.
    pub fn spectral_state(&self) -> &[Vec<Complex64>] {
        &self.spectral_state
    }

    /// Canonical MNA branch order for the retained current spectra.
    ///
    /// An empty slice denotes a legacy node-only artifact, not evidence that
    /// an elaborated circuit has no branch unknowns. The consuming engine
    /// makes that distinction against the circuit's canonical MNA registry.
    pub fn mna_branch_names(&self) -> &[String] {
        &self.mna_branch_names
    }

    /// Solver Fourier coefficients indexed `[branch][harmonic]`, with current
    /// oriented from the authored positive terminal to the negative terminal.
    pub fn mna_branch_spectral_state(&self) -> &[Vec<Complex64>] {
        &self.mna_branch_spectral_state
    }

    /// Auxiliary descriptor coordinates, separate from physical branch currents.
    pub fn integral_spectra(&self) -> &[HbIntegralSpectrum] {
        &self.integral_spectra
    }

    /// Authenticated semantic identity minted by the producing HB engine.
    ///
    /// `None` identifies a legacy or caller-assembled artifact. Such an
    /// artifact remains inspectable for compatibility, but PAC and PNoise
    /// reject it before numerical reuse.
    pub fn producer_identity(&self) -> Option<&HbOperatingPointIdentity> {
        self.producer_identity.as_ref()
    }

    /// Number of nonlinear iterations used by the producer solve.
    pub fn iterations(&self) -> usize {
        self.iterations
    }

    /// Final producer residual norm.
    pub fn residual_norm(&self) -> Value {
        self.residual_norm
    }

    /// Highest retained positive harmonic.
    pub fn spectral_harmonic_capacity(&self) -> usize {
        self.config.num_harmonics
    }

    /// Reconstruct an HB operating point after authenticated transport.
    /// Shape, finiteness, and canonical-name checks are repeated at this
    /// boundary before the state can enter a numerical kernel.
    pub fn try_from_parts(
        config: HbConfig,
        node_names: Vec<String>,
        spectral_state: Vec<Vec<Complex64>>,
        iterations: usize,
        residual_norm: Value,
    ) -> Result<Self, SimulationError> {
        Self::try_from_parts_with_mna_branches(
            config,
            node_names,
            spectral_state,
            Vec::new(),
            Vec::new(),
            iterations,
            residual_norm,
        )
    }

    /// Reconstruct an HB operating point with authenticated circuit-MNA
    /// branch-current spectra.
    ///
    /// `mna_branch_names` and `mna_branch_spectral_state` must be in the exact
    /// canonical branch order of the elaborated circuit. The consumer repeats
    /// that circuit-specific identity check before numerical reuse.
    #[allow(clippy::too_many_arguments)]
    pub fn try_from_parts_with_mna_branches(
        config: HbConfig,
        node_names: Vec<String>,
        spectral_state: Vec<Vec<Complex64>>,
        mna_branch_names: Vec<String>,
        mna_branch_spectral_state: Vec<Vec<Complex64>>,
        iterations: usize,
        residual_norm: Value,
    ) -> Result<Self, SimulationError> {
        Self::try_from_complete_parts(
            config,
            node_names,
            spectral_state,
            mna_branch_names,
            mna_branch_spectral_state,
            Vec::new(),
            iterations,
            residual_norm,
            None,
        )
    }

    /// Reconstruct a transported HB operating point together with the exact
    /// semantic producer identity that was minted by the HB engine.
    ///
    /// This validates the identity's schema and digests but does not trust a
    /// caller assertion by itself. A dependent PAC or PNoise run always
    /// compares the identity with the currently elaborated deck and resolved
    /// engine configuration immediately before numerical reuse.
    #[allow(clippy::too_many_arguments)]
    pub fn try_from_authenticated_parts_with_mna_branches(
        producer_identity: HbOperatingPointIdentity,
        config: HbConfig,
        node_names: Vec<String>,
        spectral_state: Vec<Vec<Complex64>>,
        mna_branch_names: Vec<String>,
        mna_branch_spectral_state: Vec<Vec<Complex64>>,
        iterations: usize,
        residual_norm: Value,
    ) -> Result<Self, SimulationError> {
        Self::try_from_complete_parts(
            config,
            node_names,
            spectral_state,
            mna_branch_names,
            mna_branch_spectral_state,
            Vec::new(),
            iterations,
            residual_norm,
            Some(producer_identity),
        )
    }

    /// Reconstruct all retained coordinates, including behavioral integrals.
    /// A supplied producer identity must bind the exact numerical payload;
    /// circuit-specific identities are checked again before dependent reuse.
    #[allow(clippy::too_many_arguments)]
    pub fn try_from_complete_parts(
        config: HbConfig,
        node_names: Vec<String>,
        spectral_state: Vec<Vec<Complex64>>,
        mna_branch_names: Vec<String>,
        mna_branch_spectral_state: Vec<Vec<Complex64>>,
        integral_spectra: Vec<HbIntegralSpectrum>,
        iterations: usize,
        residual_norm: Value,
        producer_identity: Option<HbOperatingPointIdentity>,
    ) -> Result<Self, SimulationError> {
        let identity = match producer_identity {
            Some(identity) => RetainedIdentity::Claimed(identity),
            None => RetainedIdentity::Absent,
        };
        Self::from_retained_parts(
            config,
            node_names,
            spectral_state,
            mna_branch_names,
            mna_branch_spectral_state,
            integral_spectra,
            iterations,
            residual_norm,
            identity,
        )
    }

    /// The one constructor every point comes from: it checks the parts,
    /// then binds a producer's identity to them, taking their digest once,
    /// or verifies a transported identity's digest against them.
    #[allow(clippy::too_many_arguments)]
    fn from_retained_parts(
        config: HbConfig,
        node_names: Vec<String>,
        spectral_state: Vec<Vec<Complex64>>,
        mna_branch_names: Vec<String>,
        mna_branch_spectral_state: Vec<Vec<Complex64>>,
        integral_spectra: Vec<HbIntegralSpectrum>,
        iterations: usize,
        residual_norm: Value,
        identity: RetainedIdentity,
    ) -> Result<Self, SimulationError> {
        let point = Self {
            config,
            node_names,
            spectral_state,
            mna_branch_names,
            mna_branch_spectral_state,
            integral_spectra,
            producer_identity: None,
            iterations,
            residual_norm,
        };
        let producer_identity = match identity {
            RetainedIdentity::Absent => {
                point.validate_parts()?;
                None
            }
            RetainedIdentity::Claimed(identity) => {
                identity.validate()?;
                point.validate_parts()?;
                if identity.retained_state_identity != point.retained_state_digest() {
                    return Err(retained_payload_mismatch());
                }
                Some(identity)
            }
            RetainedIdentity::Produced(producer) => {
                point.validate_parts()?;
                let identity =
                    HbOperatingPointIdentity::bind(producer, point.retained_state_digest());
                identity.validate()?;
                Some(identity)
            }
        };
        Ok(Self {
            producer_identity,
            ..point
        })
    }

    /// Check the point again: its structure and, for a point with a producer
    /// identity, that identity and its digest against the state the point
    /// holds. Its constructor already checked all of this, and a point's
    /// state cannot change after, so dependent analyses do not call it. It
    /// checks structure and producer-payload authentication, not whether the
    /// state belongs to a particular consuming circuit.
    pub fn validate(&self) -> Result<(), SimulationError> {
        if let Some(identity) = self.producer_identity.as_ref() {
            identity.validate()?;
        }
        self.validate_parts()?;
        if let Some(identity) = self.producer_identity.as_ref()
            && identity.retained_state_identity != self.retained_state_digest()
        {
            return Err(retained_payload_mismatch());
        }
        Ok(())
    }

    /// The digest of the retained numerical payload.
    fn retained_state_digest(&self) -> String {
        hb_retained_state_identity(
            &self.config,
            &self.node_names,
            &self.spectral_state,
            &self.mna_branch_names,
            &self.mna_branch_spectral_state,
            &self.integral_spectra,
            self.iterations,
            self.residual_norm,
        )
    }

    /// Check the configuration, names and spectra, without copying them.
    fn validate_parts(&self) -> Result<(), SimulationError> {
        let Self {
            config,
            node_names,
            spectral_state,
            mna_branch_names,
            mna_branch_spectral_state,
            integral_spectra,
            residual_norm,
            ..
        } = self;
        config.validate().map_err(|error| {
            SimulationError::Circuit(format!(
                "retained HB state has an invalid configuration: {error}"
            ))
        })?;
        if !residual_norm.is_finite() || *residual_norm < 0.0 {
            return Err(SimulationError::Circuit(
                "retained HB state has an invalid residual norm".to_owned(),
            ));
        }
        if node_names.is_empty() || spectral_state.len() != node_names.len() {
            return Err(SimulationError::Circuit(format!(
                "retained HB state contains {} spectral row(s) for {} node name(s)",
                spectral_state.len(),
                node_names.len()
            )));
        }
        let expected_harmonics = config.num_harmonics.checked_add(1).ok_or_else(|| {
            SimulationError::Circuit("retained HB harmonic basis exceeds this platform".to_owned())
        })?;
        let mut seen = std::collections::HashSet::with_capacity(node_names.len());
        for (node, spectrum) in node_names.iter().zip(spectral_state) {
            if node.is_empty() || node.trim() != node {
                return Err(SimulationError::Circuit(
                    "retained HB state contains a non-canonical node name".to_owned(),
                ));
            }
            if !seen.insert(node.to_ascii_uppercase()) {
                return Err(SimulationError::Circuit(format!(
                    "retained HB state contains duplicate node name '{node}'"
                )));
            }
            if spectrum.len() != expected_harmonics {
                return Err(SimulationError::Circuit(format!(
                    "retained HB node '{node}' contains {} coefficients; the frozen basis requires {expected_harmonics}",
                    spectrum.len()
                )));
            }
            if spectrum
                .iter()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
            {
                return Err(SimulationError::Circuit(format!(
                    "retained HB node '{node}' contains a non-finite coefficient"
                )));
            }
            if spectrum.first().is_some_and(|value| value.im != 0.0) {
                return Err(SimulationError::Circuit(format!(
                    "retained HB node '{node}' has a nonzero imaginary DC coefficient"
                )));
            }
        }
        if mna_branch_spectral_state.len() != mna_branch_names.len() {
            return Err(SimulationError::Circuit(format!(
                "retained HB state contains {} MNA branch spectral row(s) for {} branch name(s)",
                mna_branch_spectral_state.len(),
                mna_branch_names.len()
            )));
        }
        let mut seen_branches = std::collections::HashSet::with_capacity(mna_branch_names.len());
        for (branch, spectrum) in mna_branch_names.iter().zip(mna_branch_spectral_state) {
            if branch.is_empty() || branch.trim() != branch {
                return Err(SimulationError::Circuit(
                    "retained HB state contains a non-canonical MNA branch name".to_owned(),
                ));
            }
            if !seen_branches.insert(branch.to_ascii_uppercase()) {
                return Err(SimulationError::Circuit(format!(
                    "retained HB state contains duplicate MNA branch name '{branch}'"
                )));
            }
            if spectrum.len() != expected_harmonics {
                return Err(SimulationError::Circuit(format!(
                    "retained HB MNA branch '{branch}' contains {} coefficients; the frozen basis requires {expected_harmonics}",
                    spectrum.len()
                )));
            }
            if spectrum
                .iter()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
            {
                return Err(SimulationError::Circuit(format!(
                    "retained HB MNA branch '{branch}' contains a non-finite coefficient"
                )));
            }
            if spectrum.first().is_some_and(|value| value.im != 0.0) {
                return Err(SimulationError::Circuit(format!(
                    "retained HB MNA branch '{branch}' has a nonzero imaginary DC coefficient"
                )));
            }
        }
        let mut seen_integrals = std::collections::HashSet::with_capacity(integral_spectra.len());
        for spectrum in integral_spectra {
            let name = &spectrum.name;
            if name.is_empty() || name.trim() != name {
                return Err(SimulationError::Circuit(
                    "retained HB state contains a non-canonical integral name".to_owned(),
                ));
            }
            if !seen_integrals.insert(name.to_ascii_uppercase()) {
                return Err(SimulationError::Circuit(format!(
                    "retained HB state contains duplicate integral name '{name}'"
                )));
            }
            if spectrum.coefficients.len() != expected_harmonics {
                return Err(SimulationError::Circuit(format!(
                    "retained HB integral '{name}' contains {} coefficients; the frozen basis requires {expected_harmonics}",
                    spectrum.coefficients.len()
                )));
            }
            if spectrum
                .coefficients
                .iter()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
            {
                return Err(SimulationError::Circuit(format!(
                    "retained HB integral '{name}' contains a non-finite coefficient"
                )));
            }
            if spectrum
                .coefficients
                .first()
                .is_some_and(|value| value.im != 0.0)
            {
                return Err(SimulationError::Circuit(format!(
                    "retained HB integral '{name}' has a nonzero imaginary DC coefficient"
                )));
            }
        }
        Ok(())
    }

    fn authenticate_for_reuse(
        &self,
        netlist: &Netlist,
        simulation_config: &super::SimulationConfig,
        hb_config: &HbConfig,
    ) -> Result<(), SimulationError> {
        let retained = self.producer_identity.as_ref().ok_or_else(|| {
            SimulationError::Circuit(
                "retained HB operating point is a legacy identityless artifact and is not trusted for dependent numerical reuse"
                    .to_owned(),
            )
        })?;
        // The point's constructor validated this identity and the parts, and
        // matched the digest to the state the point still holds.
        let current = HbOperatingPointIdentity::capture(netlist, simulation_config, hb_config)?;
        if retained.semantic_netlist_identity != current.semantic_netlist_identity {
            return Err(SimulationError::Circuit(
                "retained HB semantic circuit identity does not match the currently elaborated netlist"
                    .to_owned(),
            ));
        }
        if retained.resolved_simulation_identity != current.resolved_simulation_identity {
            return Err(SimulationError::Circuit(
                "retained HB resolved simulation configuration does not match the current engine configuration"
                    .to_owned(),
            ));
        }
        if retained.hb_source_transform_identity != current.hb_source_transform_identity {
            return Err(SimulationError::Circuit(
                "retained HB source-transform configuration does not match the current HB configuration"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    fn to_solver_state(
        &self,
        expected_node_names: &[String],
        expected_mna_branch_names: &[String],
        expected_integral_names: &[String],
    ) -> Result<HbSolverState, SimulationError> {
        // The point's constructor checked its structure, and it cannot have
        // changed since.
        if self.node_names != expected_node_names {
            return Err(SimulationError::Circuit(format!(
                "retained HB node basis does not match the elaborated circuit: expected {:?}, received {:?}",
                expected_node_names, self.node_names
            )));
        }
        if self.mna_branch_names != expected_mna_branch_names {
            let detail = if self.mna_branch_names.is_empty() {
                "the retained artifact is node-only"
            } else {
                "the retained branch basis differs"
            };
            return Err(SimulationError::Circuit(format!(
                "retained HB MNA branch basis does not match the elaborated circuit ({detail}): expected {:?}, received {:?}",
                expected_mna_branch_names, self.mna_branch_names
            )));
        }
        if !self
            .integral_spectra
            .iter()
            .map(|spectrum| &spectrum.name)
            .eq(expected_integral_names)
        {
            return Err(SimulationError::Circuit(format!(
                "retained HB integral basis does not match the elaborated circuit: expected {:?}, received {:?}",
                expected_integral_names,
                self.integral_spectra
                    .iter()
                    .map(|spectrum| &spectrum.name)
                    .collect::<Vec<_>>()
            )));
        }
        let mut state = HbSolverState::new(self.node_names.len(), self.config.num_harmonics);
        state.x.clone_from(&self.spectral_state);
        state
            .mna_branch_currents
            .clone_from(&self.mna_branch_spectral_state);
        state.mna_branch_currents.extend(
            self.integral_spectra
                .iter()
                .map(|spectrum| spectrum.coefficients.clone()),
        );
        state.iteration = self.iterations;
        state.total_iterations = self.iterations;
        state.residual_norm = self.residual_norm;
        state.converged = true;
        Ok(state)
    }
}

/// HB-specific error types
#[derive(Debug, Clone)]
pub enum HbError {
    /// Newton iteration did not converge
    ConvergenceFailed { iterations: usize, residual: Value },
    /// Circuit has no reactive elements
    NoReactiveElements,
    /// Invalid configuration
    InvalidConfig(String),
    /// Matrix is singular
    SingularMatrix,
    /// Circuit contains nonlinear/advanced devices not yet supported by HB runtime.
    UnsupportedNonlinearDevices(String),
}

impl std::fmt::Display for HbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConvergenceFailed {
                iterations,
                residual,
            } => {
                write!(
                    f,
                    "HB convergence failed after {} iterations (residual: {:.3e})",
                    iterations, residual
                )
            }
            Self::NoReactiveElements => write!(f, "Circuit has no capacitors or inductors"),
            Self::InvalidConfig(msg) => write!(f, "Invalid HB config: {}", msg),
            Self::SingularMatrix => write!(f, "Singular admittance matrix"),
            Self::UnsupportedNonlinearDevices(summary) => {
                write!(f, "HB runtime does not yet support {}", summary)
            }
        }
    }
}

impl std::error::Error for HbError {}

/// A harmonic-balance kernel failure as the engine reports it. Cancellation
/// and an allocator refusal keep their own types; anything else is a circuit
/// failure in `context`.
pub(super) fn hb_kernel_failure(context: &str, error: crate::analysis::HbError) -> SimulationError {
    match error {
        error @ (crate::analysis::HbError::Aborted
        | crate::analysis::HbError::Allocation { .. }
        | crate::analysis::HbError::SwitchesToggle { .. }) => hb_kernel_error(error),
        other => SimulationError::Circuit(format!("{context}: {other}")),
    }
}

/// A harmonic-balance kernel failure that carries its own context, such as a
/// device or source the solver could not take. Cancellation and an allocator
/// refusal keep their own types; anything else is a circuit failure in the
/// kernel's words.
pub(super) fn hb_kernel_error(error: crate::analysis::HbError) -> SimulationError {
    match error {
        crate::analysis::HbError::Aborted => SimulationError::Aborted,
        crate::analysis::HbError::Allocation {
            object,
            bytes,
            source,
        } => SimulationError::Allocation {
            object,
            bytes,
            source,
        },
        // A steady state that turns an ideal switch on and off is a
        // capability boundary wherever the solve ran.
        crate::analysis::HbError::SwitchesToggle {
            ref fundamental_hz,
            ref tones,
            ..
        } => {
            let card =
                crate::analysis::harmonic_balance::instead_card(*fundamental_hz, *tones, None);
            super::UnsupportedCapabilityError::new(switching::HB_SWITCHING, error.to_string())
                .with_suggestion(card)
                .into()
        }
        other => SimulationError::Circuit(other.to_string()),
    }
}

/// A collocation grid the engine builds outside the solver: a malformed size
/// stays a configuration error, an unholdable one an allocation failure.
pub(super) fn hb_grid_failure(error: crate::analysis::HbError) -> SimulationError {
    match error {
        crate::analysis::HbError::InvalidConfig(error) => {
            HbError::InvalidConfig(error.to_string()).into()
        }
        other => hb_kernel_failure("HB collocation grid", other),
    }
}

impl From<HbError> for SimulationError {
    fn from(e: HbError) -> Self {
        match e {
            HbError::ConvergenceFailed { iterations, .. } => {
                SimulationError::ConvergenceFailed(iterations)
            }
            // A device HB cannot stamp is a capability boundary, not a
            // malformed circuit: the deck is valid and this build declines it.
            HbError::UnsupportedNonlinearDevices(_) => {
                SimulationError::unsupported_capability("analysis.hb.device", e.to_string())
            }
            _ => SimulationError::Circuit(e.to_string()),
        }
    }
}

/// HB analysis result with detailed info
#[derive(Debug)]
pub struct HbAnalysisResult {
    /// The HB solution
    pub result: HbResult,
    /// Constitutive device/lead currents, including displacement current.
    /// Each positive harmonic is a peak-amplitude phasor, like node voltages.
    pub device_currents: Vec<HbCurrentSpectrum>,
    /// Fundamental frequency
    pub fundamental_freq: Value,
    /// Number of harmonics
    pub num_harmonics: usize,
    /// Whether solution converged
    pub converged: bool,
    /// Exact spectral operating point consumed by HB-dependent analyses.
    pub operating_point: HbOperatingPoint,
}

/// A physical current probe on the HB result's harmonic grid.
#[derive(Debug, Clone)]
pub struct HbCurrentSpectrum {
    /// `I(device)` for the primary lead or `@device[id]`, `@device[ig]`, etc.
    pub probe: String,
    pub coefficients: Vec<Complex64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HbDriveTone {
    harmonic: usize,
    source_filter: Option<String>,
}

#[derive(Debug, Clone)]
struct HbSourceSpectrum {
    dc: Value,
    /// Physical peak amplitudes and phases for positive harmonics. The HB
    /// solver's stamping boundary converts these to one-sided Fourier
    /// coefficients.
    harmonics: Vec<(usize, Value, Value)>,
}

/// What a harmonic-balance solve that did not settle tried, and what to
/// change. The solver enters Newton's method from the start `strategy`
/// chose, then walks its continuation ladder (`solve_newton_orbit`): GMIN
/// stepping down to none, source stepping from zero, and pseudo-transient
/// conductance continuation.
fn hb_convergence_account(strategy: HbInitialStateStrategy) -> String {
    let start = match strategy {
        HbInitialStateStrategy::DefaultDcSeed | HbInitialStateStrategy::DcOperatingPoint => {
            "the DC operating point"
        }
        HbInitialStateStrategy::Direct => "zero",
        HbInitialStateStrategy::TransientAssisted => "a one-period transient",
    };
    let advice = if strategy == HbInitialStateStrategy::TransientAssisted {
        "Raise MAXITER= on the .HB card, or give it more harmonics with HARMS= if the \
         waveforms have sharp edges"
    } else {
        "Start from a one-period transient with .OPTIONS HBINT TAHB=1, or raise MAXITER= on \
         the .HB card"
    };
    format!(
        "harmonic balance started Newton's method from {start}, then retried it with extra \
         conductance to ground, with every source ramped up from zero, and with \
         pseudo-transient damping, and none of these settled. {advice}."
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HbInitialStateStrategy {
    /// Historical RSpice behavior for an omitted Xyce package: use the HB
    /// kernel's best-effort DC seed and retain its continuation fallback.
    DefaultDcSeed,
    /// Xyce `TAHB=0`: enter HB from the caller-supplied zero spectrum.
    Direct,
    /// Xyce `TAHB=1`: transform one accepted first-tone transient period.
    TransientAssisted,
    /// Xyce `TAHB=2`: repeat the exact DC operating point over the HB grid.
    DcOperatingPoint,
}

/// What the transient-assisted start produced.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TransientAssistedSeed {
    /// Every periodic unknown took its spectrum from the transient period.
    Seeded,
    /// The retained transient state has no waveform for this periodic branch,
    /// and the HB state was left untouched.
    Unrepresentable(String),
}

impl HbDriveTone {
    fn broadcast(harmonic: usize) -> Self {
        Self {
            harmonic,
            source_filter: None,
        }
    }

    fn matches_source(&self, source_name: &str) -> bool {
        match &self.source_filter {
            None => true,
            Some(filter) => filter.eq_ignore_ascii_case(source_name),
        }
    }
}

/// One retained waveform's HB coefficients from its Fourier components: the
/// signed DC term, then half of each harmonic's peak magnitude at its phase.
fn fill_orbit_spectrum(spectrum: &mut [Complex64], components: &[(Value, Value)]) {
    for (harmonic, (coefficient, &(magnitude, phase))) in
        spectrum.iter_mut().zip(components).enumerate()
    {
        *coefficient = if harmonic == 0 {
            Complex64::new(magnitude, 0.0)
        } else {
            Complex64::from_polar(0.5 * magnitude, phase.to_radians())
        };
    }
}

/// Take a phase's whole turns out of its integral over one `period` from the
/// start of `times`, leaving the part that repeats, and give their rate: what
/// the integral gains over the period.
fn take_turns(integral: &mut [Value], times: &[Value], period: Value) -> Value {
    let (Some(first), Some(last)) = (integral.first(), integral.last()) else {
        return 0.0;
    };
    let rate = (last - first) / period;
    for (value, time) in integral.iter_mut().zip(times) {
        *value -= rate * (time - times[0]);
    }
    rate
}

/// The input of a phase whose integral repeats with `integral` beside turns
/// at `rate`.
fn phase_input_spectrum(integral: &[Complex64], rate: Value, frequency: Value) -> Vec<Complex64> {
    integral
        .iter()
        .enumerate()
        .map(|(harmonic, coefficient)| {
            if harmonic == 0 {
                Complex64::new(rate, 0.0)
            } else {
                Complex64::new(0.0, std::f64::consts::TAU * frequency * harmonic as Value)
                    * coefficient
            }
        })
        .collect()
}

impl Engine {
    /// Project an authenticated shooting-PSS orbit into the HB spectral basis
    /// used by periodic small-signal kernels. This is a representation change,
    /// not an operating-point solve: every coefficient is integrated from the
    /// retained orbit and no Newton or linear large-signal solve is run.
    #[allow(clippy::too_many_arguments)]
    fn hb_state_from_pss_operating_point(
        &self,
        operating_point: &super::PssOperatingPoint,
        circuit: &CircuitData,
        config: &HbConfig,
        node_names: &[String],
        branch_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<HbSolverState, SimulationError> {
        use crate::analysis::fourier::FourierError;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        config.validate().map_err(|error| {
            SimulationError::Circuit(format!("dependent HB configuration is invalid: {error}"))
        })?;
        let analysis = operating_point.analysis();
        let result = &analysis.result;
        let integral_names = circuit
            .behavioral_sources
            .integral_names()
            .chain(circuit.capacitors.integral_names())
            .collect::<Vec<_>>();
        let phases = circuit.behavioral_sources.phases();
        let rate_names = circuit
            .capacitors
            .value_expressions
            .iter()
            .flatten()
            .map(|expression| format!("C:{}:voltage_rate", expression.name))
            .chain(phases.iter().map(|phase| phase.input_name()))
            .collect::<Vec<_>>();
        let delayed_bjts = circuit
            .bjts
            .devices
            .iter()
            .filter(|bjt| bjt.legacy_excess_phase_delay() > 0.0)
            .collect::<Vec<_>>();
        let transport_names = delayed_bjts
            .iter()
            .map(|bjt| crate::analysis::harmonic_balance::bjt_transport_name(bjt))
            .collect::<Vec<_>>();
        let response_names = circuit
            .bsim3v3
            .devices
            .iter()
            .flat_map(|device| device.ac_nqs_response_names())
            .chain(
                circuit
                    .bsim4v8
                    .devices
                    .iter()
                    .flat_map(|device| device.ac_nqs_response_names()),
            )
            .collect::<Vec<_>>();
        let mos_rate_names = circuit
            .mosfets
            .devices
            .iter()
            .flat_map(|device| device.periodic_rate_names().into_iter().flatten())
            .collect::<Vec<_>>();
        let physical_count = branch_names
            .len()
            .checked_sub(
                integral_names.len()
                    + rate_names.len()
                    + transport_names.len()
                    + response_names.len()
                    + mos_rate_names.len(),
            )
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "dependent periodic basis omits behavioral integral coordinates".to_owned(),
                )
            })?;
        let (physical_branch_names, retained_integral_names) =
            branch_names.split_at(physical_count);
        if !retained_integral_names.iter().eq(integral_names
            .iter()
            .chain(&rate_names)
            .chain(&transport_names)
            .chain(&response_names)
            .chain(&mos_rate_names))
        {
            return Err(SimulationError::Circuit(
                "dependent periodic integral basis does not match the circuit".to_owned(),
            ));
        }
        if !result.frequency.is_finite() || result.frequency <= 0.0 {
            return Err(SimulationError::Circuit(
                "periodic operating point has an invalid fundamental frequency".to_owned(),
            ));
        }
        let relative_frequency_error =
            ((result.frequency - config.fundamental_freq) / result.frequency).abs();
        if relative_frequency_error > 1.0e-9 {
            return Err(SimulationError::Circuit(format!(
                "periodic operating-point frequency {:.16e} Hz does not match the dependent analysis basis {:.16e} Hz",
                result.frequency, config.fundamental_freq
            )));
        }
        // A generated model's carried operator sites have no waveform of the
        // orbit's own: their rows are read off the model over it.
        #[cfg(feature = "veriloga-builtins-base")]
        let sites = self.hb_project_generated_sites(
            circuit,
            &|name: &str| {
                operating_point
                    .shooting_state_basis()
                    .iter()
                    .position(|candidate| candidate == name)
                    .and_then(|index| operating_point.shooting_state().get(index).copied())
            },
            &result.time,
            analysis.period,
            config.num_harmonics,
            result
                .node_names
                .iter()
                .zip(&result.waveforms)
                .map(|(name, waveform)| (name.as_str(), waveform.values.as_slice())),
            result
                .branch_names
                .iter()
                .zip(&result.branch_waveforms)
                .map(|(name, waveform)| (name.as_str(), waveform.values.as_slice())),
            abort,
        )?;
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let sites: Vec<(String, Vec<Complex64>)> = Vec::new();
        // The orbit was solved with each N-port's rational model, whose own
        // states, delayed waves and launching currents are nodes this
        // circuit, which reads the block's file, does not have, and with the
        // two states of each Gummel-Poon excess phase, which this circuit
        // applies as a delay: they alone are left out.
        let left_out = result
            .node_names
            .iter()
            .filter(|name| {
                (circuit
                    .nports
                    .iter()
                    .any(|port| port.owns_realisation_unknown(name))
                    || circuit
                        .bjts
                        .devices
                        .iter()
                        .any(|bjt| bjt.owns_excess_phase_state(name)))
                    && !node_names
                        .iter()
                        .any(|target| target.eq_ignore_ascii_case(name))
            })
            .count();
        for (kind, count, expected) in [
            ("node", result.waveforms.len() - left_out, node_names.len()),
            (
                "branch",
                result.branch_waveforms.len(),
                physical_branch_names.len().saturating_sub(sites.len()),
            ),
        ] {
            if count != expected {
                return Err(SimulationError::Circuit(format!(
                    "periodic operating point contains {count} {kind} waveforms for {expected} dependent-circuit {kind}s"
                )));
            }
        }

        let projection_error = |error| match error {
            FourierError::Aborted => SimulationError::Aborted,
            other => SimulationError::Circuit(format!(
                "retained PSS spectral projection failed: {other}"
            )),
        };
        self.ensure_result_values(
            node_names
                .len()
                .saturating_add(branch_names.len())
                .saturating_mul(config.num_harmonics.saturating_add(1))
                .saturating_mul(2),
        )?;
        let mut state = HbSolverState::new(node_names.len(), config.num_harmonics);
        state
            .try_prepare_mna_branches(branch_names.len(), config.num_harmonics)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "retained PSS branch projection allocation failed: {error}"
                ))
            })?;
        // Each node and physical branch is a generated site's rows or one
        // retained waveform, found in order; the first without either ends
        // the walk, as it ends the projection.
        enum Source<'a> {
            Site(&'a [Complex64]),
            Waveform(usize),
        }
        let mut sources = Vec::new();
        let mut waveforms: Vec<&[Value]> = Vec::new();
        let mut missing = None;
        'targets: for (kind, target_names, source_names, retained) in [
            ("node", node_names, &result.node_names, &result.waveforms),
            (
                "branch",
                physical_branch_names,
                &result.branch_names,
                &result.branch_waveforms,
            ),
        ] {
            let source_indices: std::collections::HashMap<_, _> = source_names
                .iter()
                .enumerate()
                .map(|(index, name)| (name.to_ascii_uppercase(), index))
                .collect();
            for target_name in target_names {
                if let Some((_, site)) = sites
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(target_name))
                {
                    sources.push(Source::Site(site));
                    continue;
                }
                let Some(&source_index) = source_indices.get(&target_name.to_ascii_uppercase())
                else {
                    missing = Some(SimulationError::Circuit(format!(
                        "periodic operating point has no waveform for dependent-circuit {kind} '{target_name}'"
                    )));
                    break 'targets;
                };
                sources.push(Source::Waveform(waveforms.len()));
                waveforms.push(&retained[source_index].values);
            }
        }
        let physical_waveforms = waveforms.len();
        let forward_currents = if missing.is_none() && !delayed_bjts.is_empty() {
            Self::orbit_forward_currents(&delayed_bjts, node_names, result, abort)?
        } else {
            Vec::new()
        };
        waveforms.extend(forward_currents.iter().map(Vec::as_slice));
        // Integrate the retained samples directly: resampling can miss an
        // entire narrow source pulse on the dependent collocation grid. Every
        // waveform shares the orbit's grid, so they are integrated together.
        let components = self.hb_orbit_components(
            &result.time,
            &waveforms,
            analysis.period,
            result.frequency,
            config.num_harmonics,
            abort,
        )?;
        for (source, spectrum) in sources.into_iter().zip(
            state
                .x
                .iter_mut()
                .chain(&mut state.mna_branch_currents[..physical_count]),
        ) {
            match source {
                Source::Site(site) => {
                    for (coefficient, &value) in spectrum.iter_mut().zip(site) {
                        *coefficient = value;
                    }
                }
                Source::Waveform(index) => {
                    let components = components[index]
                        .as_ref()
                        .map_err(|error| projection_error(error.clone()))?;
                    fill_orbit_spectrum(spectrum, components);
                }
            }
        }
        if let Some(missing) = missing {
            return Err(missing);
        }
        let rate_start = physical_count + integral_names.len();
        let transport_start = rate_start + rate_names.len();
        for (components, spectrum) in components[physical_waveforms..]
            .iter()
            .zip(&mut state.mna_branch_currents[transport_start..])
        {
            fill_orbit_spectrum(
                spectrum,
                components
                    .as_ref()
                    .map_err(|error| projection_error(error.clone()))?,
            );
        }
        if !integral_names.is_empty() {
            let initial_integrals = integral_names
                .iter()
                .map(|name| {
                    operating_point
                        .shooting_state_basis()
                        .iter()
                        .position(|candidate| candidate == name)
                        .and_then(|index| operating_point.shooting_state().get(index).copied())
                        .ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "retained PSS state omits integral coordinate '{name}'"
                            ))
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut integrals = self.hb_replay_integral_samples(
                circuit,
                &initial_integrals,
                &result.time,
                result
                    .node_names
                    .iter()
                    .zip(&result.waveforms)
                    .map(|(name, waveform)| (name.as_str(), waveform.values.as_slice())),
                result
                    .branch_names
                    .iter()
                    .zip(&result.branch_waveforms)
                    .map(|(name, waveform)| (name.as_str(), waveform.values.as_slice())),
                abort,
            )?;
            let turn_rates = phases
                .iter()
                .map(|phase| {
                    take_turns(
                        &mut integrals[phase.coordinate],
                        &result.time,
                        analysis.period,
                    )
                })
                .collect::<Vec<_>>();
            let integrals = integrals.iter().map(Vec::as_slice).collect::<Vec<_>>();
            let components = self.hb_orbit_components(
                &result.time,
                &integrals,
                analysis.period,
                result.frequency,
                config.num_harmonics,
                abort,
            )?;
            for (components, spectrum) in components
                .into_iter()
                .zip(&mut state.mna_branch_currents[physical_count..])
            {
                fill_orbit_spectrum(spectrum, &components.map_err(projection_error)?);
            }
            let inputs = transport_start - phases.len();
            for (index, (phase, rate)) in phases.iter().zip(turn_rates).enumerate() {
                state.mna_branch_currents[inputs + index] = phase_input_spectrum(
                    &state.mna_branch_currents[physical_count + phase.coordinate],
                    rate,
                    result.frequency,
                );
            }
        }
        for (index, capacitor) in circuit
            .capacitors
            .value_expressions
            .iter()
            .enumerate()
            .filter(|(_, expression)| expression.is_some())
            .map(|(index, _)| index)
            .enumerate()
        {
            let stamp = &circuit.capacitors.stamps[capacitor];
            for harmonic in 0..=config.num_harmonics {
                let voltage = |node: usize| {
                    node.checked_sub(1)
                        .map_or(Complex64::ZERO, |node| state.x[node][harmonic])
                };
                state.mna_branch_currents[rate_start + index][harmonic] =
                    Complex64::new(0.0, std::f64::consts::TAU * harmonic as Value)
                        * (voltage(stamp.pp.row) - voltage(stamp.nn.row));
            }
        }
        let mut mos_rate = transport_start + transport_names.len() + response_names.len();
        for device in &circuit.mosfets.devices {
            if device.uses_legacy_bsim() {
                continue;
            }
            for negative in [device.node_source, device.node_drain, device.node_bulk] {
                for harmonic in 0..=config.num_harmonics {
                    let voltage = |node: usize| {
                        node.checked_sub(1)
                            .map_or(Complex64::ZERO, |node| state.x[node][harmonic])
                    };
                    let omega = std::f64::consts::TAU * result.frequency * harmonic as Value;
                    state.mna_branch_currents[mos_rate][harmonic] = Complex64::new(
                        0.0,
                        omega * crate::device::Mosfet::PERIODIC_RATE_TIME_SCALE,
                    ) * (voltage(device.node_gate)
                        - voltage(negative));
                }
                mos_rate += 1;
            }
        }
        state.iteration = analysis.iterations.max(1);
        state.total_iterations = analysis.iterations;
        state.residual_norm = analysis.final_residual;
        state.converged = true;
        Ok(state)
    }

    /// The undelayed forward transport current of each of `bjts` at every
    /// time of a retained orbit. Harmonic balance has it as an unknown; the
    /// orbit has the node voltages that give it.
    fn orbit_forward_currents(
        bjts: &[&crate::device::Bjt],
        node_names: &[String],
        orbit: &crate::analysis::pss::PssResult,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Value>>, SimulationError> {
        let indices: std::collections::HashMap<_, _> = orbit
            .node_names
            .iter()
            .zip(&orbit.waveforms)
            .map(|(name, waveform)| (name.to_ascii_uppercase(), waveform.values.as_slice()))
            .collect();
        let nodes = node_names
            .iter()
            .map(|name| indices.get(&name.to_ascii_uppercase()).copied())
            .collect::<Vec<_>>();
        let mut currents = vec![Vec::with_capacity(orbit.time.len()); bjts.len()];
        let mut solution = vec![0.0; nodes.len()];
        for time in 0..orbit.time.len() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for (voltage, waveform) in solution.iter_mut().zip(&nodes) {
                *voltage = waveform.map_or(0.0, |values| values[time]);
            }
            for (bjt, currents) in bjts.iter().zip(&mut currents) {
                let internal = bjt.mna_internal_state_at_solution(&solution);
                let forward = bjt
                    .legacy_forward_transport_branch(&internal)
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "BJT '{}' has no forward transport current to delay",
                            bjt.name
                        ))
                    })?;
                currents.push(forward.current);
            }
        }
        Ok(currents)
    }

    /// The Fourier components of retained orbit waveforms sampled on the
    /// orbit's own grid `time`, at harmonics `0..=harmonics` of `frequency`,
    /// spread over the run's worker pool where it has one.
    fn hb_orbit_components(
        &self,
        time: &[Value],
        waveforms: &[&[Value]],
        period: Value,
        frequency: Value,
        harmonics: usize,
        abort: &dyn AbortSignal,
    ) -> Result<crate::analysis::fourier::SharedGridComponents, SimulationError> {
        let integrate = || {
            crate::analysis::fourier::shared_grid_components(
                time, waveforms, period, frequency, harmonics, abort,
            )
        };
        #[cfg(feature = "parallel")]
        return self.install_parallel(integrate);
        #[cfg(not(feature = "parallel"))]
        Ok(integrate())
    }

    /// Run Harmonic Balance analysis
    ///
    /// This is the main entry point for HB simulation. It builds the circuit,
    /// extracts admittance matrices, and solves for spectral coefficients.
    ///
    /// # Arguments
    /// * `netlist` - The circuit netlist
    /// * `config` - HB analysis configuration
    ///
    /// # Returns
    /// * `Ok(HbAnalysisResult)` - Successful analysis with spectral voltages
    /// * `Err(SimulationError)` - Analysis failed
    ///
    /// # Example
    /// ```ignore
    /// use rspice_core::{Engine, Netlist};
    /// use rspice_core::analysis::HbConfig;
    ///
    /// let netlist = Netlist::parse("...")?;
    /// let engine = Engine::default();
    /// let config = HbConfig::new(1e9).with_harmonics(9);
    /// let result = engine.run_hb(&netlist, config)?;
    /// ```
    pub fn run_hb(
        &self,
        netlist: &Netlist,
        config: HbConfig,
    ) -> Result<HbAnalysisResult, SimulationError> {
        self.run_hb_with_abort(netlist, config, &NoAbort)
    }

    /// Run harmonic balance with cooperative cancellation.
    pub fn run_hb_with_abort(
        &self,
        netlist: &Netlist,
        config: HbConfig,
        abort: &dyn AbortSignal,
    ) -> Result<HbAnalysisResult, SimulationError> {
        self.run_hb_with_initial_dc_seed(netlist, config, None, abort)
    }

    /// Run HB from the exact configured operating point. Default and TAHB=2
    /// use its full DC node/branch spectrum; TAHB=1 integrates from this state
    /// before transforming the startup trajectory. TAHB=0 requires the ordinary
    /// unseeded entry point because it explicitly requests a zero spectrum.
    pub fn run_hb_with_dc_seed_and_abort(
        &self,
        netlist: &Netlist,
        config: HbConfig,
        dc_seed: &super::PeriodicDcOperatingPointSeed,
        abort: &dyn AbortSignal,
    ) -> Result<HbAnalysisResult, SimulationError> {
        self.run_hb_with_initial_dc_seed(netlist, config, Some(dc_seed), abort)
    }

    fn run_hb_with_initial_dc_seed(
        &self,
        netlist: &Netlist,
        config: HbConfig,
        dc_seed: Option<&super::PeriodicDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<HbAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        let config = engine.hb_config_for_netlist(netlist, config)?;
        engine.hb_validate_config(&config)?;
        let producer_identity =
            HbOperatingPointIdentity::capture(netlist, &engine.config, &config)?;

        // Build circuit using SoA architecture
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Hb)?;
        if producer_identity != HbOperatingPointIdentity::capture(netlist, &engine.config, &config)?
        {
            return Err(SimulationError::Circuit(
                "HB semantic producer inputs changed while the circuit was being elaborated"
                    .to_owned(),
            ));
        }
        engine.run_hb_with_prebuilt_circuit_abort(
            netlist,
            circuit,
            config,
            Some(producer_identity),
            dc_seed,
            abort,
        )
    }

    /// Share resolved voltage-tolerance semantics with every periodic consumer
    /// that constructs an HB carrier (PAC/PXF/PSP/PNoise included).
    fn new_hb_solver(
        &self,
        config: HbConfig,
        num_nodes: usize,
    ) -> Result<HbSolver, SimulationError> {
        HbSolver::try_new(config, num_nodes)
            .and_then(|solver| solver.with_voltage_abstol(self.voltage_abstol()))
            .map_err(|error| hb_kernel_failure("HB solver construction failed", error))
    }

    /// Apply analysis-local options authored for Xyce's HB packages.
    ///
    /// This deliberately returns a derived `HbConfig` instead of modifying
    /// `Engine::config`: `NONLIN-HB MAXSTEP` is a Newton limit for the HB
    /// nonlinear system and must never leak into DC, transient, or PSS.
    /// Frontends may use this same resolution to authenticate a returned
    /// operating point against the frozen producer's effective options.
    pub fn hb_config_for_netlist(
        &self,
        netlist: &Netlist,
        mut config: HbConfig,
    ) -> Result<HbConfig, SimulationError> {
        self.hb_dc_seed_policy(netlist)?;
        if let Some(maxstep) = netlist.options.nonlin_hb_maxstep {
            if maxstep == 0 {
                return Err(HbError::InvalidConfig(
                    ".OPTIONS NONLIN-HB MAXSTEP must be at least 1".to_string(),
                )
                .into());
            }
            config.max_iterations = maxstep;
        }
        Ok(config)
    }

    fn hb_initial_state_strategy(&self, netlist: &Netlist) -> HbInitialStateStrategy {
        let Some(mode) = netlist.options.hb_time_domain_mode else {
            // Xyce's HB constructs with taHB_(1) (N_ANP_HB.C:134), so an
            // omitted TAHB selects a transient start under the Xyce policy.
            return if self.config.resolved_numerical_policy().periodic
                == crate::config::PeriodicPolicy::Xyce
            {
                HbInitialStateStrategy::TransientAssisted
            } else {
                HbInitialStateStrategy::DefaultDcSeed
            };
        };
        match mode.xyce_value() {
            0 => HbInitialStateStrategy::Direct,
            1 => HbInitialStateStrategy::TransientAssisted,
            2 => HbInitialStateStrategy::DcOperatingPoint,
            _ => unreachable!("typed Xyce TAHB mode has no accepted integer spelling"),
        }
    }

    fn hb_dc_seed_policy(&self, netlist: &Netlist) -> Result<HbDcSeedPolicy, SimulationError> {
        Ok(match self.hb_initial_state_strategy(netlist) {
            HbInitialStateStrategy::DefaultDcSeed => HbDcSeedPolicy::Enabled,
            HbInitialStateStrategy::Direct
            | HbInitialStateStrategy::TransientAssisted
            | HbInitialStateStrategy::DcOperatingPoint => HbDcSeedPolicy::Disabled,
        })
    }

    fn hb_seed_dc_operating_point(
        &self,
        netlist: &Netlist,
        state: &mut HbSolverState,
        node_names: &[String],
        branch_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let dc = self
            .run_dc_op_with_abort(netlist, abort)
            .map_err(|error| match error {
                SimulationError::Aborted => SimulationError::Aborted,
                other => SimulationError::Circuit(format!(
                    "TAHB=2 DC operating-point initial-state construction failed: {other}"
                )),
            })?;
        for (node_index, node_name) in node_names.iter().enumerate() {
            let source_index = dc
                .node_names
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(node_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "TAHB=2 DC operating point has no value for HB node '{node_name}'"
                    ))
                })?;
            let value = dc.node_voltages.get(source_index).copied().ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "TAHB=2 DC operating point lost the value for HB node '{node_name}'"
                ))
            })?;
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "TAHB=2 DC operating point produced a non-finite value for HB node '{node_name}'"
                )));
            }
            state.x[node_index][0] = Complex64::new(value, 0.0);
        }
        for (branch_index, branch_name) in branch_names.iter().enumerate() {
            let source_index = dc
                .branch_names
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(branch_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "TAHB=2 cannot represent periodic branch '{branch_name}' from the retained DC operating point"
                    ))
                })?;
            let value = dc
                .branch_currents
                .get(source_index)
                .copied()
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "TAHB=2 DC operating point lost periodic branch '{branch_name}'"
                    ))
                })?;
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "TAHB=2 DC operating point produced a non-finite current for periodic branch '{branch_name}'"
                )));
            }
            state.mna_branch_currents[branch_index][0] = Complex64::new(value, 0.0);
        }
        Ok(())
    }

    fn hb_apply_bound_dc_seed(
        seed: &super::PeriodicDcOperatingPointSeed,
        state: &mut HbSolverState,
        nodes: &[String],
        branches: &[String],
        canonical_branches: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let (voltages, currents) = seed.solution().split_at(seed.node_names().len());
        for (names, available, values, rows, canonical_count) in [
            (
                nodes,
                seed.node_names(),
                voltages,
                &mut state.x,
                nodes.len(),
            ),
            (
                branches,
                seed.branch_names(),
                currents,
                &mut state.mna_branch_currents,
                canonical_branches,
            ),
        ] {
            for (row, name) in names.iter().enumerate() {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let Some(index) = available
                    .iter()
                    .position(|candidate| candidate.eq_ignore_ascii_case(name))
                else {
                    if row >= canonical_count {
                        // Distributed-network auxiliary coordinates have no DC
                        // MNA counterpart and begin with an explicit zero guess.
                        continue;
                    }
                    return Err(SimulationError::Circuit(format!(
                        "HB DC seed has no coordinate '{name}'"
                    )));
                };
                rows[row][0] = Complex64::new(values[index], 0.0);
            }
        }
        Ok(())
    }

    fn hb_interpolate_transient_value(
        times: &[Value],
        values: &[Value],
        time: Value,
        context: &str,
    ) -> Result<Value, SimulationError> {
        if times.len() < 2 || values.len() != times.len() {
            return Err(SimulationError::Circuit(format!(
                "{context} has {} values on a {}-point transient grid",
                values.len(),
                times.len()
            )));
        }
        if !time.is_finite()
            || times
                .windows(2)
                .any(|pair| !pair[0].is_finite() || pair[0] >= pair[1])
            || !times.last().copied().unwrap_or(Value::NAN).is_finite()
        {
            return Err(SimulationError::Circuit(format!(
                "{context} has an invalid interpolation grid"
            )));
        }
        match times.binary_search_by(|candidate| candidate.total_cmp(&time)) {
            Ok(index) => Ok(values[index]),
            Err(0) => Err(SimulationError::Circuit(format!(
                "{context} does not cover requested time {time:.16e} s"
            ))),
            Err(index) if index >= times.len() => Err(SimulationError::Circuit(format!(
                "{context} does not cover requested time {time:.16e} s"
            ))),
            Err(index) => {
                let t0 = times[index - 1];
                let t1 = times[index];
                let fraction = (time - t0) / (t1 - t0);
                let value = values[index - 1] + fraction * (values[index] - values[index - 1]);
                if value.is_finite() {
                    Ok(value)
                } else {
                    Err(SimulationError::Circuit(format!(
                        "{context} interpolation produced a non-finite value"
                    )))
                }
            }
        }
    }

    // A private run must never replay a model's external effects, including
    // file functions that can run during initialization.
    fn hb_can_try_private_seed(circuit: &CircuitData) -> bool {
        #[cfg(feature = "veriloga")]
        if circuit
            .veriloga_devices()
            .iter()
            .any(|device| device.has_analog_files())
        {
            return false;
        }
        !circuit.has_point_analog_tasks()
    }

    fn hb_seed_transient_assisted(
        &self,
        netlist: &Netlist,
        config: &HbConfig,
        state: &mut HbSolverState,
        node_names: &[String],
        branch_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<TransientAssistedSeed, SimulationError> {
        // A speculative period is private to the solver. Keep cancellation,
        // but do not publish transient samples, reset the caller's metrics,
        // deliver output, or let a model finish the outer analysis.
        struct Cancellation<'a>(&'a dyn AbortSignal);
        impl AbortSignal for Cancellation<'_> {
            fn is_aborted(&self) -> bool {
                self.0.is_aborted()
            }
            fn abort_reason(&self) -> crate::abort_signal::AbortReason {
                self.0.abort_reason()
            }
        }
        let cancellation = Cancellation(abort);
        let private = crate::abort_signal::ModelRunSignal::new(&cancellation);
        let mut settings = self.config.clone();
        settings.hdl.output = None;
        settings.hdl.run_files = None;
        let mut seed_engine = Self::new_with_resolved_config(settings);
        seed_engine.integrals_in_expressions = self.integrals_in_expressions;
        seed_engine.hb_seed_transient_assisted_with_dc_seed(
            netlist,
            config,
            state,
            node_names,
            branch_names,
            None,
            None,
            &private,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "numerical API keeps independent circuit, spectral, and resource inputs explicit"
    )]
    fn hb_seed_transient_assisted_with_dc_seed(
        &self,
        netlist: &Netlist,
        config: &HbConfig,
        state: &mut HbSolverState,
        node_names: &[String],
        branch_names: &[String],
        dc_seed: Option<&super::PeriodicDcOperatingPointSeed>,
        transient: Option<switching::FirstToneTransient>,
        abort: &dyn AbortSignal,
    ) -> Result<TransientAssistedSeed, SimulationError> {
        let collocation_points = config
            .checked_fft_size()
            .map_err(|error| HbError::InvalidConfig(error.to_string()))?;
        // The switch check before the solve runs this same transient and
        // hands it over, so a run with a switch pays for it once.
        let (transient, mut integrals) = match transient {
            Some(run) => run,
            None => self.hb_first_tone_transient(
                netlist,
                config,
                dc_seed,
                Some(collocation_points),
                abort,
            )?,
        };
        let transient_period = config
            .tones
            .first()
            .map(|tone| tone.frequency)
            .unwrap_or(config.fundamental_freq)
            .recip();
        let physical_count = branch_names
            .len()
            .checked_sub(integrals.names.len())
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "TAHB=1 integral coordinates are missing from the HB basis".into(),
                )
            })?;
        if branch_names[physical_count..] != integrals.names {
            return Err(SimulationError::Circuit(
                "TAHB=1 integral basis does not match the transient".into(),
            ));
        }
        // Xyce seeds every periodic unknown from its transient solution
        // vector, where a lossless line carries its port currents as internal
        // variables (N_DEV_TRA.C:153, :352). The retained transient keeps the
        // circuit's own branch currents only, so a periodic branch it lacks
        // leaves this start unrepresentable before the state is touched.
        if let Some(branch) = branch_names[..physical_count].iter().find(|name| {
            !transient
                .branch_names
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(name))
        }) {
            return Ok(TransientAssistedSeed::Unrepresentable(branch.clone()));
        }
        let mut fft = HbFft::try_with_size(config.num_harmonics, collocation_points)
            .map_err(hb_grid_failure)?;
        let hb_period = config.fundamental_freq.recip();
        let sample_times = (0..collocation_points)
            .map(|sample| {
                (hb_period * (sample as Value / collocation_points as Value))
                    .rem_euclid(transient_period)
            })
            .collect::<Vec<_>>();

        for (node_index, node_name) in node_names.iter().enumerate() {
            let source_index = transient
                .node_names
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(node_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "TAHB=1 transient has no retained waveform for HB node '{node_name}'"
                    ))
                })?;
            let waveform = transient.voltages.get(source_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "TAHB=1 transient lost the waveform for HB node '{node_name}'"
                ))
            })?;
            let samples = sample_times
                .iter()
                .map(|time| {
                    Self::hb_interpolate_transient_value(
                        &transient.time,
                        waveform,
                        *time,
                        &format!("TAHB=1 node '{node_name}'"),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            state.x[node_index] = fft.to_frequency_domain(&samples);
        }
        for (branch_index, branch_name) in branch_names[..physical_count].iter().enumerate() {
            let source_index = transient
                .branch_names
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(branch_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "TAHB=1 cannot represent periodic branch '{branch_name}' from the retained transient state"
                    ))
                })?;
            let waveform = transient.branch_currents.get(source_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "TAHB=1 transient lost periodic branch '{branch_name}'"
                ))
            })?;
            let samples = sample_times
                .iter()
                .map(|time| {
                    Self::hb_interpolate_transient_value(
                        &transient.time,
                        waveform,
                        *time,
                        &format!("TAHB=1 branch '{branch_name}'"),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            state.mna_branch_currents[branch_index] = fft.to_frequency_domain(&samples);
        }
        // The solve fixes each phase's turns from the inputs this start shows.
        for &phase in &integrals.phases {
            take_turns(
                &mut integrals.values[phase],
                &transient.time,
                transient_period,
            );
        }
        for (index, (name, values)) in integrals.names.iter().zip(&integrals.values).enumerate() {
            let samples = sample_times
                .iter()
                .map(|time| {
                    Self::hb_interpolate_transient_value(
                        &transient.time,
                        values,
                        *time,
                        &format!("TAHB=1 integral '{name}'"),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            state.mna_branch_currents[physical_count + index] = fft.to_frequency_domain(&samples);
        }
        Ok(TransientAssistedSeed::Seeded)
    }

    fn hb_validate_config(&self, config: &HbConfig) -> Result<(), SimulationError> {
        config
            .validate()
            .map_err(|error| HbError::InvalidConfig(error.to_string()))?;
        config
            .checked_fft_size()
            .map_err(|error| HbError::InvalidConfig(error.to_string()))?;
        config.num_harmonics.checked_add(1).ok_or_else(|| {
            HbError::InvalidConfig("num_harmonics exceeds the addressable spectrum".to_owned())
        })?;
        Ok(())
    }

    /// The unknowns a harmonic balance of `circuit` solves for at each
    /// frequency: its nodes and its branches, those a periodic solve adds
    /// among them.
    pub fn harmonic_balance_unknowns(circuit: &CircuitData) -> Result<usize, SimulationError> {
        let periodic_branches = circuit
            .num_branches()
            .checked_add(Self::hb_periodic_extra_branch_count(circuit)?)
            .and_then(|count| count.checked_add(circuit.behavioral_sources.integral_count()))
            .and_then(|count| count.checked_add(circuit.capacitors.periodic_auxiliary_count()))
            .and_then(|count| count.checked_add(Self::hb_device_auxiliary_count(circuit)))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "HB canonical and distributed-network branch count overflows this platform"
                        .to_string(),
                )
            })?;
        circuit
            .num_nodes()
            .checked_add(periodic_branches)
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "HB node and canonical branch count overflows this platform".to_string(),
                )
            })
    }

    /// Solve an already elaborated circuit. HB-specific clients use this
    /// boundary when they must authenticate a source transformation before
    /// the periodic solve; ordinary callers always enter through
    /// [`Self::run_hb_with_abort`].
    fn run_hb_with_prebuilt_circuit_abort(
        &self,
        netlist: &Netlist,
        circuit: CircuitData,
        config: HbConfig,
        producer_inputs: Option<HbOperatingPointProducerInputs>,
        dc_seed: Option<&super::PeriodicDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<HbAnalysisResult, SimulationError> {
        // Get node count (excluding ground)
        let num_nodes = circuit.num_nodes();
        if num_nodes == 0 {
            return Err(SimulationError::Circuit("Circuit has no nodes".to_string()));
        }

        Self::ensure_bjt_phase_causality(&circuit, abort)?;
        // No reactive-element gate: junction devices carry their own charge
        // storage, and HB on a resistive nonlinear circuit is legitimate
        // distortion analysis (every harmonic system is solvable regardless).
        if let Some(summary) =
            periodic_capability::summarize(&periodic_capability::hb_residual_gaps(&circuit))
        {
            return Err(HbError::UnsupportedNonlinearDevices(summary).into());
        }
        let has_supported_nonlinear =
            periodic_capability::has_exact_periodic_nonlinear_devices(&circuit);
        #[cfg(feature = "veriloga")]
        let has_supported_nonlinear = has_supported_nonlinear || circuit.has_mixed_signal_hosts();
        if let Some(summary) =
            periodic_capability::summarize(&periodic_capability::hb_descriptor_gaps(&circuit))
        {
            return Err(SimulationError::unsupported_capability(
                "analysis.hb.periodic_mna",
                format!("exact HB MNA is unavailable because the circuit contains {summary}"),
            ));
        }
        let mna_unknowns = Self::harmonic_balance_unknowns(&circuit)?;
        let one_sided_scalar_coordinates = config
            .num_harmonics
            .checked_mul(2)
            .and_then(|count| count.checked_add(1))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "HB realified spectral coordinate count overflows this platform".to_string(),
                )
            })?;
        let matrix_unknowns = mna_unknowns
            .checked_mul(one_sided_scalar_coordinates)
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "HB realified MNA dimension overflows this platform".to_string(),
                )
            })?;
        self.ensure_matrix_unknowns(matrix_unknowns)?;
        let retained_complex_values = config
            .num_harmonics
            .checked_add(1)
            .and_then(|harmonics| harmonics.checked_mul(mna_unknowns))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "HB retained complex-value count overflows this platform".to_string(),
                )
            })?;
        let retained_scalar_values = retained_complex_values.checked_mul(2).ok_or_else(|| {
            SimulationError::Circuit(
                "HB retained scalar-value count overflows this platform".to_string(),
            )
        })?;
        self.ensure_result_values(retained_scalar_values)?;
        let initial_state_strategy = self.hb_initial_state_strategy(netlist);
        if dc_seed.is_some() && initial_state_strategy == HbInitialStateStrategy::Direct {
            return Err(HbError::InvalidConfig(
                "TAHB=0 direct initialization cannot consume a DC seed".into(),
            )
            .into());
        }
        let bound_seed = dc_seed.map(|seed| seed.for_circuit(&circuit)).transpose()?;
        let dc_seed = bound_seed.as_deref();
        // The kernel's internal DC construction must not replace a bound OP.
        let dc_seed_policy = if dc_seed.is_some() {
            HbDcSeedPolicy::Disabled
        } else {
            self.hb_dc_seed_policy(netlist)?
        };
        let drive_tones = Self::hb_collect_drive_tones(&config)?;
        Self::hb_validate_multi_tone_sources(&circuit, &config, &drive_tones)?;
        Self::hb_validate_drive_tone_sources(
            &circuit,
            &config,
            &drive_tones,
            self.config.spice_dialect,
        )?;

        // Each switch whose law changes state is followed through one period
        // of transient from the operating point; one whose law carries a
        // state runs in the state it holds. A transient-assisted start
        // transforms the same transient.
        let tahb_points = (initial_state_strategy == HbInitialStateStrategy::TransientAssisted)
            .then(|| config.checked_fft_size())
            .transpose()
            .map_err(|error| HbError::InvalidConfig(error.to_string()))?;
        let switch_period =
            self.hb_switch_period(netlist, &circuit, &config, dc_seed, tahb_points, abort)?;
        Self::hb_refuse_toggling_switches(
            netlist,
            &circuit,
            &config,
            switch_period.as_ref(),
            crate::identity::AnalysisKind::HarmonicBalance,
        )?;
        let held_switches =
            Self::hb_held_switches(netlist, &circuit, &config, switch_period.as_ref())?;
        let mut tahb_transient = switch_period.and_then(|period| period.transient);

        // Create solver
        let mut solver = self.new_hb_solver(config.clone(), num_nodes)?;

        // Set node names from circuit's node map
        let node_names = self.hb_build_node_names(&circuit, num_nodes);
        solver.set_node_names(node_names.clone());

        // Stamp linear circuit elements into HB solver
        self.hb_stamp_resistors(&circuit, &mut solver);
        self.hb_stamp_capacitors(&circuit, &mut solver);
        self.hb_stamp_voltage_sources(&circuit, &mut solver, &config, &drive_tones)?;
        self.hb_stamp_periodic_mna_branches(&circuit, &mut solver)?;
        self.hb_stamp_current_sources(&circuit, &mut solver, &config, &drive_tones)?;
        #[cfg(feature = "veriloga")]
        self.hb_stamp_mixed((netlist, &circuit), &config, dc_seed, &mut solver, abort)?;
        if has_supported_nonlinear {
            self.hb_stamp_supported_nonlinear_devices(
                &circuit,
                &mut solver,
                num_nodes,
                BehavioralBasis::Periodic {
                    autonomous: false,
                    retained: false,
                    abort,
                },
            )?;
        }
        for &(index, held) in &held_switches {
            let switch = &circuit.vswitches[index];
            let (threshold, smooth) = switching::held_law(switch, held);
            solver
                .hold_voltage_switch(&switch.name, threshold, smooth)
                .map_err(hb_kernel_error)?;
        }
        let periodic_branch_names = solver.try_periodic_mna_branch_names().map_err(|error| {
            SimulationError::Circuit(format!(
                "HB initial-state branch metadata construction failed: {error}"
            ))
        })?;

        let branch_count = solver.exact_mna_branches().len();
        let fresh_state = || {
            let mut state = HbSolverState::new(num_nodes, config.num_harmonics);
            state
                .try_prepare_mna_branches(branch_count, config.num_harmonics)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "HB canonical MNA state allocation failed: {error}"
                    ))
                })?;
            Ok::<_, SimulationError>(state)
        };
        let mut state = fresh_state()?;
        let retained_state_values = state.try_total_unknowns().map_err(|error| {
            SimulationError::Circuit(format!("HB state qualification failed: {error}"))
        })?;
        let expected_retained_state_values = mna_unknowns
            .checked_mul(config.num_harmonics + 1)
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "HB retained state dimension exceeds this platform".to_string(),
                )
            })?;
        if retained_state_values != expected_retained_state_values {
            return Err(SimulationError::Circuit(format!(
                "HB retained state contains {retained_state_values} complex coordinates; resource qualification authorized {expected_retained_state_values}"
            )));
        }

        // Construct the authored initial trajectory before Newton. TAHB=2
        // either produces the complete retained node/branch spectrum or fails
        // closed. A transient-assisted start whose transient cannot represent
        // every periodic unknown takes the standard DC start instead, so the
        // Xyce default never refuses a deck the standard start runs; an
        // authored TAHB=1 says so once.
        let default_start =
            initial_state_strategy == HbInitialStateStrategy::DefaultDcSeed && dc_seed.is_none();
        let mut initial_state_strategy = initial_state_strategy;
        let mut dc_seed_policy = dc_seed_policy;
        if initial_state_strategy == HbInitialStateStrategy::TransientAssisted
            && let TransientAssistedSeed::Unrepresentable(branch) = self
                .hb_seed_transient_assisted_with_dc_seed(
                    netlist,
                    &config,
                    &mut state,
                    &node_names,
                    &periodic_branch_names[..solver.capacitor_rate_start()],
                    dc_seed,
                    tahb_transient.take(),
                    abort,
                )?
        {
            if netlist.options.hb_time_domain_mode.is_some() {
                log::warn!(
                    "HB: TAHB=1 cannot seed periodic branch '{branch}' from its transient; \
                     starting from the DC operating point instead"
                );
            }
            initial_state_strategy = HbInitialStateStrategy::DefaultDcSeed;
            if dc_seed.is_none() {
                dc_seed_policy = HbDcSeedPolicy::Enabled;
            }
        }
        match initial_state_strategy {
            HbInitialStateStrategy::TransientAssisted => {}
            _ if dc_seed.is_some() => Self::hb_apply_bound_dc_seed(
                dc_seed.expect("the matched branch has a seed"),
                &mut state,
                &node_names,
                &periodic_branch_names[..solver.physical_branch_count()],
                circuit.num_branches(),
                abort,
            )?,
            HbInitialStateStrategy::DcOperatingPoint => self.hb_seed_dc_operating_point(
                netlist,
                &mut state,
                &node_names,
                &periodic_branch_names[..solver.physical_branch_count()],
                abort,
            )?,
            HbInitialStateStrategy::DefaultDcSeed if has_supported_nonlinear => {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                match self.run_dc_op_with_abort(netlist, abort) {
                    Ok(dc) => {
                        for node in 0..num_nodes {
                            if node < state.x.len() && !state.x[node].is_empty() {
                                let v = dc.node_voltages.get(node + 1).copied().unwrap_or(0.0);
                                state.x[node][0] = Complex64::new(v, 0.0);
                            }
                        }
                    }
                    // A node the operating point holds through GMIN whose
                    // flows do not balance has no DC path for them, in every
                    // analysis: harmonic balance refuses it by name too.
                    Err(err @ SimulationError::Circuit(_))
                        if err.to_string().contains(" has no DC path: ") =>
                    {
                        return Err(err);
                    }
                    Err(err) => {
                        log::warn!(
                            "HB: DC operating point for the harmonic-0 seed failed ({err}); \
                             starting from zero"
                        );
                    }
                }
            }
            // The zero spectrum opens every junction at its first Newton load,
            // as Xyce's TAHB=0 operating-point start raises initJct.
            HbInitialStateStrategy::Direct => state.opening_junction_load = true,
            HbInitialStateStrategy::DefaultDcSeed => {}
        }

        if has_supported_nonlinear {
            let mut solved = self.hb_solve_from_start(
                (netlist, &config),
                &mut solver,
                dc_seed,
                &node_names,
                abort,
                |solver| {
                    solver.solve_newton_with_abort_seed_policy(&mut state, abort, dc_seed_policy)
                },
            )?;
            // At the declared DC bias an idt's initial condition is binding.
            // The periodic drive can have a different mean, leaving the new
            // integrand constraint singular at that bias. Only after the
            // ordinary continuation ladder fails, try one physical period.
            if matches!(
                solved,
                Err(crate::analysis::HbError::ConvergenceFailed { .. })
            ) && default_start
                && config.tones.len() <= 1
                && held_switches.is_empty()
                && solver.has_bias_dependent_integral()
                && Self::hb_can_try_private_seed(&circuit)
            {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let attempted = state.total_iterations;
                drop(state);
                state = fresh_state()?;
                state.total_iterations = attempted;
                let seed = self.hb_seed_transient_assisted(
                    netlist,
                    &config,
                    &mut state,
                    &node_names,
                    &periodic_branch_names[..solver.capacitor_rate_start()],
                    abort,
                );
                if abort.is_aborted() || matches!(seed, Err(SimulationError::Aborted)) {
                    return Err(SimulationError::Aborted);
                }
                // An unavailable seed leaves the original convergence
                // failure intact. Never publish a transient as an HB answer.
                if let Ok(TransientAssistedSeed::Seeded) = seed {
                    initial_state_strategy = HbInitialStateStrategy::TransientAssisted;
                    solved = self.hb_solve_from_start(
                        (netlist, &config),
                        &mut solver,
                        dc_seed,
                        &node_names,
                        abort,
                        |solver| {
                            solver.solve_newton_with_abort_seed_policy(
                                &mut state,
                                abort,
                                HbDcSeedPolicy::Disabled,
                            )
                        },
                    )?;
                }
            }
            // A held switch the solution (or the last iterate of a failed
            // solve) would move out of its state was never in that state.
            if matches!(
                solved,
                Ok(()) | Err(crate::analysis::HbError::ConvergenceFailed { .. })
            ) {
                Self::hb_refuse_unheld_switches(
                    netlist,
                    &circuit,
                    &state,
                    &config,
                    &held_switches,
                )?;
            }
            solved.map_err(|e| match e {
                crate::analysis::HbError::ConvergenceFailed { iterations, .. } => {
                    let mut account = hb_convergence_account(initial_state_strategy);
                    if default_start
                        && initial_state_strategy == HbInitialStateStrategy::TransientAssisted
                    {
                        account.insert_str(0, "After the DC operating point start failed, ");
                    }
                    SimulationError::ConvergenceFailed(state.total_iterations.max(iterations))
                        .with_convergence_context(&account)
                }
                crate::analysis::HbError::SwitchesToggle {
                    switches,
                    sample_points,
                    ..
                } => switching::switching_refusal_error(
                    &switches,
                    crate::analysis::harmonic_balance::SwitchingReason::Sampled { sample_points },
                    &config,
                    switching::authored_harmonics(netlist, &config),
                    crate::identity::AnalysisKind::HarmonicBalance,
                ),
                other => hb_kernel_failure("HB nonlinear solve failed", other),
            })?;
        } else {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            // Solve linear HB system
            self.hb_solve_from_start(
                (netlist, &config),
                &mut solver,
                dc_seed,
                &node_names,
                abort,
                |solver| solver.solve_linear(&mut state),
            )?
            .map_err(|error| match error {
                crate::analysis::HbError::ConvergenceFailed {
                    iterations,
                    residual,
                } => HbError::ConvergenceFailed {
                    iterations,
                    residual,
                }
                .into(),
                crate::analysis::HbError::SingularMatrix => circuit
                    .translated_transfer_on(
                        (0..=config.num_harmonics)
                            .map(|harmonic| harmonic as f64 * config.fundamental_freq),
                        "harmonic-balance",
                    )
                    .map_or_else(|| HbError::SingularMatrix.into(), SimulationError::Circuit),
                other => hb_kernel_failure("HB linear solve failed", other),
            })?;
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
        }

        // Build result
        let mut result = solver.build_result(&state).map_err(|error| {
            SimulationError::Circuit(format!("HB result construction failed: {error}"))
        })?;
        let device_currents = self.hb_device_current_spectra(
            &circuit,
            &mut solver,
            &state,
            &result,
            &config,
            &drive_tones,
            abort,
        )?;
        self.hb_attach_periodic_state(&circuit, &mut result, &device_currents)?;

        let physical_branches = solver.physical_branch_count();
        let integral_spectra = periodic_branch_names[physical_branches..]
            .iter()
            .zip(&state.mna_branch_currents[physical_branches..])
            .map(|(name, coefficients)| HbIntegralSpectrum {
                name: name.clone(),
                coefficients: coefficients.clone(),
            })
            .collect::<Vec<_>>();
        let mna_branch_names = periodic_branch_names[..physical_branches].to_vec();
        let mna_branch_spectral_state = state.mna_branch_currents[..physical_branches].to_vec();
        let identity = if let Some(producer) = producer_inputs {
            if producer != HbOperatingPointIdentity::capture(netlist, &self.config, &config)? {
                return Err(SimulationError::Circuit(
                    "HB semantic producer inputs changed during the periodic solve".to_owned(),
                ));
            }
            RetainedIdentity::Produced(producer)
        } else {
            RetainedIdentity::Absent
        };
        let operating_point = HbOperatingPoint::from_retained_parts(
            config.clone(),
            result.node_names.clone(),
            state.x.clone(),
            mna_branch_names,
            mna_branch_spectral_state,
            integral_spectra,
            state.total_iterations.max(state.iteration),
            state.residual_norm,
            identity,
        )?;
        Ok(HbAnalysisResult {
            result,
            device_currents,
            fundamental_freq: config.fundamental_freq,
            num_harmonics: config.num_harmonics,
            converged: state.converged,
            operating_point,
        })
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimulationConfig;

    #[test]
    fn dependent_source_basis_preserves_clock_wrappers_and_limits() {
        let engine = Engine::default();
        let config = HbConfig::new(1.0).with_harmonics(8).with_oversample(4);
        for (source, expected) in [
            ("I1 0 out DC 0 AC 1 SIN(0 1 10)", 10),
            ("V1 out 0 PULSE(0 1 0 1m 1m 48m 100m)", 10),
            ("V1 out 0 SIN(0 0.1 11) portnum 1 z0 50 pwr=50u freq=13", 13),
            ("I1 0 out SIN(0 0 1e100)", 8),
            ("V1 out 0 PULSE(1 1 0 0 0 0 1e-100)", 8),
        ] {
            let deck =
                Netlist::parse(&format!("Carrier basis\n{source}\nR1 out 0 1\n.end\n")).unwrap();
            let circuit = engine.build_circuit(&deck).unwrap();
            let selected = engine
                .hb_config_for_dependent_sources(&circuit, config.clone(), Some(16), &NoAbort)
                .unwrap();
            assert_eq!(selected.num_harmonics, expected, "{source}");
            engine
                .run_pnoise(&deck, 1.0, &[0.25], "out", None, None, 0)
                .unwrap();
        }

        let deck =
            Netlist::parse("Carrier limits\nI1 0 out SIN(0 1 200)\nR1 out 0 1\n.end\n").unwrap();
        let circuit = engine.build_circuit(&deck).unwrap();
        let error = engine
            .hb_config_for_dependent_sources(&circuit, config.clone(), Some(128), &NoAbort)
            .unwrap_err();
        assert!(error.to_string().contains("sampling capacity 128"));
        let abort = crate::abort_signal::CountingAbort::new(0);
        assert!(matches!(
            engine.hb_config_for_dependent_sources(&circuit, config.clone(), None, &abort,),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.count(), 1);
        for frequency in [10.25, 1e100] {
            let source = SourceSpec::Sin {
                offset: 0.0,
                amplitude: 1.0,
                frequency,
                delay: 0.0,
                damping: 0.0,
                phase: 0.0,
                cycles: None,
                timing_rule: crate::netlist::SinTimingRule::Dialect,
            };
            let mut circuit = engine.build_circuit(&deck).unwrap();
            circuit.current_sources.source_specs[0] = Some(source);
            assert!(
                engine
                    .hb_config_for_dependent_sources(&circuit, config.clone(), None, &NoAbort,)
                    .is_err()
            );
        }
    }

    #[test]
    fn retained_pss_projection_preserves_phase_at_extreme_periods() {
        let engine = Engine::new(SimulationConfig::default());
        for frequency in [1e-308, 1e3, 1e18] {
            let capacitance = 1.0 / (std::f64::consts::TAU * 1e3 * frequency);
            let netlist = Netlist::parse(&format!(
                "PSS projection phase\nB1 in 0 V=sin(2*pi*{frequency:e}*time+0.37)\nR1 in out 1k\nC1 out 0 {capacitance:e}\n.end\n"
            )).unwrap();
            let point = engine
                .run_pss_operating_point_with_abort(
                    &netlist,
                    crate::analysis::PssConfig::new(frequency)
                        .with_points_per_period(300)
                        .with_tstab_periods(0),
                    &NoAbort,
                )
                .unwrap();
            let state = engine
                .hb_state_from_pss_operating_point(
                    &point,
                    &engine.build_circuit(&netlist).unwrap(),
                    &HbConfig::new(frequency).with_harmonics(3),
                    &["IN".to_owned(), "OUT".to_owned()],
                    &point.analysis().result.branch_names,
                    &NoAbort,
                )
                .unwrap();
            let expected = Complex64::new(0.5 * 0.37_f64.sin(), -0.5 * 0.37_f64.cos());
            assert!(
                (state.x[0][1] - expected).norm() < 3e-5,
                "{frequency:e}: {:?}",
                state.x[0][1]
            );
        }
    }

    #[test]
    fn retained_pss_projection_keeps_narrow_source_area_across_collocation_sizes() {
        let engine = Engine::default();
        let netlist = Netlist::parse("PSS pulse projection\nV1 in 0 PULSE(0 1 400p 10p 10p 100p 1u)\nR1 in out 1k\nC1 out 0 159.154943091895p\n.end\n").unwrap();
        let point = engine
            .run_pss_operating_point_with_abort(
                &netlist,
                crate::analysis::PssConfig::new(1e6).with_tstab_periods(0),
                &NoAbort,
            )
            .unwrap();
        let names = vec!["IN".to_owned(), "OUT".to_owned()];
        let sinc = |x: Value| if x == 0.0 { 1.0 } else { x.sin() / x };
        for collocation in [9, 257] {
            let config = HbConfig::new(1e6)
                .with_harmonics(3)
                .with_collocation_points(collocation);
            let state = engine
                .hb_state_from_pss_operating_point(
                    &point,
                    &engine.build_circuit(&netlist).unwrap(),
                    &config,
                    &names,
                    &point.analysis().result.branch_names,
                    &NoAbort,
                )
                .unwrap();
            for harmonic in 0..=3 {
                let angle = std::f64::consts::PI * harmonic as Value;
                let expected = Complex64::from_polar(
                    1.1e-4 * sinc(angle * 1.1e-4) * sinc(angle * 1e-5),
                    -2.0 * angle * 4.6e-4,
                );
                assert!(
                    (state.x[0][harmonic] - expected).norm() < 1e-10,
                    "N={collocation}, h={harmonic}: {:?} vs {expected:?}",
                    state.x[0][harmonic]
                );
                let output = expected / Complex64::new(1.0, harmonic as Value);
                assert!(
                    (state.x[1][harmonic] - output).norm() < 1e-7,
                    "N={collocation}, h={harmonic}: {:?} vs {output:?}",
                    state.x[1][harmonic]
                );
            }
            assert!(matches!(
                engine.hb_state_from_pss_operating_point(
                    &point,
                    &engine.build_circuit(&netlist).unwrap(),
                    &config,
                    &names,
                    &point.analysis().result.branch_names,
                    &crate::abort_signal::CountingAbort::new(2)
                ),
                Err(SimulationError::Aborted)
            ));
        }
    }

    #[test]
    fn authored_nonlin_hb_budget_changes_only_the_derived_hb_config() {
        let netlist = Netlist::parse(
            "typed HB runtime options\n\
             V1 out 0 1\n\
             R1 out 0 1k\n\
             .options hbint tahb=0\n\
             .options nonlin-hb maxstep=2\n\
             .hb 1k\n\
             .end\n",
        )
        .expect("typed HB deck parses");
        let simulation = SimulationConfig {
            max_iterations: 37,
            ..Default::default()
        };
        let engine = Engine::new(simulation);
        let caller_config = HbConfig::new(1.0e3).with_max_iterations(19);

        let effective = engine
            .hb_config_for_netlist(&netlist, caller_config.clone())
            .expect("TAHB=0 and NONLIN-HB MAXSTEP are supported");

        assert_eq!(
            engine
                .hb_dc_seed_policy(&netlist)
                .expect("direct policy resolves"),
            HbDcSeedPolicy::Disabled
        );
        assert_eq!(effective.max_iterations, 2);
        assert_eq!(caller_config.max_iterations, 19);
        assert_eq!(engine.config.max_iterations, 37);

        let analysis = engine
            .run_hb(&netlist, caller_config)
            .expect("typed direct HB options run through the production entry point");
        assert_eq!(analysis.operating_point.config().max_iterations, 2);

        let without_authored_budget =
            Netlist::parse("caller HB budget\nV1 out 0 1\nR1 out 0 1k\n.end\n")
                .expect("base deck parses");
        let unchanged = engine
            .hb_config_for_netlist(
                &without_authored_budget,
                HbConfig::new(1.0e3).with_max_iterations(19),
            )
            .expect("an omitted package leaves the caller's HB budget intact");
        assert_eq!(
            engine
                .hb_dc_seed_policy(&without_authored_budget)
                .expect("omitted TAHB policy resolves"),
            HbDcSeedPolicy::Enabled
        );
        assert_eq!(unchanged.max_iterations, 19);
    }

    #[test]
    fn explicit_tahb_direct_runs_nonlinear_hb_without_a_dc_seed_policy() {
        let netlist = Netlist::parse(
            "direct nonlinear HB\n\
             V1 in 0 SIN(0 0.01 1k)\n\
             R1 in out 1k\n\
             D1 out 0 DMOD\n\
             C1 out 0 1n\n\
             .model DMOD D IS=1e-14\n\
             .options hbint tahb=0\n\
             .hb 1k\n\
             .end\n",
        )
        .expect("direct nonlinear HB deck parses");
        let engine = Engine::new(SimulationConfig::default());
        assert_eq!(
            engine
                .hb_dc_seed_policy(&netlist)
                .expect("direct policy resolves"),
            HbDcSeedPolicy::Disabled
        );

        let analysis = engine
            .run_hb(&netlist, HbConfig::new(1.0e3).with_harmonics(3))
            .expect("direct frequency-domain nonlinear HB converges from the supplied zero state");
        assert!(analysis.converged);
        assert!(analysis.result.is_valid());
        assert!(
            analysis.operating_point.iterations() > 0,
            "direct nonlinear HB must execute Newton rather than publishing its zero initializer"
        );
        let input = analysis
            .result
            .spectral_voltages
            .iter()
            .find(|spectrum| spectrum.node_name.eq_ignore_ascii_case("in"))
            .expect("driven input spectrum is retained");
        assert!(
            input.coefficients[1].norm() > 4.0e-3,
            "direct nonlinear HB lost its exact periodic source constraint: {:?}",
            input.coefficients
        );
    }

    #[test]
    fn tahb_initializers_construct_exact_frequency_domain_seed_shapes() {
        let transient_netlist = Netlist::parse(
            "transient-assisted seed\n\
             V1 in 0 SIN(0 1 2k)\n\
             R1 in 0 1k\n\
             .options hbint tahb=1\n\
             .hb 2k 3k\n\
             .end\n",
        )
        .expect("TAHB=1 deck parses");
        let config = HbConfig::multi_tone(vec![
            crate::analysis::harmonic_balance::HbTone::new(2.0e3, 2),
            crate::analysis::harmonic_balance::HbTone::new(3.0e3, 2),
        ])
        .with_collocation_points(13);
        let engine = Engine::new(SimulationConfig::default());
        let mut transient_seed = HbSolverState::new(1, config.num_harmonics);
        transient_seed
            .try_prepare_mna_branches(1, config.num_harmonics)
            .expect("one ideal-source branch fits the qualified seed");
        engine
            .hb_seed_transient_assisted(
                &transient_netlist,
                &config,
                &mut transient_seed,
                &["in".to_string()],
                &["V1".to_string()],
                &NoAbort,
            )
            .expect("TAHB=1 transforms the accepted first-tone trajectory");
        // Independent closed-form oracle. The ideal source fixes
        // v(in)=sin(2*pi*2 kHz*t), whose one-sided Fourier coefficient on the
        // 1 kHz common grid is -j/2 at k=2. KCL through the 1 kohm resistor
        // fixes the source current to -v(in)/1 kohm, hence +j/2000 at k=2.
        // This pins both retained coordinate families without asking another
        // simulator or another RSpice analysis for the expected values.
        let expected_voltage = Complex64::new(0.0, -0.5);
        let expected_source_current = Complex64::new(0.0, 0.5e-3);
        // The initializer deliberately samples the accepted transient through
        // piecewise-linear interpolation. For a sine, the interpolation error
        // is bounded by max(|v''|)*h^2/8. A normalized DFT coefficient cannot
        // exceed the largest sample error, so this is an analytic bound on
        // both the wanted coefficient error and leakage into every other bin.
        let angular_frequency = std::f64::consts::TAU * 2.0e3;
        // Xyce's tolerance run bounds every step by a tenth of the period.
        let maximum_step: Value = 0.1 * 0.5e-3;
        let interpolation_bound = angular_frequency.powi(2) * maximum_step.powi(2) / 8.0;
        let voltage_tolerance = interpolation_bound + 1.0e-10;
        let current_tolerance = interpolation_bound / 1.0e3 + 1.0e-12;
        assert!(
            (transient_seed.x[0][2] - expected_voltage).norm() < voltage_tolerance,
            "TAHB=1 node spectrum differs from the sine oracle: expected {expected_voltage:?}, got {:?}",
            transient_seed.x[0][2]
        );
        assert!(
            (transient_seed.mna_branch_currents[0][2] - expected_source_current).norm()
                < current_tolerance,
            "TAHB=1 branch spectrum differs from the KCL oracle: expected {expected_source_current:?}, got {:?}",
            transient_seed.mna_branch_currents[0][2]
        );
        for (harmonic, coefficient) in transient_seed.x[0].iter().enumerate() {
            if harmonic != 2 {
                assert!(
                    coefficient.norm() < voltage_tolerance,
                    "TAHB=1 node seed has non-oracle harmonic {harmonic}: {coefficient:?}"
                );
            }
        }
        for (harmonic, coefficient) in transient_seed.mna_branch_currents[0].iter().enumerate() {
            if harmonic != 2 {
                assert!(
                    coefficient.norm() < current_tolerance,
                    "TAHB=1 branch seed has non-oracle harmonic {harmonic}: {coefficient:?}"
                );
            }
        }

        let dc_netlist = Netlist::parse(
            "DC trajectory seed\nV1 out 0 1.25\nR1 out 0 1k\n.options hbint tahb=2\n.hb 1k\n.end\n",
        )
        .expect("TAHB=2 deck parses");
        let mut dc_seed = HbSolverState::new(1, 3);
        dc_seed
            .try_prepare_mna_branches(1, 3)
            .expect("one ideal-source branch fits the qualified seed");
        engine
            .hb_seed_dc_operating_point(
                &dc_netlist,
                &mut dc_seed,
                &["out".to_string()],
                &["V1".to_string()],
                &NoAbort,
            )
            .expect("TAHB=2 repeats the converged DC point");
        assert!((dc_seed.x[0][0].re - 1.25).abs() < 1.0e-12);
        assert_eq!(dc_seed.x[0][0].im, 0.0);
        assert!(
            dc_seed.x[0][1..]
                .iter()
                .all(|value| *value == Complex64::new(0.0, 0.0))
        );
        // KCL independently fixes i(V1)=-1.25 V / 1 kohm=-1.25 mA. A
        // constant trajectory has no non-DC coefficients.
        assert!(
            (dc_seed.mna_branch_currents[0][0] - Complex64::new(-1.25e-3, 0.0)).norm() < 1.0e-12,
            "TAHB=2 branch spectrum differs from the DC KCL oracle: {:?}",
            dc_seed.mna_branch_currents[0][0]
        );
        assert!(
            dc_seed.mna_branch_currents[0][1..]
                .iter()
                .all(|value| *value == Complex64::new(0.0, 0.0))
        );
    }

    #[test]
    fn omitted_policy_matches_native_restart_and_carrier_identities() {
        use crate::config::{NonlinearPolicy, NumericalPolicy, TimestepPolicy};
        use crate::engine::transient::simulation_checkpoint_identity;
        use crate::numerics::integration::TransientLteReference;
        let netlist = Netlist::parse(
            "controls\nV1 a 0 1\nR1 a 0 1k\n.options TIMEINT ERROPTION=1\n.options NONLIN-TRAN DELTAXTOL=0.15\n.end\n",
        ).unwrap();
        let identities = |config: &SimulationConfig| {
            (
                hb_resolved_simulation_identity(config),
                simulation_checkpoint_identity(&netlist, config),
            )
        };
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            let resolved = |numerical_policy| {
                let config = SimulationConfig {
                    numerical_policy,
                    transient_lte_reference: Some(TransientLteReference::SignalGlobal),
                    ..Default::default()
                }
                .with_spice_dialect(dialect);
                Engine::new(config).resolved_for_netlist(&netlist)
            };
            let implicit = resolved(None);
            let native = resolved(Some(NumericalPolicy::NATIVE));
            for engine in [&implicit, &native] {
                assert_eq!(
                    engine.config.resolved_numerical_policy(),
                    NumericalPolicy::NATIVE
                );
                assert_eq!(
                    engine.config.resolved_transient_numerical_policy(),
                    NumericalPolicy {
                        timestep: TimestepPolicy::Xyce,
                        nonlinear: NonlinearPolicy::Xyce,
                        ..NumericalPolicy::NATIVE
                    }
                );
                assert_eq!(
                    engine.config.resolved_transient_lte_reference(),
                    TransientLteReference::SignalGlobal
                );
            }
            let expected = identities(&native.config);
            assert_eq!(identities(&implicit.config), expected, "{dialect:?}");
            let other = identities(&resolved(Some(NumericalPolicy::XYCE)).config);
            assert_ne!(other.0, expected.0, "{dialect:?}");
            assert_ne!(other.1, expected.1, "{dialect:?}");
        }
    }

    #[test]
    fn omitted_tahb_is_the_transient_assisted_start_in_the_xyce_periodic_policy_only() {
        use crate::config::NumericalPolicy;
        let netlist =
            Netlist::parse("omitted TAHB\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.hb 1k\n.end\n")
                .expect("HB deck without an HBINT package parses");
        for (algorithms, strategy, policy) in [
            (
                NumericalPolicy::XYCE,
                HbInitialStateStrategy::TransientAssisted,
                HbDcSeedPolicy::Disabled,
            ),
            (
                NumericalPolicy::NGSPICE,
                HbInitialStateStrategy::DefaultDcSeed,
                HbDcSeedPolicy::Enabled,
            ),
            (
                NumericalPolicy::NATIVE,
                HbInitialStateStrategy::DefaultDcSeed,
                HbDcSeedPolicy::Enabled,
            ),
        ] {
            let engine = Engine::new(SimulationConfig {
                numerical_policy: Some(algorithms),
                ..Default::default()
            });
            assert_eq!(
                engine.hb_initial_state_strategy(&netlist),
                strategy,
                "{algorithms:?}"
            );
            assert_eq!(
                engine
                    .hb_dc_seed_policy(&netlist)
                    .expect("omitted TAHB policy resolves"),
                policy,
                "{algorithms:?}"
            );
        }
    }

    /// A solve that does not settle says what harmonic balance tried and
    /// what to change, still as a convergence failure with its count.
    #[test]
    fn a_solve_that_does_not_settle_names_what_it_tried_and_what_to_change() {
        let deck = Netlist::parse(
            "rectifier\nVs s 0 SIN(0 5 1meg)\nD1 s c dmod\nC1 c 0 1n\nR1 c 0 1k\n\
             .model dmod D(Is=1e-14)\n.end\n",
        )
        .unwrap();
        let mut config = HbConfig::new(1.0e6).with_harmonics(8);
        config.max_iterations = 1;
        let error = Engine::new(SimulationConfig::default())
            .run_hb(&deck, config)
            .expect_err("one Newton iteration does not settle a rectifier");
        let SimulationError::MixedConvergenceFailed { context, .. } = &error else {
            panic!("a convergence failure with its account: {error}");
        };
        assert!(
            context.starts_with(
                "harmonic balance started Newton's method from the DC operating point"
            ),
            "{error}"
        );
        assert!(context.contains(".OPTIONS HBINT TAHB=1"), "{error}");
        assert!(context.contains("MAXITER="), "{error}");
    }

    #[test]
    fn a_private_hb_seed_forwards_cancellation_and_keeps_samples_private() {
        struct Observer(crate::abort_signal::CountingAbort);
        impl AbortSignal for Observer {
            fn is_aborted(&self) -> bool {
                self.0.is_aborted()
            }
            fn observe_transient_sample(&self, _: crate::abort_signal::TransientSample<'_>) {
                panic!("a speculative seed published a transient sample");
            }
        }
        let netlist = Netlist::parse("seed\nV1 in 0 SIN(0 1 1meg)\nR1 in 0 1k\n.end\n").unwrap();
        let config = HbConfig::new(1.0e6).with_harmonics(4);
        let seed = |checks| {
            let mut state = HbSolverState::new(1, 4);
            state.try_prepare_mna_branches(1, 4).unwrap();
            Engine::new(SimulationConfig::default()).hb_seed_transient_assisted(
                &netlist,
                &config,
                &mut state,
                &["in".to_string()],
                &["V1".to_string()],
                &Observer(crate::abort_signal::CountingAbort::new(checks)),
            )
        };
        assert!(matches!(seed(4), Err(SimulationError::Aborted)));
        assert!(matches!(
            seed(usize::MAX),
            Ok(TransientAssistedSeed::Seeded)
        ));
    }

    #[test]
    fn tahb_transient_takes_its_own_steps_instead_of_a_quarter_hb_sample() {
        // Xyce's BUG_407 HB deck. A step bound of a quarter HB sample
        // (period / 404) drives this resistive diode into a stall at the
        // source minimum, 7.48 us, in an ordinary transient (Xyce 7.10 stalls
        // there too); the tolerance run that sizes Xyce's TAHB transient
        // takes about 250 steps.
        let netlist = Netlist::parse(
            "TAHB step sizing\nv1 a 0 sin 1 1 100k\nR1 a b 1k\nd1 b 0 dmod\n.model dmod d\n\
             .options hbint tahb=1\n.hb 100k\n.end\n",
        )
        .expect("TAHB deck parses");
        let config = HbConfig::new(1.0e5)
            .with_harmonics(50)
            .with_collocation_points(101);
        let mut simulation = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        simulation.resource_limits.max_result_values = 20_000;
        let engine = Engine::new(simulation);
        let mut seed = HbSolverState::new(2, config.num_harmonics);
        seed.try_prepare_mna_branches(1, config.num_harmonics)
            .expect("one source branch fits the seed");
        engine
            .hb_seed_transient_assisted(
                &netlist,
                &config,
                &mut seed,
                &["a".to_string(), "b".to_string()],
                &["v1".to_string()],
                &NoAbort,
            )
            .expect("the TAHB transient fits a 20k-value budget");
        // v(a) = 1 + sin(2*pi*100 kHz*t): DC 1 and -j/2 at k=1, to within
        // the linear-interpolation bound over steps of at most a tenth of
        // the period, (2*pi*1e5)^2 * (1e-6)^2 / 8.
        let bound = (std::f64::consts::TAU * 1.0e5 * 1.0e-6).powi(2) / 8.0;
        assert!((seed.x[0][0] - Complex64::new(1.0, 0.0)).norm() < bound);
        assert!((seed.x[0][1] - Complex64::new(0.0, -0.5)).norm() < bound);
    }

    #[test]
    fn parsed_xyce_multitone_pulse_reaches_the_engine_apft_path() {
        let netlist = Netlist::parse(
            "parsed APFT integration\n\
             VDRIVE in 0 PULSE(-0.2 0.8 17n 23n 31n 400n 500n)\n\
             R1 in 0 1k\n\
             .options hbint numfreq=2 numfreq2=2 tahb=1\n\
             .hb 2Meg 3Meg\n\
             .end\n",
        )
        .expect("typed multi-tone Xyce deck parses");
        let frequencies = match &netlist.analyses[0] {
            crate::netlist::AnalysisCommand::Hb(card) => &card.frequencies,
            other => panic!("expected parsed HB command, got {other:?}"),
        };
        assert_eq!(frequencies, &[2.0e6, 3.0e6]);
        assert_eq!(netlist.options.hb_num_frequencies, [2, 2]);
        assert_eq!(
            netlist.options.hb_time_domain_mode,
            Some(crate::netlist::XyceHbTimeDomainMode::TransientAssisted)
        );
        let config = HbConfig::multi_tone(
            frequencies
                .iter()
                .zip(&netlist.options.hb_num_frequencies)
                .map(|(frequency, order)| {
                    crate::analysis::harmonic_balance::HbTone::new(*frequency, *order)
                })
                .collect(),
        )
        .with_collocation_points(13);
        let simulation = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        let analysis = Engine::new(simulation)
            .run_hb(&netlist, config)
            .expect("parser-authored TAHB/APFT deck runs through the production engine");
        let input = analysis
            .result
            .spectral_voltages
            .iter()
            .find(|spectrum| spectrum.node_name.eq_ignore_ascii_case("in"))
            .expect("input spectrum is retained");
        assert!(input.coefficients[2].norm() > 0.1);
        assert!(input.coefficients.iter().all(|value| value.is_finite()));
    }

    #[test]
    fn a_kernel_failure_with_its_own_context_keeps_its_type() {
        let source = Vec::<u8>::new()
            .try_reserve(usize::MAX)
            .expect_err("no allocator backs usize::MAX bytes");
        let refused = super::hb_kernel_error(crate::analysis::HbError::Allocation {
            object: "prescribed integral basis",
            bytes: 64,
            source,
        });
        assert!(
            matches!(
                refused,
                SimulationError::Allocation {
                    object: "prescribed integral basis",
                    ..
                }
            ),
            "{refused}"
        );
        assert!(matches!(
            super::hb_kernel_error(crate::analysis::HbError::Aborted),
            SimulationError::Aborted
        ));
        let invalid = super::hb_kernel_error(crate::analysis::HbError::InvalidCircuit(
            "behavioral source 'B1' is not certified periodic".to_owned(),
        ));
        assert_eq!(
            invalid.to_string(),
            "Circuit error: Invalid circuit: behavioral source 'B1' is not certified periodic"
        );
    }

    #[test]
    fn retained_inductor_state_requires_a_complete_exact_mna_spectrum() {
        let netlist = Netlist::parse(
            "retained exact inductor state\n\
             V1 in 0 DC 1\n\
             R1 in out 1k\n\
             LSTATE out 0 1m\n\
             .end\n",
        )
        .expect("exact inductor deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let exact = engine
            .run_hb(&netlist, HbConfig::new(1.0e3).with_harmonics(2))
            .expect("exact branch-aware HB converges")
            .result;

        let mut missing = exact.clone();
        missing.reactive_spectra.clear();
        missing
            .mna_branch_currents
            .retain(|branch| !branch.device_name.eq_ignore_ascii_case("LSTATE"));
        let error = engine
            .hb_attach_periodic_state(&circuit, &mut missing, &[])
            .expect_err("missing exact inductor branch state must fail closed");
        assert!(
            error
                .to_string()
                .contains("lost exact MNA current spectrum")
        );

        let mut malformed = exact;
        malformed.reactive_spectra.clear();
        malformed
            .mna_branch_currents
            .iter_mut()
            .find(|branch| branch.device_name.eq_ignore_ascii_case("LSTATE"))
            .expect("exact inductor branch is retained")
            .coefficients
            .pop();
        let error = engine
            .hb_attach_periodic_state(&circuit, &mut malformed, &[])
            .expect_err("truncated exact inductor branch state must fail closed");
        assert!(error.to_string().contains("is malformed"));
    }

    #[test]
    fn explicit_tahb_modes_are_hb_local_and_execute_the_authored_initializer() {
        for mode in [1, 2] {
            let netlist = Netlist::parse(&format!(
                "supported TAHB mode\nV1 out 0 PULSE(0 1 0 10u 10u 480u 1m)\nR1 out 0 1k\n.options hbint tahb={mode}\n.options nonlin-hb maxstep=2\n.hb 1k\n.end\n"
            ))
            .expect("known Xyce TAHB modes remain typed");
            let engine = Engine::new(SimulationConfig::default());

            let dc = engine
                .run_dc_op(&netlist)
                .expect("HB-local options must not affect DC");
            assert!(dc.node_voltages[1].abs() < 1.0e-12);

            assert_eq!(
                engine
                    .hb_dc_seed_policy(&netlist)
                    .expect("typed policy resolves"),
                HbDcSeedPolicy::Disabled,
                "an explicit initializer must not be overwritten by the legacy kernel DC seed"
            );
            let analysis = engine
                .run_hb(&netlist, HbConfig::new(1.0e3).with_harmonics(3))
                .unwrap_or_else(|error| panic!("TAHB={mode} failed: {error}"));
            assert!(analysis.converged);
            assert!(analysis.result.is_valid());
        }
    }

    #[test]
    fn manually_constructed_zero_nonlin_hb_budget_fails_closed() {
        let mut netlist = Netlist::parse("invalid HB budget\nV1 1 0 1\nR1 1 0 1k\n.end\n")
            .expect("base deck parses");
        netlist.options.nonlin_hb_maxstep = Some(0);
        let error = Engine::new(SimulationConfig::default())
            .hb_config_for_netlist(&netlist, HbConfig::new(1.0e3))
            .expect_err("invalid typed AST must be rejected at the runtime boundary");
        assert!(error.to_string().contains("must be at least 1"));
    }

    #[test]
    fn qspice_hb_pulse_uses_the_extended_waveform_period() {
        let deck = Netlist::parse(
            "period\n.options rspice_dialect=qspice\nV1 a 0 PULSE(0 1 -3 1 1 4 2)\n.end",
        )
        .unwrap();
        let crate::netlist::ElementKind::VoltageSource(pulse) = &deck.elements[0].kind else {
            panic!("expected a voltage source");
        };
        assert_eq!(Engine::hb_pulse_period(pulse), 6.0);
        let spectrum = Engine::hb_source_spectrum(
            0.0,
            Some(pulse),
            &HbConfig::new(1.0 / 6.0).with_harmonics(2),
            &[1],
            SpiceDialect::BestAvailable,
        )
        .unwrap();
        assert!((spectrum.dc - 5.0 / 6.0).abs() < 1e-14);
        assert_eq!(spectrum.harmonics[0].0, 1);
    }

    #[test]
    fn pulse_source_coefficients_are_analytic_and_grid_invariant() {
        let minimal_grid = HbConfig::new(10.0e3)
            .with_harmonics(50)
            .with_collocation_points(101);
        let oversized_grid = minimal_grid.clone().with_collocation_points(401);
        let pulse = SourceSpec::Pulse {
            v1: 1.0,
            v2: 2.0,
            delay: 1.234_567e-6,
            rise: 10.0e-6,
            fall: 10.0e-6,
            width: 40.0e-6,
            period: 100.0e-6,
            pulse_count: 0.0,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        };
        let spectrum = Engine::hb_source_spectrum(
            1.0,
            Some(&pulse),
            &minimal_grid,
            &[1],
            SpiceDialect::BestAvailable,
        )
        .expect("periodic pulse spectrum");
        let oversized = Engine::hb_source_spectrum(
            1.0,
            Some(&pulse),
            &oversized_grid,
            &[1],
            SpiceDialect::BestAvailable,
        )
        .expect("same pulse on an oversized collocation grid");

        assert_eq!(spectrum.dc, oversized.dc);
        assert_eq!(spectrum.harmonics, oversized.harmonics);
        assert!((spectrum.dc - 1.5).abs() < 1.0e-15);
        let (_, h1_amplitude, h1_phase) = spectrum.harmonics[0];
        let h1 = Complex64::from_polar(h1_amplitude, h1_phase);
        let envelope = (2.0 / std::f64::consts::PI) * (std::f64::consts::PI / 10.0).sin()
            / (std::f64::consts::PI / 10.0);
        let center = 30.0e-6 + 1.234_567e-6;
        let expected_h1 =
            Complex64::from_polar(envelope, -std::f64::consts::TAU * center / 100.0e-6);
        assert!(
            (h1 - expected_h1).norm() < 1.0e-14,
            "h1={h1:?}, expected={expected_h1:?}"
        );
        let h2_norm = spectrum
            .harmonics
            .iter()
            .find(|(harmonic, _, _)| *harmonic == 2)
            .map(|(_, amplitude, phase)| Complex64::from_polar(*amplitude, *phase))
            .map_or(0.0, |phasor| phasor.norm());
        assert!(h2_norm < 1.0e-14, "symmetric trapezoid h2={h2_norm}");
    }

    #[test]
    fn xyce_pulse_source_uses_the_requested_collocation_projection() {
        let config = HbConfig::new(1.0e6)
            .with_harmonics(101)
            .with_collocation_points(203);
        let pulse = SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: 0.0,
            rise: 5.0e-9,
            fall: 5.0e-9,
            width: 0.49e-6,
            period: 1.0e-6,
            pulse_count: 0.0,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        };
        let spectrum =
            Engine::hb_source_spectrum(0.0, Some(&pulse), &config, &[1], SpiceDialect::Xyce)
                .expect("Xyce-compatible periodic pulse spectrum");

        let samples = (0..203)
            .map(|sample| {
                let time = sample as Value / (203.0 * 1.0e6);
                if time < 5.0e-9 {
                    time / 5.0e-9
                } else if time < 495.0e-9 {
                    1.0
                } else if time < 500.0e-9 {
                    (500.0e-9 - time) / 5.0e-9
                } else {
                    0.0
                }
            })
            .collect::<Vec<_>>();
        let expected_dc = samples.iter().sum::<Value>() / samples.len() as Value;
        let expected_h1 = samples
            .iter()
            .enumerate()
            .map(|(sample, value)| {
                Complex64::from_polar(
                    *value,
                    -std::f64::consts::TAU * sample as Value / samples.len() as Value,
                )
            })
            .sum::<Complex64>()
            / samples.len() as Value
            * 2.0;
        let (_, amplitude, phase) = spectrum.harmonics[0];
        let actual_h1 = Complex64::from_polar(amplitude, phase);
        assert!((spectrum.dc - expected_dc).abs() < 1.0e-15);
        assert!((actual_h1 - expected_h1).norm() < 1.0e-14);
        assert!((spectrum.dc - 0.495).abs() > 1.0e-6);
    }

    #[test]
    fn xyce_multi_tone_pulse_uses_a_certified_nonuniform_apft_transform() {
        let config = HbConfig::multi_tone(vec![
            crate::analysis::harmonic_balance::HbTone::new(2.0e6, 2),
            crate::analysis::harmonic_balance::HbTone::new(3.0e6, 2),
        ])
        .with_collocation_points(13);
        let pulse = SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: 17.0e-9,
            rise: 23.0e-9,
            fall: 31.0e-9,
            width: 0.40e-6,
            period: 0.5e-6,
            pulse_count: 0.0,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        };

        let spectrum =
            Engine::hb_source_spectrum(0.0, Some(&pulse), &config, &[2], SpiceDialect::Xyce)
                .expect("multi-tone PULSE has an exact finite APFT projection");

        let period = config.fundamental_freq.recip();
        let rotation = 0.5 * (5.0_f64.sqrt() - 1.0);
        let mut time_points = (0..13)
            .map(|index| (((index as Value + 0.5) * rotation).fract()) * period)
            .collect::<Vec<_>>();
        time_points.sort_by(Value::total_cmp);
        for time in time_points {
            let expected =
                crate::circuit::VoltageSources::evaluate_source_spec_at_time_with_dialect(
                    &pulse,
                    time,
                    period / 13.0,
                    period,
                    SpiceDialect::Xyce,
                );
            let reconstructed = spectrum.dc
                + spectrum
                    .harmonics
                    .iter()
                    .map(|(harmonic, amplitude, phase)| {
                        amplitude
                            * (std::f64::consts::TAU
                                * *harmonic as Value
                                * config.fundamental_freq
                                * time
                                + *phase)
                                .cos()
                    })
                    .sum::<Value>();
            assert!(
                (reconstructed - expected).abs() < 1.0e-10,
                "APFT reconstruction at {time:.16e}: {reconstructed:.16e} != {expected:.16e}"
            );
        }
    }

    #[test]
    fn xyce_apft_rejects_aliased_inexact_and_mismatched_grids() {
        let pulse = SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: 0.0,
            rise: 10.0e-9,
            fall: 10.0e-9,
            width: 0.48e-6,
            period: 0.5e-6,
            pulse_count: 0.0,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        };
        let aliased = HbConfig::multi_tone(vec![
            crate::analysis::harmonic_balance::HbTone::new(2.0e6, 2),
            crate::analysis::harmonic_balance::HbTone::new(2.0e6, 2),
        ])
        .with_collocation_points(9);
        let error =
            Engine::hb_source_spectrum(0.0, Some(&pulse), &aliased, &[1], SpiceDialect::Xyce)
                .expect_err("duplicate authored APFT axes must not collapse silently");
        assert!(error.to_string().contains("alias common-grid harmonic"));

        let exact = HbConfig::multi_tone(vec![
            crate::analysis::harmonic_balance::HbTone::new(2.0e6, 2),
            crate::analysis::harmonic_balance::HbTone::new(3.0e6, 2),
        ])
        .with_collocation_points(13);
        let mut inexact = exact.clone();
        inexact.tones[0].frequency += 1.0e-4;
        let error =
            Engine::hb_source_spectrum(0.0, Some(&pulse), &inexact, &[2], SpiceDialect::Xyce)
                .expect_err("nearby but distinct tones must not be rounded onto the APFT grid");
        assert!(error.to_string().contains("cannot be represented exactly"));

        let sparse_authored_grid = HbConfig::multi_tone(vec![
            crate::analysis::harmonic_balance::HbTone::new(2.0e6, 2),
            crate::analysis::harmonic_balance::HbTone::new(5.0e6, 2),
        ]);
        let error = Engine::hb_source_spectrum(
            0.0,
            Some(&pulse),
            &sparse_authored_grid,
            &[2],
            SpiceDialect::Xyce,
        )
        .expect_err("a sparse authored APFT lattice must not be silently densified");
        assert!(error.to_string().contains("authored signed-frequency grid"));

        let mismatched = exact.with_collocation_points(15);
        let error =
            Engine::hb_source_spectrum(0.0, Some(&pulse), &mismatched, &[2], SpiceDialect::Xyce)
                .expect_err("an authored APFT grid cannot be silently resized");
        assert!(error.to_string().contains("authored grid requests 15"));
    }

    /// A PULSE the APFT tests project: two cycles in the common period.
    fn apft_test_pulse() -> SourceSpec {
        SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: 0.0,
            rise: 10.0e-9,
            fall: 10.0e-9,
            width: 0.24e-6,
            period: 0.5e-6,
            pulse_count: 0.0,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        }
    }

    #[test]
    fn an_apft_grid_no_machine_can_hold_is_refused_as_an_allocation_failure() {
        // A one-megahertz tone of order 2^28 asks for a dense interpolation
        // matrix of (2^29 + 1)^2 values with its factorization beside it.
        let config = HbConfig::multi_tone(vec![
            crate::analysis::harmonic_balance::HbTone::new(1.0e6, 1 << 28),
            crate::analysis::harmonic_balance::HbTone::new(2.0e6, 1),
        ]);
        let error = Engine::hb_source_spectrum(
            0.0,
            Some(&apft_test_pulse()),
            &config,
            &[2],
            SpiceDialect::Xyce,
        )
        .expect_err("no allocator backs the matrix");
        assert!(
            matches!(
                error,
                SimulationError::Allocation {
                    object: "Xyce APFT interpolation matrix and its factorization",
                    ..
                }
            ),
            "{error}"
        );
    }

    #[test]
    fn an_out_of_band_apft_entry_refuses_the_lattice_before_it_grows() {
        // Thirteen tones that each fit the 1000-harmonic band, mixed without
        // an order limit. Their lattice leaves the band at its second tone,
        // but the expansion ran all thirteen first: 17,170,759 steps, which
        // the old work bound refused instead.
        let mut config = HbConfig::multi_tone(
            [
                (1, 1000),
                (2, 500),
                (3, 333),
                (5, 200),
                (7, 142),
                (11, 90),
                (13, 76),
                (17, 58),
                (19, 52),
                (23, 43),
                (29, 34),
                (31, 32),
                (37, 27),
            ]
            .into_iter()
            .map(|(harmonic, order)| {
                crate::analysis::harmonic_balance::HbTone::new(harmonic as Value * 1.0e6, order)
            })
            .collect(),
        );
        assert_eq!(config.num_harmonics, 1000);
        config.max_mixing_order = 1_000_000;
        let error = Engine::hb_source_spectrum(
            0.0,
            Some(&apft_test_pulse()),
            &config,
            &[2],
            SpiceDialect::Xyce,
        )
        .expect_err("an out-of-band lattice is refused");
        assert!(
            error
                .to_string()
                .contains("authored signed-frequency grid in the dense common-frequency HB kernel: contains out-of-band common harmonic 1001"),
            "{error}"
        );
    }

    #[test]
    fn xyce_single_filtered_tone_uses_the_single_tone_collocation_transform() {
        let ordinary = HbConfig::new(1.0e6)
            .with_harmonics(2)
            .with_collocation_points(5);
        let filtered = HbConfig::multi_tone(vec![
            crate::analysis::harmonic_balance::HbTone::new(1.0e6, 2).with_source("VDRIVE"),
        ])
        .with_collocation_points(5);
        let pulse = SourceSpec::Pulse {
            v1: -0.25,
            v2: 0.75,
            delay: 20.0e-9,
            rise: 30.0e-9,
            fall: 40.0e-9,
            width: 0.35e-6,
            period: 1.0e-6,
            pulse_count: 0.0,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        };

        let ordinary_spectrum =
            Engine::hb_source_spectrum(-0.25, Some(&pulse), &ordinary, &[1], SpiceDialect::Xyce)
                .expect("ordinary single-tone Xyce projection");
        let filtered_spectrum =
            Engine::hb_source_spectrum(-0.25, Some(&pulse), &filtered, &[1], SpiceDialect::Xyce)
                .expect("source-filtered single-tone Xyce projection");

        assert_eq!(filtered_spectrum.dc, ordinary_spectrum.dc);
        assert_eq!(filtered_spectrum.harmonics, ordinary_spectrum.harmonics);
    }

    #[test]
    fn sin_source_is_converted_from_sine_to_cosine_reference() {
        let config = HbConfig::new(1.0e3).with_harmonics(3);
        let sin = SourceSpec::Sin {
            offset: 2.0,
            amplitude: 3.0,
            frequency: 1.0e3,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        let spectrum =
            Engine::hb_source_spectrum(2.0, Some(&sin), &config, &[1], SpiceDialect::BestAvailable)
                .expect("periodic sine spectrum");

        assert_eq!(spectrum.dc, 2.0);
        let (_, amplitude, phase) = spectrum.harmonics[0];
        let phasor = Complex64::from_polar(amplitude, phase);
        assert!(phasor.re.abs() < 1.0e-12, "phasor={phasor:?}");
        assert!((phasor.im + 3.0).abs() < 1.0e-12, "phasor={phasor:?}");
    }

    #[test]
    fn transient_waveform_takes_precedence_over_small_signal_ac_annotation() {
        let config = HbConfig::new(1.0e3).with_harmonics(3);
        let source = SourceSpec::AcTransient {
            ac_magnitude: 99.0,
            ac_phase: 1.0,
            transient: Box::new(SourceSpec::Sin {
                offset: 1.0,
                amplitude: 2.0,
                frequency: 1.0e3,
                delay: 0.0,
                damping: 0.0,
                phase: 0.0,
                cycles: None,
                timing_rule: crate::netlist::SinTimingRule::Dialect,
            }),
        };
        for source in [source.clone(), source.with_dc_value(0.0)] {
            let spectrum = Engine::hb_source_spectrum(
                0.0,
                Some(&source),
                &config,
                &[1],
                SpiceDialect::BestAvailable,
            )
            .expect("periodic transient spectrum");
            assert_eq!(spectrum.dc, 1.0);
            let (_, amplitude, phase) = spectrum.harmonics[0];
            let phasor = Complex64::from_polar(amplitude, phase);
            assert!(phasor.re.abs() < 1.0e-12, "phasor={phasor:?}");
            assert!((phasor.im + 2.0).abs() < 1.0e-12, "phasor={phasor:?}");
        }
    }

    #[test]
    fn unmatched_periodic_source_contributes_dc_but_no_harmonics() {
        let config = HbConfig::new(1.0e3).with_harmonics(3);
        let sin = SourceSpec::Sin {
            offset: 2.0,
            amplitude: 3.0,
            frequency: 1.0e3,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        let spectrum =
            Engine::hb_source_spectrum(2.0, Some(&sin), &config, &[], SpiceDialect::BestAvailable)
                .expect("filtered periodic source");

        assert_eq!(spectrum.dc, 2.0);
        assert!(spectrum.harmonics.is_empty());
    }

    #[test]
    fn periodic_source_rejects_non_finite_parameters() {
        let config = HbConfig::new(1.0e3).with_harmonics(3);
        let sin = SourceSpec::Sin {
            offset: 0.0,
            amplitude: f64::NAN,
            frequency: 1.0e3,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        let err =
            Engine::hb_source_spectrum(0.0, Some(&sin), &config, &[1], SpiceDialect::BestAvailable)
                .expect_err("non-finite source parameters must fail");
        assert!(err.to_string().contains("amplitude must be finite"));
    }

    #[test]
    fn invalid_exact_collocation_grid_fails_before_solver_construction() {
        let netlist =
            Netlist::parse("invalid HB grid\nV1 1 0 1\nR1 1 0 1k\n.end\n").expect("deck parses");
        let config = HbConfig::new(1.0e3)
            .with_harmonics(5)
            .with_collocation_points(10);
        let err = Engine::new(SimulationConfig::default())
            .run_hb(&netlist, config)
            .expect_err("even/undersized collocation grid must fail");
        assert!(err.to_string().contains("collocation grid"));
    }

    #[test]
    fn non_finite_fundamental_is_rejected() {
        let netlist = Netlist::parse("invalid HB frequency\nV1 1 0 1\nR1 1 0 1k\n.end\n")
            .expect("deck parses");
        let err = Engine::new(SimulationConfig::default())
            .run_hb(&netlist, HbConfig::new(f64::NAN))
            .expect_err("NaN fundamental must fail");
        assert!(err.to_string().contains("finite and positive"));
    }
}
