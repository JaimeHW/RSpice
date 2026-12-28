//! Checkpointed DC voltage populations. The engine owns sample order, draws,
//! checkpoint encoding and all statistics. The CLI owns admission, disjoint
//! ranges and atomic persistence independently of the final report transaction.
use super::{RunContext, advanced, deck, publish};
use crate::cli::{CliError, Config, RunArgs, map_atomic_output_error};
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::{Distribution, MonteCarloResult};
use rspice_core::engine::{GenericSpread, MonteCarloCheckpoint, MonteCarloStudyConfig};
use rspice_core::netlist::{AnalysisCommand, SaveSignal, parse_save_probe};
use rspice_core::{
    Engine, Netlist, ResourceKind, ResourceLimitError, ResourceLimits, SimulationConfig,
    SimulationError,
};
use rspice_vocabulary::product::ContentDigest;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

fn invalid(message: impl Into<String>) -> CliError {
    CliError::InvalidArgument {
        message: message.into(),
        suggestion: None,
    }
}

pub(super) fn unsupported() -> CliError {
    SimulationError::UnsupportedCapability(Box::new(
        rspice_core::UnsupportedCapabilityError::new("monte_carlo.checkpoint",
            "checkpointed trials require a single independent DC deck without verification cards, scripts, external HDL, axes or authored analyses other than .OP. Use ordinary run for those decks")
    )).into()
}

pub(super) fn check_deck(deck: &Netlist) -> Result<(), CliError> {
    if !deck.measurements.is_empty()
        || !deck.assertions.is_empty()
        || !deck.veriloga_includes.is_empty()
        || deck.control_script.is_some()
        || !deck.bias_files.saves.is_empty()
        || !deck.wave_files.is_empty()
        || !deck.fft_analyses.is_empty()
        || !deck.spectre_statistics.variations.is_empty()
        || deck.options.restart.is_some()
        || deck.options.efficiency.requested()
        || deck.options.steady_state.requested
        || deck
            .options
            .add_resistors
            .as_ref()
            .is_some_and(|r| !r.is_empty())
        || !matches!(deck.analyses.as_slice(), [] | [AnalysisCommand::Op])
    {
        return Err(unsupported());
    }
    Ok(())
}

pub(super) fn distribution(args: &RunArgs) -> Result<Distribution, CliError> {
    let spread = args.mc_spread.unwrap_or(0.01);
    if !spread.is_finite() || spread < 0.0 {
        return Err(CliError::InvalidArgument {
            message: format!("--mc-spread must be a finite non-negative value, got {spread}"),
            suggestion: Some(
                "Use 0 for deterministic samples, or e.g. --mc-spread 0.05 for 5% variation".into(),
            ),
        });
    }
    Ok(match args.mc_distribution.as_deref() {
        Some("uniform") => Distribution::Uniform { tolerance: spread },
        Some("worst-case") => Distribution::WorstCase { tolerance: spread },
        _ => Distribution::Gaussian { sigma: spread },
    })
}

/// Whether the options ask for the spread of the circuit's parameters.
pub(super) fn generic_spread(args: &RunArgs) -> GenericSpread {
    if args.mc_distribution.is_some() || args.mc_spread.is_some() || !args.mc_params.is_empty() {
        GenericSpread::Requested
    } else {
        GenericSpread::WhereNoneIsWritten
    }
}

fn limit(args: &RunArgs, kind: ResourceKind, value: usize, max: usize) -> Result<(), CliError> {
    ResourceLimitError::ensure(kind, value, max).map_err(|source| CliError::ResourceLimit {
        path: args.input.clone(),
        source,
    })
}

