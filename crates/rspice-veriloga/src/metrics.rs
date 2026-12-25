//! Structured, portable measurements for compiler and Rust-backend work.
//!
//! Timings are operational evidence, not artifact identity. They are therefore
//! reported alongside compilation products but are never folded into source,
//! compiler-contract, or runtime-contract digests.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A stable phase identifier shared by the front end and offline Rust backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelinePhase {
    Preprocess,
    Lex,
    Parse,
    Semantic,
    BytecodeGeneration,
    HirLowering,
    MirLowering,
    CanonicalNoisePlanning,
    RuntimeQualification,
    IntegrityValidation,
    CfgLowering,
    DerivativePreparation,
    Differentiation,
    DerivativeExtraction,
    NoisePlanning,
    StampPlanning,
    CfgOptimization,
    Scheduling,
    StampEmission,
    StateEmission,
    NoiseEmission,
    CheckpointFinalization,
    // Append phases to preserve the ordinal of existing serialized timings.
    StateRenumbering,
    ObservedCfgLowering,
    RowChargePlanning,
    RowChargeIntegration,
    RuntimeModelFinalization,
}

impl fmt::Display for PipelinePhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Preprocess => "preprocess",
            Self::Lex => "lex",
            Self::Parse => "parse",
            Self::Semantic => "semantic",
            Self::BytecodeGeneration => "bytecode_generation",
            Self::HirLowering => "hir_lowering",
            Self::MirLowering => "mir_lowering",
            Self::CanonicalNoisePlanning => "canonical_noise_planning",
            Self::RuntimeQualification => "runtime_qualification",
            Self::IntegrityValidation => "integrity_validation",
            Self::CfgLowering => "cfg_lowering",
            Self::DerivativePreparation => "derivative_preparation",
            Self::Differentiation => "differentiation",
            Self::DerivativeExtraction => "derivative_extraction",
            Self::NoisePlanning => "noise_planning",
            Self::StampPlanning => "stamp_planning",
            Self::CfgOptimization => "cfg_optimization",
            Self::Scheduling => "scheduling",
            Self::StampEmission => "stamp_emission",
            Self::StateEmission => "state_emission",
            Self::NoiseEmission => "noise_emission",
            Self::CheckpointFinalization => "checkpoint_finalization",
            Self::StateRenumbering => "state_renumbering",
            Self::ObservedCfgLowering => "observed_cfg_lowering",
            Self::RowChargePlanning => "row_charge_planning",
            Self::RowChargeIntegration => "row_charge_integration",
            Self::RuntimeModelFinalization => "runtime_model_finalization",
        })
    }
}

/// Elapsed time accumulated for one pipeline phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseTiming {
    pub phase: PipelinePhase,
    /// Monotonic elapsed time, saturated at `u64::MAX`.
    pub elapsed_nanos: u64,
}

/// Structural size of one CFG at a stable compiler-pipeline boundary.
///
/// These counts explain generated-source and compiler-cost changes without
/// depending on wall-clock timing. They are representation-level facts rather
/// than estimates of runtime work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfgStructureMetrics {
    pub value_count: u64,
    pub instruction_count: u64,
    pub block_count: u64,
    pub block_parameter_count: u64,
    pub branch_count: u64,
    pub lane_widen_count: u64,
}

/// One normalized canonical CFG region used to assess family-kernel sharing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelRegionMetric {
    pub fingerprint: String,
    pub instruction_count: u64,
    pub newton_instruction_count: u64,
}

/// Whether the intra-phase spans print.
///
/// [`PipelineMetrics::phases`] resolves a compile to phases, which says
/// *that* a phase is expensive and never *which pass inside it* is. The spans
/// below fill that in, under the two switches the phase-level trace already
/// reads, so a cost investigation turns one variable on and gets both
/// granularities. The answer is cached because a span sits inside per-equation
/// loops, where an environment lookup would itself be measurable.
pub(crate) fn fine_span_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("RSPICE_VERILOGA_PHASE_TRACE").is_some()
            || std::env::var_os("RSPICE_VERILOGA_CANONICAL_IR_PHASE_TRACE").is_some()
            || std::env::var_os("RSPICE_VERILOGA_COMPILE_TIMINGS").is_some()
    })
}

