//! One input-resolution contract for run, check and info.

use crate::cli::{CliError, Config, NetlistOptions};
use rspice_core::netlist::{NetlistParseOptions, ParseWithAbortError};
use rspice_core::{Netlist, ResourceLimits};
use std::path::{Path, PathBuf};

/// HDL roots shared by compile-va and deck commands. Resolve -I at the
/// command's working directory, ahead of config-file-relative roots.
pub(crate) fn hdl_include_paths(
    flags: &[PathBuf],
    config: &Config,
) -> Result<Vec<PathBuf>, CliError> {
    flags
        .iter()
        .chain(&config.paths.veriloga_includes)
        .map(|path| {
            std::path::absolute(path).map_err(|source| CliError::InputReadError {
                path: path.clone(),
                source,
            })
        })
        .collect()
}

pub(crate) fn parse_options(
    args: &NetlistOptions,
    limits: ResourceLimits,
    retain_control_script: bool,
) -> NetlistParseOptions {
    let mut options = NetlistParseOptions {
        resource_limits: limits,
        retain_control_script,
        ..Default::default()
    };
    if let Some(mode) = args.redefined_params {
        (
            options.parameter_redefinition_policy,
            options.parameter_redefinition_diagnostic_policy,
        ) = mode.parse_policies();
    }
    if let Some(dialect) = args.spice_dialect {
        options.expression_dialect = dialect.expression_dialect();
        options.spice_dialect = Some(dialect.simulation_dialect());
        options.spice_profile = Some(dialect.input_profile());
    }
    options
}

pub(crate) fn map_error(error: ParseWithAbortError, path: &Path, timeout: Option<f64>) -> CliError {
    match error {
        ParseWithAbortError::Parse(rspice_core::netlist::ParseError::Io(source)) => {
            if source.kind() == std::io::ErrorKind::NotFound {
                CliError::InputNotFound {
                    path: path.to_path_buf(),
                    source,
                }
            } else {
                CliError::InputReadError {
                    path: path.to_path_buf(),
                    source,
                }
            }
        }
        ParseWithAbortError::Aborted => super::run::cancellation_cli_error(timeout),
        ParseWithAbortError::Parse(error) => super::map_parse_error(error),
    }
}

pub(crate) fn parse_source(
    source: &str,
    path: &Path,
    args: &NetlistOptions,
    config: &Config,
    mut options: NetlistParseOptions,
    timeout: Option<f64>,
    temperature_celsius: Option<f64>,
) -> Result<Netlist, CliError> {
    options.explicit_search_paths_only = config.isolated;
    let mut paths = args.includes.clone();
    paths.extend(config.paths.include_paths.iter().cloned());
    paths.extend(config.paths.library_paths.iter().cloned());
    let mut overrides = args
        .defines
        .iter()
        .map(|definition| parse_define(definition))
        .collect::<Result<Vec<_>, _>>()?;
    overrides.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    if let Some(pair) = overrides.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(CliError::InvalidArgument {
            message: format!("--define specifies '{}' more than once", pair[0].0),
            suggestion: Some("supply one value per parameter".into()),
        });
    }
    // Fold conditionals, models and source values at the same temperature
    // that the run engine will use, including on later parameter replays.
    if config.temperature_supplied {
        options.default_temperature = Some(rspice_core::netlist::DefaultTemperature::from_celsius(
            config.simulation.temperature,
        )?);
    }
    if let Some(temp) = temperature_celsius {
        overrides.retain(|(name, _)| !name.eq_ignore_ascii_case("TEMP"));
        overrides.push(("TEMP".to_owned(), temp));
    }
    let mut netlist = Netlist::parse_with_root_parameter_overrides_and_abort(
        source,
        path,
        &paths,
        options,
        &overrides,
        &crate::abort::ProcessAbort,
    )
    .map_err(|error| map_error(error, path, timeout))?;
    if !netlist.veriloga_includes.is_empty() {
        netlist.set_veriloga_include_paths(hdl_include_paths(&args.includes, config)?);
    }
    Ok(netlist)
}

fn parse_define(definition: &str) -> Result<(String, f64), CliError> {
    let invalid = |message| CliError::InvalidArgument {
        message,
        suggestion: Some("use -D NAME=VALUE, e.g. -D RLOAD=4.7k".to_string()),
    };
    let (name, value) = definition
        .split_once('=')
        .ok_or_else(|| invalid(format!("malformed --define '{definition}'")))?;
    let name = name.trim();
    if name.is_empty() {
        return Err(invalid(format!(
            "missing parameter name in --define '{definition}'"
        )));
    }
    let value = crate::cli::spice_value(value.trim())
        .map_err(|error| invalid(format!("invalid value in --define '{definition}': {error}")))?;
    Ok((name.to_ascii_uppercase(), value))
}
