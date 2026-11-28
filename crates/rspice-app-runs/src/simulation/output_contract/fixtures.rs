//! Authored-deck execution followed by saved-output materialization and persistence.

pub use crate::simulation::controller::test_execution::saved_outputs::run;
use crate::state::{
    SavedOutput, SavedOutputCompatibility, SavedOutputPolicy, SavedOutputStreaming,
};
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::config::FrequencySweep;

pub fn output(name: &str, expression: &str) -> SavedOutput {
    SavedOutput::new(
        name,
        expression,
        SavedOutputCompatibility::AllCompatibleAnalyses,
        SavedOutputPolicy::EveryAcceptedPoint,
        SavedOutputStreaming::StoreOnly,
    )
    .unwrap()
}

/// `probe` as written, or, when `derived`, as an expression of it: the same
/// signal read through the calculator rather than as a probe.
pub fn spelled(probe: &str, derived: bool) -> String {
    if derived {
        format!("({probe})")
    } else {
        probe.to_owned()
    }
}

pub fn ac() -> AnalysisSpec {
    AnalysisSpec::Ac {
        start_freq: 1.0,
        stop_freq: 10.0,
        points_per_unit: 3,
        sweep: FrequencySweep::Linear,
    }
}
