//! CLI Argument Definitions
//!
//! Comprehensive argument structures for all subcommands using clap derive.

use super::NumericBound;
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Parse a numeric flag value, accepting SPICE suffixes (`4.7k`, `1u`,
/// `100meg`) alongside plain and scientific notation.
pub fn spice_value(s: &str) -> Result<f64, String> {
    let value =
        rspice_core::netlist::lexer::parse_spice_value_complete(s).map_err(|e| e.to_string())?;
    if !value.is_finite() {
        return Err("numeric argument must be finite".into());
    }
    Ok(value)
}

/// Format used for fatal diagnostics written to stderr.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ErrorFormat {
    /// Human-readable diagnostics with a separate suggestion line.
    #[default]
    Text,
    /// One machine-readable JSON document.
    Json,
}

/// Format used for diagnostic log records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum LogFormat {
    /// Standard `env_logger` text records.
    #[default]
    Text,
    /// Newline-delimited JSON records with source and process context.
    Json,
}

/// Depth of the backend health probe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum HealthMode {
    /// Verify process startup and engine configuration only.
    Liveness,
    /// Exercise bounded parsing, circuit construction, and a DC solve.
    #[default]
    Readiness,
}

/// Transfer excitation selected by the CLI pole-zero shortcut.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum PzTransferMode {
    /// Drive and measure the input port as a voltage transfer.
    #[default]
    Voltage,
    /// Inject current at the input port and measure a transimpedance transfer.
    Current,
}

/// Xyce-compatible behavior for a parameter defined more than once in one
/// lexical scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RedefinedParamsMode {
    /// Keep the first definition without a warning.
    Ignore,
    /// Keep the first definition and warn for every later definition.
    #[value(name = "warning", alias = "warn")]
    Warning,
    /// Keep the first definition without a warning.
    #[value(name = "usefirst", alias = "use-first")]
    UseFirst,
    /// Keep the first definition and warn for every later definition.
    #[value(name = "usefirstwarn", alias = "use-first-warn")]
    UseFirstWarn,
    /// Keep the last definition without a warning.
    #[value(name = "uselast", alias = "use-last")]
    UseLast,
    /// Keep the last definition and warn for every later definition.
    #[value(name = "uselastwarn", alias = "use-last-warn")]
    UseLastWarn,
    /// Reject the first repeated definition.
    Error,
}

/// Numerical algorithms selected independently of the input grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SolverPolicyArg {
    #[value(name = "rspice", alias = "native")]
    Rspice,
    Ngspice,
    Xyce,
}

impl SolverPolicyArg {
    pub const fn policy(self) -> rspice_core::config::NumericalPolicy {
        use rspice_core::config::NumericalPolicy;
        match self {
            Self::Rspice => NumericalPolicy::NATIVE,
            Self::Ngspice => NumericalPolicy::NGSPICE,
            Self::Xyce => NumericalPolicy::XYCE,
        }
    }
}

/// Source interpretation requested for the root deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SpiceDialectArg {
    /// Native RSpice syntax. Accepts the legacy best and best_available names.
    #[value(name = "rspice", alias = "best", alias = "best_available")]
    Best,
    /// Read ngspice expressions, source defaults and measurement windows.
    Ngspice,
    /// Read Xyce expressions, source defaults and measurement windows.
    Xyce,
    /// Partial LTspice support for operators, sources and measurement windows.
    Ltspice,
    /// Partial QSPICE support for sources and measurement windows.
    Qspice,
}

impl SpiceDialectArg {
    pub const fn input_profile(self) -> rspice_core::netlist::SpiceInputProfile {
        use rspice_core::netlist::SpiceInputProfile;
        match self {
            Self::Best => SpiceInputProfile::Rspice,
            Self::Ngspice => SpiceInputProfile::Ngspice,
            Self::Xyce => SpiceInputProfile::Xyce,
            Self::Ltspice => SpiceInputProfile::Ltspice,
            Self::Qspice => SpiceInputProfile::Qspice,
        }
    }

    pub const fn expression_dialect(self) -> rspice_core::config::ExpressionDialect {
        match self {
            Self::Xyce => rspice_core::config::ExpressionDialect::Xyce,
            _ => rspice_core::config::ExpressionDialect::Ngspice,
        }
    }

    pub const fn simulation_dialect(self) -> rspice_core::SpiceDialect {
        self.input_profile().dialect()
    }
}

impl RedefinedParamsMode {
    pub fn parse_policies(
        self,
    ) -> (
        rspice_core::netlist::ParameterRedefinitionPolicy,
        rspice_core::netlist::ParameterRedefinitionDiagnosticPolicy,
    ) {
        use rspice_core::netlist::{
            ParameterRedefinitionDiagnosticPolicy as Diagnostic,
            ParameterRedefinitionPolicy as Selection,
        };
        match self {
            Self::Ignore | Self::UseFirst => (Selection::UseFirst, Diagnostic::Silent),
            Self::Warning | Self::UseFirstWarn => (Selection::UseFirst, Diagnostic::Warning),
            Self::UseLast => (Selection::UseLast, Diagnostic::Silent),
            Self::UseLastWarn => (Selection::UseLast, Diagnostic::Warning),
            Self::Error => (Selection::UseFirst, Diagnostic::Error),
        }
    }
}

impl HealthMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Liveness => "liveness",
            Self::Readiness => "readiness",
        }
    }
}

/// Version string with build metadata for `--version`.
const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("RSPICE_BUILD_TARGET"),
    ", ",
    env!("RSPICE_BUILD_PROFILE"),
    " build, commit ",
    env!("RSPICE_BUILD_COMMIT"),
    ")"
);

/// RSpice - High-performance SPICE circuit simulator
#[derive(Parser, Debug)]
#[command(name = "rspice")]
#[command(version, about, long_about = None)]
#[command(long_version = LONG_VERSION)]
#[command(propagate_version = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// Show build features with --version, or enable verbose output and debug logging
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Suppress all non-error output
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Configuration file path (default: .rspicerc)
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Ignore user and project configuration, environment overrides and implicit search paths.
    /// An explicit --config FILE and declared input paths still apply.
    #[arg(long, global = true)]
    pub isolated: bool,

    /// Keep the engine's shipped resource limits, as a service running decks
    /// it did not write does
    ///
    /// By default the limits on a deck's size (its bytes and lines, the files
    /// it includes and reads, its devices, nodes and results) are sized to
    /// this machine's memory, as the desktop app sizes them, so a deck runs if
    /// the machine can hold it. This flag, RSPICE_SHIPPED_LIMITS=1 or
    /// `shipped_limits = true` under [resources] starts them from the
    /// engine's shipped limits instead: a 64 MB deck, 250,000 devices.
    /// Either way each [resources] key and RSPICE_MAX_<RESOURCE> variable
    /// overrides its own limit.
    #[arg(long, global = true)]
    pub shipped_limits: bool,

    /// Set log level, overriding RUST_LOG and --verbose
    #[arg(
        long,
        global = true,
        value_name = "LEVEL",
        value_parser = ["off", "error", "warn", "info", "debug", "trace"]
    )]
    pub log_level: Option<String>,

    /// Format diagnostic log records on stderr
    #[arg(long, global = true, value_enum, default_value_t = LogFormat::Text)]
    pub log_format: LogFormat,

    /// Format stderr diagnostics for automation (json also selects JSON logs)
    #[arg(long, global = true, value_enum, default_value_t = ErrorFormat::Text)]
    pub error_format: ErrorFormat,
}

