//! Runtime simulation results and projections over exact engine evidence.

use std::collections::HashMap;

mod checks;
mod measurements;
mod precision;
mod qpac;
mod qpnoise;
pub mod qpss;
mod qpxf;
mod stb;
#[cfg(test)]
pub(crate) mod test_fixtures;
#[cfg(test)]
mod units_tests;
pub use checks::SimulationChecks;
pub(crate) use precision::{holds_single, single};

pub use rspice_results::fft::recorded::RecordedFftSpectrum;
pub use rspice_results::waveform::SampledWaveform;

/// The results store a transient wrote its rows to as it ran: one segment file that its time axis
/// and waveforms read, deleted with the last of them.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientStoreReceipt {
    /// The segment file.
    pub path: std::path::PathBuf,
    /// The rows it holds.
    pub rows: u64,
    /// Its size in bytes.
    pub bytes: u64,
    /// The logical digest of its rows and events, which does not depend on how they were coded.
    pub digest: Option<[u8; 32]>,
    /// Why the run ended before its stop time, keeping the rows it had written.
    pub stopped: Option<TransientStoreStop>,
}

/// A transient its results store stopped: the volume holding the store filled, or the run's
/// results reached its plan's storage budget.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientStoreStop {
    /// The time of the last row kept.
    pub at: Option<f64>,
    /// The bytes the volume had free when the run ended, when the host can say.
    pub free: Option<u64>,
    /// The plan's storage budget, when it stopped the run rather than the volume.
    pub budget: Option<StorageBudgetReached>,
}

/// The storage budget a run's plan set, which its results reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageBudgetReached {
    /// The bytes the plan lets the run keep.
    pub budget: u64,
    /// The bytes the run's results store held, across every analysis of the run, when it stopped.
    pub written: u64,
}

/// The waveform a stability run retains its Nyquist contour under.
///
/// This is a contract between two modules that never meet: the run writes the
/// contour into its result's waveform map, and the post-run population reads
/// it back out by name to seed the Nyquist sheet. Nothing compiles the pair
/// together, so as two independent string literals a rename on either side
/// left the sheet quietly showing nothing at all. It lives here, beside the
/// result the name is a key into, so both ends resolve the same constant.
pub const STB_NYQUIST_CONTOUR_WAVEFORM: &str = "Nyquist L(jw)";

/// The waveforms a PSS run displays, as the period lists them, with the
/// display name, samples and unit of each: every listed net but ground, then
/// every current, then every module variable the run kept (`X1:gm`). The
/// run's waveform map and the retained orbit it is checked against read this
/// one list.
pub(crate) fn pss_display_columns(
    result: &rspice_core::analysis::PssResult,
) -> Vec<(String, &[f64], &str)> {
    result
        .listed_waveforms()
        .into_iter()
        .filter_map(|(name, waveform, kind)| match kind {
            rspice_core::analysis::PssColumnKind::Voltage
                if name == "0" || name.eq_ignore_ascii_case("gnd") =>
            {
                None
            }
            rspice_core::analysis::PssColumnKind::Voltage => {
                Some((format!("V({name})"), waveform.values.as_slice(), "V"))
            }
            rspice_core::analysis::PssColumnKind::Current => {
                Some((format!("I({name})"), waveform.values.as_slice(), "A"))
            }
        })
        .chain(
            result
                .module_variables()
                .map(|(trace, units)| (trace.name(), trace.values.as_slice(), units)),
        )
        .collect()
}

pub use rspice_results::simulation_values::{
    DigitalEventPoint, EventNodeHistory, RealEventPoint, TransferFunctionQuantity,
    TransferFunctionScalar,
};

pub use rspice_results::events::TransientEventHistory;

//=============================================================================
// Simulation Result Container
//=============================================================================

/// Container for all simulation results
#[derive(Debug, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "result variants preserve the existing typed payload shape"
)]
pub enum SimulationResult {
    /// DC operating point. Boxed: the operating-point result is three
    /// times the next largest variant, and every result value paid for it.
    DcOp(Box<DcOpResult>),

    /// DC sweep results
    DcSweep {
        /// Exact curve identities and traversal; absent on legacy/imported data.
        evidence: Option<std::sync::Arc<rspice_results::dc_sweep::DcSweepEvidence>>,
        /// Sweep variable name
        sweep_var: String,
        /// Sweep values
        sweep_values: Vec<f64>,
        /// Waveforms indexed by signal name
        waveforms: HashMap<String, SampledWaveform>,
        /// Evaluated `.MEAS DC` results.
        measurements: Vec<rspice_core::MeasureResult>,
        /// The HDL severity records and `.ASSERT DC` reports of the sweep.
        checks: SimulationChecks,
    },

