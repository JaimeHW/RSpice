//! Ngspice Regression Test Runner
//!
//! Automated test runner that validates RSpice against ngspice
//! reference outputs. Supports DC, AC, and transient analysis with comprehensive
//! result comparison.
//!
//! # Architecture
//!
//! ```text
//! TestRunner
//!     ├── discover_tests()     - Find .cir files
//!     └── run_test()           - Execute single test
//!         ├── parse_analyses() - Detect .op, .dc, .tran, .ac
//!         ├── execute_analysis() - Run appropriate simulation
//!         └── compare_results() - Validate against .out
//! ```

use rspice_core::engine::{ConvergenceConfig, SimulationConfig};
use rspice_core::{Complex64, Engine, Netlist, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

mod codec;
mod dc_analyses;
mod directives;
mod discovery;
mod engines;
mod execution;
mod frequency_analyses;
mod manifest;
pub(crate) mod reference;
mod suite;
mod time_analyses;
mod validation;

// The result-file protocol spoken between `rspice-ngspice-case-runner` and
// the parent suite. It encodes this module's [`TestResult`], so it lives with
// the suite rather than at the crate root; the generic framing lifts out when
// the Xyce suite arrives and there are two payloads to serve.
pub use codec::{decode_test_result, encode_test_result};

// ═══════════════════════════════════════════════════════════════════════════════
// Analysis Types
// ═══════════════════════════════════════════════════════════════════════════════

/// Parsed analysis directive from netlist
#[derive(Debug, Clone)]
pub enum AnalysisSpec {
    /// DC operating point (.op)
    DcOp,
    /// DC sweep (.dc source start stop step)
    DcSweep {
        source: String,
        start: Value,
        stop: Value,
        step: Value,
    },
    /// Two-dimensional DC sweep (.dc src1 s1 e1 st1 src2 s2 e2 st2)
    /// `inner_*` is the fast sweep axis (x-axis in ngspice tabular output).
    DcSweep2 {
        inner_source: String,
        inner_start: Value,
        inner_stop: Value,
        inner_step: Value,
        outer_source: String,
        outer_start: Value,
        outer_stop: Value,
        outer_step: Value,
    },
    /// Transient analysis (`.tran tstep tstop [tstart] [tmax]`)
    Transient {
        tstep: Value,
        tstop: Value,
        tstart: Value,
        tmax: Option<Value>,
    },
    /// AC analysis (.ac dec|oct|lin points fstart fstop)
    Ac {
        sweep_type: AcSweepType,
        points: usize,
        fstart: Value,
        fstop: Value,
    },
    /// Pole-zero analysis (.pz in+ in- out+ out- cur|vol pol|zer|pz)
    PoleZero {
        input_pos: String,
        input_neg: Option<String>,
        output_pos: String,
        output_neg: Option<String>,
        input_is_current: bool,
        compute_poles: bool,
        compute_zeros: bool,
    },
    /// Noise analysis (`.noise v(out[,ref]) input dec|oct|lin points fstart fstop`)
    Noise {
        output_pos: String,
        output_neg: Option<String>,
        input_source: String,
        sweep_type: AcSweepType,
        points: usize,
        fstart: Value,
        fstop: Value,
    },
    /// Sensitivity analysis (`.sens v(out[,ref]) [ac dec|oct|lin points fstart fstop]`)
    Sensitivity {
        output_pos: String,
        output_neg: Option<String>,
        sweep: Option<(AcSweepType, usize, Value, Value)>,
    },
    /// Transfer-function analysis (`.tf v(out[,ref])|i(dev) source`)
    TransferFunction {
        output: String,
        input_source: String,
    },
    /// Explicitly fail when a deck requests an analysis the regression harness
    /// does not know how to execute.
    Unsupported { directive: String },
}

/// AC sweep type
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AcSweepType {
    Dec,
    Oct,
    Lin,
}

// ═══════════════════════════════════════════════════════════════════════════════
// Test Results
// ═══════════════════════════════════════════════════════════════════════════════

/// Test result for a single circuit
#[derive(Debug)]
pub struct TestResult {
    /// Test name (filename without extension)
    pub name: String,
    /// Whether the test passed
    pub passed: bool,
    /// Error message if failed
    pub error: Option<String>,
    /// Value mismatches found
    pub mismatches: Vec<ValueMismatch>,
    /// Execution time in milliseconds
    pub duration_ms: u128,
    /// Analysis type that was run
    pub analysis_type: Option<String>,
}

/// The deck an analysis runner is executing, and when its clock started.
///
/// Every `run_*_test` needs the same five values to build a [`TestResult`] —
/// what to call the case, where it was discovered, where its authoritative
/// source lives, that source's text, and the instant the analysis began — and
/// none of them varies between the analyses of one deck. Threading them as one
/// borrowed record keeps each runner's own signature to the parameters of the
/// analysis it actually implements.
#[derive(Clone, Copy)]
pub(in crate::suites::ngspice) struct RegressionCase<'a> {
    /// Reported test name: the discovered file's stem.
    pub name: &'a str,
    /// The discovered deck, which is what validation contracts are keyed on.
    pub cir_path: &'a Path,
    /// The authoritative source actually read, which differs from `cir_path`
    /// when a live-oracle run materializes its own copy.
    pub source_path: &'a Path,
    /// The text of `source_path`, before include preprocessing.
    pub source: &'a str,
    /// When this analysis started, for the result's duration.
    pub start: Instant,
}