/// Available CLI subcommands
#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Commands {
    /// Run a SPICE simulation
    ///
    /// HDL tasks publish accepted samples. $stop ends a batch successfully.
    /// $fatal ends it with exit code 3. $error records a failed check and
    /// continues to the requested end, then exits with code 3.
    #[command(before_long_help = RUN_EXAMPLES)]
    Run(RunArgs),

    /// Run independent decks from a versioned TOML manifest in isolated mode
    Campaign(CampaignArgs),

    /// Run standalone digital Verilog testbenches
    #[command(subcommand)]
    Hdl(super::hdl::HdlCommands),

    /// Export the saved test of a native project as a runnable SPICE deck.
    ///
    /// Uses the application's hierarchy, design checks and execution preparation.
    /// Requires a single-point test with self-contained stimuli. Model sections
    /// and includes are expanded. Verilog-A files go beside the deck.
    Netlist(ProjectNetlistArgs),

    /// Study Verilog-A sampled filters in z or approximate transport delays in s.
    ///
    /// Use a single operating-point .pz card. The result is a separate report
    /// and is never stored or resumed as an exact continuous-time analysis.
    PzStudy(PzStudyArgs),

    /// Probe backend liveness or numerical readiness
    Health(HealthArgs),

    /// Describe available CLI execution routes and result representations
    Capabilities(CapabilitiesArgs),

    /// Prepare and execute a versioned study over named analysis tasks
    #[command(after_help = format!(
        "Use study schema version {} for one sweep, corner or Monte Carlo axis and Verilog-A source bindings. \
         Task graphs in version {} remain supported.\n\n\
         rspice study plan study.json --json\n\
         rspice study run study.json -o results.json --json\n\
         rspice results inspect results.json --json",
        rspice_simulation::study_document::STUDY_SCHEMA_VERSION,
        rspice_simulation::study_document::STUDY_MIN_SCHEMA_VERSION,
    ))]
    Study(StudyArgs),

    /// Display netlist information without simulating
    Info(InfoArgs),

    /// Check a Verilog-A, Verilog-AMS or supported digital module
    ///
    /// Check the interface by default. Use --backend native to construct an
    /// executable with default parameters. Use run to simulate the circuit.
    #[command(name = "compile-va")]
    CompileVa(CompileVaArgs),

    /// Validate netlist syntax and connectivity
    Check(CheckArgs),

    /// Convert between output formats
    ///
    /// Rawfile, CSV, TSV, JSON and HDF5 all carry the same table, and complex
    /// AC data survives every round trip between them.
    ///
    /// One sample is a result: an operating point is a single point, and every
    /// table format writes it and reads it back. An empty coordinate is not,
    /// and is refused when the file is read.
    ///
    /// `--to vcd` writes a Value Change Dump instead of a table. A rawfile
    /// carrying event plots and a typed JSON result document both hold the
    /// event timelines themselves, and convert exactly. Any other source is
    /// converted from its `D(node)` and `E(node)` grid columns: 0, 1 and 0.5
    /// become 0, 1 and x, one change per distinct value, and the drive
    /// strength a grid column already dropped is not recovered.
    ///
    /// Converting from `vcd` builds a table whose rows are the dump's distinct
    /// ticks: time is tick times timescale, each signal holds its last value,
    /// and x and z become 0.5 in a `digital` column. A vector variable becomes
    /// one D(bus[k]) column per bit, because a table has no place for a
    /// declaration that says N of its columns are one word.
    ///
    /// A declared digital bus — a vector boundary port of a mixed Verilog-AMS
    /// module, or a wide `$var` in a dump being read — reaches `--to vcd` as
    /// one `$var wire N` named `bus [msb:lsb]`, with no member scalar beside
    /// it, from every source that carries the declaration: a rawfile with
    /// event plots, a typed JSON result document, or a dump. Those artifacts
    /// of one run convert to the same dump. A CSV, TSV or HDF5 table carries
    /// no declaration, only the members' flattened D(node) columns, so its
    /// dump has one scalar per member, and x where a member was x or z.
    /// Converting to a table format writes the members as the separate
    /// flattened D(node) columns the grid already holds, whichever artifact of
    /// the run is being read: a dump's vector expands the same way.
    Convert(ConvertArgs),

    /// Compare results against golden file (regression testing)
    Compare(CompareArgs),

    /// Inspect saved evidence, measure a stored transient or export derived waveforms
    #[command(subcommand)]
    Results(ResultsCommands),

    /// Generate shell completions on stdout
    Completions(CompletionsArgs),
}

/// Additional Verilog-A pole-zero studies.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PzMethodArg {
    /// Exact difference equations on one common sampling clock.
    Sampled,
    /// First-order Padé approximation of each transport delay.
    DelayPade,
}

#[derive(Args, Debug)]
pub struct PzStudyArgs {
    /// Netlist containing a single .pz card, evaluated at a fresh DC bias.
    #[arg(value_name = "NETLIST")]
    pub input: PathBuf,
    #[command(flatten)]
    pub netlist_options: NetlistOptions,

    /// Root domain or delay approximation. Use run for exact s-domain results.
    #[arg(long, value_enum)]
    pub method: PzMethodArg,

    /// Upper edge of the validation band in Hz, strictly below Nyquist for sampled filters.
    #[arg(long, value_parser=spice_value)]
    pub max_hz: f64,

    /// Absolute complex error tolerance for each delay, required only for delay-pade.
    /// Circuit response and root errors can exceed this bound.
    #[arg(long,value_parser=spice_value,required_if_eq("method","delay-pade"))]
    pub max_operator_error: Option<f64>,

    /// Emit rspice.pz-study.v1 JSON with [real, imaginary] root pairs.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for the `completions` subcommand
#[derive(Args, Debug)]
pub struct CompletionsArgs {
    /// Target shell
    #[arg(value_name = "SHELL")]
    pub shell: clap_complete::Shell,
}

/// Arguments for the backend health probe.
#[derive(Args, Debug)]
pub struct HealthArgs {
    /// Probe depth
    #[arg(long, value_enum, default_value_t = HealthMode::Readiness)]
    pub mode: HealthMode,