    /// Transient analysis results
    Transient {
        /// Time vector, shared by every waveform: in memory, or a window of the run's results
        /// store.
        time: rspice_results::waveform::WaveformValues,
        /// Waveforms indexed by signal name
        waveforms: HashMap<String, SampledWaveform>,
        /// Evaluated `.MEAS TRAN` results.
        measurements: Vec<rspice_core::MeasureResult>,
        /// Exact shooting-PSS numerical state when this transient-shaped
        /// result was produced by PSS. Ordinary transient results carry none.
        periodic_state: Option<std::sync::Arc<rspice_core::engine::PssOperatingPoint>>,
        /// What the solver had to do to produce these waveforms.
        ///
        /// Source times remain tied to the engine trajectory after cropping
        /// or projection. Force-accepted points converged in Newton but failed
        /// the local truncation error test. Missing evidence means unknown.
        convergence: Option<
            std::sync::Arc<rspice_results::convergence_quality::TransientConvergenceEvidence>,
        >,
        /// Committed XSPICE event histories, when the deck has event nodes.
        ///
        /// Events keep their own sparse schedule instead of being resampled
        /// onto `time`: the instant a digital node changed is the datum, and
        /// the analog grid would only approximate it.
        events: TransientEventHistory,
        /// Spectra the engine computed for the `.fft` cards this solve carried.
        ///
        /// Recorded rather than derived: a `.fft` card makes every requested
        /// sample time a solver stop, so its spectrum belongs to this solve and
        /// nothing downstream can reproduce it from the retained waveforms.
        /// Empty for a transient that carried no card, which is every transient
        /// with no bound FFT analysis.
        spectra: Vec<std::sync::Arc<RecordedFftSpectrum>>,
        /// What the deck's HDL designs printed as this solve accepted its
        /// points: `$display` and its kin, severity
        /// reports and finish notices, in emission order. Bounded at 64 MiB of
        /// text; an overflow ends in one explicit truncation record. Empty for
        /// a transient with no HDL design and for a PSS rebuild. A result
        /// that crossed the browser worker keeps only its `$error` and
        /// `$fatal` records: the rest streamed to the run log as it ran.
        hdl_output: Vec<rspice_core::config::HdlOutputRecord>,
        /// The waveforms that read a module instance's variable, `X1:vdiff`: those the
        /// engine found the instance's module declares, which a reader tells from a node
        /// named alone by this list, never by their spelling. In sorted order; empty for a
        /// solve that keeps none.
        module_variables: Vec<String>,
        /// The HDL severity records and `.ASSERT TRAN` reports of the solve,
        /// the assertions evaluated over its whole accepted trajectory. Empty
        /// for a PSS rebuild and the other analyses that reuse this shape.
        checks: SimulationChecks,
        /// The results store the solve wrote its rows to, which its time axis and waveforms read;
        /// `None` for a transient kept in memory.
        store: Option<TransientStoreReceipt>,
    },

    /// AC analysis results
    Ac {
        /// Quality of a transient source used to derive this spectrum, when available.
        convergence: Option<
            std::sync::Arc<rspice_results::convergence_quality::TransientConvergenceEvidence>,
        >,
        /// Frequency vector
        frequencies: Vec<f64>,
        /// Complex waveforms indexed by signal name
        waveforms: HashMap<String, SampledWaveform>,
        /// Evaluated `.MEAS AC` results (against magnitude data).
        measurements: Vec<rspice_core::MeasureResult>,
        /// Resolved power-wave references for SP/PSP/HBSP; absent for ordinary AC.
        reference_impedances_ohm: Option<Vec<f64>>,
        /// Temperature qualifying SP Norton covariance and two-port noise factors.
        noise_reference_temperature_kelvin: Option<f64>,
    },

    /// Harmonic-balance spectra plus the exact retained numerical state used
    /// by HB-dependent analyses. Display behavior matches frequency-domain
    /// AC data; the operating point is an execution artifact, not a trace.
    HarmonicBalance {
        frequencies: Vec<f64>,
        waveforms: HashMap<String, SampledWaveform>,
        measurements: Vec<rspice_core::MeasureResult>,
        operating_point: std::sync::Arc<rspice_core::engine::HbOperatingPoint>,
    },