/// One named region inside a pipeline phase.
///
/// Disabled it holds `None` and does no clock reads at all, so a span may be
/// opened per equation without changing what an untraced compile costs. It
/// prints in the `timing <label> ...` shape [`crate::codegen`] already uses, so
/// one grep collects both.
pub(crate) struct FineSpan {
    label: &'static str,
    started: Option<web_time::Instant>,
}

impl FineSpan {
    #[inline]
    pub(crate) fn new(label: &'static str) -> Self {
        Self {
            label,
            started: fine_span_trace_enabled().then(web_time::Instant::now),
        }
    }

    /// Elapsed time so far, for a span whose total is accumulated across
    /// loop iterations rather than printed per iteration.
    #[inline]
    pub(crate) fn elapsed(&self) -> Duration {
        self.started
            .map_or(Duration::ZERO, |started| started.elapsed())
    }

    pub(crate) fn finish(self, detail: &str) {
        let Some(started) = self.started else {
            return;
        };
        report_fine_span(self.label, started.elapsed(), detail);
    }
}

/// Report a region whose time was accumulated by the caller.
pub(crate) fn report_fine_span(label: &str, elapsed: Duration, detail: &str) {
    if !fine_span_trace_enabled() {
        return;
    }
    eprintln!(
        "timing {label} elapsed={:.3}s{}{detail}",
        elapsed.as_secs_f64(),
        if detail.is_empty() { "" } else { " " }
    );
    use std::io::Write as _;
    let _ = std::io::stderr().flush();
}

/// Cooperative control surface for long-running compiler pipelines.
///
/// Implementations must make [`Self::is_cancelled`] cheap and thread-safe.
/// Phase callbacks execute on the compiler thread after a phase has completed;
/// they should not block.
pub trait PipelineControl: Send + Sync {
    fn is_cancelled(&self) -> bool;

    fn phase_completed(&self, _timing: PhaseTiming, _metrics: &PipelineMetrics) {}
}

/// Control object for callers that do not need cancellation or progress.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPipelineControl;

impl PipelineControl for NoPipelineControl {
    #[inline(always)]
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[cfg(any(test, feature = "rust-codegen"))]
static NO_PIPELINE_CONTROL: NoPipelineControl = NoPipelineControl;

impl PhaseTiming {
    pub fn elapsed(&self) -> Duration {
        Duration::from_nanos(self.elapsed_nanos)
    }
}

/// Structured measurements returned by compiler and transpiler entry points.
///
/// Counts that do not apply to a particular entry point remain zero. Phase
/// timings preserve execution order; [`Self::phase_elapsed_nanos`] sums a phase
/// if it occurred more than once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineMetrics {
    pub phases: Vec<PhaseTiming>,
    pub total_elapsed_nanos: u64,
    pub input_bytes: u64,
    pub preprocessed_bytes: u64,
    pub token_count: u64,
    pub top_level_item_count: u64,
    pub module_count: u64,
    pub dependency_count: u64,
    /// Primal CFG after charge recovery and before automatic differentiation.
    #[serde(default)]
    pub primal_cfg: CfgStructureMetrics,
    /// Differentiated CFG after every requested Jacobian lane is extracted.
    #[serde(default)]
    pub differentiated_cfg: CfgStructureMetrics,
    /// Final stamp CFG after the ordinary algebraic optimizer.
    #[serde(default)]
    pub optimized_cfg: CfgStructureMetrics,
    /// Optimized primal CFG used by the independent noise evaluator.
    #[serde(default)]
    pub noise_cfg: CfgStructureMetrics,
    /// Noise values by invalidation class: model, instance, temperature,
    /// timestep, and Newton.
    #[serde(default)]
    pub noise_invalidation_value_count: [u64; 5],
    /// Noise preprocessing instructions whose original value is already live
    /// in an accepted stamp preprocessing stage. This is the exact structural
    /// upper bound for sharing without adding arithmetic to stamp.
    #[serde(default)]
    pub noise_shared_preprocess_value_count: u64,
    /// Normalized final-CFG block fingerprints for family-sharing discovery.
    #[serde(default)]
    pub kernel_regions: Vec<KernelRegionMetric>,
    /// Model-card-controlled branches that shape Newton-stage work.
    #[serde(default)]
    pub model_structural_guard_count: u64,
    /// Per-instance-controlled branches that shape Newton-stage work.
    #[serde(default)]
    pub instance_structural_guard_count: u64,
    /// Newton-class CFG instructions control-dependent on static guards. A
    /// value guarded more than once is counted once per controlling guard,
    /// matching the repeated branch work a specializer can remove.
    #[serde(default)]
    pub structural_guard_newton_values: u64,
    /// Number of invalidation-class splits that safely fell back to the
    /// unsplit direct CFG because its control-flow projection was not total.
    #[serde(default)]
    pub invalidation_split_fallback_count: u64,
    /// Independent variables carried into automatic differentiation, including
    /// the limiter-correction lane when present.
    #[serde(default)]
    pub derivative_seed_count: u64,
    /// Optimized derivative values emitted as plain `f64`.
    #[serde(default)]
    pub scalar_derivative_value_count: u64,
    /// Optimized derivative values emitted as `Lanes<N>`, where `N >= 2`.
    #[serde(default)]
    pub packed_derivative_value_count: u64,
    /// Sum of live lane widths over optimized derivative values.
    #[serde(default)]
    pub derivative_lane_entry_count: u64,
    /// Widest optimized derivative value.
    #[serde(default)]
    pub max_derivative_width: u64,
    pub generated_rust_bytes: u64,
    pub generated_rust_lines: u64,
}

