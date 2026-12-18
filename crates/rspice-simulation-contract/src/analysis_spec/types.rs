//! Analysis specification types.

use crate::config::FrequencySweep;
use crate::config::{NoiseContributionDetail, NoiseIntegrationMode, NoiseSweepType};
use crate::config::{
    OpAccuracy, OpAnnotation, OpDeviceDetail, OpHomotopy, OpInitialGuess, OpNodeInitialization,
    OpPreviousState, OpRunPointContext, OpSaveDevice, OpTemperatureMode,
};
use crate::options::IntegrationMethod;
use serde::{Deserialize, Serialize};

use crate::config::SensitivitySweepSpec;

pub use crate::analysis_spec_values::PssMethod;

pub use crate::envelope_policy::{
    EnvelopeAdaptiveMode, EnvelopeExtractionPath, EnvelopeInitialPeriodicSolve,
};

const fn default_pss_stabilization_cycles() -> usize {
    20
}

const fn default_pss_shooting_points() -> usize {
    512
}

/// The line-search step floor a harmonic-balance specification sealed before
/// the form could author one ran at.
///
/// A literal rather than a read of the engine's current default, because the
/// value has to stay the one that specification's run actually used: this is
/// the number the HB line search backtracked to while it was hardcoded, and a
/// default that tracked the engine would silently re-solve a sealed manifest
/// at whatever floor the engine grew later.
const fn hb_min_damping_default() -> f64 {
    0.01
}

/// Every harmonic-balance run sealed before the form could author this one
/// solved with the exact real-split Jacobian, which is the engine's own
/// default. Same argument as above for the literal.
const fn hb_use_exact_jacobian_default() -> bool {
    true
}

// The engine's own `.PSS` card defaults, so a request that never stated one
// restores as the run the engine gave it.
const fn default_pss_max_iterations() -> usize {
    100
}

const fn default_pss_abstol() -> f64 {
    1.0e-12
}

const fn default_pss_damping() -> f64 {
    1.0
}

const fn default_pss_max_period_change() -> f64 {
    0.1
}

const fn default_true() -> bool {
    true
}

const fn default_periodic_network_reltol() -> f64 {
    1.0e-3
}

const fn default_periodic_network_abstol() -> f64 {
    1.0e-12
}

fn default_noise_reference_node() -> String {
    "0".to_owned()
}

pub use crate::analysis_spec_values::{
    OptimizationAlgorithm, OptimizationGoal, OptimizationVariable, SpPort, TfAccuracy,
    TfNormalization,
};

pub use crate::quasi_periodic_controls::HbToneSpec;

/// Where a trial's variation comes from.
///
/// The two sources are not two spellings of one thing. One states the spread
/// here and applies it to the deck's eligible parameters; the other takes the
/// spread from the deck, which is how a PDK expresses it.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum McVariationSource {
    /// Perturb the deck's eligible `.param` values by the spread stated below.
    /// Model cards are not touched.
    #[default]
    ParameterTolerance,
    /// Redraw the deck's own `agauss`/`gauss`/`unif` expressions from a fresh
    /// seed each trial, model cards included. The deck states the spread, so
    /// the distribution and spread controls below do not apply.
    DeckStatistics,
}

impl McVariationSource {
    pub const ALL: [Self; 2] = [Self::ParameterTolerance, Self::DeckStatistics];

    /// Whether the distribution and spread controls reach this trial's engine.
    pub const fn uses_stated_spread(self) -> bool {
        matches!(self, Self::ParameterTolerance)
    }
}