    /// Complete quasi-periodic response, plus the selected tuple display.
    Qpac {
        /// Probe offsets, not the translated physical frequencies.
        frequencies: Vec<f64>,
        waveforms: HashMap<String, SampledWaveform>,
        response: std::sync::Arc<rspice_core::engine::QpacAnalysisResult>,
    },

    /// Complete physical noise evidence and all requested measurement outputs.
    /// Complete loop-gain evidence. Nullable Bode ordinates are retained with their raw samples.
    Stb {
        response: std::sync::Arc<rspice_core::analysis::stb::StbResult>,
        measurements: Vec<rspice_core::MeasureResult>,
    },
    Qpnoise {
        /// Physical output frequencies, including negative values and zero.
        frequencies: Vec<f64>,
        waveforms: HashMap<String, SampledWaveform>,
        response: std::sync::Arc<rspice_core::engine::QpnoiseAnalysisResult>,
    },

    Qpxf {
        /// Physical output frequencies, including negative values and zero.
        frequencies: Vec<f64>,
        waveforms: HashMap<String, SampledWaveform>,
        response: std::sync::Arc<rspice_core::engine::QpxfAnalysisResult>,
    },

    /// Independent-tone spectra with the signed tuple for every displayed bin
    /// and the complete MNA operating point for persistence and consumers.
    Qpss {
        frequencies: Vec<f64>,
        tuples: Vec<Vec<i32>>,
        waveforms: HashMap<String, SampledWaveform>,
        operating_point: std::sync::Arc<rspice_core::engine::QpssOperatingPoint>,
    },

    /// Noise analysis results
    Noise {
        /// Explicit spectrum unit; absent on imported or historical data.
        output_unit: Option<rspice_core::analysis::MeasurementUnit>,
        /// Frequency vector
        frequencies: Vec<f64>,
        /// Output noise spectral density (V²/Hz or A²/Hz)
        output_noise: Vec<f64>,
        /// An oscillator's carrier-normalized single-sideband phase noise
        /// L(f) in dBc/Hz, on `frequencies`; `output_noise` is then the PM
        /// noise that phase noise puts on the output. `None` for every other
        /// noise run.
        phase_noise: Option<Vec<f64>>,
        /// Input-referred noise (optional)
        input_noise: Option<Vec<f64>>,
        /// Noise contributors by source
        contributors: HashMap<String, Vec<f64>>,
        /// Ranked band-integrated contributor summary (per device and
        /// mechanism), when the analysis provides it.
        summary: Option<rspice_results::noise::NoiseSummary>,
        /// Evaluated `.MEAS NOISE` results. Periodic-noise analyses leave
        /// this empty until their own measurement grammar is supported.
        measurements: Vec<rspice_core::MeasureResult>,
    },

    /// Pole-zero analysis results
    PoleZero {
        /// Poles (complex values)
        poles: Vec<(f64, f64)>,
        /// Zeros (complex values)
        zeros: Vec<(f64, f64)>,
        /// Completeness and numerical qualification evidence for `poles`.
        pole_evidence: rspice_results::pole_zero::PoleZeroRootSetEvidence,
        /// Completeness and numerical qualification evidence for `zeros`.
        zero_evidence: rspice_results::pole_zero::PoleZeroRootSetEvidence,
        /// Finite DC transfer gain, when the selected transfer has one.
        gain: Option<f64>,
    },

    /// Linearized DC mismatch spread and its ranked contributors.
    ///
    /// The whole answer is the evidence: `.DCMATCH` produces five standard
    /// deviations and one ranked table, no waveform, and nothing a viewer
    /// should re-derive.
    DcMismatch {
        evidence: std::sync::Arc<rspice_results::dc_mismatch::DcMismatchEvidence>,
    },

    /// The spread mismatch puts on an AC response at every frequency of the
    /// band, with its ranked contributors. As for DC, the evidence is the
    /// whole answer.
    AcMismatch {
        evidence: std::sync::Arc<rspice_results::ac_mismatch::AcMismatchEvidence>,
    },

    /// One `.SENS` study, exactly as the engine's complete entries answered
    /// it: one filter, one grid, and one column per variable per point.
    SensitivityStudy {
        evidence: std::sync::Arc<rspice_results::sensitivity::SensitivityStudyEvidence>,
    },

