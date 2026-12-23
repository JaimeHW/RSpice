//! Analysis engines for circuit simulation
//!
//! Provides:
//! - DC operating point and sweep
//! - AC small-signal frequency response
//! - Transient time-domain simulation
//! - Noise analysis (thermal, shot, flicker)
//! - Fourier/THD analysis
//! - Parametric sweeps
//! - Temperature analysis
//! - Measurement statements
//! - Monte Carlo statistical analysis
//! - Transfer function analysis
//! - Sensitivity analysis
//! - S-parameter analysis
//! - Pole-zero analysis

// One module per analysis, each a sibling.
//
// These used to be split across `core` and `advanced` submodules, both of
// which re-exported everything to this level anyway, so the directories were
// a hop that changed no path. The line they drew was not one the code
// enforced: `distortion` and `stb` are no less advanced than `noise`, and
// deciding which of the two to open was guesswork.
pub mod ac;
pub mod acmatch;
mod assertions;
pub(crate) use assertions::load_vector_file;
pub mod dc;
pub mod dcmatch;
pub mod distortion;
pub mod error;
pub mod floquet;
pub mod fourier;
// Frequency-table results are published from `engine`; measurements here
// consume them, so the types live at this layer.
pub(crate) mod frequency_data;
pub mod frequency_grid;
pub mod harmonic_balance;
pub mod hbxf;
pub mod measure;
mod measure_file;
pub use measure_file::bind_error_measurement_reference;
pub mod measure_signals;
mod measure_units;
pub use measure_units::{MeasurementUnit, MeasurementUnits, expression_unit, measurement_units};
pub mod monte_carlo;
pub mod noise;
pub mod pac;
mod phase;
pub mod pnoise;
pub mod pole_zero;
pub mod pss;
pub mod pxf;
pub mod quasi_periodic;
pub mod s_param;
pub mod sensitivity;
pub mod signal_integrity;
pub mod stb;
pub mod temperature;
pub mod transfer;
pub mod transient;
pub(crate) mod whole_turns;
mod working_memory;
pub(crate) use working_memory::confirm_working_values;