/// Strongly-typed analysis request used by queue execution.
///
/// This removes hidden/default execution parameters from the run executor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnalysisSpec {
    /// Compatibility representation written by plans before OP acquired its
    /// typed eight-field payload. Current code never emits this variant and
    /// executes it with the exact current default contract.
    #[serde(rename = "DcOp")]
    LegacyDcOp,
    /// DC operating point with an exact solve and retention contract.
    #[serde(rename = "DcOpConfigured")]
    DcOp {
        temperature_mode: OpTemperatureMode,
        temperature_celsius: f64,
        initial_guess: OpInitialGuess,
        node_initialization: OpNodeInitialization,
        homotopy: OpHomotopy,
        annotation: OpAnnotation,
        device_detail: OpDeviceDetail,
        save_device_op: OpSaveDevice,
        accuracy: OpAccuracy,
        selected_devices: Vec<String>,
        previous_state: Option<OpPreviousState>,
        violation_devices: Vec<String>,
        violation_source_content_digest: Option<rspice_vocabulary::product::ContentDigest>,
        run_point: OpRunPointContext,
        #[serde(default, skip_serializing_if = "crate::config::OpBiasFiles::is_empty")]
        bias_files: crate::config::OpBiasFiles,
    },
    /// DC sweep
    DcSweep {
        source_name: String,
        start: f64,
        stop: f64,
        step: f64,
        /// The sources swept around the primary one, nearest it first.
        #[serde(default)]
        outer: Vec<crate::config::DcOuterSweep>,
        /// Sweep to `stop` and then back to `start` as one continued solve.
        ///
        /// Defaulted on read: every run recorded before retracing existed was
        /// one-way, which is exactly what `false` means, so an old project
        /// loads as the analysis it actually ran.
        #[serde(default)]
        hysteresis: bool,
        #[serde(default)]
        modes: crate::config::DcSweepModes,
    },
    /// AC analysis
    Ac {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
    },
    /// AC analysis at explicit table-provided frequency points
    AcData {
        table_name: String,
        frequencies: Vec<f64>,
        #[serde(default)]
        table_options: crate::config::AcDataTableOptions,
    },
    /// Distortion analysis
    Disto {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        f2_over_f1: Option<f64>,
    },
    /// Transient analysis
    Transient {
        stop_time: f64,
        step_time: f64,
        start_time: f64,
        max_timestep: Option<f64>,
        uic: bool,
    },
    /// Noise analysis
    Noise {
        output_node: String,
        /// Exact differential-output reference. Legacy specifications default
        /// to canonical ground; no live UI singleton is consulted.
        #[serde(default = "default_noise_reference_node")]
        reference_node: String,
        /// Independent source used to normalize input-referred density.
        /// Empty legacy values deliberately fail validation instead of being
        /// guessed from mutable setup state.
        #[serde(default)]
        input_source: String,
        start_freq: f64,
        stop_freq: f64,
        points_per_decade: usize,
        /// Exact selected sweep mode, including explicit-list mode.
        #[serde(default)]
        sweep: NoiseSweepType,
        /// Exact authored axis when `sweep` is explicit-list.
        #[serde(default)]
        explicit_frequencies: Option<Vec<f64>>,
        /// Named `.DATA` table for imported manual decks. The table remains
        /// bound to the immutable source while the resolved axis is retained
        /// above for validation and identity.
        #[serde(default)]
        data_table_name: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        parameter_columns: Vec<crate::config::AcDataParameterColumn>,
        #[serde(default)]
        contribution_detail: NoiseContributionDetail,
        #[serde(default)]
        integration_mode: NoiseIntegrationMode,
        temperature: f64,
    },
    /// Periodic steady-state
    Pss {
        /// Numerical mode. Only authenticated shooting is accepted; the HB
        /// variant exists solely to reject legacy HB-PSS state explicitly.
        #[serde(default)]
        method: PssMethod,
        fundamental_freq: f64,
        /// Exact named periodic large-signal sources. A spec that named none
        /// restores as one that named none; no reader can supply a source
        /// name the design does not carry.
        #[serde(default)]
        tone_sources: Vec<String>,
        /// Settling periods before the shooting solve.
        #[serde(default = "default_pss_stabilization_cycles")]
        tstab_periods: usize,
        /// Shooting waveform samples per period.
        #[serde(default = "default_pss_shooting_points")]
        points_per_period: usize,
        /// Relative periodicity tolerance.
        tolerance: f64,
        /// Whether the fundamental is an oscillator-period initial guess.
        #[serde(default)]
        oscillator_mode: bool,
        /// Oscillator waveform used for period detection in autonomous mode.
        #[serde(default)]
        oscillator_node: Option<String>,
        /// Numeric harmonic retention count. Zero retains no spectrum.
        num_harmonics: usize,
        /// Integration method the shooting solve's inner transients run
        /// under, or `None` for the engine's own default. Defaulted on read:
        /// every request recorded before the control existed ran under the
        /// engine's default, which is exactly what `None` means.
        #[serde(default)]
        integration_method: Option<IntegrationMethod>,
        /// Stabilization window in seconds. Zero takes it from
        /// `tstab_periods` instead, which is the engine's own rule and what
        /// every request written before this control asked for.
        #[serde(default)]
        tstab: f64,
        /// Shooting-Newton correction limit per integration grid.
        #[serde(default = "default_pss_max_iterations")]
        max_iterations: usize,
        /// Absolute periodicity tolerance, in each coordinate's SI unit.
        #[serde(default = "default_pss_abstol")]
        abstol: f64,
        /// Newton damping factor in `[0.1, 1.0]`.
        #[serde(default = "default_pss_damping")]
        damping: f64,
        /// Largest relative period correction one autonomous iteration takes.
        #[serde(default = "default_pss_max_period_change")]
        max_period_change: f64,
        /// Whether the solver logs its convergence progress.
        ///
        /// No form control reaches this: the engine writes the log through
        /// `log::debug!` and nothing in the product displays that channel, so
        /// a switch for it would be a control with no visible effect. A manual
        /// deck may still author `VERBOSE=`, and it reaches the engine.
        #[serde(default)]
        verbose: bool,
    },
    /// Harmonic content of a converged periodic steady state.
    ///
    /// Retained as its own analysis rather than folded into the PSS result:
    /// harmonics are indexed by frequency and the periodic waveform by time,
    /// so one shared abscissa cannot describe both. It depends on the PSS
    /// task's periodic state exactly as Fourier depends on a transient
    /// trajectory, which is what gives it a prepared identity of its own
    /// instead of an alias of the PSS task's.
    PssSpectrum {
        /// Harmonics to retain, matching the PSS request that produced the
        /// periodic state this reads.
        num_harmonics: usize,
    },
    /// Harmonic balance
    HarmonicBalance {
        tones: Vec<HbToneSpec>,
        reltol: f64,
        abstol: f64,
        max_iterations: usize,
        damping: f64,
        #[serde(default = "hb_min_damping_default")]
        min_damping: f64,
        oversample: usize,
        #[serde(default)]
        collocation_points: Option<usize>,
        max_mixing_order: usize,
        use_krylov: bool,
        gmres_restart: usize,
        source_stepping: bool,
        #[serde(default = "hb_use_exact_jacobian_default")]
        use_exact_jacobian: bool,
        verbose: bool,
    },
    /// DC-linearized transfer function.
    Tf {
        input_source: String,
        output_expression: String,
        transfer_gain: bool,
        input_resistance: bool,
        output_resistance: bool,
        normalization: TfNormalization,
        accuracy: TfAccuracy,
        /// A swept transfer function's band. Absent is the DC transfer of
        /// `input_source`; present, the transfer from every independent
        /// source to the output at each frequency, and `input_source` and the
        /// three DC flags are not read.
        #[serde(default)]
        sweep: Option<crate::config::TfSweepSpec>,
    },
    /// Sensitivity
    Sensitivity {
        output_var: String,
        ac_mode: bool,
        frequency: Option<f64>,
        /// The `.SENS` filter list, canonical and space separated. Empty is
        /// the engine's default — every device and model parameter — and it
        /// is always serialized, because an absent filter means "saved before
        /// filters existed", which is a different statement.
        #[serde(default = "crate::config::design_parameters_filter")]
        filter: String,
        /// The rest of the AC band, when the run asked for more than one
        /// point. Absent is a single frequency, which is what every plan
        /// saved before the sweep existed asked for.
        #[serde(default)]
        sweep: Option<SensitivitySweepSpec>,
    },
    /// Pole-zero
    PoleZero {
        input_node: String,
        input_ref: String,
        output_node: String,
        output_ref: String,
        transfer_type: String,
        analysis_type: String,
    },
    /// Periodic AC
    Pac,
    /// Periodic noise
    Pnoise,
    /// Periodic transfer function
    Pxf,
    /// Stability analysis
    Stb {
        probe_node: String,
        start_freq: f64,
        stop_freq: f64,
        #[serde(default)]
        sweep: FrequencySweep,
        points_per_decade: usize,
        /// Retain the Nyquist contour. Older specifications predate the
        /// control and were executed with the contour on, so that is the
        /// serde default.
        #[serde(default = "default_true")]
        compute_nyquist: bool,
        /// The second probe of a differential loop probe and the loop the
        /// pair measures; absent is the one probe at `probe_node`.
        #[serde(default)]
        probe_pair: Option<crate::stb_draft::StbProbePair>,
    },
    /// Monte Carlo
    MonteCarlo {
        /// Where a trial's variation comes from. Older specifications predate
        /// the choice and were executed against the deck's eligible parameter
        /// values, so that is the serde default.
        #[serde(default)]
        variation_source: McVariationSource,
        /// The eligible parameters a trial may vary, in authored order. Empty
        /// is the card's absent `PARAMS` list: vary everything eligible, which
        /// is also what every specification sealed before the field existed
        /// asked for.
        #[serde(default)]
        params: Vec<String>,
    },
    /// Parametric sweep
    Parametric,
    /// Optimization analysis.
    Optimization {
        #[serde(default)]
        search: crate::optimization_search::OptimizationSearchControls,
        variables: Vec<OptimizationVariable>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        objective_unit: String,
        #[serde(default)]
        objective_expression: Option<String>,
        objective_node: String,
        objective_ref: String,
        goal: OptimizationGoal,
        target: Option<f64>,
        algorithm: OptimizationAlgorithm,
        max_iterations: usize,
        cost_tolerance: f64,
        fd_step: f64,
        initial_step: f64,
        min_step: f64,
    },
    /// S-parameter analysis
    SParameter {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        z0: f64,
        ports: Vec<SpPort>,
        #[serde(default)]
        do_noise: bool,
    },
    /// Envelope transient analysis
    Envelope {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        multirate: Option<crate::envelope_multirate::EnvelopeMultirateConfig>,
        #[serde(default)]
        initialization: crate::envelope_initialization::EnvelopeInitializationConfig,
        /// First carrier frequency. Retained as a scalar for legacy payload
        /// compatibility; subsequent carriers are stored separately.
        fundamental_freq: f64,
        #[serde(default)]
        additional_carrier_tones: Vec<f64>,
        stop_time: f64,
        num_harmonics: usize,
        #[serde(default)]
        envelope_step: Option<f64>,
        #[serde(default)]
        modulation_sources: Vec<String>,
        #[serde(default)]
        initial_periodic_solve: EnvelopeInitialPeriodicSolve,
        #[serde(default)]
        adaptive_mode: EnvelopeAdaptiveMode,
        #[serde(default)]
        extraction_path: EnvelopeExtractionPath,
    },
    /// Fourier analysis
    Fourier {
        fundamental_freq: f64,
        num_harmonics: usize,
        #[serde(default = "crate::config::default_fourier_periods")]
        num_periods: usize,
        output_node: String,
        output_ref: String,
        /// The outputs decomposed beside the first one, in authored order,
        /// each spelled as the card spells it (`V(node)`, `V(node+, node-)`,
        /// `I(device)`). One transient serves them all: this is a list of
        /// projections, not a list of runs. Empty is the one-output card every
        /// specification sealed before the list existed asked for.
        #[serde(default)]
        additional_outputs: Vec<String>,
        start_time: f64,
        stop_time: f64,
        /// Retain the derived total-harmonic-distortion result.
        #[serde(default = "default_true")]
        compute_thd: bool,
        /// Scale spectral components and DC by the fundamental magnitude.
        ///
        /// Older serialized specifications omitted this field and produced
        /// dimensional, unnormalized results, so its serde default is false.
        #[serde(default)]
        normalize: bool,
    },
    /// Quasi-periodic steady state with independent driven clocks and an
    /// optional free-running tone solved with a node-voltage phase condition.
    Qpss {
        tones: Vec<HbToneSpec>,
        max_iterations: usize,
        relative_tolerance: f64,
        autonomous: bool,
        oscillator_node: Option<String>,
        #[serde(default)]
        controls: super::QpssControls,
    },
    /// Large-signal S-parameters around harmonic balance.
    Hbsp {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        ports: Vec<SpPort>,
        max_sideband: usize,
        #[serde(default = "default_periodic_network_reltol")]
        reltol: f64,
        #[serde(default = "default_periodic_network_abstol")]
        abstol: f64,
        mixed_mode: bool,
        noise_parameters: bool,
        #[serde(default)]
        noise_reference: Option<rspice_core::analysis::s_param::PeriodicPortNoiseReference>,
    },
    /// Harmonic-balance noise.
    Hbnoise {
        #[serde(default)]
        input_sideband: i32,
        #[serde(default)]
        output_sideband: i32,
        #[serde(default)]
        noise_reference: Option<crate::hbnoise_policy::HbNoiseReference>,
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        output_node: String,
        output_ref: String,
        input_source: String,
        max_sideband: usize,
        integrated_noise: bool,
        noise_figure: bool,
        contributor_ranking: bool,
    },
    /// Periodic S-parameters around PSS.
    Psp {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        ports: Vec<SpPort>,
        max_sideband: usize,
        #[serde(default = "default_periodic_network_reltol")]
        reltol: f64,
        #[serde(default = "default_periodic_network_abstol")]
        abstol: f64,
        mixed_mode: bool,
        noise_parameters: bool,
        #[serde(default)]
        noise_reference: Option<rspice_core::analysis::s_param::PeriodicPortNoiseReference>,
    },
    /// Quasi-periodic AC conversion matrix.
    Qpac {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        input_source: String,
        /// `None` when the deck's `.QPAC` names no output: the run reports
        /// every node and branch at every sideband tuple, and `output_ref`
        /// and `output_lattice` are empty. The QPAC form always names one, and
        /// a request that names one writes it as the bare string it always did.
        #[serde(default)]
        output_node: Option<String>,
        output_ref: String,
        input_lattice: Vec<i32>,
        output_lattice: Vec<i32>,
        /// The per-tone bounds a run without an output reports between, from
        /// the card's `MINLATTICE=` and `MAXLATTICE=`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lattice_bounds: Option<rspice_core::netlist::QpacLatticeBounds>,
        #[serde(default)]
        controls: super::qpac::QpacControls,
    },
    /// Quasi-periodic noise folding and correlation.
    Qpnoise {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        output_node: String,
        output_ref: String,
        input_source: String,
        lattice_min: Vec<i32>,
        lattice_max: Vec<i32>,
        integrated_noise: bool,
        contributor_ranking: bool,
        #[serde(default)]
        controls: super::qpnoise::QpnoiseControls,
    },
    /// Quasi-periodic translated transfer.
    Qpxf {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        input_source: String,
        output_node: String,
        output_ref: String,
        input_lattice: Vec<i32>,
        output_lattice: Vec<i32>,
        group_delay: bool,
        #[serde(default)]
        controls: super::qpxf::QpxfControls,
    },
    /// Quasi-periodic scattering between the sidebands of placed ports.
    Qpsp {
        start_freq: f64,
        stop_freq: f64,
        points_per_unit: usize,
        sweep: FrequencySweep,
        /// Placed port numbers in report order; empty reports every placed
        /// port, in number order.
        ports: Vec<usize>,
        lattices: rspice_core::engine::QpspLattices,
        #[serde(default)]
        controls: super::qpsp::QpspControls,
    },
    /// Stochastic transient device-noise simulation.
    TransientNoise {
        stop_time: f64,
        step_time: f64,
        start_time: f64,
        /// `None` leaves the bound to the engine, as a card without one does.
        max_timestep: Option<f64>,
        /// None inherits `.OPTIONS SEED` or the engine's repeatable default.
        seed: Option<u64>,
        noise_fmax: f64,
        /// Lowest flicker frequency the run represents, in hertz. `None` is
        /// the engine's derivation of `1/tstop`, and is the value a
        /// specification written before this control existed carries.
        #[serde(default)]
        noise_fmin: Option<f64>,
        scale: f64,
        uic: bool,
    },
    /// Linearized local DC mismatch contribution.
    DcMismatch {
        #[serde(default)]
        moment_options: rspice_core::netlist::StatisticalMomentOptions,
        output_expression: String,
        sigma_multiplier: f64,
        /// Contributors retained in the report. Zero is the card's own
        /// spelling of "every contributor".
        contributor_limit: usize,
        include_process: bool,
        include_mismatch: bool,
        normalized_contributions: bool,
        /// Smallest variance share a contributor must carry to be listed.
        /// `None` is the engine's own default of exactly zero, and is the
        /// value a specification written before this control existed
        /// carries — an authored zero canonicalizes to it, so one analysis
        /// has one identity.
        #[serde(default)]
        contribution_threshold: Option<f64>,
    },
    /// Linearized AC mismatch spread over `.AC`'s band, frequency by
    /// frequency, reported with `.DCMATCH`'s controls.
    AcMismatch {
        start_freq: f64,
        stop_freq: f64,
        /// Points per decade or octave; the total for a linear sweep.
        points_per_unit: usize,
        sweep: FrequencySweep,
        moment_options: rspice_core::netlist::StatisticalMomentOptions,
        output_expression: String,
        sigma_multiplier: f64,
        /// Contributors retained in the report. Zero is the card's own
        /// spelling of "every contributor".
        contributor_limit: usize,
        include_process: bool,
        include_mismatch: bool,
        /// Smallest peak variance share a contributor must carry to be
        /// listed. `None` is the engine's own default of zero, and an authored
        /// zero canonicalizes to it, so one analysis has one identity.
        contribution_threshold: Option<f64>,
    },
    /// One recorded `.FFT` spectrum of a bound transient output.
    ///
    /// The whole request is the card, because the engine evaluates the card
    /// inside the transient that carries it: this specification decides which
    /// spectrum of that solve is published, never how one is computed.
    Fft { request: crate::config::FftRequest },
    /// Periodic AC on a harmonic-balance steady state. Its settings travel
    /// as PAC's, with the carrier fixed to the harmonic balance.
    Hbac,
    /// Stability analysis around a harmonic-balance steady state: the loop
    /// broken at the probe for the swept frequency, sideband zero, alone.
    /// Its settings are [`Self::Stb`]'s.
    Hbstb {
        probe_node: String,
        start_freq: f64,
        stop_freq: f64,
        sweep: FrequencySweep,
        points_per_decade: usize,
        compute_nyquist: bool,
        probe_pair: Option<crate::stb_draft::StbProbePair>,
    },
    /// Stability analysis around the periodic steady state of a `.PSS`,
    /// `.PSTB` or `.STB FROM=PSS`: the loop broken at the probe for the swept
    /// frequency, sideband zero, alone, each switch edge moving with the
    /// loop. Its settings are [`Self::Stb`]'s.
    Pstb {
        probe_node: String,
        start_freq: f64,
        stop_freq: f64,
        sweep: FrequencySweep,
        points_per_decade: usize,
        compute_nyquist: bool,
        probe_pair: Option<crate::stb_draft::StbProbePair>,
    },
}