    /// Emit a versioned JSON health document
    #[arg(long)]
    pub json: bool,
}

/// Build-specific frontend capabilities; no netlist or solver work is performed.
#[derive(Args, Debug)]
pub struct CapabilitiesArgs {
    /// Emit a versioned JSON capability document
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct StudyArgs {
    #[command(subcommand)]
    pub command: StudyCommands,
}

#[derive(Subcommand, Debug)]
pub enum StudyCommands {
    /// Validate study settings, captured circuit sources, and task dependencies
    Check(StudyInspectArgs),
    /// Show the prepared execution order and source/configuration identities
    Plan(StudyInspectArgs),
    /// Execute the prepared graph and atomically publish typed retained results
    Run(StudyRunArgs),
}

#[derive(Args, Debug)]
pub struct StudyInspectArgs {
    /// Versioned JSON study file; circuit paths are relative to this file
    #[arg(value_name = "STUDY")]
    pub input: PathBuf,
    /// Emit one versioned JSON document, including validation failures
    #[arg(long)]
    pub json: bool,
    /// Stop preparation or execution after this many seconds
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<f64>,
}

#[derive(Args, Debug)]
pub struct StudyRunArgs {
    #[command(flatten)]
    pub study: StudyInspectArgs,
    /// Destination for the versioned study result JSON document
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,
    /// Emit versioned task/progress events as JSON lines on stderr
    #[arg(long)]
    pub progress_json: bool,
}

/// A local, isolated batch of independent netlists.
#[derive(Args, Debug)]
pub struct CampaignArgs {
    /// Version 1 TOML manifest. Relative deck and include paths start beside this file.
    #[arg(value_name = "MANIFEST")]
    pub manifest: PathBuf,
    /// New directory for per-job results, campaign.json and junit.xml
    #[arg(short = 'o', long, value_name = "DIR")]
    pub out_dir: PathBuf,
    /// Maximum local jobs in flight. Use 0 for the configured machine limit.
    #[arg(short = 'j', long, value_name = "N", default_value_t = 1)]
    pub jobs: usize,
    /// Reuse verified successes from an earlier campaign.json and retry other jobs
    #[arg(long, value_name = "FILE")]
    pub retry: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct ProjectNetlistArgs {
    /// Saved native project containing a simulation plan.
    #[arg(value_name = "PROJECT")]
    pub project: PathBuf,

    /// Schematic to prepare. Defaults to the saved test's configured root.
    #[arg(long, value_name = "LIB/CELL/VIEW")]
    pub top: Option<String>,

    /// Additional project include folder (repeatable).
    #[arg(short = 'I', long = "include", value_name = "DIR")]
    pub includes: Vec<PathBuf>,

    /// Destination file for the deck.
    #[arg(short = 'o', long, value_name = "DECK")]
    pub output: PathBuf,

    /// Bindings, include closure and line origins (default <DECK>.json, '-' for stdout).
    #[arg(long, value_name = "FILE")]
    pub summary: Option<PathBuf>,
}

/// Parsing options shared by simulation, validation and inspection.
#[derive(Args, Debug, Clone, Default)]
pub struct NetlistOptions {
    /// Search directories for .include/.lib and HDL headers (repeatable).
    /// HDL searches beside the source, then these working-directory-relative
    /// roots in order, config-file roots and built-in headers.
    #[arg(short = 'I', long = "include", value_name = "DIR")]
    #[arg(help_heading = "Netlist")]
    pub includes: Vec<PathBuf>,

    /// Override or define a root-scope netlist parameter (repeatable)
    #[arg(short = 'D', long = "define", value_name = "NAME=VALUE")]
    #[arg(help_heading = "Netlist")]
    pub defines: Vec<String>,

    /// Override root input interpretation. Included files can declare their own dialect
    #[arg(long, value_enum, ignore_case = true, value_name = "DIALECT")]
    #[arg(help_heading = "Netlist")]
    pub spice_dialect: Option<SpiceDialectArg>,

    /// Xyce-compatible policy for repeated .PARAM definitions
    #[arg(long = "redefined-params", value_enum, value_name = "MODE")]
    #[arg(help_heading = "Netlist")]
    pub redefined_params: Option<RedefinedParamsMode>,
}

const RUN_EXAMPLES: &str = "Save this deck as demo.cir
  * RC circuit
  V1 in 0 1
  R1 in out 1k
  C1 out 0 1u
  .tran 10u 1m
  .meas tran peak MAX v(out)
  .end

Run locally
  rspice run demo.cir -o demo.csv -f csv

Run in CI and check the exit status
  rspice run demo.cir --summary - --report-format junit --report-file checks.xml --timeout 60";

/// Arguments for the `run` subcommand
#[derive(Args, Debug, Clone)]
#[command(group(clap::ArgGroup::new("analysis_mode")
    .args(["monte_carlo", "pss_freq", "hb_freq", "pz_input", "sens_output", "sparam", "corners"])
    .multiple(false)))]
pub struct RunArgs {
    /// Input netlist file (.sp, .cir, .net, .spice)
    #[arg(value_name = "NETLIST")]
    pub input: PathBuf,

    /// Output file, or - for one CSV or TSV table on stdout. Use ./- for a literal dash.
    #[arg(short, long, value_name = "FILE")]
    #[arg(help_heading = "Storage and output")]
    pub output: Option<PathBuf>,

    /// Export Xyce .PRINT, measurement and step files to an existing directory.
    /// Existing files are preserved. Selecting a dialect alone creates none of these files.
    #[arg(long, value_name = "DIR", conflicts_with_all = ["output", "corners"])]
    #[arg(help_heading = "Storage and output")]
    pub xyce_output_dir: Option<PathBuf>,

    /// Allow .control redirects, .WAVE and .SAVEBIAS to create files under an existing directory.
    #[arg(long, value_name = "DIR", help_heading = "Storage and output")]
    pub deck_output_dir: Option<PathBuf>,