    /// Scalar DC small-signal transfer function around the converged
    /// operating point.
    TransferFunction {
        input_source: String,
        output_expression: String,
        input_quantity: TransferFunctionQuantity,
        output_quantity: TransferFunctionQuantity,
        input_unit: String,
        output_unit: String,
        normalization: rspice_simulation_contract::analysis_spec::TfNormalization,
        accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy,
        gain: Option<TransferFunctionScalar>,
        input_resistance: Option<TransferFunctionScalar>,
        output_resistance: Option<TransferFunctionScalar>,
        nominal_input: Option<f64>,
        nominal_output: Option<f64>,
    },

    /// Monte Carlo statistical analysis results.
    MonteCarlo {
        /// Effective random seed used by the Monte Carlo engine.
        seed: u64,
        /// Number of samples requested by .MC
        runs_requested: usize,
        /// Number of converged runs completed
        runs_completed: usize,
        /// Number of failed/non-converged runs
        num_failures: usize,
        /// Whether all runs converged according to engine summary
        all_converged: bool,
        /// Per-variable statistical summaries
        variables: Vec<MonteCarloVariableResult>,
        /// What each retained trial measured, with the trial's own identity.
        ///
        /// Per-variable statistics describe the distribution; they cannot say
        /// which trial produced the worst value or how many trials held a
        /// bound. A specification judging a distribution needs both, so the
        /// trials keep their measurements rather than only their moments.
        member_measurements: Vec<rspice_results::family_measurements::FamilyMemberMeasurements>,
        /// What each trial drew, quantity by quantity.
        draws: Option<rspice_results::monte_carlo_draws::MonteCarloDraws>,
    },

    /// Parametric sweep result (including .STEP TEMP).
    Parametric {
        /// Sweep target label (e.g., PARAM rload, TEMP)
        target: String,
        /// Sweep values in execution order
        sweep_values: Vec<f64>,
        /// Waveforms indexed by signal name
        waveforms: HashMap<String, SampledWaveform>,
        /// What each point that did not solve failed on, by the point's name.
        failed_points: Vec<String>,
        /// What each swept point measured, with the point's own identity.
        member_measurements: Vec<rspice_results::family_measurements::FamilyMemberMeasurements>,
    },

    /// Corner sweep result.
    Corner {
        /// X-axis values in execution order.
        x_values: Vec<f64>,
        /// X-axis label (e.g. Temperature, Corner Index).
        x_label: String,
        /// X-axis unit (e.g. C for temperature).
        x_unit: String,
        /// Corner temperatures (Celsius) in execution order.
        temperatures_c: Vec<f64>,
        /// Corner labels in execution order (e.g. `TT_1.000000V_25.000000C`).
        corner_labels: Vec<String>,
        /// Waveforms indexed by signal name
        waveforms: HashMap<String, SampledWaveform>,
        /// Number of failed corners
        num_failures: usize,
        /// What each corner measured, with the corner's own identity.
        member_measurements: Vec<rspice_results::family_measurements::FamilyMemberMeasurements>,
    },

    /// Optimization analysis result.
    Optimization {
        /// Iteration axis values.
        iterations: Vec<f64>,
        /// Waveforms indexed by signal name.
        waveforms: HashMap<String, SampledWaveform>,
        /// Best cost reached.
        best_cost: f64,
        /// Best variable values.
        best_variables: HashMap<String, f64>,
        best_objectives: Vec<rspice_results::optimization::OptimizationObjectiveObservation>,
        best_constraints: Vec<rspice_results::optimization::OptimizationConstraintObservation>,
        /// Whether convergence criterion was met.
        converged: bool,
    },

    /// One recorded `.FFT` spectrum, selected from the transient that
    /// computed it. The analysis runs no solve of its own, so the numbers here
    /// are the bound transient's; its convergence evidence travels with them.
    Fft {
        spectrum: std::sync::Arc<RecordedFftSpectrum>,
        convergence: Option<
            std::sync::Arc<rspice_results::convergence_quality::TransientConvergenceEvidence>,
        >,
    },

    /// Scalar-only result payload for analyses that report measurements
    /// without generating waveform families.
    MeasurementsOnly {
        /// Associated measurements
        measurements: HashMap<String, f64>,
    },
}

impl Default for SimulationResult {
    fn default() -> Self {
        Self::MeasurementsOnly {
            measurements: HashMap::new(),
        }
    }
}

/// DC operating point data with the exact applied solve and retention contract.
#[derive(Debug, Clone, Default)]
pub struct DcOpResult {
    /// Exact solve, annotation, and retention contract applied to this result.
    pub configuration: rspice_simulation_contract::config::OpConfig,

