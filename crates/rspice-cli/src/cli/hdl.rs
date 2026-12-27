//! Standalone HDL command line. Keep ordered inputs distinct from SPICE
//! parameter overrides and from simulator options.

use super::{HdlDelaySelectArg, NumericBound, ReportFormat, spice_value};
use clap::{ArgMatches, Args, Command, Error, FromArgMatches, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Clone, Subcommand)]
pub enum HdlCommands {
    /// Simulate a self-checking Verilog or SystemVerilog testbench
    ///
    /// rspice hdl run --top tb design.v tb.v +N=4 --summary -
    ///
    /// rspice hdl run --top tb -f sources.f --end-time 1u --vcd trace.vcd
    Run(HdlRunArgs),
}

#[derive(Debug, Clone, Args)]
pub struct HdlRunArgs {
    /// Root module to elaborate
    #[arg(long, value_name="MODULE", value_parser=clap::builder::NonEmptyStringValueParser::new())]
    pub top: String,

    #[command(flatten)]
    pub inputs: Inputs,

    /// Use SystemVerilog-2017 keywords also for .v sources (supported subset)
    #[arg(long)]
    pub systemverilog: bool,

    /// Search before configured directories and source parents (repeatable)
    #[arg(short = 'I', long = "include-dir", value_name = "DIR")]
    pub include_dirs: Vec<PathBuf>,

    /// Predefine a Verilog macro before the first source (repeatable)
    #[arg(short='D',long="define",value_name="NAME[=VALUE]",value_parser=define)]
    pub defines: Vec<(String, Option<String>)>,

    /// Initial HDL random seed
    #[arg(long, default_value_t = 0)]
    pub seed: u32,

    /// Stop at or before this simulation time in seconds (e.g. 250n)
    #[arg(long,value_name="SECONDS",value_parser=end_time)]
    pub end_time: Option<NumericBound>,

    /// Wall-clock limit in seconds, including compilation
    #[arg(long,value_name="SECONDS",value_parser=spice_value)]
    pub timeout: Option<f64>,

    /// Resolve design-authored file paths against this directory (default cwd)
    #[arg(long, value_name = "DIR")]
    pub hdl_run_dir: Option<PathBuf>,

    /// Let design-authored file writes leave the HDL run directory
    #[arg(long)]
    pub hdl_unrestricted_io: bool,

    /// Which value of each min:typ:max delay to use
    #[arg(long, value_enum, default_value = "typ")]
    pub hdl_delay_select: HdlDelaySelectArg,

    /// Apply specify path delays
    #[arg(long,value_name="yes|no",default_value="yes",value_parser=clap::builder::BoolishValueParser::new(),action=clap::ArgAction::Set)]
    pub hdl_path_delays: bool,

    /// Run specify timing checks
    #[arg(long,value_name="yes|no",default_value="yes",value_parser=clap::builder::BoolishValueParser::new(),action=clap::ArgAction::Set)]
    pub hdl_timing_checks: bool,

    /// Maximum retained diagnostic bytes. Live output and VCD are unaffected.
    #[arg(long,value_name="BYTES",default_value_t=crate::console::HDL_OUTPUT_BYTES)]
    pub hdl_output_bytes: usize,

    /// Trace the design to a VCD file. Incompatible with authored $dump tasks.
    #[arg(long, value_name = "FILE")]
    pub vcd: Option<PathBuf>,

    /// Machine-readable verification summary (use - for stdout)
    #[arg(long, value_name = "FILE")]
    pub summary: Option<PathBuf>,

    /// CI report format
    #[arg(long, requires = "report_file")]
    pub report_format: Option<ReportFormat>,

    /// CI report path
    #[arg(long, requires = "report_format", value_name = "FILE")]
    pub report_file: Option<PathBuf>,
}

fn end_time(text: &str) -> Result<NumericBound, String> {
    let bound: NumericBound = text.parse()?;
    if bound.is_negative() {
        return Err("--end-time must be nonnegative".into());
    }
    if bound.value() == 0.0 && bound.grid_position(0) != Some((0, true)) {
        return Err("--end-time is too small to represent in seconds".into());
    }
    Ok(bound)
}

pub(crate) fn macro_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '$'
        })
}

fn define(text: &str) -> Result<(String, Option<String>), String> {
    let (name, value) = text
        .split_once('=')
        .map_or((text, None), |(n, v)| (n, Some(v.to_owned())));
    if !macro_identifier(name) {
        return Err(format!("invalid Verilog macro name '{name}'"));
    }
    Ok((name.into(), value))
}

#[derive(Debug, Clone)]
pub enum Input {
    Source(PathBuf),
    List(PathBuf),
}

#[derive(Debug, Clone)]
pub struct Inputs {
    pub files: Vec<Input>,
    pub plusargs: Vec<String>,
}

#[derive(Args)]
struct RawInputs {
    /// Ordered Verilog sources and +PLUSARG values (first match wins)
    #[arg(value_name = "SOURCE|+ARG")]
    sources: Vec<PathBuf>,

    /// Insert sources here, one path or -f LIST per line, relative to each list
    #[arg(short = 'f', long = "file-list", value_name = "LIST")]
    lists: Vec<PathBuf>,
}

// clap groups repeated values by argument. Restore command-line order
// before expanding lists so preprocessor state flows across their boundaries.
impl FromArgMatches for Inputs {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, Error> {
        let raw = RawInputs::from_arg_matches(matches)?;
        let mut files = Vec::new();
        let mut plusargs = Vec::new();
        for (i, path) in matches
            .indices_of("sources")
            .into_iter()
            .flatten()
            .zip(raw.sources)
        {
            if let Some(arg) = path.to_str().filter(|s| s.starts_with('+')) {
                if arg == "+" {
                    return Err(Error::raw(
                        clap::error::ErrorKind::InvalidValue,
                        "empty HDL plusarg",
                    ));
                }
                plusargs.push(arg.to_owned());
            } else {
                files.push((i, Input::Source(path)));
            }
        }
        files.extend(
            matches
                .indices_of("lists")
                .into_iter()
                .flatten()
                .zip(raw.lists)
                .map(|(i, path)| (i, Input::List(path))),
        );
        files.sort_by_key(|(i, _)| *i);
        if files.is_empty() {
            return Err(Error::raw(
                clap::error::ErrorKind::MissingRequiredArgument,
                "hdl run requires a source or --file-list",
            ));
        }
        Ok(Self {
            files: files.into_iter().map(|(_, f)| f).collect(),
            plusargs,
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl Args for Inputs {
    fn augment_args(command: Command) -> Command {
        RawInputs::augment_args(command)
    }
    fn augment_args_for_update(command: Command) -> Command {
        RawInputs::augment_args_for_update(command)
    }
}