    /// Allow .control, .WAVE and .SAVEBIAS to replace or append existing files in that directory.
    #[arg(
        long,
        requires = "deck_output_dir",
        help_heading = "Storage and output"
    )]
    pub replace_deck_files: bool,

    /// Export negative and positive HB frequency bins, splitting each non-DC
    /// peak phasor evenly between the two conjugate bins. DC stays unchanged.
    #[arg(long, requires = "output", help_heading = "Storage and output")]
    pub hb_two_sided: bool,

    /// Output format (default: config `output.format`, else `raw`).
    /// `vcd` writes the transient's event timelines at the times they
    /// happened: one wire per digital node, one real per real event node, and
    /// one N-bit vector per declared digital bus
    #[arg(short, long, value_name = "FORMAT")]
    #[arg(help_heading = "Storage and output")]
    pub format: Option<OutputFormat>,

    /// Override simulation temperature (Celsius)
    #[arg(long, value_name = "TEMP", value_parser = spice_value, allow_hyphen_values = true)]
    #[arg(help_heading = "Execution")]
    pub temp: Option<f64>,

    #[command(flatten)]
    pub netlist_options: NetlistOptions,

    /// Waive failed .MEAS results from analyses that ran, including missed
    /// triggers. Missing analyses and checks still fail verification.
    #[arg(long)]
    #[arg(help_heading = "Verification exceptions")]
    pub allow_failed_meas: bool,

    /// Export results even when they contain NaN/Inf (default: non-finite
    /// results are a simulation error)
    #[arg(long)]
    #[arg(help_heading = "Verification exceptions")]
    pub allow_nonfinite: bool,

    /// Delete the results store (`<output>.rsr/`) a transient leaves beside
    /// its output once the output is written
    #[arg(long)]
    #[arg(help_heading = "Storage and output")]
    pub no_store: bool,

    /// Abort the run after this many seconds (exit code 124). Transient
    /// and DC sweep analyses stop at the next safe point.
    #[arg(long, value_name = "SECONDS", value_parser = spice_value)]
    #[arg(help_heading = "Execution")]
    pub timeout: Option<f64>,

    /// Override the .TRAN stop time without editing the deck (checkpoint
    /// segments must keep identical source text). With --checkpoint, a time
    /// before the deck's own stop interrupts the deck's run there
    #[arg(long, value_name = "TIME", value_parser = spice_value)]
    #[arg(help_heading = "Execution")]
    pub tran_stop: Option<f64>,

    /// Write each digital bus member as its own one-bit $var instead of one
    /// vector (--format vcd only), for readers that cannot take vectors
    #[arg(long)]
    #[arg(help_heading = "HDL")]
    pub expand_buses: bool,

    /// Save the transient integrator state to FILE when the run completes,
    /// or where --tran-stop interrupts it, for later --resume
    #[arg(long, value_name = "FILE")]
    #[arg(help_heading = "Storage and output")]
    pub checkpoint: Option<PathBuf>,

    /// Resume a transient from --checkpoint using the byte-identical deck.
    /// If the adaptive step lands on --tran-stop naturally, the continuation
    /// keeps the original step sequence. If a trial would pass the stop,
    /// the solver forces a landing and the following steps can differ.
    /// Extending past the deck's stop also uses a new step sequence
    #[arg(long, value_name = "FILE")]
    #[arg(help_heading = "Storage and output")]
    pub resume: Option<PathBuf>,

    /// Show a completed-percentage progress bar during transient analysis
    #[arg(long)]
    #[arg(help_heading = "Diagnostics")]
    pub progress: bool,

    /// Enable waveform compression for long simulations
    #[arg(long)]
    #[arg(help_heading = "Storage and output")]
    pub compress: bool,

    /// Compression tolerance (default: 1e-4)
    #[arg(long, value_name = "TOL", requires = "compress", value_parser = spice_value)]
    #[arg(help_heading = "Storage and output")]
    pub compress_tol: Option<f64>,

    /// Parallel workers for multi-run plans (.alter/.data variants) and
    /// corner sweeps; 0 = all cores. With more than one worker, per-run
    /// console output reduces to status lines (files and reports carry
    /// the data)
    #[arg(short = 'j', long, value_name = "N", default_value_t = 1)]
    #[arg(help_heading = "Execution")]
    pub jobs: usize,

    /// Choose numerical algorithms independently of the netlist dialect (default rspice)
    #[arg(long, value_enum, help_heading = "Solver")]
    pub solver_policy: Option<SolverPolicyArg>,

    /// Maximum Newton-Raphson iterations
    #[arg(long, value_name = "N")]
    #[arg(help_heading = "Solver")]
    pub maxiter: Option<usize>,

    /// Branch current absolute tolerance in amperes (ABSTOL)
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub abstol: Option<f64>,

    /// Relative tolerance, including unspecified transient LTE and Newton tolerances
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub reltol: Option<f64>,

    /// Relative residual tolerance for equation convergence checks
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub residual_reltol: Option<f64>,

    /// Minimum timestep for transient analysis
    #[arg(long, value_name = "TIME", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub min_step: Option<f64>,

    /// Maximum timestep for transient analysis
    #[arg(long, value_name = "TIME", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub max_step: Option<f64>,

    /// DC convergence mode: fast, default, or robust
    #[arg(long, value_name = "MODE", value_parser = ["fast", "default", "robust"])]
    #[arg(help_heading = "Solver")]
    pub convergence: Option<String>,

    /// Transient integration method (default: trap; trapgear switches to Gear-2 on ringing)
    #[arg(
        long,
        value_name = "METHOD",
        value_parser = ["trap", "gear", "trapgear", "euler"]
    )]
    #[arg(help_heading = "Solver")]
    pub integration_method: Option<String>,

    /// Transient truncation-error tolerance (TRTOL) for SPICE step controllers
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub trtol: Option<f64>,

    /// Initial GMIN conductance for convergence aids
    #[arg(long, value_name = "G", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub gmin: Option<f64>,

    /// Voltage absolute tolerance (VNTOL)
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub voltage_abstol: Option<f64>,

    /// Current absolute tolerance
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub current_abstol: Option<f64>,

    /// Charge absolute tolerance (CHGTOL)
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub charge_abstol: Option<f64>,

    /// Physical-event flux-linkage absolute tolerance in weber-turns (EVENTFLUXTOL)
    #[arg(long, value_name = "TOL", value_parser = spice_value)]
    #[arg(help_heading = "Solver")]
    pub event_flux_abstol: Option<f64>,

    /// Limit exported signals (repeatable; overrides the netlist
    /// .SAVE/.PROBE/.PRINT/.PLOT selection), e.g. --save "V(out)" --save "I(v1)"
    #[arg(long = "save", value_name = "SIGNAL")]
    #[arg(help_heading = "Storage and output")]
    pub saves: Vec<String>,

    /// Number of Monte Carlo trials (enables Monte Carlo mode). Each trial draws
    /// the spreads the circuit writes, or varies its .PARAM values where it
    /// writes none
    #[arg(long, value_name = "N")]
    #[arg(help_heading = "Sweeps and Monte Carlo")]
    pub monte_carlo: Option<usize>,

    /// Override the random seed for --monte-carlo or authored Monte Carlo cards
    #[arg(long, value_name = "SEED")]
    #[arg(help_heading = "Sweeps and Monte Carlo")]
    pub seed: Option<u64>,

    /// Vary the .PARAM values too, by this distribution (default: gaussian)
    #[arg(
        long,
        value_name = "DIST",
        requires = "monte_carlo",
        value_parser = ["gaussian", "uniform", "worst-case"]
    )]
    #[arg(help_heading = "Sweeps and Monte Carlo")]
    pub mc_distribution: Option<String>,

    /// Vary the .PARAM values too, by this relative spread: non-negative sigma
    /// for gaussian, tolerance for uniform/worst-case (0 = nominal values;
    /// default: 0.01 = 1%)
    #[arg(long, value_name = "SPREAD", requires = "monte_carlo", value_parser = spice_value)]
    #[arg(help_heading = "Sweeps and Monte Carlo")]
    pub mc_spread: Option<f64>,

    /// Vary this .PARAM value too, and no other that is not named (repeatable)
    #[arg(long = "mc-param", value_name = "PARAM", requires = "monte_carlo")]
    #[arg(help_heading = "Sweeps and Monte Carlo")]
    pub mc_params: Vec<String>,

    /// First zero-based trial index in the seeded Monte Carlo stream (default 0)
    #[arg(
        long,
        value_name = "INDEX",
        requires = "monte_carlo",
        help_heading = "Sweeps and Monte Carlo"
    )]
    pub mc_start: Option<usize>,

    /// Atomically record completed DC trials. Required --save V(node) replaces deck probe selection.
    #[arg(long, value_name = "FILE", requires_all = ["monte_carlo","saves"], conflicts_with_all=["checkpoint","resume"], help_heading = "Sweeps and Monte Carlo")]
    pub mc_checkpoint: Option<PathBuf>,

    /// Restore a disjoint set of completed trials from FILE (repeatable)
    #[arg(
        long,
        value_name = "FILE",
        requires = "mc_checkpoint",
        help_heading = "Sweeps and Monte Carlo"
    )]
    pub mc_resume: Vec<PathBuf>,

    /// Require complete coverage from --mc-resume inputs and run no missing trials
    #[arg(long, requires = "mc_resume", help_heading = "Sweeps and Monte Carlo")]
    pub mc_merge_only: bool,

    #[arg(skip)]
    pub(crate) mc_batch: Option<std::sync::Arc<crate::commands::run::mc_batch::Batch>>,

    /// CI/CD report format (junit, tap)
    #[arg(long, value_name = "FORMAT", requires = "report_file")]
    #[arg(help_heading = "Reporting")]
    pub report_format: Option<ReportFormat>,

    /// CI/CD report output file
    #[arg(long, value_name = "FILE", requires = "report_format")]
    #[arg(help_heading = "Reporting")]
    pub report_file: Option<PathBuf>,

    /// Machine-readable .MEAS output format (json, csv)
    #[arg(long, value_name = "FORMAT", requires = "meas_file")]
    #[arg(help_heading = "Reporting")]
    pub meas_format: Option<MeasFormat>,

    /// .MEAS output file (defaults to JSON format if --meas-format not specified)
    #[arg(long, value_name = "FILE")]
    #[arg(help_heading = "Reporting")]
    pub meas_file: Option<PathBuf>,

    /// Prepare all variants and emit the execution plan as JSON without solving.
    /// Use --summary FILE to write the plan atomically instead of to stdout.
    #[arg(long, help_heading = "Reporting")]
    pub dry_run: bool,

    /// Write a JSON run summary (tool version, per-run status, measurements,
    /// verdict) to FILE, or to stdout with `-`
    #[arg(long, value_name = "FILE")]
    #[arg(help_heading = "Reporting")]
    pub summary: Option<PathBuf>,

    /// Write phase timings as JSON to PATH (`-` for stderr)
    ///
    /// Linear sensitivity counts include completed forward and transpose
    /// solves, excluding bias, iterative refinement and finite differences.
    #[arg(long, value_name = "PATH")]
    #[arg(help_heading = "Diagnostics")]
    pub timings: Option<PathBuf>,

    /// The collector `--timings` reports from, shared by every engine the
    /// run builds.
    #[arg(skip)]
    pub(crate) phase_timings: Option<std::sync::Arc<crate::timings::RunTimings>>,

    /// The record of the files the run's analyses opened for writing, shared
    /// by every engine the run builds, so a later analysis appends where an
    /// earlier one wrote (LRM 2.4 section 9.5.1.1).
    #[arg(skip)]
    pub(crate) hdl_run_files: Option<rspice_core::config::HdlRunFiles>,

    /// HDL output failures shared by every worker and checked before publication.
    #[arg(skip)]
    pub(crate) hdl_output: std::sync::Arc<crate::console::HdlOutput>,

    /// The coordinator owns cancellation and each member's private directory.
    #[arg(skip)]
    pub(crate) campaign: Option<std::sync::Arc<crate::commands::run::campaign::Member>>,

    /// Shared by the engines of every variant, in the invocation summary.
    #[arg(skip)]
    pub(crate) warnings: crate::commands::warnings::RunWarnings,

    // =========================================================================
    // Advanced RF/Analog Analysis Options
    // =========================================================================
    /// PSS (Periodic Steady-State) fundamental frequency in Hz
    #[arg(
        long,
        value_name = "FREQ",
        help = "Enable PSS analysis at specified frequency",
        value_parser = spice_value
    )]
    #[arg(help_heading = "RF and analog analyses")]
    pub pss_freq: Option<f64>,

    /// Number of harmonics for PSS analysis (default: 9)
    #[arg(long, value_name = "N", default_value = "9", requires = "pss_freq")]
    #[arg(help_heading = "RF and analog analyses")]
    pub pss_harmonics: usize,

    /// PSS stabilization time before shooting method (default: auto)
    #[arg(long, value_name = "TIME", requires = "pss_freq", value_parser = spice_value)]
    #[arg(help_heading = "RF and analog analyses")]
    pub pss_tstab: Option<f64>,

    /// HB (Harmonic Balance) fundamental frequency in Hz
    #[arg(
        long,
        value_name = "FREQ",
        help = "Enable HB analysis at specified frequency",
        value_parser = spice_value
    )]
    #[arg(help_heading = "RF and analog analyses")]
    pub hb_freq: Option<f64>,

    /// Number of harmonics for HB analysis (default: 9)
    #[arg(long, value_name = "N", default_value = "9", requires = "hb_freq")]
    #[arg(help_heading = "RF and analog analyses")]
    pub hb_harmonics: usize,

    /// PZ (Pole-Zero) analysis input node (name)
    #[arg(
        long,
        value_name = "NODE",
        help = "Input node for pole-zero analysis",
        requires = "pz_output"
    )]
    #[arg(help_heading = "RF and analog analyses")]
    pub pz_input: Option<String>,

    /// PZ (Pole-Zero) analysis output node (name)
    #[arg(long, value_name = "NODE", requires = "pz_input")]
    #[arg(help_heading = "RF and analog analyses")]
    pub pz_output: Option<String>,

    /// PZ input transfer type (default: voltage)
    #[arg(long, value_enum, value_name = "TYPE", requires = "pz_input")]
    #[arg(help_heading = "RF and analog analyses")]
    pub pz_transfer: Option<PzTransferMode>,

    /// Sensitivity analysis output node (name)
    #[arg(
        long,
        value_name = "NODE",
        requires = "sens_param",
        help = "Output node for sensitivity analysis"
    )]
    #[arg(help_heading = "RF and analog analyses")]
    pub sens_output: Option<String>,

    /// Sensitivity analysis parameter name
    #[arg(long, value_name = "PARAM", requires = "sens_output")]
    #[arg(help_heading = "RF and analog analyses")]
    pub sens_param: Option<String>,

    /// Sensitivity analysis parameter nominal value
    #[arg(long, value_name = "VALUE", requires = "sens_param", value_parser = spice_value, allow_hyphen_values = true)]
    #[arg(help_heading = "RF and analog analyses")]
    pub sens_value: Option<f64>,

    // =========================================================================
    // Process Corner Options
    // =========================================================================
    /// Corners to simulate, comma-separated, each named as a section of the
    /// --corner-lib file or the deck's library
    #[arg(
        long,
        value_name = "CORNERS",
        help = "Run simulation for each specified corner, named by its library section"
    )]
    #[arg(help_heading = "Sweeps and Monte Carlo")]
    pub corners: Option<String>,

    /// Internal identity of one prepared corner after the sweep is expanded.
    /// Kept separate from display labels so valid '-' and '_' names stay distinct.
    #[arg(skip)]
    pub(crate) selected_corner: Option<String>,

    /// Two-port S-parameter extraction: four port nodes as
    /// "P1+,P1-,P2+,P2-" (use 0 for grounded references). Uses the deck's
    /// .AC card for the sweep; ports are driven through Z0 with the other
    /// port terminated in Z0
    #[arg(long, value_name = "NODES")]
    #[arg(help_heading = "RF and analog analyses")]
    pub sparam: Option<String>,

    /// S-parameter reference impedance in ohms (default: 50)
    #[arg(long, value_name = "OHMS", requires = "sparam", value_parser = spice_value)]
    #[arg(help_heading = "RF and analog analyses")]
    pub sparam_z0: Option<f64>,

    /// Model file whose sections --corners names
    #[arg(long, value_name = "FILE", requires = "corners")]
    #[arg(help_heading = "Sweeps and Monte Carlo")]
    pub corner_lib: Option<PathBuf>,

    // =========================================================================
    // HDL run options (Verilog designs in the deck)
    // =========================================================================
    /// Plusargs for `$test$plusargs` and `$value$plusargs`, after the netlist
    /// (`rspice run tb.cir +VERBOSE +N=4`). They come before the deck's
    /// `.options hdl_plusargs`, and the first match wins
    #[arg(value_name = "+PLUSARG", value_parser = plusarg)]
    #[arg(help_heading = "HDL")]
    pub plusargs: Vec<String>,

    /// Directory that relative HDL file paths resolve against (default: the
    /// deck's directory)
    #[arg(long, value_name = "DIR")]
    #[arg(help_heading = "HDL")]
    pub hdl_run_dir: Option<PathBuf>,

    /// Invocation-wide byte limit for each of the HDL transcript and retained
    /// diagnostics. Zero keeps counts and live output only.
    #[arg(long, value_name="BYTES", default_value_t=crate::console::HDL_OUTPUT_BYTES)]
    #[arg(help_heading = "HDL")]
    pub hdl_output_bytes: usize,

    /// Let HDL file writes leave the run directory
    #[arg(long)]
    #[arg(help_heading = "HDL")]
    pub hdl_unrestricted_io: bool,

    /// Map XSPICE events to the nearest HDL tick or round down (default nearest)
    #[arg(long, value_enum, help_heading = "HDL")]
    pub hdl_event_rounding: Option<EventRoundingArg>,

    /// Which value of each min:typ:max HDL delay to use (default: typ)
    #[arg(long, value_enum, value_name = "WHICH")]
    #[arg(help_heading = "HDL")]
    pub hdl_delay_select: Option<HdlDelaySelectArg>,

    /// Delay the destinations of HDL `specify` module paths (default: yes)
    #[arg(long, value_name = "yes|no", value_parser = clap::builder::BoolishValueParser::new())]
    #[arg(help_heading = "HDL")]
    pub hdl_path_delays: Option<bool>,

    /// Run the timing checks of HDL `specify` blocks (default: yes)
    #[arg(long, value_name = "yes|no", value_parser = clap::builder::BoolishValueParser::new())]
    #[arg(help_heading = "HDL")]
    pub hdl_timing_checks: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EventRoundingArg {
    Nearest,
    Floor,
}