pub use acmatch::{AcMatchContributor, AcMatchPoint, AcMatchResult};
pub use dcmatch::{DcMatchContributor, DcMatchResult, DcMatchScope};
pub use floquet::{
    FLOQUET_UNIT_CIRCLE_BAND, FloquetOrbitKind, FloquetSpectrumCertificate,
    FloquetSpectrumEvidence, FloquetStabilityVerdict, classify_floquet_stability,
    select_autonomous_phase_mode,
};
pub use frequency_grid::FrequencyGridError;
pub use monte_carlo::{
    Distribution, MonteCarloConfig, MonteCarloResult, MonteCarloRunner, Tolerance,
    VariableStatistics, VariationSet,
};
pub use noise::{
    IntegratedContribution, IntegratedNoise, NOISE_MECHANISM_MAX_BYTES, NoiseContribution,
    NoiseContributionKind, NoiseContributionProbe, NoiseContributionProbeError, NoiseResult,
    NoiseSource, NoiseSourceIdentity, NoiseSourceType, NoiseTotals, PortNoiseCorrelationResult,
    is_persistable_noise_mechanism,
};
pub use pac::{ConversionMatrix, PacConfig, PacError, PacResult, PacSweepType};
pub use pole_zero::{
    Matrix as PzMatrix, PoleZeroAnalysisError, PoleZeroAnalyzer, PoleZeroConfig, PoleZeroResult,
    RootSetEvidence, SpectrumCertificate, StabilityVerdict,
};
pub use pss::{
    FloquetSpectrumError, PeriodDetector, PeriodEstimate, PeriodicWaveform, PssColumnKind,
    PssConfig, PssDeviceTrace, PssResult, PssStabilityVerdict, ShootingNewtonSolver, ShootingState,
};
pub use pxf::{PxfConfig, PxfError, PxfResult, PxfSweepType, TransferPoint};
pub use s_param::{
    NetworkError, Port, PortError, SMatrix, SParameterPort, SParameterResult, TwoPortNoise,
    collect_ports, derive_two_port_noise, invert_complex_matrix, set_excitations,
};
pub use sensitivity::{
    AcSensitivity, AcSensitivityOutput, AcSensitivityResult, ElementDesc, ElementType, Sensitivity,
    SensitivityAnalysisError, SensitivityAnalyzer, SensitivityResult, SensitivityUnavailability,
    SensitivityValue,
};
pub use stb::{
    BodePoint, CrossoverMargin, NyquistPoint, StabilityMargins, StbAnalysisError, StbAnalyzer,
    StbConfig, StbConfigError, StbResult, StbSweepType,
};
pub use temperature::{ResistorTempCoeffs, TemperatureContext};
pub use transfer::{
    SourceTransfer, SweptTransferResult, TransferFunctionResult, TransferSourceQuantity,
};
pub use {
    ac::AcResult,
    assertions::{
        AssertViolation, AssertionReport, SamplesAfterStop, TranAssertStream,
        applicable as applicable_assertions, evaluate_dc_assertions, evaluate_op_assertions,
        evaluate_tran_assertions,
    },
    dc::{DcAnalysis, DcSweep},
    distortion::{
        DistortionAnalysisResult, DistortionPointResult, DistortionProduct, DistortionProductResult,
    },
    fourier::{
        FourierAnalysis, FourierConfig, FourierError, FourierMethod, FourierRecord, FourierResult,
        HarmonicComponent,
    },
    harmonic_balance::{
        HbConfig, HbContinuationLimitation, HbError, HbFft, HbPhaseProjectionError, HbPhaseState,
        HbReactiveKind, HbReactivePhaseState, HbReactiveSpectrum, HbResult, HbSolver,
        HbSolverState, HbTone, SpectralBranchCurrent, SpectralVoltage,
    },
    measure::{
        ContinuousMeasureAggregatePolicy, ContinuousMeasureCoordinate,
        ContinuousMeasureFailureMetadata, ContinuousMeasureRecord, ContinuousMeasureResult,
        ContinuousMeasureVerificationFailure, EdgeType, ErrorFunctionNorm, EventOccurrence,
        ExtremaOutput, FileErrorNorm, MeasureEngine, MeasureOperand, MeasurePrintPolicy,
        MeasureResult, MeasureStatement, MeasureType, TranContinuousStream, TranMeasureStream,
        TrigSpec, TriggerEvent, WhenCondition, canonical_measure_signal_name,
    },
    measure_signals::{
        AcSweepSeries, DcSweepSeries, EquationMeasureTrace, NoiseSweepSeries,
        digital::tran_print_operands_read_digital_nodes, evaluate_ac_continuous_measurements,
        evaluate_ac_continuous_measurements_with_limits_and_abort,
        evaluate_ac_equation_measurements, evaluate_ac_measurements,
        evaluate_ac_measurements_with_abort, evaluate_ac_printed_measures_with_limits_and_abort,
        evaluate_ac_table_continuous_measurements_with_limits_and_abort,
        evaluate_ac_table_measurements_with_abort, evaluate_dc_continuous_measurements,
        evaluate_dc_continuous_measurements_with_limits_and_abort,
        evaluate_dc_continuous_measurements_with_parameter_contexts,
        evaluate_dc_continuous_measurements_with_parameter_contexts_limits_and_abort,
        evaluate_dc_equation_measurements, evaluate_dc_measurements,
        evaluate_dc_measurements_with_abort, evaluate_dc_measurements_with_parameter_contexts,
        evaluate_dc_measurements_with_parameter_contexts_and_abort,
        evaluate_dc_output_requests_with_abort, evaluate_fft_measurements_with_abort,
        evaluate_noise_continuous_measurements,
        evaluate_noise_continuous_measurements_with_limits_and_abort,
        evaluate_noise_equation_measurements, evaluate_noise_measurements,
        evaluate_noise_measurements_with_abort,
        evaluate_noise_table_continuous_measurements_with_limits_and_abort,
        evaluate_noise_table_measurements_with_abort, evaluate_op_measurements_with_abort,
        evaluate_tran_continuous_measurements,
        evaluate_tran_continuous_measurements_with_limits_and_abort,
        evaluate_tran_equation_measurements, evaluate_tran_four_output_requests_with_abort,
        evaluate_tran_measurements, evaluate_tran_measurements_with_abort,
        evaluate_tran_measurements_with_limits_and_abort, evaluate_tran_output_requests_with_abort,
        evaluate_tran_remeasurements, tran_four_operands_read_other_rows,
        tran_print_operands_read_other_rows, transient_signal_map, unevaluated_measurements,
    },
};

use crate::Value;

/// Common analysis configuration
#[derive(Debug, Clone)]
pub struct AnalysisConfig {
    /// Convergence tolerance
    pub tolerance: Value,
    /// Maximum iterations for nonlinear solve
    pub max_iterations: usize,
    /// Enable verbose output
    pub verbose: bool,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            tolerance: 1e-9,
            max_iterations: 50,
            verbose: false,
        }
    }
}