impl PipelineMetrics {
    pub fn phase_elapsed_nanos(&self, phase: PipelinePhase) -> u64 {
        self.phases
            .iter()
            .filter(|timing| timing.phase == phase)
            .fold(0_u64, |total, timing| {
                total.saturating_add(timing.elapsed_nanos)
            })
    }

    pub fn phase_elapsed(&self, phase: PipelinePhase) -> Duration {
        Duration::from_nanos(self.phase_elapsed_nanos(phase))
    }

    pub fn has_phase(&self, phase: PipelinePhase) -> bool {
        self.phases.iter().any(|timing| timing.phase == phase)
    }
}

/// A compilation product paired with the measurements that produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measured<T> {
    pub output: T,
    pub metrics: PipelineMetrics,
}

fn code_generation_checkpoint_at(
    control: &dyn PipelineControl,
    phase: PipelinePhase,
) -> Result<(), PipelineCancelled> {
    if control.is_cancelled() {
        Err(PipelineCancelled { phase })
    } else {
        Ok(())
    }
}

/// A pass over a whole module's assignments takes seconds on a large model,
/// so it asks between items rather than only when it is done.
pub(crate) fn code_generation_checkpoint(
    control: &dyn PipelineControl,
) -> Result<(), PipelineCancelled> {
    code_generation_checkpoint_at(control, PipelinePhase::BytecodeGeneration)
}

/// A pipeline stopped at a cooperative cancellation checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelineCancelled {
    /// Phase that would have started at the checkpoint.
    pub phase: PipelinePhase,
}

impl fmt::Display for PipelineCancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pipeline cancelled before phase {}", self.phase)
    }
}

impl std::error::Error for PipelineCancelled {}

pub(crate) struct MetricsRecorder<'a> {
    metrics: PipelineMetrics,
    control: &'a dyn PipelineControl,
}

#[cfg(any(test, feature = "rust-codegen"))]
impl MetricsRecorder<'static> {
    pub(crate) fn new(input_bytes: usize) -> Self {
        Self::with_control(input_bytes, &NO_PIPELINE_CONTROL)
    }
}