/// `--hdl-delay-select`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HdlDelaySelectArg {
    Min,
    Typ,
    Max,
}

impl HdlDelaySelectArg {
    pub fn core(self) -> rspice_core::config::HdlDelaySelect {
        match self {
            Self::Min => rspice_core::config::HdlDelaySelect::Min,
            Self::Typ => rspice_core::config::HdlDelaySelect::Typ,
            Self::Max => rspice_core::config::HdlDelaySelect::Max,
        }
    }
}

/// A positional token after the netlist must be a `+plusarg`.
fn plusarg(token: &str) -> Result<String, String> {
    if token.starts_with('+') && token.len() > 1 {
        Ok(token.to_owned())
    } else {
        Err(format!(
            "`{token}` is not a plusarg; arguments after the netlist must begin with `+`"
        ))
    }
}

/// Arguments for the `info` subcommand
#[derive(Args, Debug)]
pub struct InfoArgs {
    /// Input netlist file
    #[arg(value_name = "NETLIST")]
    pub input: PathBuf,

    #[command(flatten)]
    pub netlist_options: NetlistOptions,

    /// Show detailed element information
    #[arg(short, long)]
    pub detailed: bool,

    /// Show model definitions
    #[arg(long)]
    pub models: bool,

    /// Show subcircuit definitions and instance references by scope
    #[arg(long)]
    pub hierarchy: bool,