impl AnalysisSpec {
    /// This loop-stability request measured around the harmonic-balance
    /// steady state rather than the operating point. Any other request is
    /// returned as it is.
    #[must_use]
    pub fn around_harmonic_balance(self) -> Self {
        match self {
            Self::Stb {
                probe_node,
                start_freq,
                stop_freq,
                sweep,
                points_per_decade,
                compute_nyquist,
                probe_pair,
            } => Self::Hbstb {
                probe_node,
                start_freq,
                stop_freq,
                sweep,
                points_per_decade,
                compute_nyquist,
                probe_pair,
            },
            other => other,
        }
    }

    /// This loop-stability request measured around the periodic steady
    /// state of the `.PSS` before it rather than the operating point. Any
    /// other request is returned as it is.
    #[must_use]
    pub fn around_periodic_steady_state(self) -> Self {
        match self {
            Self::Stb {
                probe_node,
                start_freq,
                stop_freq,
                sweep,
                points_per_decade,
                compute_nyquist,
                probe_pair,
            } => Self::Pstb {
                probe_node,
                start_freq,
                stop_freq,
                sweep,
                points_per_decade,
                compute_nyquist,
                probe_pair,
            },
            other => other,
        }
    }

    /// Canonical fresh operating-point request used by imported `.OP` decks.
    #[must_use]
    pub fn dc_op() -> Self {
        let config = crate::config::OpConfig::default();
        Self::DcOp {
            temperature_mode: config.temperature_mode,
            temperature_celsius: config.temperature_celsius,
            initial_guess: config.initial_guess,
            node_initialization: config.node_initialization,
            homotopy: config.homotopy,
            annotation: config.annotation,
            device_detail: config.device_detail,
            save_device_op: config.save_device_op,
            accuracy: config.accuracy,
            selected_devices: config.selected_devices,
            previous_state: config.previous_state,
            violation_devices: config.violation_devices,
            violation_source_content_digest: config.violation_source_content_digest,
            run_point: config.run_point,
            bias_files: config.bias_files,
        }
    }
}

