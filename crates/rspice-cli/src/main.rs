//! RSpice CLI - High-performance SPICE circuit simulator
//!
//! Usage:
//!   rspice run <netlist.sp>           Run the analyses a deck requests
//!   rspice pz-study <netlist.sp>      Analyze sampled filters or approximate delays
//!   rspice health                     Probe backend liveness or readiness
//!   rspice capabilities               Describe CLI routes and result mappings
//!   rspice study check|plan <study>   Validate a study or show its run order
//!   rspice study run <study> -o <out> Execute a study and publish its results
//!   rspice info <netlist.sp>          Summarize a netlist without simulating
//!   rspice check <netlist.sp>         Validate syntax, topology, and outputs
//!   rspice compile-va <model.va>      Compile a Verilog-A model
//!   rspice convert <in> <out>         Convert between result formats
//!   rspice compare <result> <golden>  Golden-file regression check
//!   rspice completions <shell>        Emit a shell completion script
//!   rspice --help                     Show help
//!
//! See `README.md` for flags, exit codes, and configuration.

use clap::Parser;
use std::process::ExitCode;

/// mimalloc outperforms the Windows system heap substantially on the
/// many small allocations of parsing, netlist expansion, and result
/// recording. Scoped to the CLI binary: rspice-core stays
/// allocator-agnostic. Cargo.toml selects the v2 backend qualified
/// against Windows sweep replay and interrupted-output recovery.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod abort;
mod checks;
mod cli;
mod commands;
mod console;
mod disk_pause;
mod hdf5;
mod input_file;
mod observability;
mod report;
mod timings;

use cli::{Cli, Commands, Config};

/// Where the failure was authored, rendered for a human reading a terminal.
///
/// A diagnostic that says "line 41" only inside its own prose costs the
/// operator a search; the location belongs beside the message.
fn source_context(details: &cli::ErrorDetails) -> Option<String> {
    let line = details.line?;
    Some(match &details.path {
        Some(path) => format!("{path}:{line}"),
        None => format!("line {line}"),
    })
}

fn print_cli_error(error: &cli::CliError, format: cli::ErrorFormat) {
    let details = error.details();
    match format {
        cli::ErrorFormat::Text => {
            if details.diagnostics.is_empty() {
                match source_context(&details) {
                    Some(location) => {
                        crate::console::diagnostic_line(format_args!("Error: {location}: {error}"))
                    }
                    None => crate::console::diagnostic_line(format_args!("Error: {error}")),
                }
            } else {
                for diagnostic in &details.diagnostics {
                    observability::compiler_diagnostic_text(diagnostic);
                }
            }
            let mut identity = Vec::new();
            if let Some(analysis) = &details.analysis_id {
                identity.push(format!("analysis {analysis}"));
            }
            if let Some(coordinate) = &details.coordinate_id {
                identity.push(format!("run {coordinate}"));
            }
            if !identity.is_empty() {
                crate::console::diagnostic_line(format_args!("  in {}", identity.join(", ")));
            }
            if let Some(capability) = details.capability
                && !details.sentence_only
            {
                crate::console::diagnostic_line(format_args!(
                    "  unsupported capability: {capability}"
                ));
            }
            if let Some(suggestion) = error.suggestion() {
                crate::console::diagnostic_line(format_args!("Suggestion: {suggestion}"));
            }
        }
        cli::ErrorFormat::Json => {
            let payload = serde_json::json!({
                // Version 2: the fatal diagnostic's categories are the engine's own,
                // several category strings changed with them, and the exit codes
                // they map to are new. Adding fields alone would not have needed
                // a bump; changing what a category means does.
                "schema_version": 2,
                "tool": {
                    "name": "rspice",
                    "version": env!("CARGO_PKG_VERSION"),
                    "target": env!("RSPICE_BUILD_TARGET"),
                    "profile": env!("RSPICE_BUILD_PROFILE"),
                    "commit": env!("RSPICE_BUILD_COMMIT"),
                },
                "run_id": observability::run_id(),
                "error": {
                    "message": error.to_string(),
                    "code": details.code,
                    "category": details.category,
                    "retryable": details.retryable,
                    "exit_code": error.exit_code() as u8,
                    "suggestion": error.suggestion(),
                    "analysis": details.analysis,
                    "analysis_id": details.analysis_id,
                    "coordinate_id": details.coordinate_id,
                    "capability": details.capability,
                    "line": details.line,
                    "path": details.path,
                    "iterations": details.iterations,
                    "resource": details.resource,
                    "requested": details.requested,
                    "limit": details.limit,
                    "bytes": details.bytes,
                    "instance_name": details.instance_name,
                    "canonical_instance_name": details.canonical_instance_name,
                    "missing_dependency": details.missing_dependency,
                    "reason": details.reason,
                    "diagnostics": details.diagnostics,
                    "publication": details.publication,
                },
            });
            match serde_json::to_string(&payload) {
                Ok(json) => crate::console::diagnostic_line(format_args!("{json}")),
                Err(serialization_error) => {
                    crate::console::diagnostic_line(format_args!("Error: {error}"));
                    crate::console::diagnostic_line(format_args!(
                        "Error: failed to serialize the machine-readable diagnostic: {serialization_error}"
                    ));
                }
            }
        }
    }
}