    /// Show parameter values
    #[arg(long)]
    pub params: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Execution targets available for explicit compile-va qualification.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum CompileVaBackend {
    /// Construct the host-native executable with the module's defaults.
    Native,
}

/// Arguments for the compile-va subcommand.
#[derive(Args, Debug)]
#[command(
    after_help = "The default checks the source and reports the module interface. Use --show-usage for netlist cards. A successful check can still fail executable construction, parameter binding or analysis.\n\nUse --backend native to require native JIT construction at the module defaults. Use rspice run on a deck to exercise actual parameters, mixed events and analysis support. Browser WebAssembly and offline Rust generation have separate qualification paths.\n\nVerilog-AMS 2.4, IEEE 1364-2005 digital and IEEE 1800-2017 SystemVerilog are supported in subsets. See crates/rspice-veriloga/README.md for syntax, extensions and limits."
)]
pub struct CompileVaArgs {
    /// Verilog-A, Verilog-AMS, Verilog or supported SystemVerilog source file
    #[arg(value_name = "FILE")]
    pub input: PathBuf,

    /// Require executable construction using default parameters (default: front end only)
    #[arg(long, value_enum)]
    pub backend: Option<CompileVaBackend>,

    /// Use the true exponential at convergence (strict), or the historical
    /// tangent above 80 (legacy). --show-usage records the matching .options.
    #[arg(long,value_name="strict|legacy",default_value=rspice_veriloga::LimexpMode::EXTERNAL_DEFAULT.keyword())]
    pub limexp: rspice_veriloga::LimexpMode,

    /// Choose Verilog-AMS discipline propagation before inserting converters.
    #[arg(long, value_name = "basic|detail")]
    pub discipline_resolution: Option<rspice_veriloga::connect::ResolutionMode>,

