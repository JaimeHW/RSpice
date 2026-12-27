//! Turning command-line arguments and a deck source into something runnable.
//!
//! Everything here happens before any solver work: reading and preprocessing
//! the source, refusing a command line that contradicts the deck, refusing an
//! argument that is not a number the analysis can use, resolving the
//! simulation configuration, and computing the physical-analysis signature a
//! run axis must preserve at every coordinate.

// This module was split out of `run.rs` and still works against the run
// command's own context, errors, and helpers, so it takes the parent's
// imports rather than restating them.
use super::axis::preflight_step_coordinates;
use super::naming::analysis_output_tag;
use super::*;

pub(super) fn parse_options_for_run(
    args: &RunArgs,
    resource_limits: rspice_core::ResourceLimits,
) -> rspice_core::netlist::NetlistParseOptions {
    // A run reads only the model cards its deck names; `check` still reads
    // every card it validates.
    rspice_core::netlist::NetlistParseOptions {
        skip_unreferenced_models: true,
        ..crate::commands::input::parse_options(
            &args.netlist_options,
            resource_limits,
            requested_mode_name(args).is_none(),
        )
    }
}

/// `--pss-freq` and an authored `.PSS` both name a periodic steady state.
/// Executing one and dropping the other would silently discard what the deck
/// or the command line asked for.
pub(super) fn validate_pss_flag_conflict(
    netlist: &Netlist,
    args: &RunArgs,
) -> Result<(), CliError> {
    if args.pss_freq.is_none() {
        return Ok(());
    }
    if !netlist
        .analyses
        .iter()
        .any(|analysis| matches!(analysis, AnalysisCommand::Pss(_)))
    {
        return Ok(());
    }
    Err(CliError::InvalidArgument {
        message: "--pss-freq cannot be combined with an authored .PSS card".to_string(),
        suggestion: Some(
            "drop --pss-freq and author the whole periodic steady state on the .PSS card"
                .to_string(),
        ),
    })
}

pub(super) fn materialize_addresistors_artifact(
    netlist: &Netlist,
    input: &std::path::Path,
    from_stdin: bool,
    timeout_seconds: Option<f64>,
) -> Result<Option<PathBuf>, CliError> {
    if netlist
        .options
        .add_resistors
        .as_ref()
        .is_none_or(|policy| policy.is_empty())
    {
        return Ok(None);
    }
    if from_stdin {
        return Err(CliError::InvalidArgument {
            message: ".PREPROCESS ADDRESISTORS requires a file-backed input; stdin has no unambiguous sibling artifact path"
                .to_string(),
            suggestion: Some(
                "save the deck to a file and run `rspice run <file>` to create <file>_xyce.cir"
                    .to_string(),
            ),
        });
    }

    let materialized = netlist
        .materialize_xyce_add_resistors_with_abort(&crate::abort::ProcessAbort)
        .map_err(|source| {
            if matches!(
                source,
                rspice_core::netlist::XyceAddResistorsMaterializationError::Aborted
            ) {
                match crate::abort::reason() {
                    Some(crate::abort::AbortReason::Interrupt) => return CliError::Interrupted,
                    Some(crate::abort::AbortReason::Timeout) => {
                        return CliError::TimedOut {
                            seconds: timeout_seconds.unwrap_or(0.0),
                        };
                    }
                    None => {}
                }
            }
            CliError::AddResistorsMaterialization { source }
        })?;
    let path = xyce_addresistors_artifact_path(input);
    publish::artifact(&path, |writer| {
        writer.write_all(materialized.derived_source.as_bytes())
    })
    .map_err(|source| CliError::AddResistorsArtifactIo {
        path: path.clone(),
        source,
    })?;
    Ok(Some(path))
}

