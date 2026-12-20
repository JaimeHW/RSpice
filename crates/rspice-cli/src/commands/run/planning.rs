//! Admission for complete outer variants, corners, and canonical run axes.
use super::*;

pub(super) enum PreparedDeck {
    Single(Box<Netlist>),
    Corners(Vec<corners::PreparedCorner>),
}

/// A prepared deck whose every concrete run passed the preflight, carrying
/// what that preflight established so execution does not establish it again.
pub(super) enum PreflightedDeck {
    Single(Box<Netlist>, DeckPreflight),
    Corners(Vec<corners::PreflightedCorner>),
}

impl PreparedDeck {
    pub fn prepare(source: &str, args: &RunArgs, config: &Config) -> Result<Self, CliError> {
        crate::commands::preflight::source(source, &args.input)?;
        if args.corners.is_some() {
            Ok(Self::Corners(corners::prepare(source, args, config)?))
        } else {
            Ok(Self::Single(Box::new(load_netlist_from_source(
                source, args, config,
            )?)))
        }
    }

    pub fn preflight(
        self,
        args: &RunArgs,
        config: &Config,
        multi_run: bool,
        run_label: Option<&str>,
        mut inventory: Option<&mut receipt::Collector>,
    ) -> Result<PreflightedDeck, CliError> {
        let mut check = |netlist: &Netlist, args: &RunArgs, label: Option<&str>| {
            if multi_run
                && netlist
                    .options
                    .add_resistors
                    .as_ref()
                    .is_some_and(|policy| !policy.is_empty())
            {
                return Err(CliError::InvalidArgument {
                    message: ".PREPROCESS ADDRESISTORS is ambiguous in a multi-run .ALTER/.DATA/corner deck".into(),
                    suggestion: Some("run each expanded deck separately".into()),
                });
            }
            super::bias_files::check_destinations(netlist, args)?;
            super::wave_files::check_destinations(netlist, args)?;
            preflight_deck(netlist, args, config, label, inventory.as_deref_mut())
        };
        match self {
            Self::Single(netlist) => {
                let preflight = check(&netlist, args, run_label)?;
                Ok(PreflightedDeck::Single(netlist, preflight))
            }
            Self::Corners(corners) => corners
                .into_iter()
                .map(|corner| {
                    let preflight = check(&corner.netlist, &corner.args, run_label)?;
                    Ok(corners::PreflightedCorner { corner, preflight })
                })
                .collect::<Result<_, _>>()
                .map(PreflightedDeck::Corners),
        }
    }
}

impl PreflightedDeck {
    /// The number of concrete runs this deck executes.
    pub fn runs(&self) -> usize {
        match self {
            Self::Single(_, preflight) => preflight.runs(),
            Self::Corners(corners) => corners.iter().fold(0usize, |count, corner| {
                count.saturating_add(corner.preflight.runs())
            }),
        }
    }

    pub fn run(
        &self,
        args: &RunArgs,
        config: &Config,
        verbose: bool,
        quiet: bool,
        label: Option<&str>,
    ) -> Result<DeckOutcome, CliError> {
        match self {
            Self::Corners(corners) => corners::run(corners, args, config, quiet, label),
            Self::Single(netlist, preflight) => {
                args.warnings.netlist(netlist, quiet);
                validate_pss_flag_conflict(netlist, args)?;
                validate_step_frontend_compatibility(netlist, args)?;
                let derived = materialize_addresistors_artifact(
                    netlist,
                    &args.input,
                    crate::commands::is_stdin(&args.input),
                    args.timeout,
                )?;
                let mut outcome =
                    run_deck(netlist, preflight, args, config, verbose, quiet, label)?;
                if let Some(path) = derived {
                    outcome.outputs.push(path);
                }
                Ok(outcome)
            }
        }
    }
}