/// One axis of a `.dc` sweep: the source to walk and the grid to walk it on.
///
/// A two-dimensional sweep is two of these, which is why they travel together
/// rather than as four loose values repeated twice in a signature.
#[derive(Clone, Copy)]
pub(in crate::suites::ngspice) struct DcSweepAxis<'a> {
    pub source: &'a str,
    pub start: Value,
    pub stop: Value,
    pub step: Value,
}

/// The frequency grid an `.ac` or `.noise` directive asks for.
///
/// ngspice derives the point list from all four values together — the spacing
/// decides whether `points` counts per decade, per octave, or in total — so no
/// runner has a use for one of them without the rest.
#[derive(Clone, Copy)]
pub(in crate::suites::ngspice) struct FrequencySweep {
    pub sweep_type: AcSweepType,
    pub points: usize,
    pub fstart: Value,
    pub fstop: Value,
}

/// The transfer function a `.pz` directive is taken across: its input port,
/// its output port, and whether the input is a current.
#[derive(Clone, Copy)]
pub(in crate::suites::ngspice) struct PoleZeroPorts<'a> {
    pub input_pos: &'a str,
    pub input_neg: Option<&'a str>,
    pub output_pos: &'a str,
    pub output_neg: Option<&'a str>,
    pub input_is_current: bool,
}

const EXPECTED_UNSUPPORTED_MARKER: &str = "EXPECTED_UNSUPPORTED:";

fn expected_unsupported_message(reason: &str) -> String {
    format!("{EXPECTED_UNSUPPORTED_MARKER} {reason}")
}

fn is_expected_unsupported_result(result: &TestResult) -> bool {
    result.passed
        && result
            .error
            .as_ref()
            .is_some_and(|error| error.starts_with(EXPECTED_UNSUPPORTED_MARKER))
}

