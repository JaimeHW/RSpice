//! `rspice-bench` — developer benchmarks and performance qualification.
//!
//! This binary times *whole simulator processes* (RSpice vs. a locally
//! installed ngspice) over the shared benchmark deck set (`tools/rspice-bench/circuits/`
//! plus the generated decks) and emits a JSON scoreboard plus a human-readable
//! table. Its headline `run` measurement is deliberately a macro-benchmark: it
//! times end-to-end wall-clock of `rspice run <deck> -q` and `ngspice -b
//! <deck>`, including parsing and output. The in-process subcommands alongside
//! it isolate one layer each, so an optimization there is attributable.
//!
//! Subcommands:
//!
//! * `analysis` — time FFT measurements and quasi-periodic noise sources.
//! * `generated-rust` — authenticate and gate generated Verilog-A Rust
//!   source resources.
//! * `klu` — time the KLU solver kernels (analyze/factor/refactor/solve) in
//!   isolation on circuit-shaped matrices, with optional per-nonzero budgets.
//! * `native-jit` — in-process Verilog-A native JIT gate.
//! * `run` — execute the benchmark suite and write the JSON scoreboard.
//! * `paired` — time two RSpice executables in alternating pairs over one
//!   population, disqualifying workloads whose outputs differ.
//!
//! `rspice-bench --spawn-floor` exits at once; `run` and `paired` time it as
//! the process floor under every measurement.
//!
//! The `generated-stamp` subcommand is behind `generated-stamp-base`, the gate
//! that `generated-stamp` and `generated-stamp-subset` build on to select a
//! corpus. Verilog-A golden-oracle ownership lives in `rspice-conformance`.
//!
//! See `tools/rspice-bench/README.md` for methodology and operating conventions.

#[cfg(feature = "analysis")]
mod analysis;
mod error;
mod generate;
mod generated_rust;
#[cfg(feature = "generated-stamp-base")]
mod generated_stamp;
mod klu;
mod native_jit;
mod paired;
mod population;
mod provenance;
mod rawcmp;
mod report;
mod runner;

use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Command-line interface of the benchmark rig.
#[derive(Parser, Debug)]
#[command(name = "rspice-bench", version, about = "RSpice macro-benchmark rig")]
struct Cli {
    /// Selected subcommand.
    #[command(subcommand)]
    command: BenchCommand,
}

/// Top-level subcommands.
#[derive(Subcommand, Debug)]
enum BenchCommand {
    /// Check and time FFT reductions and quasi-periodic noise sources.
    #[cfg(feature = "analysis")]
    Analysis(analysis::AnalysisArgs),
    /// Authenticate and gate generated Verilog-A Rust source resources.
    GeneratedRust(generated_rust::GeneratedRustArgs),
    /// Measure and gate generated Verilog-A built-in stamp throughput.
    #[cfg(feature = "generated-stamp-base")]
    GeneratedStamp(generated_stamp::GeneratedStampArgs),
    /// Measure the KLU solver kernels in isolation, with optional budgets.
    Klu(klu::KluArgs),
    /// Run the in-process native Verilog-A JIT benchmark gate.
    NativeJit(native_jit::NativeJitArgs),
    /// Run the benchmark suite and emit a JSON scoreboard.
    Run(runner::RunArgs),
    /// Time two RSpice executables against each other in alternating pairs.
    Paired(paired::PairedArgs),
}

pub(crate) fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("rspice-bench is a workspace tool under tools/")
        .to_path_buf()
}

fn main() -> ExitCode {
    // The spawn floor: exit before parsing anything.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument == population::SPAWN_FLOOR_ARG)
    {
        return ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    let outcome = match cli.command {
        #[cfg(feature = "analysis")]
        BenchCommand::Analysis(args) => analysis::run(&args),
        BenchCommand::GeneratedRust(args) => generated_rust::run(&args),
        #[cfg(feature = "generated-stamp-base")]
        BenchCommand::GeneratedStamp(args) => generated_stamp::run(&args),
        BenchCommand::Klu(args) => klu::run(&args),
        BenchCommand::NativeJit(args) => native_jit::run(&args),
        BenchCommand::Run(args) => runner::run(&args),
        BenchCommand::Paired(args) => paired::run(&args),
    };
    match outcome {
        Ok(code) => code,
        Err(err) => {
            eprintln!("rspice-bench: error: {err}");
            let mut source = std::error::Error::source(&err);
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regression_policy_flags_require_a_baseline() {
        let error = Cli::try_parse_from(["rspice-bench", "run", "--max-regression-percent", "5"])
            .expect_err("a threshold without a baseline is meaningless");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn klu_budgets_are_off_unless_asked_for() {
        let cli = Cli::try_parse_from(["rspice-bench", "klu"]).expect("klu needs no arguments");
        let BenchCommand::Klu(args) = cli.command else {
            panic!("klu command expected");
        };
        // Budgets cannot be chosen before baselines exist, so an unqualified
        // run measures and reports without ever failing.
        assert_eq!(args.max_refactor_ns_per_lu_nnz, None);
        assert_eq!(args.max_solve_ns_per_lu_nnz, None);
        assert_eq!(args.max_fill_ratio, None);
        assert_eq!(args.sizes, vec![100, 1_000, 10_000]);
    }

    #[test]
    fn native_host_budgets_are_opt_in_and_explicit_values_are_preserved() {
        let cli = Cli::try_parse_from(["rspice-bench", "native-jit"]).unwrap();
        let BenchCommand::NativeJit(args) = cli.command else {
            panic!("native-jit command expected");
        };
        assert_eq!(args.max_native_setup_ms, None);
        assert_eq!(args.max_native_p95_ns_per_sweep, None);
        assert_eq!(args.max_relative_stddev, None);
        assert_eq!(args.max_native_code_bytes, None);
        let cli = Cli::try_parse_from([
            "rspice-bench",
            "native-jit",
            "--max-native-setup-ms",
            "10",
            "--max-native-p95-ns-per-sweep",
            "5000",
            "--max-relative-stddev",
            "0.25",
            "--max-native-code-bytes",
            "16384",
        ])
        .unwrap();
        let BenchCommand::NativeJit(args) = cli.command else {
            panic!("native-jit command expected");
        };
        assert_eq!(args.max_native_setup_ms, Some(10.0));
        assert_eq!(args.max_native_p95_ns_per_sweep, Some(5000.0));
        assert_eq!(args.max_relative_stddev, Some(0.25));
        assert_eq!(args.max_native_code_bytes, Some(16384));
    }

    #[test]
    fn klu_sizes_accept_a_comma_separated_sweep() {
        let cli = Cli::try_parse_from(["rspice-bench", "klu", "--sizes", "64,256"])
            .expect("comma-separated sizes parse");
        let BenchCommand::Klu(args) = cli.command else {
            panic!("klu command expected");
        };
        assert_eq!(args.sizes, vec![64, 256]);
    }

    #[test]
    fn baseline_uses_the_runtime_default_threshold() {
        let cli = Cli::try_parse_from(["rspice-bench", "run", "--baseline", "baseline.json"])
            .expect("baseline arguments parse");
        let BenchCommand::Run(args) = cli.command else {
            panic!("run command expected");
        };
        assert_eq!(args.max_regression_percent, None);
        assert!(!args.allow_host_mismatch);
    }
}