    /// Write a JSON interface summary (model name, terminals, parameters)
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Search for headers beside the including file, then in these directories
    /// (repeatable, relative to the working directory), config roots and built-ins
    #[arg(short = 'I', long = "include", value_name = "DIR")]
    pub includes: Vec<PathBuf>,

    /// Define a preprocessor macro before reading the source, as `NAME` (empty) or
    /// `NAME=VALUE` (repeatable)
    #[arg(short = 'D', long = "define", value_name = "NAME[=VALUE]")]
    pub defines: Vec<String>,

    /// Remove a predefined preprocessor macro before the definitions apply (repeatable)
    #[arg(short = 'U', long = "undefine", value_name = "NAME")]
    pub undefines: Vec<String>,

    /// Select a module when the source declares more than one
    #[arg(long, value_name = "NAME")]
    pub module: Option<String>,

    /// Also print per-branch stamp and Jacobian entry counts
    #[arg(long)]
    pub detailed: bool,

    /// Print netlist cards with one node per bus bit in declared order
    #[arg(long)]
    pub show_usage: bool,
}

/// Arguments for the `check` subcommand
#[derive(Args, Debug)]
pub struct CheckArgs {
    /// Input netlist file
    #[arg(value_name = "NETLIST")]
    pub input: PathBuf,

    #[command(flatten)]
    pub netlist_options: NetlistOptions,

    /// Check connectivity (warn about floating nodes)
    #[arg(long)]
    pub connectivity: bool,

    /// Check for undefined models
    #[arg(long)]
    pub models: bool,

    /// Treat warnings as errors
    #[arg(long)]
    pub strict: bool,

    /// List the converters the build inserts on mixed-signal boundaries
    #[arg(long)]
    pub converters: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Write phase timings as JSON to PATH (`-` for stderr)
    #[arg(long, value_name = "PATH")]
    pub timings: Option<PathBuf>,

    /// The collector `--timings` reports from.
    #[arg(skip)]
    pub(crate) phase_timings: Option<std::sync::Arc<crate::timings::RunTimings>>,
}

/// Arguments for the `convert` subcommand
#[derive(Args, Debug)]
pub struct ConvertArgs {
    /// Exact study task ID, or a RAW/HDF5/Touchstone section name or one-based index
    #[arg(long, value_name = "NAME_OR_INDEX")]
    pub section: Option<String>,

    /// Input file
    #[arg(value_name = "INPUT")]
    pub input: PathBuf,

    /// Output file
    #[arg(value_name = "OUTPUT")]
    pub output: PathBuf,

    /// Input format (auto-detected if not specified)
    #[arg(long, value_name = "FORMAT")]
    pub from: Option<InputFormat>,

    /// Output format (required)
    #[arg(long, value_name = "FORMAT")]
    pub to: OutputFormat,

    /// Variables to include (default: all). Writing a dump, a declared
    /// digital bus answers to its name (DATA), its range (DATA[7:0] or
    /// DATA [7:0]) and any of its bits (DATA[3]) — naming one bit keeps the
    /// whole vector, because a VCD vector is written whole or not at all
    #[arg(long, value_name = "VAR")]
    pub variables: Vec<String>,

    /// Time/frequency range start
    #[arg(long, value_name = "VALUE")]
    pub start: Option<NumericBound>,

    /// Time/frequency range end
    #[arg(long, value_name = "VALUE")]
    pub stop: Option<NumericBound>,

    /// Export partial FFT evidence to JSON. Select requests by ID or unique
    /// signal with --variables and/or bin centers in Hz with --start/--stop.
    #[arg(long)]
    pub fft_subset: bool,

    /// Write each digital bus member as its own one-bit $var instead of one
    /// vector (--to vcd only), for readers that cannot take vectors. Each
    /// member is declared where the vector was, so a dump keeps its own scopes
    #[arg(long)]
    pub expand_buses: bool,
}

#[derive(Subcommand, Debug)]
pub enum ResultsCommands {
    /// List sections, signal types, units, ranges and available evidence
    Inspect {
        /// Result file or results store directory
        input: PathBuf,
        /// Exact study task ID, or a RAW/HDF5/Touchstone section name or one-based index
        #[arg(long)]
        section: Option<String>,
        /// Print one rspice.results.inspect document
        #[arg(long)]
        json: bool,
    },
    /// Evaluate .MEAS TRAN statements on a verified store without solving
    Measure {
        /// Complete .rsr directory from a transient run
        input: PathBuf,
        /// Statement after .MEAS TRAN, e.g. "peak MAX V(out)" (repeatable)
        #[arg(long, required = true, value_name = "STATEMENT")]
        meas: Vec<String>,
        /// Print one rspice.results.measure document, including failed checks
        #[arg(long)]
        json: bool,
    },
    /// Evaluate transient expressions on saved samples for external plotting
    Derive {
        /// Complete .rsr directory from a transient run
        input: PathBuf,
        /// One real expression, e.g. "V(in)-V(out)" (repeatable)
        #[arg(long, required = true, value_name = "EXPR")]
        expression: Vec<String>,
        /// Output table with a .csv, .tsv or .json extension
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,
        /// Print one rspice.results.derive receipt
        #[arg(long)]
        json: bool,
    },
}

/// Arguments for the `compare` subcommand
#[derive(Args, Debug)]
pub struct CompareArgs {
    /// Require numeric signals and apply per-signal tolerances and windows from TOML.
    /// Native VCD and typed FFT comparisons accept JUnit reports but reject policies.
    #[arg(long, value_name = "FILE", conflicts_with = "bless")]
    pub policy: Option<PathBuf>,

    /// Write a JUnit case for each comparison check
    #[arg(long, value_parser = ["junit"], requires = "report_file")]
    pub report_format: Option<String>,

    /// Destination for the comparison report
    #[arg(
        long,
        value_name = "FILE",
        requires = "report_format",
        conflicts_with = "bless"
    )]
    pub report_file: Option<PathBuf>,

    /// Limit comparison to one RAW/HDF5/Touchstone section by exact name or one-based index
    #[arg(long, value_name = "NAME_OR_INDEX")]
    pub section: Option<String>,

    /// Result file to compare
    #[arg(value_name = "RESULT")]
    pub result: PathBuf,

    /// Golden (reference) file
    #[arg(value_name = "GOLDEN")]
    pub golden: PathBuf,

    /// Absolute tolerance in signal units (default: 1e-9); the scale (time,
    /// frequency or sweep) never uses it and must agree within --reltol
    #[arg(long, value_name = "TOL", default_value = "1e-9", value_parser = spice_value)]
    pub abstol: f64,

    /// Relative tolerance (default: 1e-6)
    #[arg(long, value_name = "TOL", default_value = "1e-6", value_parser = spice_value)]
    pub reltol: f64,

    /// Variables to compare (default: all)
    #[arg(long, value_name = "VAR")]
    pub variables: Vec<String>,

    /// Stop on first difference
    #[arg(long)]
    pub fail_fast: bool,

    /// Compare VCD via a sampled table, losing X/Z distinctions and same-tick transitions
    #[arg(long, conflicts_with = "bless")]
    pub lossy_table: bool,

    /// Output differences as JSON
    #[arg(long)]
    pub json: bool,

    /// Tolerate point-count mismatches and compare only the overlap
    /// (default: a truncated result fails)
    #[arg(long)]
    pub allow_truncated: bool,

    /// Tolerate golden variables missing from the result
    /// (default: missing variables fail)
    #[arg(long)]
    pub ignore_missing: bool,

    /// Accept the result as the new reference: copy it over the golden
    /// file when they differ (or when the golden file does not exist yet)
    #[arg(long, conflicts_with = "section")]
    pub bless: bool,

    /// Resample the result onto the golden file's scale before comparing.
    /// Analog signals interpolate linearly; digital and real event signals
    /// hold their last value. The result scale must cover the golden range.
    #[arg(long)]
    pub interpolate: bool,
}