pub(super) fn validate_run_numeric_args(args: &RunArgs) -> Result<(), CliError> {
    if matches!(args.maxiter, Some(0)) {
        return Err(invalid_run_arg(
            "--maxiter",
            "must be at least 1",
            "e.g. --maxiter 100",
        ));
    }

    require_celsius_arg("--temp", args.temp)?;
    require_positive_arg("--timeout", args.timeout)?;
    require_positive_arg("--tran-stop", args.tran_stop)?;
    require_positive_arg("--compress-tol", args.compress_tol)?;
    require_positive_arg("--abstol", args.abstol)?;
    require_positive_arg("--reltol", args.reltol)?;
    require_positive_arg("--residual-reltol", args.residual_reltol)?;
    require_positive_arg("--min-step", args.min_step)?;
    require_positive_arg("--max-step", args.max_step)?;
    if let (Some(min_step), Some(max_step)) = (args.min_step, args.max_step)
        && min_step > max_step
    {
        return Err(invalid_run_arg(
            "--min-step/--max-step",
            &format!("must satisfy --min-step <= --max-step, got {min_step} > {max_step}"),
            "set --min-step less than or equal to --max-step",
        ));
    }
    require_positive_arg("--trtol", args.trtol)?;
    require_non_negative_arg("--gmin", args.gmin)?;
    require_positive_arg("--voltage-abstol", args.voltage_abstol)?;
    require_positive_arg("--current-abstol", args.current_abstol)?;
    require_positive_arg("--charge-abstol", args.charge_abstol)?;
    require_positive_arg("--event-flux-abstol", args.event_flux_abstol)?;
    require_non_negative_arg("--mc-spread", args.mc_spread)?;

    Ok(())
}

fn require_positive_arg(name: &str, value: Option<f64>) -> Result<(), CliError> {
    if let Some(value) = value
        && (!value.is_finite() || value <= 0.0)
    {
        return Err(invalid_run_arg(
            name,
            &format!("must be a positive finite number, got {value}"),
            "use a positive SPICE value",
        ));
    }
    Ok(())
}

fn require_non_negative_arg(name: &str, value: Option<f64>) -> Result<(), CliError> {
    if let Some(value) = value
        && (!value.is_finite() || value < 0.0)
    {
        return Err(invalid_run_arg(
            name,
            &format!("must be a finite non-negative number, got {value}"),
            "use 0 or a positive SPICE value",
        ));
    }
    Ok(())
}

fn require_celsius_arg(name: &str, value: Option<f64>) -> Result<(), CliError> {
    if let Some(value) = value
        && (!value.is_finite() || value <= -273.15)
    {
        return Err(invalid_run_arg(
            name,
            &format!("must be finite and above absolute zero, got {value} C"),
            "use a Celsius value greater than -273.15",
        ));
    }
    Ok(())
}

fn invalid_run_arg(name: &str, message: &str, suggestion: &str) -> CliError {
    CliError::InvalidArgument {
        message: format!("{name} {message}"),
        suggestion: Some(suggestion.to_string()),
    }
}

/// Whether one authored card post-processes an already completed transient
/// instead of driving the solver itself.
pub(crate) const fn is_transient_post_process(analysis: &AnalysisCommand) -> bool {
    matches!(analysis, AnalysisCommand::Four { .. })
}

/// Authored cards in execution order: every physical analysis first, then the
/// transient post-processors.
///
/// A `.FOUR` card is source-order independent in SPICE decks, so it must
/// consume the deck's final authored transient even when the card precedes
/// `.TRAN`. This is the one place that ordering is decided; every executor
/// walks the deck through it.
pub(crate) fn analyses_in_execution_order(
    netlist: &Netlist,
) -> impl Iterator<Item = &AnalysisCommand> {
    netlist
        .analyses
        .iter()
        .filter(|analysis| !is_transient_post_process(analysis))
        .chain(
            netlist
                .analyses
                .iter()
                .filter(|analysis| is_transient_post_process(analysis)),
        )
}

/// Signature symbol of one authored card under a run axis.
///
/// A run axis contributes nothing: it decorates the deck rather than naming a
/// child analysis. `.FOUR` does contribute even though `DeckPlan` mints no
/// planned slot for it and it owns no physical output namespace, because a
/// conditional that adds or drops a Fourier card changes what a coordinate
/// publishes; it is marked as a post-process entry so it cannot be mistaken
/// for a planned physical analysis.
fn step_analysis_signature_kind(analysis: &AnalysisCommand) -> Option<&'static str> {
    match analysis {
        AnalysisCommand::Four { .. } => Some(POST_PROCESS_FOURIER_SIGNATURE),
        other => analysis_output_tag(other),
    }
}

/// Signature symbol of a `.FOUR` card. It is deliberately not an output tag:
/// `.FOUR` publishes under the post-process instance identity of the transient
/// it consumes, never under a physical analysis namespace.
const POST_PROCESS_FOURIER_SIGNATURE: &str = "post-process:four";