pub(super) fn check_range(args: &RunArgs, limits: ResourceLimits) -> Result<(), CliError> {
    if args.mc_start.is_none() && args.mc_checkpoint.is_none() {
        return Ok(());
    }
    let count = args.monte_carlo.unwrap_or_default();
    if count == 0 {
        return Err(invalid(
            "Monte Carlo batches require a positive trial count",
        ));
    }
    // Parameter streams must advance every preceding draw, even on a resume.
    let end = args
        .mc_start
        .unwrap_or(0)
        .checked_add(count)
        .ok_or_else(|| invalid("Monte Carlo trial range overflows"))?;
    limit(args, ResourceKind::BatchRuns, end, limits.max_batch_runs)?;
    if args.mc_checkpoint.as_deref() == Some(Path::new("-"))
        || args.mc_resume.iter().any(|p| p == Path::new("-"))
    {
        return Err(invalid("Monte Carlo checkpoints require file paths"));
    }
    Ok(())
}

fn checkpoint_error(args: &RunArgs, error: SimulationError) -> CliError {
    match error {
        SimulationError::Aborted => super::cancellation_cli_error(args.timeout),
        SimulationError::Circuit(message) => CliError::parse_error(message),
        other => other.into(),
    }
}

// Report sinks and phase counters have no role in the sampled circuit. In
// particular the transcript's destination must not key the population.
fn sampling_config(mut config: SimulationConfig) -> SimulationConfig {
    config.hdl.output = None;
    config.hdl.run_files = None;
    config.phase_timings = None;
    config
}

#[derive(Debug)]
pub(crate) struct Batch {
    study: MonteCarloStudyConfig,
    nodes: Vec<String>,
    checkpoint: Mutex<Option<MonteCarloCheckpoint>>,
    target: PathBuf,
    evaluation: ContentDigest,
    population: ContentDigest,
    inputs: Vec<Value>,
    restored: usize,
    merge_only: bool,
    published: Mutex<Option<Publication>>,
    statistical_failures: OnceLock<usize>,
}

#[derive(Debug)]
struct Publication {
    count: usize,
    digest: ContentDigest,
}

impl Batch {
    pub(super) fn prepare(
        args: &RunArgs,
        target: &Path,
        netlist: &Netlist,
        config: &Config,
        evaluation: ContentDigest,
    ) -> Result<Self, CliError> {
        let mut nodes = Vec::new();
        let mut names = BTreeSet::new();
        for save in &args.saves {
            let Some(SaveSignal::Voltage(node)) = parse_save_probe(save) else {
                return Err(invalid(
                    "--mc-checkpoint requires --save V(node) for every requested observation",
                ));
            };
            if !names.insert(node.to_ascii_uppercase()) {
                return Err(invalid(format!("duplicate Monte Carlo observation {save}")));
            }
            nodes.push(node);
        }
        let trials = args.monte_carlo.unwrap_or_default();
        let mut study = MonteCarloStudyConfig::new(
            trials,
            args.seed.unwrap_or(1),
            nodes.iter().map(|name| format!("V({name})")).collect(),
        );
        study.first_trial = args.mc_start.unwrap_or(0);
        study.parameter_filter.clone_from(&args.mc_params);
        study.distribution = distribution(args)?;
        study.generic_spread = generic_spread(args);
        let limits = config.resources.limits();
        limit(
            args,
            ResourceKind::ResultValues,
            trials
                .saturating_mul(nodes.len().saturating_add(2))
                .saturating_mul(2),
            limits.max_result_values,
        )?;
        let engine = Engine::try_new_with_resolved_config(sampling_config(
            deck::build_sim_config(args, config, netlist),
        ))?;
        let empty = engine
            .new_monte_carlo_checkpoint(
                netlist,
                &study,
                *evaluation.as_bytes(),
                &crate::abort::ProcessAbort,
            )
            .map_err(|e| checkpoint_error(args, e))?;
        let population = ContentDigest::from_bytes(empty.population_identity());
        let (checkpoint, inputs) = restore(args, &study, empty, limits)?;
        let restored = checkpoint.completed_trials();
        if args.mc_merge_only && restored != trials {
            return Err(CliError::parse_error(format!(
                "incomplete Monte Carlo population: received {restored} of {trials} requested trials"
            )));
        }
        Ok(Self {
            study,
            nodes,
            checkpoint: Mutex::new(Some(checkpoint)),
            target: target.into(),
            evaluation,
            population,
            inputs,
            restored,
            merge_only: args.mc_merge_only,
            published: Mutex::new(None),
            statistical_failures: OnceLock::new(),
        })
    }