// Some solver and HDL settings are read directly by the engine. Isolate
// them before logging, configuration, worker creation or model discovery.
// No marker is needed. A clean environment takes the direct path.
fn isolate_environment(arguments: &[std::ffi::OsString]) -> std::io::Result<()> {
    let keys = std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| {
            let key = key.to_string_lossy().to_ascii_uppercase();
            key.starts_with("RSPICE_")
                || matches!(
                    key.as_str(),
                    "NGSPICE_INPUT_DIR" | "RUST_LOG" | "RAYON_NUM_THREADS"
                )
        })
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        // Replace the current image to preserve all pipes, signals and exit
        // status without mutating a potentially shared POSIX environment.
        use std::os::unix::process::CommandExt;
        let mut process = std::process::Command::new(std::env::current_exe()?);
        process.args(arguments.iter().skip(1));
        for key in keys {
            process.env_remove(key);
        }
        Err(process.exec())
    }
    #[cfg(windows)]
    {
        let _ = arguments;
        for key in keys {
            // SAFETY: remove_var is thread-safe on Windows. No other platform
            // executes this branch. The process keeps its console handlers.
            unsafe {
                std::env::remove_var(key);
            }
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = arguments;
        Err(std::io::Error::other(
            "environment isolation is unavailable on this platform",
        ))
    }
}

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&arguments) {
        Ok(cli) => cli,
        Err(error) => {
            // Clap cannot produce the full CLI on a usage error. Still honor
            // the explicitly requested diagnostic format, up to `--`.
            let mut json = false;
            let mut verbose = false;
            let mut arguments = arguments.iter().skip(1);
            while let Some(argument) = arguments.next() {
                if argument == "--" {
                    break;
                }
                if argument == "--error-format" {
                    json = arguments.next().is_some_and(|value| value == "json");
                } else if argument == "--verbose" || argument == "-v" {
                    verbose = true;
                } else if let Some(value) = argument
                    .to_str()
                    .and_then(|value| value.strip_prefix("--error-format="))
                {
                    json = value == "json";
                }
            }
            if !json
                || matches!(
                    error.kind(),
                    clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
                )
            {
                let use_stderr = error.use_stderr();
                if let Err(source) = error.print()
                    && !use_stderr
                {
                    let error = cli::CliError::output_error(std::path::Path::new("stdout"), source);
                    print_cli_error(
                        &error,
                        if json {
                            cli::ErrorFormat::Json
                        } else {
                            cli::ErrorFormat::Text
                        },
                    );
                    return error.exit_code().into();
                }
                // Clap finishes parsing at --version, including before a
                // trailing --verbose. Keep its packaging line untouched.
                if verbose
                    && error.kind() == clap::error::ErrorKind::DisplayVersion
                    && let Err(output) =
                        console::line(format_args!("{}", commands::capabilities::build_summary()))
                {
                    print_cli_error(
                        &output,
                        if json {
                            cli::ErrorFormat::Json
                        } else {
                            cli::ErrorFormat::Text
                        },
                    );
                    return output.exit_code().into();
                }
                // Failed stderr diagnostics cannot change the usage verdict.
                return ExitCode::from(error.exit_code() as u8);
            }
            let error = cli::CliError::InvalidArgument {
                message: error.to_string(),
                suggestion: Some("run rspice --help for available commands and options".into()),
            };
            print_cli_error(&error, cli::ErrorFormat::Json);
            return error.exit_code().into();
        }
    };
    let study_progress_json = matches!(
        &cli.command,
        Commands::Study(cli::StudyArgs { command: cli::StudyCommands::Run(args) }) if args.progress_json
    );
    let error_format = if study_progress_json {
        cli::ErrorFormat::Json
    } else {
        cli.error_format
    };
    let isolated = cli.isolated || matches!(cli.command, Commands::Campaign(_));
    if isolated && let Err(error) = isolate_environment(&arguments) {
        let err = cli::CliError::ConfigError {
            message: format!("cannot isolate process environment: {error}"),
        };
        print_cli_error(&err, error_format);
        return err.exit_code().into();
    }
    observability::set_machine_diagnostics(error_format == cli::ErrorFormat::Json);

    // Quiet execution has no observable log records, so avoid constructing
    // env_logger's filters and formatter on the latency-sensitive batch path.
    // Machine-readable fatal diagnostics still obtain their run ID lazily.
    if !cli.quiet {
        let log_level = cli.log_level.as_deref().or(cli.verbose.then_some("debug"));
        let log_format = if error_format == cli::ErrorFormat::Json {
            cli::LogFormat::Json
        } else {
            cli.log_format
        };
        if let Err(error) = observability::init(log_level, log_format) {
            print_cli_error(&error, error_format);
            return error.exit_code().into();
        }
    }

    // Load configuration
    let loaded = if isolated {
        Config::load_isolated(cli.config.as_deref(), cli.shipped_limits)
    } else if let Some(ref config_path) = cli.config {
        Config::load_file(config_path, cli.shipped_limits)
    } else {
        Config::load(cli.shipped_limits)
    };
    let config = match loaded {
        Ok(config) => config,
        Err(error) => {
            let err = cli::CliError::ConfigError {
                message: error.to_string(),
            };
            print_cli_error(&err, error_format);
            return err.exit_code().into();
        }
    };

    // Execute command
    // A Verilog-A loop running inside one evaluation polls the process's
    // interrupt and timeout, as the engine's own loops do.
    let result: Result<(), cli::CliError> =
        rspice_core::engine::with_loop_abort(&abort::ProcessAbort, || match cli.command {
            Commands::Run(args) => commands::run(args, &config, cli.verbose, cli.quiet),
            Commands::Campaign(args) => commands::run::campaign::execute(args, &config, cli.quiet),
            Commands::Hdl(cli::hdl::HdlCommands::Run(args)) => {
                commands::hdl::execute(args, &config, cli.quiet)
            }
            Commands::Netlist(args) => commands::netlist::execute(args, &config, cli.quiet),
            Commands::PzStudy(args) => commands::pz_study::execute(args, &config, cli.quiet),
            Commands::Health(args) => commands::health(args, &config, cli.quiet),
            Commands::Capabilities(args) => commands::capabilities::execute(args, cli.quiet),
            Commands::Study(args) => commands::study::execute(args, &config, cli.quiet),
            Commands::Info(args) => commands::info(args, &config, cli.quiet),
            Commands::CompileVa(args) => {
                commands::compile_va(args, &config, cli.verbose, cli.quiet)
            }
            Commands::Check(args) => commands::check(args, &config, cli.quiet),
            Commands::Convert(args) => commands::convert(args, &config, cli.quiet),
            Commands::Results(args) => commands::results::execute(args, &config, cli.quiet),
            Commands::Completions(args) => {
                use clap::CommandFactory;
                // clap_complete treats writer failures as internal panics. Its
                // output is bounded by our fixed command tree, so generate it in
                // memory and publish through the same fallible path as reports.
                let mut script = Vec::new();
                clap_complete::generate(args.shell, &mut Cli::command(), "rspice", &mut script);
                console::bytes(&script)
            }
            Commands::Compare(args) => {
                let compare_args = commands::compare::CompareArgs {
                    policy: args
                        .policy
                        .map(|path| {
                            commands::compare::Policy::load(path, config.resources.limits())
                        })
                        .transpose()?,
                    report_file: args.report_file,
                    section: args.section,
                    result: args.result,
                    golden: args.golden,
                    abstol: args.abstol,
                    reltol: args.reltol,
                    format: if args.json {
                        cli::OutputFormat::Json
                    } else {
                        cli::OutputFormat::Raw
                    },
                    variables: args.variables,
                    fail_fast: args.fail_fast,
                    allow_truncated: args.allow_truncated,
                    ignore_missing: args.ignore_missing,
                    lossy_table: args.lossy_table,
                    bless: args.bless,
                    interpolate: args.interpolate,
                };
                commands::compare::execute(compare_args, &config, cli.quiet)
            }
        });

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(ref e) => {
            print_cli_error(e, error_format);
            e.exit_code().into()
        }
    }
}
