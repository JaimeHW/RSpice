//! Stable, presentation-independent simulation-plan domain.
//!
//! This module owns analysis-instance identity, editable drafts, dependency
//! edges, lifecycle transactions, and frozen plan projections. Engine request
//! construction and egui presentation consume this model but are not part of
//! its authority boundary.

mod config;
pub mod connect_rules;
#[cfg(test)]
mod model_app_tests;
mod options_draft;

pub use config::{
    AcDataDraft, AcMismatchDraft, AnalysisDependencyRepairContext, AnalysisDraft, DcMismatchDraft,
    DistoDraft, FftDraft, FrequencySweepDraft, HbNoiseDraft, NetworkPortDraft, NoiseDraft,
    PeriodicNetworkDraft, QpnoiseLatticeSelection, QpnoiseOutputDraft, QpnoiseSourceSelection,
    QpspSidebandSelection, QpssDraft, QpxfSidebandSelection, QpxfSourceSelection,
    QuasiPeriodicAcDraft, QuasiPeriodicNoiseDraft, QuasiPeriodicSParameterDraft,
    QuasiPeriodicTransferDraft,
};
pub use options_draft::{OptionsDialogState, option_text};
pub use rspice_simulation_contract::analysis_kind::{AnalysisAvailability, AnalysisKind};
#[cfg(any(test, feature = "test-support"))]
pub use rspice_simulation_contract::numeric_override::OverrideValue;
pub use rspice_simulation_contract::numeric_override::{
    AnalysisNumericOverride, NumericOverrideOption, OverrideSection, OverrideValueKind,
    SolverOwnership,
};
#[cfg(any(test, feature = "test-support"))]
pub use rspice_simulation_contract::plan_model::FrozenAnalysisInstance;
pub use rspice_simulation_contract::plan_model::{
    AnalysisDependency, AnalysisInstance, AnalysisLifecycleCommand, AnalysisLifecycleReceipt,
    AnalysisLifecycleState, AnalysisPlanError, AnalysisPlanIssue, FrozenSimulationPlan,
    SimulationPlan,
};