/// CI/CD report formats
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReportFormat {
    /// JUnit XML format
    Junit,
    /// TAP (Test Anything Protocol)
    Tap,
}

/// Measurement output formats
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MeasFormat {
    /// JSON format
    Json,
    /// CSV format
    Csv,
}

/// Result input formats, including read-only interchange carriers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InputFormat {
    Raw,
    #[value(name = "ascii")]
    RawAscii,
    Csv,
    Json,
    Tsv,
    Hdf5,
    Vcd,
    Touchstone,
    /// A transient's results store (`out.rsr/`), as a run leaves it beside its output.
    Rsr,
}

impl From<OutputFormat> for InputFormat {
    fn from(format: OutputFormat) -> Self {
        match format {
            OutputFormat::Raw => Self::Raw,
            OutputFormat::RawAscii => Self::RawAscii,
            OutputFormat::Csv => Self::Csv,
            OutputFormat::Json => Self::Json,
            OutputFormat::Tsv => Self::Tsv,
            OutputFormat::Hdf5 => Self::Hdf5,
            OutputFormat::Vcd => Self::Vcd,
        }
    }
}

/// Supported output formats
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// SPICE raw format (binary)
    Raw,
    /// SPICE raw format (ASCII)
    #[value(name = "ascii")]
    RawAscii,
    /// Comma-separated values
    Csv,
    /// JSON format
    Json,
    /// Tab-separated values
    Tsv,
    /// HDF5 format
    Hdf5,
    /// Value Change Dump (digital and real event timelines)
    Vcd,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_arguments_keep_engineering_suffixes_and_require_whole_finite_values() {
        for (text, expected) in [
            ("4.7k", 4700.0),
            ("1u", 1e-6),
            ("100meg", 1e8),
            ("2MHz", 2e6),
            ("3ns", 3e-9),
            ("1e3k", 1e6),
            (" -2.5mV ", -2.5e-3),
        ] {
            let actual = spice_value(text).unwrap();
            assert!(
                (actual - expected).abs() <= expected.abs() * 2.0 * f64::EPSILON,
                "{text}: {actual}"
            );
        }
        for text in ["1+2", "1/2", "1 extra", "1u;", "1.2.3", "1e999", "1e308k"] {
            assert!(spice_value(text).is_err(), "{text}");
        }
    }

    #[test]
    fn redefined_parameter_modes_accept_release_spellings_and_map_independently() {
        use rspice_core::netlist::{
            ParameterRedefinitionDiagnosticPolicy as Diagnostic,
            ParameterRedefinitionPolicy as Selection,
        };

        for (spelling, expected_mode, expected_policies) in [
            (
                "ignore",
                RedefinedParamsMode::Ignore,
                (Selection::UseFirst, Diagnostic::Silent),
            ),
            (
                "warning",
                RedefinedParamsMode::Warning,
                (Selection::UseFirst, Diagnostic::Warning),
            ),
            (
                "warn",
                RedefinedParamsMode::Warning,
                (Selection::UseFirst, Diagnostic::Warning),
            ),
            (
                "usefirst",
                RedefinedParamsMode::UseFirst,
                (Selection::UseFirst, Diagnostic::Silent),
            ),
            (
                "usefirstwarn",
                RedefinedParamsMode::UseFirstWarn,
                (Selection::UseFirst, Diagnostic::Warning),
            ),
            (
                "uselast",
                RedefinedParamsMode::UseLast,
                (Selection::UseLast, Diagnostic::Silent),
            ),
            (
                "uselastwarn",
                RedefinedParamsMode::UseLastWarn,
                (Selection::UseLast, Diagnostic::Warning),
            ),
            (
                "error",
                RedefinedParamsMode::Error,
                (Selection::UseFirst, Diagnostic::Error),
            ),
        ] {
            let cli = Cli::try_parse_from([
                "rspice",
                "run",
                "duplicate.cir",
                "--redefined-params",
                spelling,
            ])
            .unwrap_or_else(|error| panic!("failed to parse {spelling}: {error}"));
            let Commands::Run(args) = cli.command else {
                panic!("run command changed")
            };
            let actual = args
                .netlist_options
                .redefined_params
                .expect("mode retained");
            assert_eq!(actual, expected_mode);
            assert_eq!(actual.parse_policies(), expected_policies);
        }
    }

    #[test]
    fn spice_dialect_selects_matching_parser_and_simulator_policies() {
        use rspice_core::SpiceDialect;
        use rspice_core::config::ExpressionDialect;

        for (spelling, expression, simulation) in [
            (
                "rspice",
                ExpressionDialect::Ngspice,
                SpiceDialect::BestAvailable,
            ),
            (
                "BEST_AVAILABLE",
                ExpressionDialect::Ngspice,
                SpiceDialect::BestAvailable,
            ),
            (
                "best",
                ExpressionDialect::Ngspice,
                SpiceDialect::BestAvailable,
            ),
            ("ngspice", ExpressionDialect::Ngspice, SpiceDialect::Ngspice),
            ("xyce", ExpressionDialect::Xyce, SpiceDialect::Xyce),
            (
                "ltspice",
                ExpressionDialect::Ngspice,
                SpiceDialect::BestAvailable,
            ),
            (
                "QSPICE",
                ExpressionDialect::Ngspice,
                SpiceDialect::BestAvailable,
            ),
        ] {
            let cli =
                Cli::try_parse_from(["rspice", "run", "dialect.cir", "--spice-dialect", spelling])
                    .unwrap_or_else(|error| panic!("failed to parse {spelling}: {error}"));
            let Commands::Run(args) = cli.command else {
                panic!("run command changed")
            };
            let actual = args
                .netlist_options
                .spice_dialect
                .expect("dialect retained");
            let profile_name = match spelling {
                "best" | "BEST_AVAILABLE" => "rspice".to_owned(),
                _ => spelling.to_ascii_lowercase(),
            };
            assert_eq!(actual.input_profile().name(), profile_name);
            assert_eq!(actual.expression_dialect(), expression);
            assert_eq!(actual.simulation_dialect(), simulation);
        }
    }
}