#[cfg(test)]
mod operating_point_serde_tests {
    use super::*;

    #[test]
    fn legacy_unit_operating_point_plan_migrates_without_guessing_fields() {
        let legacy: AnalysisSpec = serde_json::from_str("\"DcOp\"").expect("legacy unit OP");
        assert_eq!(legacy, AnalysisSpec::LegacyDcOp);
        assert_eq!(
            legacy.run_type(),
            crate::analysis_run_type::AnalysisRunType::DcOp
        );

        let current = AnalysisSpec::dc_op();
        let encoded = serde_json::to_string(&current).expect("current OP serializes");
        assert!(encoded.contains("DcOpConfigured"));
        assert_eq!(
            serde_json::from_str::<AnalysisSpec>(&encoded).unwrap(),
            current
        );
    }

    #[test]
    fn legacy_noise_spec_is_retained_but_fails_closed_without_input_identity() {
        let legacy = r#"{"Noise":{"output_node":"out","start_freq":1.0,"stop_freq":1000.0,"points_per_decade":10,"temperature":300.15}}"#;
        let decoded: AnalysisSpec =
            serde_json::from_str(legacy).expect("legacy noise spec decodes");
        assert!(matches!(
            &decoded,
            AnalysisSpec::Noise {
                reference_node,
                input_source,
                sweep: NoiseSweepType::Decade,
                contribution_detail: NoiseContributionDetail::Top50,
                integration_mode: NoiseIntegrationMode::Enabled,
                ..
            } if reference_node == "0" && input_source.is_empty()
        ));
        assert!(decoded.validate().is_err());
    }
}
