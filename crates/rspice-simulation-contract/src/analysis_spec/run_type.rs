//! Resolving a specification to its run type.

use crate::analysis_run_type::AnalysisRunType;

use super::AnalysisSpec;

impl AnalysisSpec {
    /// Get the corresponding run type.
    pub fn run_type(&self) -> AnalysisRunType {
        match self {
            AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. } => AnalysisRunType::DcOp,
            AnalysisSpec::DcSweep { .. } => AnalysisRunType::DcSweep,
            AnalysisSpec::Ac { .. } | AnalysisSpec::AcData { .. } => AnalysisRunType::Ac,
            AnalysisSpec::Disto { .. } => AnalysisRunType::Disto,
            AnalysisSpec::Transient { .. } => AnalysisRunType::Transient,
            AnalysisSpec::Noise { .. } => AnalysisRunType::Noise,
            AnalysisSpec::Pss { .. } => AnalysisRunType::Pss,
            AnalysisSpec::PssSpectrum { .. } => AnalysisRunType::PssSpectrum,
            AnalysisSpec::HarmonicBalance { .. } => AnalysisRunType::HarmonicBalance,
            AnalysisSpec::Tf { .. } => AnalysisRunType::Tf,
            AnalysisSpec::Sensitivity { .. } => AnalysisRunType::Sensitivity,
            AnalysisSpec::PoleZero { .. } => AnalysisRunType::PoleZero,
            AnalysisSpec::Pac => AnalysisRunType::Pac,
            AnalysisSpec::Pnoise => AnalysisRunType::Pnoise,
            AnalysisSpec::Pxf => AnalysisRunType::Pxf,
            AnalysisSpec::Pstb { .. } => AnalysisRunType::Pstb,
            AnalysisSpec::Stb { .. } => AnalysisRunType::Stb,
            AnalysisSpec::MonteCarlo { .. } => AnalysisRunType::MonteCarlo,
            AnalysisSpec::Parametric => AnalysisRunType::Parametric,
            AnalysisSpec::Optimization { .. } => AnalysisRunType::Optimization,
            AnalysisSpec::SParameter { .. } => AnalysisRunType::SParameter,
            AnalysisSpec::Envelope { .. } => AnalysisRunType::Envelope,
            AnalysisSpec::Fourier { .. } => AnalysisRunType::Fourier,
            AnalysisSpec::Qpss { .. } => AnalysisRunType::Qpss,
            AnalysisSpec::Hbsp { .. } => AnalysisRunType::Hbsp,
            AnalysisSpec::Hbnoise { .. } => AnalysisRunType::Hbnoise,
            AnalysisSpec::Psp { .. } => AnalysisRunType::Psp,
            AnalysisSpec::Qpac { .. } => AnalysisRunType::Qpac,
            AnalysisSpec::Qpnoise { .. } => AnalysisRunType::Qpnoise,
            AnalysisSpec::Qpxf { .. } => AnalysisRunType::Qpxf,
            AnalysisSpec::Qpsp { .. } => AnalysisRunType::Qpsp,
            AnalysisSpec::TransientNoise { .. } => AnalysisRunType::TransientNoise,
            AnalysisSpec::DcMismatch { .. } => AnalysisRunType::DcMismatch,
            AnalysisSpec::AcMismatch { .. } => AnalysisRunType::AcMismatch,
            AnalysisSpec::Fft { .. } => AnalysisRunType::Fft,
            AnalysisSpec::Hbac => AnalysisRunType::Hbac,
            AnalysisSpec::Hbstb { .. } => AnalysisRunType::Hbstb,
        }
    }
}
