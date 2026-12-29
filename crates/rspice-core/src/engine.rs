//! Simulation Engine - Wires netlist -> circuit -> solver -> results
//!
//! This module provides the main simulation loop that connects all components.
//!
//! # Architecture
//!
//! The engine is organized into focused submodules. They are private: the
//! public surface is [`Engine`] plus the configuration, result, and error
//! types re-exported below.
//!
//! Orchestration and setup:
//!
//! - `core` - the [`Engine`] type itself and shared orchestration helpers
//! - `builder` - circuit construction from a parsed netlist
//! - `config`, `config_resolver` - simulation/convergence configuration and
//!   the precedence rules that resolve it
//! - `matrix`, `stamping` - MNA topology reservation and DC stamping
//! - `source_values` - independent-source value evaluation over time/frequency
//! - `convergence` - Newton driver plus the GMIN/source/pseudo-transient aids
//! - `result`, `error`, `health` - result structures, typed errors, and the
//!   [`EngineHealthReport`] diagnostics summary
//! - `periodic_capability` - what each native device family can contribute to
//!   a periodic analysis, declared once and queried by every advanced driver
//!   below instead of restated as a family list per driver
//!
//! Analysis drivers, one per family:
//!
//! - `dc` - operating point and DC sweep
//! - `ac` - frequency-domain small-signal sweep
//! - `transient` - time-domain integration, including checkpoint/resume
//! - `distortion` - third-order Volterra distortion (`.DISTO`)
//! - `hb` - harmonic balance
//! - `pss`, `pss_noise`, `pstb` - periodic steady state with its Floquet
//!   multipliers, periodic noise, and the loop gain around a periodic orbit
//! - `stb` - loop-gain stability
//! - `transfer` - small-signal transfer function (`.TF`)
//! - `noise`, `monte_carlo`, `pole_zero`, `sensitivity`, `step` - the rest,
//!   one module each
//!
//! Those last five used to sit together under an `advanced` submodule, which
//! drew a line no rule justified: `distortion` and `stb` are no less advanced
//! than `noise`, and the split meant knowing which of two directories to look
//! in. Every driver is now a sibling.

mod ac;
mod analog_tasks;
mod analysis_capability;
pub use analysis_capability::{
    CapabilityAnalysis, CapabilityFamily, CellSupport, InstanceGate, capability_cell,
};
mod builder;
mod built_topology;
pub(crate) use builder::without_repeated_topology_reports;
pub use builder::{
    FlattenedDeck, ModelBinAxisRange, ModelBinCardGeometry, ModelBinCardInspection,
    ModelBinCoverageGap, ModelBinDecisions, ModelBinInspection, ModelBinInstanceInspection,
    ModelBinSelectionKind, ModelParameterReference, XYCE_DEFAULT_CAPACITOR_AGE_DEGRADATION,
    bridge_files::{BridgeFile, BridgeFileSource},
    build_native_xyce_memristor,
    data_dependencies::CodeModelDataFile,
    model_parameter_reference, native_instance_parameters,
    validate_native_xyce_ltra_model_contract,
};

mod config_resolver;
pub(crate) mod control;
pub use control::{
    ControlAnalysisResult, ControlCircuit, ControlCommandEffect, ControlCurrentSource,
    ControlEvaluator, ControlExecutionError, ControlNamedDataset, ControlPlotOptions,
    ControlPresentation, ControlPresentationKind, ControlRedirect, ControlScalar, ControlSettings,
    ControlTrace, ControlVector, ControlVectorId, ControlVoltageSource,
};
#[cfg(feature = "veriloga")]
mod compiler_diagnostics;
mod convergence;
mod core;
mod data;
pub use data::{FrequencyDataColumn, FrequencyDataResult, FrequencyDataTarget};
mod acmatch;
mod dc;
mod dcmatch;
mod distortion;
mod exact_constraints;
#[cfg(behavioral_kernels)]
mod expr_kernel;
use crate::analysis::error;
/// Whether circuits built on this thread get compiled behavioural kernels.
#[cfg(behavioral_kernels)]
#[doc(hidden)]
pub use expr_kernel::{install_behavioral_source_kernels, set_behavioral_kernels};
/// Whether transients run on this thread allow behavioral source rows the
/// rounding of the source's value in their residual test.
#[doc(hidden)]
pub use transient::set_behavioral_rounding_floor;
mod hb;
mod health;
mod held_findings;
mod logic_levels;
mod matrix;
mod monte_carlo;
pub use monte_carlo::{
    GenericSpread, MonteCarloCheckpoint, MonteCarloEnvironment, MonteCarloRunConfig,
    MonteCarloStudyConfig, SettledSpreads, apply_supply_voltage_scale_with_abort,
    monte_carlo_deck_trial_seed,
};
mod node_resolver;
pub use node_resolver::NodeResolver;
mod noise;
/// Declared native periodic-analysis device capabilities, keyed by family.
/// Every advanced-analysis admission check reads this table instead of a
/// hand-maintained device list.
pub(crate) mod periodic_capability;
mod pole_zero;
mod pss;
mod pss_event;
mod pss_noise;
mod pstb;
use crate::analysis::transient as result;
mod progress;
mod sensitivity;
pub use sensitivity::{
    DcSweepSensitivityPoint, DesignParameterTangent, DesignParameterTangents, DesignTangentMethod,
    DesignVoltageTangents, OperatingPointDirection, SensitivityCardResult,
};
mod simprobes;
mod small_signal_bias;
mod small_signal_state;
pub use small_signal_state::{SmallSignalCardResult, StateLinearizedResult, TransientState};
mod sp;
pub use sp::SParameterRun;
mod source_values;
mod stamping;
mod stb;
mod step;
mod transfer;
mod transient;
pub use crate::analysis::transient::waveform;
pub use rspice_veriloga_runtime::packed_word;
// CI ratchets on the XSPICE settle loop's dispatch and copy-on-write cost.
// Nothing but tests lives here, and it lives at rank 12 because it drives a
// whole transient run through `Engine` to take its measurement.
#[cfg(test)]
mod xspice_settle_ratchet;