/// A mismatch between expected and actual values
#[derive(Debug, Clone)]
pub struct ValueMismatch {
    /// Time point (for transient) or frequency (for AC)
    pub x_value: f64,
    /// Node or variable name
    pub node: String,
    /// Expected value from reference
    pub expected: f64,
    /// Actual value from simulation
    pub actual: f64,
    /// Relative error (0.0 to 1.0)
    pub relative_error: f64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ReferenceSeries {
    pub(crate) x: Vec<f64>,
    pub(crate) y: Vec<f64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ReferenceTable {
    pub(crate) x_name: String,
    pub(crate) variables: BTreeMap<String, ReferenceSeries>,
}

#[derive(Debug, Clone, Default)]
struct DigitalReferenceRow {
    time: f64,
    values: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct DigitalReferenceTable {
    columns: Vec<String>,
    rows: Vec<DigitalReferenceRow>,
}

#[derive(Debug, Clone, Default)]
struct OpReference {
    node_voltages: HashMap<String, f64>,
    branch_currents: HashMap<String, f64>,
}

#[derive(Debug, Clone, Default)]
struct PzReference {
    poles: Vec<rspice_core::Complex64>,
    zeros: Vec<rspice_core::Complex64>,
    all: Vec<rspice_core::Complex64>,
}

#[derive(Debug, Clone, Default)]
struct TransferFunctionReference {
    transfer_function: Option<f64>,
    output_probe: Option<String>,
    input_source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AcProbe {
    Voltage {
        func: &'static str,
        node_pos: String,
        node_neg: Option<String>,
    },
    Current {
        func: &'static str,
        branch: String,
    },
}

use super::deadline::DeadlineAbort;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValidationContract {
    /// Execution-only coverage: the deck must parse, build, and complete
    /// its analyses; no comparable reference output exists.
    Smoke,
    /// Upstream deck whose validation lives in a `.control` script. This
    /// runner judges its declarative analyses; the script and the checks it
    /// makes run through `rspice run` in rspice-cli's
    /// `ngspice_control_decks` test, the path users take.
    ScriptedControl,
    /// The deck intentionally exercises a simulator feature that has not
    /// been implemented in RSpice yet. The unsupported feature detector
    /// must name the gap explicitly; if the detector stops matching, the
    /// contract is stale and the deck must be re-adjudicated.
    ExpectedUnsupported,
    /// The deck requires a generated Verilog-A builtin that is intentionally
    /// absent from the default feature set. Default builds must report a
    /// named unsupported generated-builtin feature; `veriloga-builtins`
    /// builds exercise the deck normally.
    ExpectedUnsupportedWithoutGeneratedBuiltins,
    /// The deck is adjudicated genuinely un-simulatable (e.g., a certified
    /// right-half-plane instability that the reference simulator also
    /// fails): some analysis must terminate with a clean refusal
    /// diagnostic — Newton convergence failure or timestep-collapse
    /// refusal — and completing every analysis instead demands
    /// re-adjudication. The refusing phase may legitimately move as
    /// solver disciplines evolve: diffamp's operating point, unsolvable
    /// for ngspice-46 (singular matrix), converges on the 2026-06-12
    /// solver line to an audited genuine equilibrium (strict
    /// componentwise residual, no cancellation-floor involvement,
    /// physically sane voltages) whose certified RHP pole ladder then
    /// makes the transient the refusing analysis.
    ExpectedUnsolvable,
    /// The current reference simulator cannot produce a comparable oracle for
    /// the source deck. Historical upstream `.out` data is retained for
    /// provenance, but it is not a numeric oracle; RSpice must still parse,
    /// build, and either complete the requested analyses or terminate with a
    /// clean refusal diagnostic.
    ReferenceUnsolvable,
    /// Transient comparison replays the reference's recorded time grid as
    /// the accepted-step sequence: physics parity judged on equal grids,
    /// the standard for waveforms whose pointwise free-run values encode
    /// the producing binary's adaptive-step choices rather than circuit
    /// behavior.
    LockedGrid,
    /// Transient comparison gates on extracted engineering measures
    /// (crossing times, settled levels, peaks) from a sidecar
    /// `<deck>.gates.tsv`, computed identically from the reference table
    /// and the simulation. The standard for waveforms whose raw tail
    /// samples are chaotic amplifications below solver tolerance — the
    /// reference simulator's own answers move tens of percent under step
    /// refinement there.
    Measures,
}

impl ValidationContract {
    fn parse(token: &str) -> Option<Self> {
        match token.trim() {
            "smoke" => Some(Self::Smoke),
            "scripted_control" => Some(Self::ScriptedControl),
            "expected_unsupported" => Some(Self::ExpectedUnsupported),
            "expected_unsupported_without_veriloga_builtins" => {
                Some(Self::ExpectedUnsupportedWithoutGeneratedBuiltins)
            }
            "expected_unsolvable" => Some(Self::ExpectedUnsolvable),
            "reference_unsolvable" => Some(Self::ReferenceUnsolvable),
            "locked_grid" => Some(Self::LockedGrid),
            "measures" => Some(Self::Measures),
            _ => None,
        }
    }

    fn allows_missing_comparable_reference(self) -> bool {
        matches!(
            self,
            Self::Smoke | Self::ScriptedControl | Self::ReferenceUnsolvable
        )
    }

    fn suppresses_historical_reference_output(self) -> bool {
        matches!(self, Self::ReferenceUnsolvable)
    }

    fn accepts_clean_refusal(self) -> bool {
        matches!(self, Self::ExpectedUnsolvable | Self::ReferenceUnsolvable)
    }

    fn expects_unsupported_in_this_build(self) -> bool {
        match self {
            Self::ExpectedUnsupported => true,
            Self::ExpectedUnsupportedWithoutGeneratedBuiltins => {
                !cfg!(feature = "veriloga-builtins-base")
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
struct LiveNgspiceReferenceConfig {
    source_root: PathBuf,
    ngspice_exe: PathBuf,
    timeout_ms: u128,
    direct_decks: bool,
}

struct ReferenceOutput {
    content: String,
    description: String,
}

// ═══════════════════════════════════════════════════════════════════════════════
// Configuration
// ═══════════════════════════════════════════════════════════════════════════════

/// Configuration for the test runner
#[derive(Debug, Clone)]
pub struct TestRunnerConfig {
    /// Numerical comparison profile. Oracle interpretation, tolerances,
    /// integration requests, capture and grid alignment are independent.
    pub numerical_policy: rspice_core::config::NumericalPolicy,
    /// Relative tolerance for value comparison (default: 2%)
    pub relative_tolerance: f64,
    /// Absolute tolerance for very small values (default: 1e-12)
    pub absolute_tolerance: f64,
    /// Maximum number of mismatches to report per test
    pub max_mismatches: usize,
    /// Skip tests that use unsupported features
    pub skip_unsupported: bool,
    /// Verbose output during test execution
    pub verbose: bool,
    /// Maximum time allowed per test in milliseconds (default: 5000ms = 5s)
    pub max_time_per_test_ms: u128,
    /// Local ngspice source tree used for live reference generation.
    ///
    /// When this and `live_ngspice_exe` are both set, they take precedence
    /// over the live-reference environment variables.
    pub live_ngspice_source_root: Option<PathBuf>,
    /// Local ngspice executable used for live reference generation.
    pub live_ngspice_exe: Option<PathBuf>,
    /// Timeout for each live ngspice reference run, in milliseconds.
    pub live_ngspice_timeout_ms: Option<u128>,
    /// Run live ngspice against the candidate deck path exactly as supplied.
    ///
    /// Generated parity suites should set this to compare the exact
    /// instrumented deck that RSpice is executing.
    pub live_ngspice_direct_decks: bool,
    /// Judge every value by `relative_tolerance` and `absolute_tolerance`
    /// alone: no waveform-scale floors and no transient timing, envelope or
    /// event-step allowances. For a reference whose tolerance was derived
    /// from its deck, where those allowances would loosen it unseen.
    pub exact_tolerance: bool,
}

impl Default for TestRunnerConfig {
    fn default() -> Self {
        Self {
            numerical_policy: rspice_core::config::NumericalPolicy::NGSPICE,
            relative_tolerance: 0.02, // 2%
            absolute_tolerance: 1e-12,
            max_mismatches: 10,
            skip_unsupported: false,
            verbose: false,
            max_time_per_test_ms: 30000, // 30 seconds max per test
            live_ngspice_source_root: None,
            live_ngspice_exe: None,
            live_ngspice_timeout_ms: None,
            live_ngspice_direct_decks: false,
            exact_tolerance: false,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// Test Runner Implementation
// ═══════════════════════════════════════════════════════════════════════════════

/// Ngspice regression test runner
pub struct TestRunner {
    config: TestRunnerConfig,
    test_dir: PathBuf,
    checked_in_reference_extension: &'static str,
    checked_in_reference_content: Option<(PathBuf, String)>,
    validation_manifest_root: PathBuf,
    validation_manifest: HashMap<String, ValidationContract>,
    live_reference_config: Result<Option<LiveNgspiceReferenceConfig>, String>,
    live_reference_cache: Mutex<HashMap<PathBuf, Result<String, String>>>,
    live_raw_reference_cache: Mutex<HashMap<PathBuf, Result<Vec<ReferenceTable>, String>>>,
}

impl TestRunner {
    /// Create a new test runner for the given test directory
    pub fn new<P: AsRef<Path>>(test_dir: P, config: TestRunnerConfig) -> Self {
        let test_dir = test_dir
            .as_ref()
            .canonicalize()
            .unwrap_or_else(|_| test_dir.as_ref().to_path_buf());
        let (validation_manifest_root, validation_manifest) =
            Self::load_validation_manifest(&test_dir);
        let live_reference_config = Self::live_ngspice_reference_config(&config);
        Self {
            config,
            checked_in_reference_extension: "out",
            checked_in_reference_content: None,
            validation_manifest_root,
            validation_manifest,
            test_dir,
            live_reference_config,
            live_reference_cache: Mutex::new(HashMap::new()),
            live_raw_reference_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Construct a comparator that is guaranteed to use checked-in output.
    ///
    /// Corpus execution tests call this path so a developer's live-reference
    /// environment cannot silently change the oracle under an ordinary run.
    pub(crate) fn new_checked_in_oracle<P: AsRef<Path>>(
        test_dir: P,
        config: TestRunnerConfig,
    ) -> Self {
        let test_dir = test_dir
            .as_ref()
            .canonicalize()
            .unwrap_or_else(|_| test_dir.as_ref().to_path_buf());
        let (validation_manifest_root, validation_manifest) =
            Self::load_validation_manifest(&test_dir);
        Self {
            config,
            checked_in_reference_extension: "oracle.out",
            checked_in_reference_content: None,
            validation_manifest_root,
            validation_manifest,
            test_dir,
            live_reference_config: Ok(None),
            live_reference_cache: Mutex::new(HashMap::new()),
            live_raw_reference_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Supply one already validated analysis section for this exact circuit.
    /// Only checked-in comparators can use it; live-reference settings stay disabled.
    pub(crate) fn with_checked_in_reference_content(mut self, path: &Path, content: &str) -> Self {
        self.live_reference_config = Ok(None);
        self.checked_in_reference_content = Some((path.to_path_buf(), content.to_string()));
        self
    }

    /// Get the test runner configuration
    pub fn config(&self) -> &TestRunnerConfig {
        &self.config
    }

    /// Read a deck as ngspice reads it: in the ngspice dialect, the parse-time
    /// half of the dialect the regression engines run in, as
    /// `--spice-dialect ngspice` selects both.
    fn parse_regression_source(
        source: &str,
        source_path: &Path,
    ) -> Result<Netlist, rspice_core::netlist::ParseError> {
        Netlist::parse_with_path_and_options(
            source,
            source_path,
            rspice_core::netlist::NetlistParseOptions {
                spice_dialect: Some(rspice_core::engine::SpiceDialect::Ngspice),
                ..Default::default()
            },
        )
    }
}

/// Aggregate test statistics
#[derive(Debug, Clone)]
pub struct TestStatistics {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub expected_unsupported: usize,
    pub total_time_ms: u128,
}

impl TestStatistics {
    pub fn pass_rate(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.passed as f64 / self.total as f64 * 100.0
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