    pub(super) fn provenance(&self) -> Value {
        let (distribution, spread) = match self.study.distribution {
            Distribution::Gaussian { sigma } => ("gaussian", sigma),
            Distribution::Uniform { tolerance } => ("uniform", tolerance),
            Distribution::WorstCase { tolerance } => ("worst-case", tolerance),
        };
        json!({"population_id":self.population,"first_trial":self.study.first_trial,
            "trials":self.study.num_runs,"seed":self.study.seed,"observations":self.study.measurements,
            "generic_spread":match self.study.generic_spread {
                GenericSpread::Requested => "requested",
                GenericSpread::WhereNoneIsWritten => "where the circuit writes no spread",
            },
            "distribution":distribution,"relative_spread":spread,"parameters":self.study.parameter_filter,
            "restored":self.restored,"merge_only":self.merge_only,"inputs":self.inputs})
    }

    pub(super) fn progress(&self) -> Value {
        let saved = self
            .published
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = saved.as_ref().map_or(self.restored, |p| p.count);
        json!({"path":self.target,"sha256":saved.as_ref().map(|p|p.digest),
            "restored":self.restored,"completed":count,"new":count-self.restored,
            "pending":self.study.num_runs-count,"statistical_failures":self.statistical_failures.get()})
    }

    fn save(
        &self,
        checkpoint: &MonteCarloCheckpoint,
        limits: ResourceLimits,
        final_write: bool,
    ) -> Result<(), CliError> {
        let mut saved = self
            .published
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = checkpoint.completed_trials();
        if count == 0 || saved.as_ref().is_some_and(|p| p.count == count) {
            return Ok(());
        }
        // Geometric spacing keeps the total bytes written linear. An ordinary
        // completion or cooperative abort always flushes the last accepted row.
        let prior = saved.as_ref().map_or(self.restored, |p| p.count);
        if !final_write && count < prior.saturating_mul(2) {
            return Ok(());
        }
        let bytes = checkpoint.to_bytes_with_limits(limits, &NoAbort)?;
        rspice_output::write_atomic(&self.target, |w| {
            w.write_all(&bytes)
                .map_err(|e| CliError::output_error(&self.target, e))
        })
        .map_err(|e| map_atomic_output_error(&self.target, e))?;
        *saved = Some(Publication {
            count,
            digest: ContentDigest::from_bytes(Sha256::digest(&bytes).into()),
        });
        Ok(())
    }

    pub(super) fn run(&self, ctx: &RunContext<'_>) -> Result<MonteCarloResult, CliError> {
        publish::destinations::claim_checkpoint(&self.target)?;
        let mut checkpoint = self
            .checkpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .ok_or_else(|| CliError::InternalError {
                message: "Monte Carlo batch was already consumed".into(),
            })?;
        let engine = ctx
            .engine
            .try_resolved_with_config(sampling_config(ctx.engine.config().clone()))?;
        let limits = engine.config().resource_limits;
        let failure = Mutex::new(None);
        let result = engine
            .run_monte_carlo_measurements_checkpointed_with_abort(
                ctx.netlist,
                &self.study,
                *self.evaluation.as_bytes(),
                &mut checkpoint,
                &crate::abort::ProcessAbort,
                |engine, trial, _, abort| {
                    let point = engine.run_dc_op_with_abort(trial, abort)?;
                    self.nodes
                        .iter()
                        .map(|name| {
                            point.try_voltage_named(name).ok_or_else(|| {
                                SimulationError::Circuit(format!(
                                    "unavailable trial voltage V({name})"
                                ))
                            })
                        })
                        .collect()
                },
                |saved| {
                    self.save(saved, limits, false).map_err(|e| {
                        *failure
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(e);
                        SimulationError::Circuit("Monte Carlo checkpoint publication failed".into())
                    })
                },
            )
            .map_err(|error| advanced::map_advanced_simulation_error(ctx, "Monte Carlo", error));
        if let Some(error) = failure
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return Err(error);
        }
        if (result.is_ok() || checkpoint.completed_trials() > self.restored)
            && let Err(error) = self.save(&checkpoint, limits, true)
        {
            return Err(CliError::publication_failure(result.err(), error, &[]));
        }
        if let Ok(population) = &result {
            self.statistical_failures
                .get_or_init(|| population.num_failures);
        }
        result
    }
}