fn step_commands(netlist: &Netlist) -> Vec<rspice_core::netlist::StepCommand> {
    netlist
        .analyses
        .iter()
        .filter_map(|analysis| match analysis {
            AnalysisCommand::Step(step) => Some(step.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn step_analysis_signature(netlist: &Netlist) -> Vec<&'static str> {
    netlist
        .analyses
        .iter()
        .filter_map(step_analysis_signature_kind)
        .collect()
}

/// Seed-only overrides apply to authored studies, but must never be ignored
/// because a control script or an explicit analysis mode replaces those cards.
pub(super) fn validate_seed_usage(netlist: &Netlist, args: &RunArgs) -> Result<(), CliError> {
    if args.seed.is_none() || args.monte_carlo.is_some() {
        return Ok(());
    }
    let runs_authored_monte_carlo = requested_mode_name(args)
        .is_none_or(|mode| mode == "--corners")
        && netlist.control_script.is_none()
        && netlist
            .analyses
            .iter()
            .any(|analysis| matches!(analysis, AnalysisCommand::MonteCarlo(_)));
    if runs_authored_monte_carlo {
        return Ok(());
    }
    Err(CliError::InvalidArgument {
        message: "--seed requires an executed Monte Carlo analysis in every run".into(),
        suggestion: Some(
            "use --monte-carlo N or an authored .MC card without an overriding analysis mode or control script, or remove --seed".into(),
        ),
    })
}

pub(super) fn validate_step_frontend_compatibility(
    netlist: &Netlist,
    args: &RunArgs,
) -> Result<(), CliError> {
    validate_seed_usage(netlist, args)?;
    let transient_option =
        args.checkpoint.is_some() || args.resume.is_some() || args.tran_stop.is_some();
    let runs_authored_transient = netlist
        .analyses
        .iter()
        .any(|analysis| matches!(analysis, AnalysisCommand::Tran { .. }))
        && requested_mode_name(args).is_none_or(|mode| mode == "--corners");
    if transient_option && !runs_authored_transient && netlist.control_script.is_none() {
        return Err(CliError::InvalidArgument {
            message: "--checkpoint, --resume and --tran-stop require an executed .TRAN analysis".into(),
            suggestion: Some("add a .TRAN card and remove overriding analysis modes, or remove the transient options".into()),
        });
    }
    let steps = step_commands(netlist);
    let has_temperature_axis = netlist
        .analyses
        .iter()
        .any(|analysis| matches!(analysis, AnalysisCommand::Temp { .. }))
        || steps
            .iter()
            .any(|step| step.target == rspice_core::netlist::StepTarget::Temp);
    if has_temperature_axis && args.temp.is_some() {
        return Err(CliError::InvalidArgument {
            message: "--temp conflicts with an authored .TEMP or .STEP TEMP axis".into(),
            suggestion: Some("remove --temp to execute the authored temperatures, or remove the temperature axis to use one override".into()),
        });
    }
    if steps.is_empty() && !has_temperature_axis {
        return Ok(());
    }
    if let Some(mode) = requested_mode_name(args) {
        return Err(CliError::InvalidArgument {
            message: format!("{mode} cannot be combined with authored .STEP/.TEMP run axes"),
            suggestion: Some(
                "encode the desired supported physical child analysis in the deck".to_string(),
            ),
        });
    }
    if netlist
        .options
        .add_resistors
        .as_ref()
        .is_some_and(|policy| !policy.is_empty())
    {
        return Err(CliError::InvalidArgument {
            message: ".PREPROCESS ADDRESISTORS cannot emit one canonical artifact for a .STEP deck"
                .to_string(),
            suggestion: Some(
                "materialize each coordinate separately when generating ADDRESISTORS artifacts"
                    .to_string(),
            ),
        });
    }

    for step in &steps {
        shared::validate_step_sweep(&step.sweep)?;
    }
    let signature = step_analysis_signature(netlist);
    if (args.checkpoint.is_some() || args.resume.is_some())
        && !signature.contains(&"tran")
        && netlist.control_script.is_none()
    {
        return Err(CliError::InvalidArgument {
            message: ".STEP --checkpoint/--resume requires an authored .TRAN child analysis"
                .to_string(),
            suggestion: Some(
                "add at least one .TRAN card or remove the transient checkpoint option".to_string(),
            ),
        });
    }
    Ok(())
}

/// What the preflight of one outer variant established before any solve: how
/// many concrete runs it executes and the contract of each axis coordinate.
pub(super) struct DeckPreflight {
    runs: usize,
    coordinates: Vec<super::axis::StepCoordinateContract>,
}

impl DeckPreflight {
    /// The number of concrete Cartesian coordinates this variant executes.
    pub(super) const fn runs(&self) -> usize {
        self.runs
    }

    /// Each axis coordinate's contract, in canonical order; empty for a deck
    /// without axes.
    pub(super) fn coordinates(&self) -> &[super::axis::StepCoordinateContract] {
        &self.coordinates
    }
}

/// Reserve the same qualified result names that the run context will use,
/// before a parallel worker or an earlier analysis can publish a sibling.
pub(super) fn reserve_outputs(
    netlist: &Netlist,
    args: &RunArgs,
    output: Option<&std::path::Path>,
    label: Option<&str>,
    coordinate: bool,
    analyses: impl Iterator<Item = AnalysisInstanceId>,
) -> Result<(), CliError> {
    let Some(base) = output else { return Ok(()) };
    let Some(registry) = publish::destinations::current() else {
        return Ok(());
    };
    let qualified = label.map(|label| tag_output_path(base, &sanitize_run_tag(label)));
    let base = qualified.as_deref().unwrap_or(base);
    let multi = coordinate || netlist.analyses.len() > 1 || !netlist.fft_analyses.is_empty();
    if !multi && (label.is_some() || args.selected_corner.is_some() || args.summary.is_some()) {
        registry.reserve(base, publish::destinations::Role::RESULT)?;
    }
    for id in analyses {
        let tagged = multi.then(|| tag_output_path(base, &id.tag()));
        if let Some(path) = tagged.as_deref() {
            registry.reserve(path, publish::destinations::Role::RESULT)?;
        }
        if id.kind() == rspice_core::execution::AnalysisKind::Tran {
            super::stored_transient::reserve_store(
                tagged.as_deref().unwrap_or(base),
                !args.no_store,
            )?;
        }
    }
    Ok(())
}

/// Preflight one already-expanded `.ALTER`/textual-`.DATA` variant without
/// solving it or publishing output.
pub(super) fn preflight_deck(
    netlist: &Netlist,
    args: &RunArgs,
    config: &Config,
    run_label: Option<&str>,
    mut inventory: Option<&mut receipt::Collector>,
) -> Result<DeckPreflight, CliError> {
    validate_step_frontend_compatibility(netlist, args)?;
    if let Some(collector) = inventory.as_deref_mut() {
        collector.sources(netlist, args)?;
    }

    let resource_limits = config.resources.limits();
    let canonical_plan =
        DeckPlan::from_netlist_with_abort(netlist, &resource_limits, &crate::abort::ProcessAbort)
            .map_err(|error| map_deck_plan_error(error, args))?;
    if args.mc_checkpoint.is_some() && !canonical_plan.axes().is_empty() {
        return Err(super::mc_batch::unsupported());
    }
    if stdout_table(args)
        && (!canonical_plan.axes().is_empty()
            || netlist.analyses.len() > 1
            || !netlist.fft_analyses.is_empty()
            || netlist.control_script.is_some()
            || run_label.is_some())
    {
        return Err(stream_error(
            "-o - requires one stdout table without run axes, post-processing files or a control script",
        ));
    }
    let output = resolve_output_path(args.output.clone(), config)?.filter(|_| !stdout_table(args));
    if canonical_plan.axes().is_empty() {
        reserve_outputs(
            netlist,
            args,
            output.as_deref(),
            run_label,
            false,
            canonical_plan
                .analyses()
                .iter()
                .map(|analysis| analysis.id()),
        )?;
        super::restart::protect_planned_inputs(
            netlist,
            args,
            run_label,
            false,
            canonical_plan
                .analyses()
                .iter()
                .map(|analysis| analysis.id())
                .filter(|id| id.kind() == rspice_core::execution::AnalysisKind::Tran),
            resource_limits,
        )?;
        if requested_mode_name(args).is_none() {
            crate::commands::preflight::netlist(
                netlist,
                &args.input,
                resource_limits,
                args.tran_stop,
            )?;
        }
        if let Some(collector) = inventory {
            collector.capture(
                netlist,
                args,
                config,
                run_label,
                None,
                canonical_plan
                    .analyses()
                    .iter()
                    .map(|analysis| analysis.id()),
            )?;
        }
        return Ok(DeckPreflight {
            runs: 1,
            coordinates: Vec::new(),
        });
    }

    if let Some(base) = output.as_deref()
        && let Some(registry) = publish::destinations::current()
    {
        if let Some(manifest) = axis_set_manifest_path(args, config, run_label)? {
            registry.reserve(&manifest, publish::destinations::Role::RESULT)?;
        }
        let tagged = run_label.map(|name| tag_output_path(base, &sanitize_run_tag(name)));
        if canonical_plan.axes().len() == 1
            && step_analysis_signature(netlist).is_empty()
            && netlist.control_script.is_none()
        {
            // Implicit OP can publish one table after all solved schemas agree.
            registry.reserve(
                tagged.as_deref().unwrap_or(base),
                publish::destinations::Role::RESULT,
            )?;
        }
        registry.reserve(
            &conditional_step_schema_path(tagged.as_deref().unwrap_or(base)),
            publish::destinations::Role::RESULT,
        )?;
    }
    let base_signature = step_analysis_signature(netlist);
    let engine = build_engine(args, config, netlist)?;
    let materializer = engine
        .prepare_deck_plan_materializer_with_abort(
            netlist,
            &canonical_plan,
            &crate::abort::ProcessAbort,
        )
        .map_err(|error| map_materialized_run_error(error, args, "Step planning preflight"))?;
    let coordinates = preflight_step_coordinates(
        &engine,
        &materializer,
        &base_signature,
        config,
        args,
        run_label,
        output.as_deref(),
        inventory,
    )?;
    Ok(DeckPreflight {
        runs: materializer.len(),
        coordinates,
    })
}

pub(super) fn load_netlist_from_source(
    source: &str,
    args: &RunArgs,
    config: &Config,
) -> Result<Netlist, CliError> {
    let parse_options = parse_options_for_run(args, config.resources.limits());
    let mut netlist = crate::commands::input::parse_source(
        source,
        &args.input,
        &args.netlist_options,
        config,
        parse_options,
        args.timeout,
        args.temp,
    )?;
    netlist.require_supported_analyses()?;
    if args.mc_checkpoint.is_some() {
        super::mc_batch::check_deck(&netlist)?;
    }
    if args.campaign.is_some() {
        super::campaign::check_deck(&netlist)?;
    }
    super::sources::protect(
        &netlist,
        &build_engine(args, config, &netlist)?,
        args.timeout,
    )?;

    // --save replaces the deck's output selection outright: the caller is
    // asking for exactly these signals. Applied after any -D re-parse so the
    // override always wins.
    if !args.saves.is_empty() {
        let mut saves = rspice_core::netlist::SaveSet::default();
        let mut override_requests = Vec::with_capacity(args.saves.len());
        for (index, spec) in args.saves.iter().enumerate() {
            // The netlist parser falls back to a bare vector name for
            // anything unrecognized; a spec with parentheses that didn't
            // parse as V(...)/I(...) is a typo, not a vector name.
            let parsed = rspice_core::netlist::parse_save_probe(spec).ok_or_else(|| {
                CliError::InvalidArgument {
                    message: format!("invalid --save probe '{spec}'"),
                    suggestion: Some(
                        "use forms like V(out), V(a,b), I(v1), @m1[id], or all".to_string(),
                    ),
                }
            })?;
            let malformed = match &parsed {
                rspice_core::netlist::SaveSignal::Raw(_) => {
                    spec.contains('(') || spec.contains(')')
                }
                _ => false,
            };
            if malformed {
                return Err(CliError::InvalidArgument {
                    message: format!("invalid --save probe '{spec}'"),
                    suggestion: Some(
                        "use forms like V(out), V(a,b), I(v1), @m1[id], or all".to_string(),
                    ),
                });
            }
            saves.signals.push(parsed);
            override_requests.push(rspice_core::netlist::OutputRequest::from_save_override(
                rspice_core::netlist::NetlistSourceLocation::in_file(
                    "<command line --save>",
                    index + 1,
                ),
                spec,
            ));
        }
        netlist.override_output_selection(saves, override_requests);
    }

    rspice_core::netlist::validate_output_symbols_with_abort(&netlist, &crate::abort::ProcessAbort)
        .map_err(|error| map_cancellable_parse_error(error, args.timeout))?;

    // A waveform database (a rawfile, an HDF5 file or a typed document)
    // keeps every vector unless `.SAVE`/`.PROBE` narrow it; the
    // `.PRINT`/`.PLOT` columns choose what a table prints.
    if args.saves.is_empty() && args.output.is_some() {
        let format = match args.format {
            Some(format) => format,
            None => parse_format_name(&config.output.format)?,
        };
        if matches!(
            format,
            OutputFormat::Raw | OutputFormat::RawAscii | OutputFormat::Hdf5 | OutputFormat::Json
        ) {
            crate::commands::run_signals::release_print_selection(&mut netlist);
        }
    }

    Ok(netlist)
}

/// Parse a config `output.format` name.
pub(super) fn parse_format_name(name: &str) -> Result<OutputFormat, CliError> {
    use clap::ValueEnum;
    OutputFormat::from_str(name, true).map_err(|_| CliError::ConfigError {
        message: format!(
            "invalid output.format '{}'; expected one of: raw, ascii, csv, json, tsv, hdf5, vcd",
            name
        ),
    })
}

/// Keep CLI overrides above any options re-evaluated by a sweep.
pub(super) fn build_engine(
    args: &RunArgs,
    config: &Config,
    netlist: &Netlist,
) -> Result<Engine, CliError> {
    let (base, overrides) = sim_config_layers(args, config);
    Ok(Engine::try_new_for_netlist(base, netlist, overrides)?)
}

pub(super) fn build_observed_engine(
    args: &RunArgs,
    config: &Config,
    netlist: &Netlist,
    quiet: bool,
) -> Result<(Engine, std::sync::Arc<crate::console::HdlConsole>), CliError> {
    // Only the engine executing this coordinate owns this sink. Compiler
    // and solver workers inherit the same Arc through the core config.
    let console = std::sync::Arc::new(crate::console::HdlConsole::new(
        args.hdl_output.clone(),
        stdout_payload(args),
    ));
    let (mut base, overrides) = sim_config_layers(args, config);
    base.hdl.output = Some(console.clone());
    let compiler = args.warnings.clone();
    let converters = args.warnings.clone();
    let engine = Engine::try_new_for_netlist(base, netlist, overrides)?
        .with_compiler_diagnostic_handler(move |diagnostic| compiler.compiler(diagnostic, quiet))
        .with_converter_observer(move |records, groups| {
            crate::commands::warnings::converter_warnings(records, groups, |code, message| {
                converters.warn(code, message, quiet)
            });
        });
    Ok((engine, console))
}

pub(super) fn build_sim_config(
    args: &RunArgs,
    config: &Config,
    netlist: &Netlist,
) -> SimulationConfig {
    let (base, overrides) = sim_config_layers(args, config);
    resolve_simulation_config(&base, Some(&netlist.options), &overrides)
}

fn sim_config_layers(
    args: &RunArgs,
    config: &Config,
) -> (SimulationConfig, SimulationConfigOverrides) {
    let mut base = config.core_simulation_config();
    if let Some(selection) = args.solver_policy {
        base = base.with_numerical_policy(selection.policy());
    }
    // CLI plusargs precede the deck's. Explicit timing settings are applied
    // after the deck, even when the caller requests the built-in value.
    base.hdl = rspice_core::config::HdlRunConfig {
        plusargs: args.plusargs.clone(),
        deck_directory: (!crate::commands::is_stdin(&args.input))
            .then(|| args.input.parent().map(std::path::Path::to_path_buf))
            .flatten(),
        run_directory: args.hdl_run_dir.clone(),
        unrestricted_io: args.hdl_unrestricted_io,
        run_files: args.hdl_run_files.clone(),
        foreign_event_tick: match args.hdl_event_rounding {
            Some(crate::cli::EventRoundingArg::Floor) => {
                rspice_core::config::ForeignEventTick::Floor
            }
            Some(crate::cli::EventRoundingArg::Nearest) => {
                rspice_core::config::ForeignEventTick::Nearest
            }
            None => base.hdl.foreign_event_tick,
        },
        ..base.hdl
    };
    base.phase_timings = args
        .phase_timings
        .as_deref()
        .map(crate::timings::RunTimings::engine);

    // Configured presets belong to the base layer. Only an explicit CLI
    // selection may replace convergence controls authored in the deck.
    let convergence_preset = args
        .convergence
        .as_deref()
        .and_then(ConvergencePreset::from_mode_name);

    let integration_method = args.integration_method.as_deref().map(|method| {
        use rspice_core::numerics::integration::IntegrationMethod;
        match method {
            "euler" => IntegrationMethod::BackwardEuler,
            "trap" => IntegrationMethod::Trapezoidal,
            "gear" => IntegrationMethod::Gear2,
            _ => IntegrationMethod::TrapGear,
        }
    });

    let overrides = SimulationConfigOverrides {
        hdl_delay_select: args
            .hdl_delay_select
            .map(crate::cli::HdlDelaySelectArg::core),
        hdl_path_delays: args.hdl_path_delays,
        hdl_timing_checks: args.hdl_timing_checks,
        temperature_kelvin: args.temp.map(|temp_c| temp_c + 273.15),
        max_iterations: args.maxiter,
        min_timestep: args.min_step,
        max_timestep: args.max_step,
        integration_method,
        transient_trtol: args.trtol,
        transient_event_flux_abstol: args.event_flux_abstol,
        transient_lte_reltol: None,
        transient_lte_abstol: None,
        transient_timeint_max_timestep: None,
        transient_use_device_max_timestep: None,
        transient_error_control: None,
        transient_min_steps_between_breakpoints: None,
        transient_timeint_nlmin: None,
        transient_timeint_nlmax: None,
        transient_timeint_min_order: None,
        transient_timeint_max_order: None,
        transient_timesteps_reversal: None,
        transient_nonlinear_reltol: None,
        transient_nonlinear_abstol: None,
        transient_nonlinear_deltaxtol: None,
        transient_nonlinear_rhstol: None,
        transient_nonlinear_max_iterations: None,
        transient_nonlinear_nox: None,
        transient_enforce_device_convergence: None,
        transient_lte_reference: None,
        transient_new_bp_stepping: None,
        ramptime: None,
        convergence_preset,
        reltol: args.reltol,
        abstol: args.abstol,
        voltage_abstol: args.voltage_abstol,
        current_abstol: args.current_abstol,
        charge_abstol: args.charge_abstol,
        residual_reltol: args.residual_reltol,
        gmin_initial: args.gmin,
        device_voltage_limiting: None,
        digital_delay_type: None,
        spice_dialect: args
            .netlist_options
            .spice_dialect
            .map(crate::cli::SpiceDialectArg::simulation_dialect),
        jfet_level2_model: None,
    };

    (base, overrides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use clap::Parser;
    use rspice_core::config::DampingStrategy;

    fn run_args(extra: &[&str]) -> RunArgs {
        let cli = Cli::try_parse_from(
            ["rspice", "run", "policy.cir"]
                .into_iter()
                .chain(extra.iter().copied()),
        )
        .expect("valid run arguments");
        let Commands::Run(args) = cli.command else {
            panic!("expected run command");
        };
        args
    }

    #[test]
    fn run_solver_policy_and_source_profile_are_orthogonal() {
        use rspice_core::config::NumericalPolicy;
        let config = Config::default();
        for dialect in ["rspice", "ngspice", "xyce", "ltspice", "qspice"] {
            for (name, policy) in [
                ("rspice", NumericalPolicy::NATIVE),
                ("ngspice", NumericalPolicy::NGSPICE),
                ("xyce", NumericalPolicy::XYCE),
            ] {
                let args = run_args(&["--spice-dialect", dialect, "--solver-policy", name]);
                let netlist = load_netlist_from_source(
                    "policy\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n",
                    &args,
                    &config,
                )
                .unwrap();
                let effective = build_sim_config(&args, &config, &netlist);
                assert_eq!(effective.resolved_numerical_policy(), policy);
                assert_eq!(
                    netlist.ast_overlay().input_profile,
                    args.netlist_options.spice_dialect.unwrap().input_profile(),
                );
            }
        }
    }

    #[test]
    fn run_temperature_precedes_folding_source_expressions() {
        let args = run_args(&["--temp", "40"]);
        let config = Config::default();
        let netlist = load_netlist_from_source(
            "ambient\n.options temp=10\nV1 in 0 {temper}\nB2 out 0 V=temper\n\
             R1 in 0 1k\nR2 out 0 1k\n.op\n.end\n",
            &args,
            &config,
        )
        .unwrap();
        let op = build_engine(&args, &config, &netlist)
            .unwrap()
            .run_dc_op_with_abort(&netlist, &rspice_core::NoAbort)
            .unwrap();
        for node in ["in", "out"] {
            assert!((op.try_voltage_named(node).unwrap() - 40.).abs() < 1e-10);
        }
    }

    #[test]
    fn dc_parameter_points_resolve_deck_options_below_explicit_arguments() {
        for (args, fixed_temperature) in [
            (run_args(&[]), None),
            (run_args(&["--temp", "28"]), Some(28.)),
        ] {
            let config = Config::default();
            let deck = load_netlist_from_source(
                "Point options\n.param p=0.1\n.options temp={27+10*p} rshunt={1000*p}\n\
                 V1 in 0 1\nR1 in out 1k tc=0.01\nR2 out 0 1k\n.dc p 1 3 1\n.end",
                &args,
                &config,
            )
            .unwrap();
            let engine = build_engine(&args, &config, &deck).unwrap();
            let result = engine
                .run_dc_analysis_with_abort(
                    &deck,
                    "p",
                    &rspice_core::netlist::DcSweepSpec::linear(1., 3., 1.),
                    None,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            assert_eq!(result.points.len(), 3);
            for point in result.points {
                let p = point.sweep_value;
                let temp = fixed_temperature.unwrap_or(27. + 10. * p);
                let r1 = 1. + 0.01 * (temp - 27.);
                let expected = 1. / (1. + r1 * (1. + 1. / p));
                let got = point.result.try_voltage_named("out").unwrap();
                assert!((got - expected).abs() < 1e-10, "p={p}, T={temp}: {got}");
            }
        }
    }

    #[test]
    fn convergence_policy_preserves_authored_deck_options_without_a_cli_preset() {
        let args = run_args(&[]);
        let netlist = Netlist::parse(
            "Convergence policy\nV1 in 0 1\nR1 in 0 1k\n\
             .options gminstepping=0 sourcestepping=1 pseudotransient=0 arclength=1 damping=bankrose\n\
             .op\n.end\n",
        ).expect("valid deck");
        for mode in ["default", "fast", "robust"] {
            let mut config = Config::default();
            config.simulation.convergence_mode = mode.into();
            let engine = build_engine(&args, &config, &netlist).expect("valid run engine");
            let policy = &engine.config().convergence_config;
            assert!(!policy.gmin_stepping, "{mode}");
            assert!(policy.source_stepping, "{mode}");
            assert!(!policy.pseudo_transient, "{mode}");
            assert!(policy.arc_length, "{mode}");
            assert_eq!(policy.damping_strategy, DampingStrategy::BankRose, "{mode}");
        }
    }

    #[test]
    fn convergence_policy_explicit_cli_presets_outrank_the_deck_and_config() {
        let netlist = Netlist::parse(
            "Convergence policy\nV1 in 0 1\nR1 in 0 1k\n\
             .options gminstepping=0 sourcestepping=1 pseudotransient=0 arclength=1 damping=bankrose\n\
             + reltol=6e-5 abstol=7e-14 vntol=8e-7 chgtol=9e-15\n.op\n.end\n",
        ).expect("valid deck");
        let mut config = Config::default();
        config.simulation.convergence_mode = "fast".into();
        config.simulation.residual_reltol = 4e-5;
        for (mode, stepping, arc_length, damping) in [
            ("fast", false, false, DampingStrategy::None),
            ("default", true, false, DampingStrategy::VoltageLimiting),
            ("robust", true, true, DampingStrategy::Combined),
        ] {
            let args = run_args(&["--convergence", mode, "--reltol", "2e-4"]);
            let engine = build_engine(&args, &config, &netlist).expect("valid run engine");
            let policy = &engine.config().convergence_config;
            assert_eq!(policy.gmin_stepping, stepping, "{mode}");
            assert_eq!(policy.source_stepping, stepping, "{mode}");
            assert_eq!(policy.pseudo_transient, stepping, "{mode}");
            assert_eq!(policy.arc_length, arc_length, "{mode}");
            assert_eq!(policy.damping_strategy, damping, "{mode}");
            assert_eq!(policy.voltage_reltol, 2e-4);
            assert_eq!(policy.voltage_abstol, 8e-7);
            assert_eq!(policy.current_abstol, 7e-14);
            assert_eq!(policy.charge_abstol, 9e-15);
            // The CLI replaces the general deck RELTOL. In the absence of
            // a dedicated residual bound, the equation check follows it.
            assert_eq!(policy.residual_reltol, 2e-4);
            let mut specific = netlist.clone();
            specific.options.residual_reltol = Some(6e-5);
            let engine = build_engine(&args, &config, &specific).expect("explicit residual");
            assert_eq!(engine.config().convergence_config.residual_reltol, 6e-5);
        }
    }

    #[test]
    fn convergence_policy_deck_changes_preserve_other_configured_preset_fields() {
        let args = run_args(&[]);
        let netlist = Netlist::parse(
            "Convergence policy\nV1 in 0 1\nR1 in 0 1k\n\
             .options gminstepping=1\n.op\n.end\n",
        )
        .expect("valid deck");
        let mut config = Config::default();
        config.simulation.convergence_mode = "fast".into();
        let engine = build_engine(&args, &config, &netlist).expect("valid run engine");
        let policy = &engine.config().convergence_config;
        assert!(policy.gmin_stepping);
        assert!(!policy.source_stepping);
        assert!(!policy.pseudo_transient);
        assert!(!policy.arc_length);
        assert_eq!(policy.damping_strategy, DampingStrategy::None);
    }
}