    /// Number of authored startup directives validated before any selected
    /// ignore/validate-only execution filtering was applied.
    pub validated_startup_directives: usize,

    /// Exact core MNA ordering and values. Ground is omitted; node values are
    /// followed by branch values. This is retained so a later compatible OP
    /// can use the converged state without reconstructing order from maps.
    pub mna_node_names: Vec<String>,
    pub mna_branch_names: Vec<String>,
    pub mna_solution: Vec<f64>,

    /// Node voltages
    pub node_voltages: HashMap<String, f64>,

    /// The units of each node value that is not in volts (`K` on a thermal
    /// net), by node name.
    pub node_units: HashMap<String, String>,

    /// Branch currents
    pub branch_currents: HashMap<String, f64>,

    /// The power of the circuit's parts at the point.
    pub power: Option<rspice_results::operating_point::PowerBalance>,

    /// Per-device operating-point report from the engine (bias and
    /// small-signal parameters with regions, in netlist order) — the data
    /// behind the OP inspector.
    pub device_report: Option<rspice_core::circuit::DeviceOpReport>,

    /// What the deck's `.MEAS OP` statements read at the point.
    pub measurements: Vec<rspice_core::MeasureResult>,

    /// The HDL severity records and `.ASSERT OP` reports of the solve.
    pub checks: SimulationChecks,
}

impl DcOpResult {
    /// The node values and the currents of the point, each in its own unit
    /// and sorted by name: the solve hands them over in no order of its own,
    /// so every point of a run lists them in one order.
    pub fn values(
        &self,
    ) -> (
        Vec<rspice_results::operating_point::OperatingPointValue>,
        Vec<rspice_results::operating_point::OperatingPointValue>,
    ) {
        use rspice_results::operating_point::OperatingPointValue;
        let sorted = |mut values: Vec<OperatingPointValue>| {
            values.sort_by(|left, right| left.name.cmp(&right.name));
            values
        };
        let nodes = self
            .node_voltages
            .iter()
            .map(|(name, &value)| OperatingPointValue {
                name: format!("V({name})"),
                value,
                // A thermal net's value is a temperature, in kelvin.
                unit: self
                    .node_units
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| "V".to_owned()),
            })
            .collect();
        let currents = self
            .branch_currents
            .iter()
            .map(|(name, &value)| OperatingPointValue {
                name: format!("I({name})"),
                value,
                unit: "A".to_owned(),
            })
            .collect();
        (sorted(nodes), sorted(currents))
    }
}

/// Monte Carlo samples and their per-variable statistics.
#[derive(Debug, Clone)]
pub struct MonteCarloVariableResult {
    /// Confidence in the mean, with estimator and successful-trial population.
    pub mean_confidence: Option<rspice_results::monte_carlo::MonteCarloMeanConfidence>,
    /// Variable name (e.g., V(out), I(V1))
    pub name: String,
    /// Exact finite sample values in engine execution order.
    pub samples: Vec<f64>,
    /// Arithmetic mean over converged runs
    pub mean: f64,
    /// Standard deviation
    pub std_dev: f64,
    /// Minimum observed value
    pub min: f64,
    /// Maximum observed value
    pub max: f64,
    /// Histogram counts for post-processing/visualization
    pub histogram: Vec<usize>,
    /// Histogram bin edges (length = histogram.len() + 1)
    pub bin_edges: Vec<f64>,
}

impl SimulationResult {
    /// What the run's checks reported, on the results that carry them: an
    /// operating point, a DC sweep and a transient.
    pub fn checks(&self) -> Option<&SimulationChecks> {
        match self {
            Self::DcOp(result) => Some(&result.checks),
            Self::DcSweep { checks, .. } | Self::Transient { checks, .. } => Some(checks),
            _ => None,
        }
    }

    /// The results store a transient wrote its rows to, where it wrote one.
    pub fn transient_store(&self) -> Option<&TransientStoreReceipt> {
        match self {
            Self::Transient { store, .. } => store.as_ref(),
            _ => None,
        }
    }

    pub fn transient_convergence(
        &self,
    ) -> Option<&std::sync::Arc<rspice_results::convergence_quality::TransientConvergenceEvidence>>
    {
        match self {
            Self::Transient { convergence, .. }
            | Self::Ac { convergence, .. }
            // A recorded FFT runs no solve of its own, so the quality of the
            // transient that computed it is the only quality it has.
            | Self::Fft { convergence, .. } => convergence.as_ref(),
            _ => None,
        }
    }
}