fn merge(
    args: &RunArgs,
    left: &mut MonteCarloCheckpoint,
    right: &MonteCarloCheckpoint,
    limits: ResourceLimits,
) -> Result<(), CliError> {
    // The core pooling API permits an identical overlap. Explicitly assembled
    // CLI batches must account for each trial exactly once, even identical rows.
    for index in right.completed_indices() {
        if crate::abort::reason().is_some() {
            return Err(super::cancellation_cli_error(args.timeout));
        }
        if left.trial(index).is_some() {
            return Err(CliError::parse_error(format!(
                "duplicate Monte Carlo trial {index}"
            )));
        }
    }
    left.merge_with_limits(right, limits, &crate::abort::ProcessAbort)
        .map_err(|e| checkpoint_error(args, e))
}

fn restore(
    args: &RunArgs,
    study: &MonteCarloStudyConfig,
    mut pooled: MonteCarloCheckpoint,
    limits: ResourceLimits,
) -> Result<(MonteCarloCheckpoint, Vec<Value>), CliError> {
    let mut levels: Vec<Option<MonteCarloCheckpoint>> = Vec::new();
    let mut receipts = Vec::new();
    let range = study.first_trial..study.first_trial + study.num_runs;
    let mut count = 0usize;
    for input in &args.mc_resume {
        let bytes = crate::input_file::read(input, limits.max_external_data_bytes)
            .map_err(|e| e.into_cli_error(input))?;
        let mut checkpoint = MonteCarloCheckpoint::from_bytes_with_limits(
            &bytes,
            limits,
            &crate::abort::ProcessAbort,
        )
        .map_err(|e| checkpoint_error(args, e))?;
        if checkpoint.population_identity() != pooled.population_identity()
            || checkpoint.measurement_count() != study.measurements.len()
        {
            return Err(CliError::parse_error(format!(
                "Monte Carlo population mismatch in {}",
                input.display()
            )));
        }
        if checkpoint.completed_trials() == 0
            || checkpoint.completed_indices().any(|i| !range.contains(&i))
        {
            return Err(CliError::parse_error(format!(
                "empty or out-of-range Monte Carlo checkpoint {}",
                input.display()
            )));
        }
        count = count.saturating_add(checkpoint.completed_trials());
        if count > study.num_runs {
            return Err(CliError::parse_error(
                "duplicate Monte Carlo trials exceed requested population",
            ));
        }
        receipts.push(json!({"path":input,"sha256":ContentDigest::from_bytes(Sha256::digest(&bytes).into()),"completed":checkpoint.completed_trials()}));
        drop(bytes);
        // Keep one partial population per binary level. A linear left fold
        // would repeatedly clone the entire prefix for many small batches.
        let mut level = 0;
        while let Some(entry) = levels.get_mut(level) {
            let Some(other) = entry.take() else {
                break;
            };
            merge(args, &mut checkpoint, &other, limits)?;
            level += 1;
        }
        if let Some(slot) = levels.get_mut(level) {
            *slot = Some(checkpoint);
        } else {
            levels.push(Some(checkpoint));
        }
    }
    for checkpoint in levels.into_iter().flatten() {
        if pooled.completed_trials() == 0 {
            pooled = checkpoint;
        } else {
            merge(args, &mut pooled, &checkpoint, limits)?;
        }
    }
    Ok((pooled, receipts))
}
