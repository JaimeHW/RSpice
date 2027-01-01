//! Prepare task identities, dependency bindings and saved-output contracts.

use super::snapshot::bound_cards;
use super::{PreparationError, PreparationStage, PreparedTask};
use crate::analysis_preparation::AnalysisInputs;
use crate::execution_artifact::PreparedDependencyBinding;
use crate::execution_identity::{analysis_kind_tag, manual_deck_analysis_instance_id};
use crate::preparation::QueuedAnalysis;
use crate::prepared_dependency::ExecutionArtifactKind;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::drafts::TranSetup;
use rspice_simulation_contract::plan_model::FrozenSimulationPlan;
use rspice_simulation_contract::small_signal_at::SmallSignalAt;
use rspice_vocabulary::product::AnalysisInstanceId;
use std::collections::{HashMap, HashSet};

/// The tasks of `plan`'s analyses, or of `only` those of them that are
/// named, which are bound to none of the others.
pub fn prepare_plan_tasks<'a, R, A, W>(
    inputs: AnalysisInputs<'a, R, A>,
    plan: &FrozenSimulationPlan,
    imported_transient_checkpoints: &'a rspice_results::transient_checkpoint::TransientCheckpointLibrary,
    design_file: Option<&std::path::Path>,
    only: Option<&HashSet<AnalysisInstanceId>>,
) -> Result<Vec<PreparedTask>, Vec<String>>
where
    R: AsRef<rspice_results::run::SimulationRun<A>>,
    A: AsRef<rspice_results::analysis_result::AnalysisResult<W>> + 'a,
    W: AsRef<rspice_results::waveform::RetainedWaveform> + 'a,
{
    let mut queue = Vec::with_capacity(plan.instances().len());
    let mut errors = Vec::new();
    let mut at_transient_times = Vec::new();

    for instance in plan.instances() {
        if only.is_some_and(|only| !only.contains(&instance.id())) {
            continue;
        }
        let dependency_ids = instance
            .dependencies()
            .iter()
            .map(|dependency| dependency.target())
            .collect();

        // Resolve the same exact draft and contextual prerequisite closure
        // used by the displayed directive. The queue and preview must
        // agree on the spec that reaches the engine.
        let spec = match crate::analysis_preparation::analysis_draft_spec(&inputs, instance.draft())
        {
            Ok(spec) => spec,
            Err(error) => {
                errors.push(format!("{}: {error}", instance.display_name()));
                continue;
            }
        };
        // An operating point's bias files: the one it starts from read, and
        // the one it saves to placed, beside the design's file.
        let spec = match crate::preparation::bias_files::bind(spec, design_file) {
            Ok(spec) => spec,
            Err(error) => {
                errors.push(format!("{}: {error}", instance.display_name()));
                continue;
            }
        };
        // A transient's WAV files land in the design's folder, which a run in
        // the browser, or of a design not yet saved, does not have.
        if let AnalysisDraft::Transient(setup) = instance.draft()
            && let Some(error) = setup.wave_files.iter().find_map(|file| {
                crate::netlist_preparation::wave_files::form_refusal(&file.file, design_file)
            })
        {
            errors.push(format!("{}: {error}", instance.display_name()));
            continue;
        }
        let analysis_line = match crate::analysis_preparation::analysis_spec_to_spice_line(
            &inputs,
            instance.draft(),
            &spec,
        ) {
            Ok(line) => line,
            Err(e) => {
                errors.push(format!("{}: {}", instance.display_name(), e));
                continue;
            }
        };
        let periodic_producer =
            match crate::analysis_preparation::bound_periodic_producer(plan, instance) {
                Ok(producer) => producer,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
        let mut spec_options = match crate::analysis_preparation::analysis_spec_execution_options(
            inputs.sim_setup,
            instance.draft(),
            periodic_producer.map(|producer| producer.draft()),
            &spec,
        ) {
            Ok(opts) => opts,
            Err(e) => {
                errors.push(format!("{}: {}", instance.display_name(), e));
                continue;
            }
        };

        let transient_resumes = if let AnalysisDraft::Transient(draft) = instance.draft() {
            match crate::transient_checkpoint::preparation::selected_images(
                inputs
                    .runs
                    .iter()
                    .flat_map(|run| run.as_ref().analyses.iter().map(AsRef::as_ref)),
                imported_transient_checkpoints,
                draft.checkpoint.as_ref(),
            ) {
                Ok(images) => images,
                Err(error) => {
                    errors.push(format!("{}: {error}", instance.display_name()));
                    continue;
                }
            }
        } else {
            Vec::new()
        };

        // A PSS request that asks to retain harmonics earns a second
        // prepared task for them. It is a task in its own right, with its
        // own identity and config digest, rather than a second result
        // smuggled out of the PSS task: harmonics are indexed by frequency
        // and the periodic waveform by time, so one analysis cannot carry
        // both, and aliasing the PSS task's authored identity would make
        // `find_analysis_by_execution` resolve the spectrum in its place for
        // every dependent analysis and retained pane binding.
        let spectrum_seed = match &spec {
            AnalysisSpec::Pss { num_harmonics, .. } if *num_harmonics > 0 => Some((
                *num_harmonics,
                analysis_line.clone(),
                spec_options.clone(),
                instance.id(),
                instance.display_name().to_owned(),
            )),
            _ => None,
        };

        // A plan whose SOA limits are on checks them on every transient it runs:
        // the limits ride on the transient's own task and are judged over
        // its own solve, so the transient solves once for both.
        if let (
            AnalysisSpec::Transient {
                stop_time,
                step_time,
                start_time,
                max_timestep,
                uic,
            },
            Some(limits),
        ) = (
            &spec,
            inputs
                .sim_setup
                .soa_checks
                .as_ref()
                .filter(|limits| limits.is_on()),
        ) {
            let timing = rspice_simulation_contract::soa_draft::SoaTiming {
                stop_time: *stop_time,
                step_time: *step_time,
                start_time: *start_time,
                max_step: *max_timestep,
                use_initial_conditions: *uic,
            };
            match crate::analysis_preparation::soa_checks(limits, &timing) {
                Ok(checks) => spec_options.soa_checks = Some(Box::new(checks)),
                Err(error) => {
                    errors.push(format!("{} SOA: {error}", instance.display_name()));
                    continue;
                }
            }
        }

        // The plan's points kept shape every transient's waveforms: within
        // a tolerance they are thinned once it has solved; at a fixed
        // interval it reports there, unless it states its own schedule.
        let kept = &inputs.sim_setup.save_policy;
        let mut report_every = None;
        if matches!(spec, AnalysisSpec::Transient { .. }) {
            use rspice_simulation_contract::output_policy::KeptPoints;
            if let Some(problem) = kept.points_kept_problem() {
                errors.push(format!("{}: {problem}", instance.display_name()));
                continue;
            }
            match kept.kept_points {
                KeptPoints::EverySolved => {}
                KeptPoints::WithinTolerance => {
                    spec_options.compression =
                        Some(crate::execution_options::WaveformCompression {
                            relative: kept.relative_tolerance,
                            absolute: kept.absolute_tolerance,
                        });
                }
                KeptPoints::FixedInterval => report_every = kept.interval,
            }
        }

        // The analysis's own numerics travel with the task rather than
        // being resolved here: snapshot preparation owns the seam where a
        // task's deck is written, and it is the only place that can splice
        // them after per-point expansion has chosen that deck.
        let numeric_override = if let Some(carrier) = periodic_producer {
            // Reusing an orbit requires its authenticated numerical
            // circuit, including every producer-local .OPTIONS package.
            // Consumer response controls travel separately in its spec.
            carrier.numeric_override().cloned()
        } else if let AnalysisDraft::Transient(TranSetup {
            accuracy: Some(accuracy),
            ..
        }) = instance.draft()
        {
            // The preset's tolerances, under whatever the analysis states.
            Some(accuracy.fill(
                instance.numeric_override(),
                inputs.sim_setup.options.compatibility,
            ))
        } else {
            instance.numeric_override().cloned()
        };
        let numeric_override = match report_every {
            Some(interval) => Some(
                numeric_override
                    .unwrap_or_default()
                    .reporting_every(interval),
            ),
            None => numeric_override,
        };

        let task = if executes_via_spec(&spec) {
            QueuedAnalysis {
                spec,
                config: None,
                spec_options,
                analysis_line,
                numeric_override: numeric_override.clone(),
            }
        } else {
            match crate::analysis_preparation::analysis_spec_to_config(&spec) {
                Ok(config) => {
                    if let Err(errs) = config.validate() {
                        errors.push(format!(
                            "{} config is invalid: {}",
                            instance.display_name(),
                            errs.join(", ")
                        ));
                        continue;
                    } else {
                        QueuedAnalysis {
                            spec,
                            config: Some(config),
                            spec_options,
                            analysis_line,
                            numeric_override: numeric_override.clone(),
                        }
                    }
                }
                Err(e) => {
                    errors.push(format!("{}: {}", instance.display_name(), e));
                    continue;
                }
            }
        };
        let run_at = instance.run_at().clone();
        if let Some((transient, times)) = instance
            .draft()
            .small_signal_at()
            .and_then(SmallSignalAt::transient_times)
        {
            // Its tasks wait for its transient's, which may come later.
            at_transient_times.push(AtTransientTimes {
                position: queue.len(),
                instance: instance.id(),
                name: instance.display_name().to_owned(),
                transient,
                times: times.to_owned(),
                dependencies: dependency_ids,
                run_at,
                task,
            });
            continue;
        }
        let mut prepared = PreparedTask::new(
            instance.id(),
            plan.revision(),
            dependency_ids,
            instance.display_name(),
            task,
        )
        .with_run_at(run_at.clone())
        .with_transient_resumes(transient_resumes);
        if let AnalysisDraft::SParameter(sp) = instance.draft() {
            match crate::preparation::touchstone::touchstone_export_policy_for_dialog(
                sp,
                inputs.testbench,
                design_file,
            ) {
                Ok(policy) => {
                    prepared = prepared.with_touchstone_export_policy(policy);
                }
                Err(error) => {
                    errors.push(format!("{}: {error}", instance.display_name()));
                    continue;
                }
            }
        }
        queue.push(prepared);

        if let Some((num_harmonics, analysis_line, spec_options, producer, label)) = spectrum_seed {
            queue.push(
                PreparedTask::derived(
                    // Derived from the PSS it reads, not minted: the prepared
                    // snapshot digest covers task identity, so a fresh id
                    // would make an unchanged plan prepare differently every
                    // time and expire its own authorization at dispatch. The
                    // derivation travels on the task so a saved project can
                    // re-derive it from the PSS the plan authored.
                    producer,
                    super::PSS_SPECTRUM_ROLE,
                    plan.revision(),
                    vec![producer],
                    format!("{label} Spectrum"),
                    QueuedAnalysis {
                        spec: AnalysisSpec::PssSpectrum { num_harmonics },
                        config: None,
                        spec_options,
                        analysis_line,
                        // The spectrum is the same authored PSS solve read at
                        // a different index, so it resolves under the same
                        // numerics; a second task under the plan policy would
                        // report harmonics of a solve that never happened.
                        numeric_override,
                    },
                )
                // And at the same points. A spectrum that ran everywhere while
                // the PSS it reads ran at one point would be asking for
                // harmonics of solves that were never dispatched.
                .with_run_at(run_at),
            );
        }
    }

    place_transient_time_tasks(plan, &mut queue, at_transient_times, &mut errors);

    if !errors.is_empty() {
        return Err(errors);
    }
    bind_prepared_task_dependencies(&mut queue, &rspice_core::NoAbort)
        .map_err(|error| vec![error.to_string()])?;
    Ok(queue)
}

/// The role a task of a small-signal analysis run at one time during a
/// transient plays for that analysis: the transient and the time name it,
/// so editing the other times leaves its identity alone.
///
/// Role strings are part of persisted identity: a role may be added, but
/// renaming one renames every identity already derived through it.
fn transient_time_role(transient: AnalysisInstanceId, time_s: f64) -> String {
    format!("transient-time/{transient}/{:016x}", time_s.to_bits())
}

/// A small-signal analysis authored to run at times during one of the
/// test's transients, held back until that transient's task is known.
struct AtTransientTimes {
    /// Where the analysis stands among the tasks prepared before it.
    position: usize,
    instance: AnalysisInstanceId,
    name: String,
    transient: Option<AnalysisInstanceId>,
    times: String,
    dependencies: Vec<AnalysisInstanceId>,
    run_at: rspice_simulation_contract::analysis_run_at::AnalysisRunAt,
    /// Its card at the operating point, which each time's task carries
    /// after its transient's `.TRAN` card with that time as `ACTIMES=`.
    task: QueuedAnalysis,
}

/// Put each analysis run at transient times into the queue as one task per
/// time, or refuse it with the reason. Its tasks stand where it does in the
/// plan, or just after its transient where that comes later, so the
/// transient runs first and hands each task the state at its time. A task
/// that depends on the analysis depends on every one of its times.
fn place_transient_time_tasks(
    plan: &FrozenSimulationPlan,
    queue: &mut Vec<PreparedTask>,
    held: Vec<AtTransientTimes>,
    errors: &mut Vec<String>,
) {
    let mut placed = Vec::with_capacity(held.len());
    for analysis in &held {
        match transient_time_tasks(plan, queue, analysis) {
            Ok((position, tasks)) => placed.push((analysis.instance, position, tasks)),
            Err(error) => errors.push(format!("{}: {error}", analysis.name)),
        }
    }
    let times_of = placed
        .iter()
        .map(|(instance, _, tasks)| {
            (
                *instance,
                tasks
                    .iter()
                    .map(PreparedTask::instance_id)
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    // Stable, so analyses at one position keep their plan order when they
    // are spliced in from the back.
    placed.sort_by_key(|(_, position, _)| *position);
    for (_, position, tasks) in placed.into_iter().rev() {
        queue.splice(position..position, tasks);
    }
    if times_of.is_empty() {
        return;
    }
    for task in queue.iter_mut() {
        if task
            .dependencies()
            .iter()
            .any(|dependency| times_of.contains_key(dependency))
        {
            let dependencies = task
                .dependencies()
                .iter()
                .flat_map(|dependency| {
                    times_of
                        .get(dependency)
                        .cloned()
                        .unwrap_or_else(|| vec![*dependency])
                })
                .collect();
            task.set_dependencies(dependencies);
        }
    }
}

/// One analysis's tasks at its transient's times, and where they go.
fn transient_time_tasks(
    plan: &FrozenSimulationPlan,
    queue: &[PreparedTask],
    analysis: &AtTransientTimes,
) -> Result<(usize, Vec<PreparedTask>), String> {
    let transient = analysis
        .transient
        .ok_or("choose the transient whose times it runs at")?;
    let Some(instance) = plan
        .instances()
        .iter()
        .find(|instance| instance.id() == transient)
    else {
        return Err("the transient it runs at is not enabled".to_owned());
    };
    let name = instance.display_name();
    let AnalysisDraft::Transient(setup) = instance.draft() else {
        return Err(format!("{name}, which it runs at, is not a transient"));
    };
    if setup.noise.enabled {
        return Err(format!(
            "{name} injects device noise, so no one state of it stands for the circuit \
             at a time"
        ));
    }
    if setup
        .checkpoint
        .as_ref()
        .is_some_and(|checkpoint| !checkpoint.resume.is_empty())
    {
        return Err(format!(
            "{name} resumes from a checkpoint, and a state during it would be solved \
             from the start"
        ));
    }
    let Some(parent) = queue
        .iter()
        .position(|task| task.instance_id() == transient)
    else {
        return Err(format!("{name} has no run to read its states from"));
    };
    let parent_task = queue[parent].queued_analysis();
    let AnalysisSpec::Transient { stop_time, .. } = parent_task.spec else {
        return Err(format!("{name}, which it runs at, is not a transient"));
    };
    let times = rspice_simulation_contract::small_signal_at::parse_state_times(&analysis.times)?;
    if let Some(past) = times.iter().find(|time| **time > stop_time) {
        return Err(format!(
            "{} is past {name}'s stop time of {}",
            time_text(*past),
            time_text(stop_time)
        ));
    }
    // The card's own options lie over its transient's: they are one run's.
    let numeric_override = match (
        parent_task.numeric_override.clone(),
        analysis.task.numeric_override.as_ref(),
    ) {
        (parent, None) => parent,
        (parent, Some(own)) => Some(parent.unwrap_or_default().with_base_options(own)),
    };
    let mut dependencies = analysis.dependencies.clone();
    if !dependencies.contains(&transient) {
        dependencies.push(transient);
    }
    let tasks = times
        .iter()
        .map(|&time_s| {
            let card = state_card(&analysis.task.analysis_line, time_s)?;
            let state = rspice_results::provenance::AnalysisResultTransientState {
                parent: transient,
                time_s,
            };
            Ok(PreparedTask::derived(
                analysis.instance,
                &transient_time_role(transient, time_s),
                plan.revision(),
                dependencies.clone(),
                state.titled(&analysis.name),
                QueuedAnalysis {
                    analysis_line: format!("{}\n{card}", parent_task.analysis_line.trim()),
                    numeric_override: numeric_override.clone(),
                    ..analysis.task.clone()
                },
            )
            .with_run_at(analysis.run_at.clone())
            .with_transient_state(Some(state)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((analysis.position.max(parent + 1), tasks))
}

/// `card` with `ACTIMES=` naming `time_s` on its analysis line.
fn state_card(card: &str, time_s: f64) -> Result<String, String> {
    const CARDS: [&str; 4] = [".ac", ".noise", ".pz", ".sens"];
    let mut found = false;
    let lines = card
        .trim()
        .lines()
        .map(|line| {
            let keyword = line.split_whitespace().next().unwrap_or_default();
            if !found && CARDS.iter().any(|name| keyword.eq_ignore_ascii_case(name)) {
                found = true;
                format!("{} actimes={time_s:e}", line.trim_end())
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>();
    if found {
        Ok(lines.join("\n"))
    } else {
        Err("its card cannot run at a transient time".to_owned())
    }
}

/// A time as Results names it.
fn time_text(time_s: f64) -> String {
    rspice_results::number_format::fmt_si_significant(time_s, "s", 4)
}

/// Bind explicit graph edges to exact producer payloads. Both application
/// plans and headless studies use this after lowering their typed requests.
/// Observation cards are attached before producer digests are captured.
pub(crate) fn bind_prepared_task_dependencies(
    queue: &mut [PreparedTask],
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> crate::error::ServiceRunResult<()> {
    use crate::error::{ServiceRunError, ensure_not_aborted};
    let mut errors = Vec::new();
    // Before the producer identities are taken, because attaching a
    // card to a transient changes that transient's payload digest —
    // and the bindings below capture the digest a dependent must see.
    // A `.fft` card makes every requested sample time a solver stop,
    // so it is part of the solve it rides on, not an observation of it;
    // so does a state card that reads its transient's own run.
    bound_cards::attach_bound_observation_cards(queue, abort)?;
    bound_cards::attach_bound_state_cards(queue, abort)?;
    let producer_identities = queue
        .iter()
        .enumerate()
        .map(|(index, task)| {
            ensure_not_aborted(abort)?;
            Ok((
                task.instance_id(),
                (
                    task.source_revision(),
                    task.config_digest(),
                    matches!(task.queued_analysis().spec, AnalysisSpec::Transient { .. }),
                    matches!(task.queued_analysis().spec, AnalysisSpec::Pss { .. }),
                    matches!(
                        task.queued_analysis().spec,
                        AnalysisSpec::HarmonicBalance { .. }
                    ),
                    matches!(
                        task.queued_analysis().spec,
                        AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. }
                    ),
                    matches!(
                        task.queued_analysis().spec,
                        AnalysisSpec::Qpss {
                            autonomous: false,
                            ..
                        }
                    ),
                    index,
                ),
            ))
        })
        .collect::<crate::error::ServiceRunResult<HashMap<_, _>>>()?;
    let mut all_bindings = Vec::with_capacity(queue.len());
    for task in queue.iter() {
        ensure_not_aborted(abort)?;
        // The kinds this task's request admits, in preference order.
        // A periodic small-signal request whose carrier is the
        // preceding periodic solve admits either family, and the one
        // it binds is whichever family the plan's own edge points at.
        let required_kinds = crate::prepared_dependency::required_artifact_kinds(
            &task.queued_analysis().spec,
            &task.queued_analysis().spec_options,
        );
        if required_kinds.is_empty() {
            all_bindings.push(Vec::new());
            continue;
        }
        let mut producers = Vec::new();
        for dependency in task.dependencies() {
            ensure_not_aborted(abort)?;
            let Some((revision, config_digest, transient, pss, hb, op, qpss, _)) =
                producer_identities.get(dependency)
            else {
                continue;
            };
            let Some(kind) = required_kinds.iter().copied().find(|kind| match kind {
                ExecutionArtifactKind::TransientTrajectory => *transient,
                ExecutionArtifactKind::PeriodicState => *pss,
                ExecutionArtifactKind::HbState => *hb,
                ExecutionArtifactKind::QpssState => *qpss,
                ExecutionArtifactKind::DcOperatingPointSeed => *op,
                ExecutionArtifactKind::TransientCheckpoint => *transient,
            }) else {
                continue;
            };
            producers.push(match kind {
                ExecutionArtifactKind::TransientTrajectory => {
                    PreparedDependencyBinding::transient_trajectory(
                        *dependency,
                        *revision,
                        *config_digest,
                    )
                }
                ExecutionArtifactKind::PeriodicState => PreparedDependencyBinding::periodic_state(
                    *dependency,
                    *revision,
                    *config_digest,
                ),
                ExecutionArtifactKind::QpssState => {
                    PreparedDependencyBinding::qpss_state(*dependency, *revision, *config_digest)
                }
                ExecutionArtifactKind::HbState => {
                    PreparedDependencyBinding::hb_state(*dependency, *revision, *config_digest)
                }
                ExecutionArtifactKind::DcOperatingPointSeed => {
                    PreparedDependencyBinding::dc_operating_point_seed(
                        *dependency,
                        *revision,
                        *config_digest,
                    )
                }
                ExecutionArtifactKind::TransientCheckpoint => {
                    PreparedDependencyBinding::transient_checkpoint(
                        *dependency,
                        *revision,
                        *config_digest,
                    )
                }
            });
        }
        ensure_not_aborted(abort)?;
        if producers.is_empty()
            && crate::prepared_dependency::artifact_is_optional(
                &task.queued_analysis().spec,
                &task.queued_analysis().spec_options,
            )
        {
            all_bindings.push(producers);
            continue;
        }
        if producers.len() != 1 {
            errors.push(format!(
                "{} must bind exactly one prepared {} task, found {}",
                task.queued_analysis().spec.run_type().display_name(),
                required_kinds
                    .iter()
                    .map(|kind| kind.producer_label())
                    .collect::<Vec<_>>()
                    .join(" or "),
                producers.len()
            ));
        } else {
            for binding in &producers {
                let producer_index = producer_identities[&binding.producer_instance_id()].7;
                if let Err(error) =
                    crate::prepared_dependency::validate_prepared_dependency_contract_with_options(
                        &task.queued_analysis().spec,
                        &task.queued_analysis().spec_options,
                        &queue[producer_index].queued_analysis().spec,
                    )
                {
                    errors.push(format!(
                        "{}: {error}",
                        task.queued_analysis().spec.run_type().display_name()
                    ));
                }
            }
        }
        all_bindings.push(producers);
    }
    if errors.is_empty() {
        for (task, bindings) in queue.iter_mut().zip(all_bindings) {
            ensure_not_aborted(abort)?;
            task.set_dependency_bindings(bindings);
        }
        Ok(())
    } else {
        Err(ServiceRunError::Failure(errors.join("; ")))
    }
}

pub(super) fn executes_via_spec(spec: &AnalysisSpec) -> bool {
    matches!(
        spec,
        AnalysisSpec::Tf { .. }
            | AnalysisSpec::AcData { .. }
            | AnalysisSpec::Disto { .. }
            | AnalysisSpec::Pnoise
            | AnalysisSpec::Pxf
            | AnalysisSpec::Pstb { .. }
            | AnalysisSpec::Stb { .. }
            | AnalysisSpec::Hbstb { .. }
            | AnalysisSpec::MonteCarlo { .. }
            | AnalysisSpec::Parametric
            | AnalysisSpec::Pss { .. }
            | AnalysisSpec::PssSpectrum { .. }
            | AnalysisSpec::HarmonicBalance { .. }
            | AnalysisSpec::Pac
            | AnalysisSpec::Hbac
            | AnalysisSpec::SParameter { .. }
            | AnalysisSpec::Envelope { .. }
            | AnalysisSpec::Fourier { .. }
            | AnalysisSpec::Fft { .. }
            | AnalysisSpec::Optimization { .. }
            | AnalysisSpec::Qpss { .. }
            | AnalysisSpec::Hbsp { .. }
            | AnalysisSpec::Hbnoise { .. }
            | AnalysisSpec::Psp { .. }
            | AnalysisSpec::Qpac { .. }
            | AnalysisSpec::Qpnoise { .. }
            | AnalysisSpec::Qpxf { .. }
            | AnalysisSpec::Qpsp { .. }
            | AnalysisSpec::TransientNoise { .. }
            | AnalysisSpec::DcMismatch { .. }
            | AnalysisSpec::AcMismatch { .. }
    )
}

pub(crate) fn prepare_manual_tasks(
    expanded_source_identity: rspice_vocabulary::product::ContentDigest,
    source_revision: rspice_vocabulary::product::ObjectRevision,
    tasks: Vec<QueuedAnalysis>,
) -> Result<Vec<PreparedTask>, PreparationError> {
    // Two cards of a deck that ask for one analysis are told apart by a
    // number, and a card keeps one name at every trial or point it solves.
    let names = rspice_results::analysis_names::numbered(tasks.iter().map(|task| {
        (
            task.spec.run_type().display_name(),
            task.spec_options.member,
        )
    }));
    let mut kind_occurrences = std::collections::HashMap::<u8, usize>::new();
    let mut prepared = tasks
        .into_iter()
        .zip(names)
        .map(|(task, label)| {
            let occurrence = kind_occurrences
                .entry(analysis_kind_tag(&task.spec))
                .or_default();
            let current_occurrence = *occurrence;
            *occurrence += 1;
            let instance_id = manual_deck_analysis_instance_id(
                expanded_source_identity,
                &task.spec,
                current_occurrence,
            );
            PreparedTask::new(instance_id, source_revision, Vec::new(), label, task)
        })
        .collect::<Vec<_>>();

    type ProducerIdentity = (
        rspice_vocabulary::product::AnalysisInstanceId,
        rspice_vocabulary::product::ObjectRevision,
        rspice_vocabulary::product::ContentDigest,
    );
    // The tasks of one kind, each with the trial or point it solves. A
    // consumer reads the producer of its own member: a point's spectrum is
    // that point's transient's.
    let producers = |produces: fn(&AnalysisSpec) -> bool| {
        prepared
            .iter()
            .filter(|task| produces(&task.queued_analysis().spec))
            .map(|task| {
                (
                    task.queued_analysis().spec_options.member,
                    (
                        task.instance_id(),
                        task.source_revision(),
                        task.config_digest(),
                    ),
                )
            })
            .collect::<Vec<_>>()
    };
    let every_transient = producers(|spec| matches!(spec, AnalysisSpec::Transient { .. }));
    let every_periodic = producers(|spec| matches!(spec, AnalysisSpec::Pss { .. }));
    let every_qpss = producers(|spec| {
        matches!(
            spec,
            AnalysisSpec::Qpss {
                autonomous: false,
                ..
            }
        )
    });
    let every_harmonic_balance =
        producers(|spec| matches!(spec, AnalysisSpec::HarmonicBalance { .. }));
    let every_operating_point =
        producers(|spec| matches!(spec, AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. }));
    for task in &mut prepared {
        let member = task.queued_analysis().spec_options.member;
        let of_member = |every: &[(Option<_>, ProducerIdentity)]| {
            every
                .iter()
                .filter(|(solved, _)| *solved == member)
                .map(|(_, identity)| *identity)
                .collect::<Vec<_>>()
        };
        if matches!(task.queued_analysis().spec, AnalysisSpec::Fft { .. }) {
            // The engine binds every `.FFT` card in a deck to that deck's
            // *first* transient, so the Studio binds the same one — not
            // Fourier's stricter "exactly one transient".
            let transients = of_member(&every_transient);
            let Some((producer_id, producer_revision, producer_config_digest)) = transients.first()
            else {
                return Err(PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    ".FFT requires a completed authored .TRAN to post-process in the same deck",
                ));
            };
            task.set_dependencies(vec![*producer_id]);
            task.set_dependency_bindings(vec![PreparedDependencyBinding::transient_trajectory(
                *producer_id,
                *producer_revision,
                *producer_config_digest,
            )]);
            continue;
        }
        type BindingConstructor = fn(
            rspice_vocabulary::product::AnalysisInstanceId,
            rspice_vocabulary::product::ObjectRevision,
            rspice_vocabulary::product::ContentDigest,
        ) -> PreparedDependencyBinding;
        // The artifact kinds this request admits, in the order it prefers
        // them, and the producer list each one names. A periodic
        // small-signal request whose carrier is the preceding periodic
        // solve admits either family, so the deck decides: a deck holding
        // only an `.HB` binds the harmonic-balance state, and one holding
        // a `.PSS` binds the shooting state.
        let required_kinds = crate::prepared_dependency::required_artifact_kinds(
            &task.queued_analysis().spec,
            &task.queued_analysis().spec_options,
        );
        if required_kinds.is_empty() {
            continue;
        }
        let candidates = required_kinds
            .iter()
            .map(|kind| {
                let (every, binding): (&[_], BindingConstructor) = match kind {
                    ExecutionArtifactKind::TransientTrajectory => (
                        &every_transient,
                        PreparedDependencyBinding::transient_trajectory,
                    ),
                    // A manual deck never resumes; a resume is bound to its
                    // producer by an explicit graph, so this only names the
                    // binding such a producer takes.
                    ExecutionArtifactKind::TransientCheckpoint => (
                        &every_transient,
                        PreparedDependencyBinding::transient_checkpoint,
                    ),
                    ExecutionArtifactKind::PeriodicState => {
                        (&every_periodic, PreparedDependencyBinding::periodic_state)
                    }
                    ExecutionArtifactKind::QpssState => {
                        (&every_qpss, PreparedDependencyBinding::qpss_state)
                    }
                    ExecutionArtifactKind::HbState => {
                        (&every_harmonic_balance, PreparedDependencyBinding::hb_state)
                    }
                    ExecutionArtifactKind::DcOperatingPointSeed => (
                        &every_operating_point,
                        PreparedDependencyBinding::dc_operating_point_seed,
                    ),
                };
                (*kind, of_member(every), binding)
            })
            .collect::<Vec<_>>();
        // A periodic solve in a deck with no `.OP` finds its own DC point.
        if candidates
            .iter()
            .all(|(_, producers, _)| producers.is_empty())
            && crate::prepared_dependency::artifact_is_optional(
                &task.queued_analysis().spec,
                &task.queued_analysis().spec_options,
            )
        {
            continue;
        }
        let Some((_, producers, binding)) = candidates
            .iter()
            .find(|(_, producers, _)| producers.len() == 1)
        else {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!(
                    "Manual-deck {} requires exactly one prepared {} producer; found {}",
                    task.queued_analysis().spec.run_type().display_name(),
                    required_kinds
                        .iter()
                        .map(|kind| kind.producer_label())
                        .collect::<Vec<_>>()
                        .join(" or "),
                    candidates
                        .iter()
                        .map(|(_, producers, _)| producers.len())
                        .max()
                        .unwrap_or_default()
                ),
            ));
        };
        let [(producer_id, producer_revision, producer_config_digest)] = producers.as_slice()
        else {
            unreachable!("the selected producer list holds exactly one identity");
        };
        task.set_dependencies(vec![*producer_id]);
        task.set_dependency_bindings(vec![binding(
            *producer_id,
            *producer_revision,
            *producer_config_digest,
        )]);
    }

    // Analysis directives are declarative, so source order cannot make a
    // .FOUR consumer precede its .TRAN producer. Preserve authored order
    // among every currently-ready task while applying the exact graph.
    let mut ordered = Vec::with_capacity(prepared.len());
    let mut completed = HashSet::with_capacity(prepared.len());
    while !prepared.is_empty() {
        let Some(ready_index) = prepared.iter().position(|task| {
            task.dependencies()
                .iter()
                .all(|dependency| completed.contains(dependency))
        }) else {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "Manual-deck analysis dependencies contain a cycle",
            ));
        };
        let task = prepared.remove(ready_index);
        completed.insert(task.instance_id());
        ordered.push(task);
    }
    Ok(ordered)
}

pub(crate) fn attach_saved_output_contracts(
    tasks: Vec<PreparedTask>,
    outputs: &[rspice_simulation_contract::saved_output::SavedOutput],
) -> Result<Vec<PreparedTask>, PreparationError> {
    if outputs.is_empty() {
        return Ok(tasks);
    }
    let analyses = tasks
        .iter()
        .map(|task| (task.instance_id(), &task.queued_analysis().spec))
        .collect::<Vec<_>>();
    let mut by_analysis = HashMap::with_capacity(tasks.len());
    for output in outputs {
        let contracts = crate::output_contract::compile_saved_output_contracts(
            output,
            analyses.iter().copied(),
        )
        .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))?;
        for contract in contracts {
            by_analysis
                .entry(contract.analysis_id())
                .or_insert_with(Vec::new)
                .push(contract);
        }
    }
    Ok(tasks
        .into_iter()
        .map(|task| {
            let contracts = by_analysis.remove(&task.instance_id()).unwrap_or_default();
            task.with_saved_output_contracts(contracts)
        })
        .collect())
}
