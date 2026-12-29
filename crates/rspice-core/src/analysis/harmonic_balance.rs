//! Harmonic Balance Analysis Module
//!
//! This module provides Harmonic Balance (HB) analysis for
//! finding periodic steady-state solutions in the frequency domain.
//!
//! # Overview
//!
//! Harmonic Balance solves for the Fourier coefficients of node voltages directly,
//! handling nonlinear circuits by iterating between time and frequency domains:
//!
//! 1. Convert spectral coefficients to time-domain waveform (IFFT)
//! 2. Evaluate nonlinear device characteristics in time domain
//! 3. Convert back to frequency domain (FFT)
//! 4. Compute residual and update via Newton iteration
//!
//! # Key Features
//!
//! - **Multi-tone analysis**: Handle circuits with multiple incommensurate frequencies
//! - **Oversampling**: Anti-aliasing via FFT zero-padding
//! - **Sparse Jacobian**: Block-diagonal structure for efficiency
//! - **Krylov solvers**: Support for large circuits

mod config;
mod fft;
mod result;
mod solver;
mod switching;

/// One interval of a periodic digital waveform. `phase` is the inclusive
/// start, expressed in cycles. Each `rhs` holds (row, current, charge)
/// until the next change. Charge is differentiated in the frequency domain.
#[cfg(feature = "veriloga")]
#[derive(Clone, Debug)]
pub(crate) struct HbForcingStep {
    pub phase: f64,
    pub controls: Vec<(usize, f64)>,
    pub rhs: Vec<(usize, f64, f64)>,
}

pub use config::{HbConfig, HbConfigError, HbTone};
pub use fft::HbFft;
pub use result::{
    HbContinuationLimitation, HbPhaseProjectionError, HbPhaseState, HbReactiveKind,
    HbReactivePhaseState, HbReactiveSpectrum, HbResult, SpectralBranchCurrent, SpectralVoltage,
};
#[cfg(test)]
pub(crate) use solver::DC_SHORT_CONDUCTANCE;
pub(crate) use solver::OpenChargeReport;
pub(crate) use solver::bjt_transport_name;
#[cfg(feature = "veriloga-builtins-base")]
pub(crate) use solver::generated_site_row_name;
#[cfg(test)]
pub(crate) use solver::small_signal_spectra_builds;
pub use solver::{
    DepletionCap, HbError, HbSolver, HbSolverState, HbSwitchNodes, HbVoltageSwitchModel,
    NonlinearDeviceInstance, NonlinearDeviceParams, NonlinearDeviceType, PeriodicAcExcitation,
    PeriodicFlickerNoise, PeriodicNPortNoise, PeriodicNoiseRow, PeriodicNoiseSource,
    StationaryPortNoise,
};
pub(crate) use solver::{
    ExactPeriodicNetwork, HbDcSeedPolicy, PeriodicCurrentTransfer, PeriodicNoiseOutput,
    PeriodicNoiseProjection, PeriodicObservation, PeriodicSidebandWindow,
};
pub(crate) use solver::{NativeNoiseDevices, ScaledNonnegative, normalize_scaled_noise_waveform};
#[cfg(feature = "veriloga")]
pub(crate) use solver::{RuntimeOrbitOutput, runtime_site_row_name};
pub(crate) use switching::{SwitchingReason, instead_card, switching_refusal};