impl<'a> MetricsRecorder<'a> {
    pub(crate) fn with_control(input_bytes: usize, control: &'a dyn PipelineControl) -> Self {
        Self {
            metrics: PipelineMetrics {
                input_bytes: usize_to_u64(input_bytes),
                ..PipelineMetrics::default()
            },
            control,
        }
    }

    pub(crate) fn checkpoint(&self, phase: PipelinePhase) -> Result<(), PipelineCancelled> {
        code_generation_checkpoint_at(self.control, phase)
    }

    pub(crate) fn record(&mut self, phase: PipelinePhase, elapsed: Duration) {
        let elapsed_nanos = duration_nanos(elapsed);
        let timing = PhaseTiming {
            phase,
            elapsed_nanos,
        };
        self.metrics.phases.push(timing);
        self.metrics.total_elapsed_nanos = self
            .metrics
            .total_elapsed_nanos
            .saturating_add(elapsed_nanos);
        self.control.phase_completed(timing, &self.metrics);
    }

    pub(crate) fn metrics(&self) -> &PipelineMetrics {
        &self.metrics
    }

    pub(crate) fn metrics_mut(&mut self) -> &mut PipelineMetrics {
        &mut self.metrics
    }

    pub(crate) fn control(&self) -> &'a dyn PipelineControl {
        self.control
    }

    pub(crate) fn finish(self) -> PipelineMetrics {
        self.metrics
    }
}

pub(crate) fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn duration_nanos(value: Duration) -> u64 {
    u64::try_from(value.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_phases_are_accumulated_without_losing_order() {
        let mut recorder = MetricsRecorder::new(17);
        recorder.record(PipelinePhase::Lex, Duration::from_nanos(3));
        recorder.record(PipelinePhase::Parse, Duration::from_nanos(5));
        recorder.record(PipelinePhase::Lex, Duration::from_nanos(7));
        let metrics = recorder.finish();

        assert_eq!(metrics.input_bytes, 17);
        assert_eq!(metrics.total_elapsed_nanos, 15);
        assert_eq!(metrics.phase_elapsed_nanos(PipelinePhase::Lex), 10);
        assert_eq!(
            metrics
                .phases
                .iter()
                .map(|timing| timing.phase)
                .collect::<Vec<_>>(),
            vec![PipelinePhase::Lex, PipelinePhase::Parse, PipelinePhase::Lex]
        );
    }

    #[test]
    fn older_metrics_payloads_default_structural_guard_counts() {
        let mut encoded =
            serde_json::to_value(PipelineMetrics::default()).expect("serialize metrics");
        let object = encoded
            .as_object_mut()
            .expect("metrics serialize as an object");
        object.remove("model_structural_guard_count");
        object.remove("instance_structural_guard_count");
        object.remove("structural_guard_newton_values");
        object.remove("invalidation_split_fallback_count");
        object.remove("derivative_seed_count");
        object.remove("scalar_derivative_value_count");
        object.remove("packed_derivative_value_count");
        object.remove("derivative_lane_entry_count");
        object.remove("max_derivative_width");
        object.remove("primal_cfg");
        object.remove("differentiated_cfg");
        object.remove("optimized_cfg");

        let decoded: PipelineMetrics =
            serde_json::from_value(encoded).expect("deserialize an older metrics payload");
        assert_eq!(decoded.model_structural_guard_count, 0);
        assert_eq!(decoded.instance_structural_guard_count, 0);
        assert_eq!(decoded.structural_guard_newton_values, 0);
        assert_eq!(decoded.invalidation_split_fallback_count, 0);
        assert_eq!(decoded.derivative_seed_count, 0);
        assert_eq!(decoded.scalar_derivative_value_count, 0);
        assert_eq!(decoded.packed_derivative_value_count, 0);
        assert_eq!(decoded.derivative_lane_entry_count, 0);
        assert_eq!(decoded.max_derivative_width, 0);
        assert_eq!(decoded.primal_cfg, CfgStructureMetrics::default());
        assert_eq!(decoded.differentiated_cfg, CfgStructureMetrics::default());
        assert_eq!(decoded.optimized_cfg, CfgStructureMetrics::default());
    }
}
