//! What kind of run an analysis is: a single point, a sweep, or a
//! statistical sample set.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AnalysisRunType {
    /// DC operating point
    DcOp,
    /// DC sweep
    DcSweep,
    /// AC analysis
    Ac,
    /// Distortion analysis
    Disto,
    /// Transient analysis
    Transient,
    /// Noise analysis
    Noise,
    /// Transfer function
    Tf,
    /// Sensitivity analysis
    Sensitivity,
    /// Pole-zero analysis
    PoleZero,
    /// Harmonic balance
    HarmonicBalance,
    /// Periodic steady-state
    Pss,
    /// Periodic AC
    Pac,
    /// Periodic noise
    Pnoise,
    /// Periodic transfer function
    Pxf,
    /// Periodic stability
    Pstb,
    /// Loop stability
    Stb,
    /// Monte Carlo
    MonteCarlo,
    /// Parametric
    Parametric,
    /// Optimization analysis
    Optimization,
    /// S-parameter analysis
    SParameter,
    /// Envelope transient analysis
    Envelope,
    /// Fourier analysis
    Fourier,
    /// Harmonic spectrum of a converged periodic steady state
    PssSpectrum,
    /// One recorded `.FFT` spectrum of a bound transient output
    Fft,
    Qpss,
    Hbsp,
    Hbnoise,
    Psp,
    Qpac,
    Qpnoise,
    Qpxf,
    TransientNoise,
    DcMismatch,
    /// Periodic AC on a harmonic-balance steady state
    Hbac,
    AcMismatch,
    Qpsp,
    /// Loop gain around a harmonic-balance steady state
    Hbstb,
}

impl AnalysisRunType {
    /// Display name
    pub fn display_name(&self) -> &'static str {
        match self {
            AnalysisRunType::DcOp => "DC Operating Point",
            AnalysisRunType::DcSweep => "DC Sweep",
            AnalysisRunType::Ac => "AC Analysis",
            AnalysisRunType::Disto => "DISTO",
            AnalysisRunType::Transient => "Transient",
            AnalysisRunType::Noise => "Noise",
            AnalysisRunType::Tf => "Transfer Function",
            AnalysisRunType::Sensitivity => "Sensitivity",
            AnalysisRunType::PoleZero => "Pole-Zero",
            AnalysisRunType::HarmonicBalance => "Harmonic Balance",
            AnalysisRunType::Pss => "PSS",
            AnalysisRunType::Pac => "PAC",
            AnalysisRunType::Pnoise => "PNoise",
            AnalysisRunType::Pxf => "PXF",
            AnalysisRunType::Pstb => "PSTB",
            AnalysisRunType::Stb => "STB",
            AnalysisRunType::MonteCarlo => "Monte Carlo",
            AnalysisRunType::Parametric => "Parametric",
            AnalysisRunType::Optimization => "Optimization",
            AnalysisRunType::SParameter => "S-Parameter",
            AnalysisRunType::Envelope => "Envelope",
            AnalysisRunType::Fourier => "Fourier",
            AnalysisRunType::PssSpectrum => "PSS Spectrum",
            AnalysisRunType::Fft => "FFT",
            AnalysisRunType::Qpss => "QPSS",
            AnalysisRunType::Hbsp => "HBSP",
            AnalysisRunType::Hbnoise => "HBNOISE",
            AnalysisRunType::Psp => "PSP",
            AnalysisRunType::Qpac => "QPAC",
            AnalysisRunType::Qpnoise => "QPNOISE",
            AnalysisRunType::Qpxf => "QPXF",
            AnalysisRunType::TransientNoise => "Transient Noise",
            AnalysisRunType::DcMismatch => "DC Mismatch Contribution",
            AnalysisRunType::Hbac => "HBAC",
            AnalysisRunType::AcMismatch => "AC Mismatch Contribution",
            AnalysisRunType::Qpsp => "QPSP",
            AnalysisRunType::Hbstb => "HBSTB",
        }
    }
}
