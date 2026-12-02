//! Canonical portable multi-run analysis specifications.
//!
//! The typed description of one analysis inside a multi-run job, its run
//! type, and the validation that rejects a specification the engine could
//! not execute.

mod qpac;
mod qpnoise;
mod qpsp;
mod qpxf;
pub use qpnoise::QpnoiseControls;
pub use qpsp::QpspControls;
pub use qpxf::QpxfControls;
mod qpss;
pub use qpac::QpacControls;
mod run_type;
mod types;
pub use qpss::QpssControls;
mod validation;

pub use types::{
    AnalysisSpec, EnvelopeAdaptiveMode, EnvelopeExtractionPath, EnvelopeInitialPeriodicSolve,
    HbToneSpec, McVariationSource, OptimizationAlgorithm, OptimizationGoal, OptimizationVariable,
    PssMethod, SpPort, TfAccuracy, TfNormalization,
};