pub use crate::config::{
    BypassConfig, ConvergenceConfig, DampingStrategy, JfetLevel2Model, SimulationConfig,
    SimulationConfigError, SpiceDialect, XyceTraInterpolation,
};
pub use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};
#[cfg(feature = "veriloga")]
pub use builder::veriloga_store;
#[cfg(feature = "veriloga")]
pub use builder::{
    BoundaryPortLayout, HeldVerilogASources, InstalledProjectVerilogARuntime,
    ProjectVerilogAConnectionLibraryRegistration, ProjectVerilogARuntimeRegistration,
    ProjectVerilogASourceRegistration, SealedVerilogAArtifact, VerilogACacheTelemetry,
    boundary_port_layout,
    hdl_spice_leaves::{
        hdl_delay_select, hdl_external_cells, hdl_string_overrides, hdl_wreal_resolution,
    },
    hold_installed_project_veriloga_runtimes, hold_project_veriloga_sources_for_session,
    open_sealed_veriloga_artifact, register_precompiled_veriloga_model,
    register_precompiled_veriloga_model_with_dependencies,
    register_precompiled_veriloga_runtime_with_dependencies, seal_veriloga_artifact,
    veriloga_cache_telemetry,
};
pub(crate) use built_topology::BuiltTopology;
pub use config_resolver::{
    ConvergencePreset, SimulationConfigOverrides, resolve_simulation_config,
};
pub use core::Engine;
pub(crate) use dc::PreparedDcCircuit;
pub use dc::{
    DcSweepAxis, DcSweepPointResult, DcSweepRange, DcSweepResult, bounded_dc_sweep_points,
    canonical_device_parameter_sweep_source,
};
pub use error::{
    ContinuationAid, ContinuationFailure, ContinuationStage, ElaborationError,
    ElaborationErrorKind, MaterializationMismatchError, OutputCommitError, OutputCommitPhase,
    PersistenceIncompatibleError, RequestedSignalUnavailableError, ResultSchemaMismatchError,
    SimulationError, SimulationErrorCategory, SimulationErrorCode, SimulationErrorDescriptor,
    UnsupportedCapabilityError,
};
pub use hb::{
    EnvelopeCarrierBasis, EnvelopeEventTolerances, EnvelopeResult, EnvelopeSourceEvent,
    EnvelopeSourceSide, HbAnalysisResult, HbCurrentSpectrum, HbEnvelopeContinuationState,
    HbEnvelopeStateGuarantee, HbIntegralSpectrum, HbNoiseFigureRequest, HbOperatingPoint,
    HbOperatingPointIdentity, MultiToneSources, NetlistEnvelopeAdvance, NetlistEnvelopeEvent,
    NetlistEnvelopeMission, NetlistEnvelopeSample, NetlistEnvelopeState, NetlistEnvelopeTransition,
    PacAnalysisResult, PeriodicNoiseEdge, PeriodicNoiseEdgeDirection, PeriodicNoiseFigureResult,
    PeriodicNoiseFigureSpectrum, PeriodicNoiseRequest, PeriodicNoiseSamplePoint,
    PeriodicNoiseSampling, PeriodicNoiseSamplingEvidence, PeriodicNoiseSidebands,
    PnoiseAnalysisResult, PreparedPsp, PreparedSpectralEnvelope, PspAnalysisResult,
    PspNoiseCorrelation, PspNoiseParameters, QpacAnalysisResult, QpacInputQuantity,
    QpacLatticeBounds, QpacOutput, QpacRequest, QpacResultMetadata, QpnoiseAnalysisResult,
    QpnoiseContributor, QpnoiseContributorRank, QpnoiseFrequencyAxis, QpnoiseInput,
    QpnoiseIntegrated, QpnoiseIntegration, QpnoiseIntegrationMethod, QpnoiseLattices,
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
pub use health::EngineHealthReport;
pub use pss::{
    PeriodicDcOperatingPointSeed, PssAnalysisResult, PssContinuationState, PssDcOperatingPointSeed,
    PssError, PssOperatingPoint, PssOperatingPointIdentity,
};
pub use pss_noise::{OscPnoiseResult, PeriodicNoiseResult, PnoiseOutputVoltage};
pub use result::energy::{
    EfficiencyDevice, EfficiencyPick, EfficiencyReport, EfficiencyWindow, LedgerDevice, LedgerKind,
    TransientEnergyLedger,
};
pub use result::{
    DigitalBusDeclaration, DigitalBusError, DigitalBusSource, DigitalTrace, DigitalTracePoint,
    HdlDriverKind, HdlSourceLine, HdlTraceDriver, HdlTraceSource, MAX_DIGITAL_BUS_WIDTH, RealTrace,
    RealTracePoint, SteadyStateClock, TransientDeviceOpTrace, TransientFftBin,
    TransientFftHarmonic, TransientFftMetrics, TransientFftResult, TransientFftStatus,
    TransientFourierResult, TransientOutputProjection, TransientOutputRow, TransientOutputWalk,
    TransientPostResults, TransientResult, TransientSteadyState, TransientStoreTrace,
    TransientUnsavedDeviceOps, TransientWaveFile, WordCoding, deck_file_destination,
    publish_deck_file, validate_digital_bus_table,
};
pub use stb::StbAnalysisResult;
pub use step::{MaterializedStepRun, StepPlan, StepPlanLimits};
pub use transient::{
    AcceptedTransientPoints, AcceptedTransientRows, DEFAULT_MAX_CHECKPOINT_BYTES,
    ScheduledTransientCheckpoint, SinkTransient, TRANSIENT_SHELL_ANNOTATION, TransientCheckpoint,
    TransientCheckpointBlocker, TransientCheckpointBlockerSource, TransientCheckpointCapability,
    TransientCheckpointEncoding, TransientCheckpointObserver, TransientCheckpointStart,
    TransientCheckpointStream, TransientEnd, TransientFftHistory, TransientFftStream,
    TransientLeadPower, TransientStartupMode, XYCE_RESTART_SCHEDULE_TOLERANCE, XyceRestartJobPlan,
    XyceRestartPlanError, decode_transient_shell, encode_transient_shell,
    evaluate_transient_fourier_results, evaluate_transient_post_results, netlist_fingerprint,
    transient_fft_window_coefficient_with_alpha, transient_fft_window_coherent_gain_with_alpha,
    xyce_restart_schedule_is_due,
};
pub use waveform::{
    CompressionConfig, TRANSIENT_COMPRESSION_REPORT_VERSION, TransientAnalysisIdentity,
    TransientChannelAvailability, TransientChannelDescriptor, TransientChannelOwner,
    TransientChannelRole, TransientChannelSample, TransientChannelUnit, TransientCompressedChannel,
    TransientCompressionAlgorithm, TransientCompressionErrorObservation,
    TransientCompressionPolicy, TransientCompressionReport, TransientCompressionSampleDomain,
    TransientCompressionSignal, TransientCompressionSignalKind, TransientCoordinateIdentity,
    TransientResultCompressed, TransientResultIdentity, TransientSampleAbsence,
};

/// Independent-source introspection: the DC and AC quantities a parsed
/// [`SourceSpec`](crate::netlist::SourceSpec) carries, as the engine reads
/// them. Frontends showing a source's operating value need the engine's own
/// interpretation rather than a second parse of the same spec, under the
/// dialect the run reads it with.
pub use source_values::{extract_ac_value, extract_dc_value, extract_dc_value_with_limits};
/// The noise and random sample trains a transient draws for its `TRNOISE`
/// and `TRRANDOM` sources, for a frontend that shows one realisation of them
/// before a run.
pub use transient::noise::expand_transient_noise;

/// Run `body` with `abort` as the hook every Verilog-A loop evaluated on this
/// thread polls.
///
/// A loop in an analog block runs inside one device evaluation, out of reach
/// of the engine's own polls, so the run's signal is handed to the runtime
/// directly: a loop that never ends is stopped by the same Stop or time limit
/// that stops the run, and every loop that ends runs to completion. The surface
/// that owns a run's signal wraps the run in this; the engine wraps each worker
/// thread it hands part of a run to.
pub fn with_loop_abort<R>(
    abort: &dyn crate::abort_signal::AbortSignal,
    body: impl FnOnce() -> R,
) -> R {
    rspice_veriloga_runtime::loop_abort::with_hook(&|| abort.is_aborted(), body)
}
