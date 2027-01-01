//! Expanding the plan across the Studio's global Run Set, one task per point
//! the analysis declared itself at.
//!
//! The point identity is part of the task identity, configuration digest,
//! prepared source, result attribution, and dependency mapping. Keeping the
//! expansion here — rather than a nominal task accompanied by descriptive PVT
//! metadata — is what makes the forecasted matrix and the authorized worker
//! queue one actual expansion.
//!
//! Participation is resolved here — [`resolve_run_set_participation`] turns
//! the keys [`rspice_simulation_contract::run_set::participating_point_keys`] returns
//! into the positions the expansion indexes by — and it is resolved in full
//! before anything is minted. A point an analysis does not declare itself
//! at simply does not mint a task: no identity is derived for it, so it
//! cannot be dispatched, cannot appear in a receipt, and cannot be re-derived
//! at project load. That is the whole of the mechanism — there is no second place where a
//! task is filtered out after being built, because a task that was built and
//! then dropped would already have consumed an identity.

use std::collections::{HashMap, HashSet};

use super::point_settings::CardLines;
use super::*;

/// Which positions of the declared space each authored analysis runs at.
///
/// Keyed by the identity a task carries *before* expansion, which is the
/// authored instance for a plan analysis and the derivation for a companion
/// such as a PSS spectrum. Every task reaching the expansion has an entry;
/// an analysis missing from the map is a preparation bug, and is reported as
/// one rather than silently run everywhere.
pub(super) type RunSetParticipation = HashMap<AnalysisInstanceId, HashSet<usize>>;

/// A task's label in the Runs list: the analysis, the point's place in the
/// run, and the point, by the name of the corner that made it where a named
/// corner did, otherwise by its coordinates.
pub(super) fn run_set_point_task_label(
    original_label: &str,
    point: &PreparedPvtPoint,
    point_index: usize,
    point_count: usize,
) -> String {
    if let Some(corner) = &point.corner {
        return format!(
            "{original_label} \u{00b7} point {}/{} \u{00b7} {corner}",
            point_index + 1,
            point_count,
        );
    }
    let mut label = format!(
        "{original_label} \u{00b7} point {}/{}",
        point_index + 1,
        point_count,
    );
    if !point.sections.is_chosen() {
        label.push_str(&format!(" \u{00b7} {}", point.sections.words()));
    }
    if let Some(voltage) = point.voltage {
        label.push_str(&format!(" \u{00b7} {voltage} V"));
    }
    label.push_str(&format!(
        " \u{00b7} {} \u{00b0}C",
        point.temperature_celsius
    ));
    for (name, value) in &point.parameter_overrides {
        label.push_str(&format!(" \u{00b7} param {name}={value}"));
    }
    for (name, value) in &point.source_overrides {
        label.push_str(&format!(" \u{00b7} source {name}={value}"));
    }
    label
}

/// How many tasks `tasks` expand to across their points, and the bytes of
/// deck text those hold until they run: each text the decks of `point_decks`
/// share once, and what each task's deck changes of it.
pub(super) fn held_by_tasks(
    tasks: &[PreparedTask],
    point_decks: &PointDecks,
    participation: &RunSetParticipation,
) -> Result<(usize, u64), PreparationError> {
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut shared = HashSet::new();
    for task in tasks {
        for point_index in participating_positions(task, participation)? {
            count = count.saturating_add(1);
            let Some(deck) = &point_decks.point(point_index).deck else {
                continue;
            };
            let (text, _) = deck.key();
            if shared.insert(text) {
                bytes = bytes.saturating_add(deck.shared().len() as u64);
            }
            bytes = bytes.saturating_add(deck.own_bytes() as u64);
        }
    }
    Ok((count, bytes))
}

/// Expand every ordinary plan analysis across the points it declared itself at.
///
/// Each point's deck is in `point_decks`, and `settings` has what a point
/// that moves a field of an analysis makes of the tasks. The tasks of a
/// machine that says what it has are `weighed` against it already
/// ([`held_by_tasks`]); elsewhere their count must fit the engine's fixed
/// count of runs.
#[allow(clippy::too_many_arguments)]
pub(super) fn expand_global_run_set_tasks(
    tasks: Vec<PreparedTask>,
    settings: &PointSettings,
    pvt_points: &[PreparedPvtPoint],
    point_decks: &PointDecks,
    participation: &RunSetParticipation,
    weighed: bool,
    run_deck: &TaskDeck,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<Vec<PreparedTask>, PreparationError> {
    if pvt_points.is_empty() {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            "There is no point to run",
        ));
    }
    let mut requested = 0usize;
    for task in &tasks {
        let visited = participating_positions(task, participation)?;
        requested = requested.checked_add(visited.len()).ok_or_else(|| {
            PreparationError::new(
                PreparationStage::AnalysisPlan,
                "The run has more tasks than this computer can count",
            )
        })?;
    }
    if !weighed {
        ensure_pvt_point_capacity(
            0,
            requested,
            rspice_core::ResourceLimits::default().max_batch_runs,
        )?;
    }

    // A deck's own temperature step owns another point declaration. Its
    // implicit cross-product with this global declaration would make both the
    // forecast and result-family authority ambiguous, so it remains an
    // explicit refusal. Ordinary spec-driven analyses receive their global
    // point through an authenticated deck below.
    //
    // The refusal names both sides — the instance by its shown name with its
    // identity beside it, and the declared space by its size — because "one of
    // these two has to own the space" is only actionable if the reader is told
    // which two.
    if let Some(task) = tasks.iter().find(|task| {
        matches!(task.task.spec, AnalysisSpec::Parametric) && task.task.spec_options.temp.is_some()
    }) {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "{} ({}) sweeps its own points, and Corners & sweeps gives {}. Both would sweep \
                 the same run: switch the rows on Corners & sweeps off to let this analysis \
                 sweep, or switch this analysis off.",
                task.label,
                task.instance_id,
                point_count(pvt_points.len()),
            ),
        ));
    }

    // What each authored analysis is called, taken from the labels the plan
    // already seeded from `display_name`. A refusal that named a prerequisite
    // by its UUID would be telling the reader to widen something they would
    // then have to go and look up.
    let names: HashMap<AnalysisInstanceId, String> = tasks
        .iter()
        .map(|task| (task.instance_id, task.label.clone()))
        .collect();

    let mut identities = HashMap::with_capacity(requested);
    let mut derivations = HashMap::with_capacity(requested);
    for task in &tasks {
        for point_index in participating_positions(task, participation)? {
            if pvt_points.len() == 1 {
                identities.insert((task.instance_id, point_index), task.instance_id);
                continue;
            }
            let derivation = task.derive(global_run_set_point_role(
                point_index,
                &pvt_points[point_index],
            ));
            identities.insert((task.instance_id, point_index), derivation.instance_id());
            derivations.insert((task.instance_id, point_index), derivation);
        }
    }

    let mut expanded = Vec::with_capacity(requested);
    let mut task_points = Vec::with_capacity(requested);
    // Where the decks hold the cards the points rewrite, worked out once for
    // the decks that share a text.
    let mut card_lines: Vec<(TaskDeck, CardLines)> = Vec::new();
    for (position, task) in tasks.iter().enumerate() {
        let original_identity = task.instance_id;
        for point_index in participating_positions(task, participation)? {
            PreparationError::check_abort(abort)?;
            let point = &pvt_points[point_index];
            let mut point_task = task.clone();
            let own_settings = settings.at(point.run_set_point_key.as_deref());
            if let Some(own) = own_settings.and_then(|own| own[position].as_ref()) {
                point_task.take_settings_of(own);
            }
            let original_label = point_task.label.clone();
            if let Some(derivation) = derivations.get(&(original_identity, point_index)) {
                point_task.adopt_derived_identity(derivation.clone());
            }
            point_task.dependencies = task
                .dependencies
                .iter()
                .map(|dependency| {
                    identities
                        .get(&(*dependency, point_index))
                        .copied()
                        .ok_or_else(|| {
                            missing_producer(&original_label, &names, *dependency, point_index)
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            // A state task reads the transient solved at its own point, and
            // a transient hands its states to the readers at its own point.
            if let Some(state) = point_task.transient_state.as_mut() {
                state.parent = identities
                    .get(&(state.parent, point_index))
                    .copied()
                    .ok_or_else(|| {
                        missing_producer(&original_label, &names, state.parent, point_index)
                    })?;
            }
            point_task.bound_state_readers.retain_mut(|reader| {
                identities
                    .get(&(reader.reader, point_index))
                    .map(|identity| reader.reader = *identity)
                    .is_some()
            });

            let own = point_decks.point(point_index);
            let nominal_supply_voltage = own.nominal_supply_voltage;
            point_task.executable_netlist_override = own.deck.clone();
            if let Some(settings) = own_settings {
                let deck = point_task.deck_mut(run_deck);
                let known = card_lines
                    .iter()
                    .position(|(held, _)| held.shares_text_with(deck));
                let known = known.unwrap_or_else(|| {
                    card_lines.push((deck.clone(), CardLines::of(deck, &tasks)));
                    card_lines.len() - 1
                });
                card_lines[known].1.write(deck, &tasks, settings)?;
            }
            point_task.pvt_point = Some(attributed_pvt_point(point).map_err(|error| {
                PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!(
                        "Point {}/{} cannot be attributed: {error}",
                        point_index + 1,
                        pvt_points.len()
                    ),
                )
            })?);

            if let Some(mut config) = operating_point_config(&point_task.task.spec) {
                use rspice_simulation_contract::config::OpRunPointContext;
                config.temperature_celsius = point.temperature_celsius;
                config.run_point = OpRunPointContext {
                    index: point_index,
                    count: pvt_points.len(),
                    sections: point.sections.clone(),
                    supply_voltage: point.voltage,
                    nominal_supply_voltage,
                    supply_source_names: point.supply_source_names.clone(),
                };
                point_task.task.spec = operating_point_spec(&config);
                point_task.task.config = Some(
                    rspice_simulation_contract::config::AnalysisConfig::DcOp(config),
                );
                point_task.execution_environment = None;
            } else {
                set_noise_temperature(&mut point_task.task, point.temperature_celsius);
                let environment = crate::runner::AnalysisExecutionEnvironment {
                    temperature_celsius: point.temperature_celsius,
                    supply_voltage: point.voltage,
                    nominal_supply_voltage,
                    supply_source_names: point.supply_source_names.clone(),
                };

                // Configuration-backed analyses and Monte Carlo apply this
                // environment to their parsed deck at dispatch. A shooting
                // PSS applies the identical values from its same-point DC seed
                // artifact. Every other spec-driven service consumes normal
                // deck options, so freeze temperature and scaled supplies into
                // that task's authenticated source now.
                let materialize_environment = point_task.task.config.is_none()
                    && !matches!(point_task.task.spec, AnalysisSpec::MonteCarlo { .. })
                    && !matches!(
                        point_task.task.spec,
                        AnalysisSpec::Pss {
                            method: rspice_simulation_contract::analysis_spec::PssMethod::Shooting,
                            ..
                        }
                    );
                if materialize_environment {
                    point_decks.write_environment(
                        point_index,
                        point_task.deck_mut(run_deck),
                        &environment,
                    )?;
                }
                point_task.execution_environment = Some(environment);
            }

            point_task.label =
                run_set_point_task_label(&original_label, point, point_index, pvt_points.len());
            let point_instance_id = point_task.instance_id;
            point_task.saved_output_contracts = task
                .saved_output_contracts
                .iter()
                .map(|contract| {
                    contract
                        .rebind_analysis(point_instance_id, &point_task.task.spec)
                        .map_err(|error| {
                            PreparationError::new(
                                PreparationStage::AnalysisPlan,
                                format!(
                                    "A saved output cannot be bound to point {}/{}: {error}",
                                    point_index + 1,
                                    pvt_points.len()
                                ),
                            )
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            point_task.config_digest = point_task.payload_digest();
            task_points.push((original_identity, point_index));
            expanded.push(point_task);
        }
    }

    let producer_details = expanded
        .iter()
        .map(|task| (task.instance_id, (task.source_revision, task.config_digest)))
        .collect::<HashMap<_, _>>();
    for (task, &(_, point_index)) in expanded.iter_mut().zip(&task_points) {
        let consumer_label = task.label.clone();
        for binding in &mut task.dependency_bindings {
            let producer = identities
                .get(&(binding.producer_instance_id(), point_index))
                .copied()
                .ok_or_else(|| {
                    missing_producer(
                        &consumer_label,
                        &names,
                        binding.producer_instance_id(),
                        point_index,
                    )
                })?;
            let (revision, digest) = producer_details[&producer];
            binding.rebind_producer(producer, revision, digest);
        }
    }

    // A Monte Carlo run's trials run in trial order, each with every analysis
    // it makes, so the first trials to finish are the run's first trials and
    // the run can stop once its yield is known. Within a trial the analyses
    // keep the plan's order, so a prerequisite still runs before its
    // dependents. A corner holding an earlier run's trial draws no trial of
    // this run, so a sweep keeps its own order.
    if pvt_points
        .iter()
        .any(|point| matches!(point.monte_carlo, Some((Some(_), _))))
    {
        let mut ordered: Vec<(usize, PreparedTask)> = task_points
            .into_iter()
            .map(|(_, point_index)| point_index)
            .zip(expanded)
            .collect();
        ordered.sort_by_key(|(point_index, _)| *point_index);
        expanded = ordered.into_iter().map(|(_, task)| task).collect();
    }

    Ok(expanded)
}

/// The positions of the declared space `task` runs at, in declared order.
fn participating_positions(
    task: &PreparedTask,
    participation: &RunSetParticipation,
) -> Result<Vec<usize>, PreparationError> {
    let visited = participation.get(&task.instance_id).ok_or_else(|| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "{} was expanded before the points it runs at were resolved",
                task.label
            ),
        )
    })?;
    let mut positions: Vec<usize> = visited.iter().copied().collect();
    positions.sort_unstable();
    Ok(positions)
}

/// A dependent runs at a point its prerequisite does not.
///
/// This is the one composition participation makes possible and cannot resolve:
/// binding the consumer to the prerequisite's *other* point would cross two
/// conditions in one result and call it one solve, and dropping the consumer's
/// task would silently narrow a participation the operator declared. So it is a
/// refusal, and it names both sides — the narrowed prerequisite is the thing to
/// widen.
fn missing_producer(
    consumer_label: &str,
    names: &HashMap<AnalysisInstanceId, String>,
    producer: AnalysisInstanceId,
    point_index: usize,
) -> PreparationError {
    // The identity is kept beside the name rather than replaced by it: a name
    // is what the reader recognises, and the identity is what they can search
    // the plan for when two analyses have been given the same words.
    let named = names.get(&producer).map_or_else(
        || producer.to_string(),
        |label| format!("{label} ({producer})"),
    );
    PreparationError::new(
        PreparationStage::AnalysisPlan,
        format!(
            "{consumer_label} runs at point {}, but its prerequisite {named} does not. Let the \
             prerequisite run at every point its dependents run at, or narrow the dependent to \
             the points the prerequisite runs at.",
            point_index + 1
        ),
    )
}

/// "1 point" or "N points", so a refusal reads as a sentence.
fn point_count(count: usize) -> String {
    if count == 1 {
        "1 point".to_owned()
    } else {
        format!("{count} points")
    }
}

/// Which positions of the declared space each prepared task runs at.
///
/// One entry per task, or a refusal naming the analysis. The resolution itself
/// belongs to `run_set::participating_point_keys` — this only turns the keys it
/// returns into the positions the expansion indexes by, and attaches the
/// analysis label to whatever it refuses, because "point selection resolves to
/// nothing" is unactionable without the name of the analysis that holds it.
pub(super) fn resolve_run_set_participation(
    tasks: &[PreparedTask],
    pvt_points: &[PreparedPvtPoint],
    run_set: Option<&PreparedRunSet>,
) -> Result<RunSetParticipation, PreparationError> {
    let run_set = run_set.ok_or_else(|| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            "Points were asked for before the rows and corners were prepared",
        )
    })?;
    let points = rspice_simulation_contract::run_set::resolve(&run_set.state).ok_or_else(|| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            "The rows and corners could not be expanded into exact points",
        )
    })?;
    let positions: HashMap<&str, usize> = pvt_points
        .iter()
        .enumerate()
        .filter_map(|(index, point)| point.run_set_point_key.as_deref().map(|key| (key, index)))
        .collect();
    let nominal = run_set.nominal_point();

    let mut resolved = RunSetParticipation::with_capacity(tasks.len());
    for task in tasks {
        let keys = rspice_simulation_contract::run_set::participating_point_keys(
            &task.run_at,
            &points,
            &nominal,
        )
        .map_err(|refusal| {
            PreparationError::new(
                PreparationStage::AnalysisPlan,
                // Named against the declaration, so the refusal the
                // preparation reports and the one the studio's point
                // table prints spell the same points the same way.
                format!(
                    "{}: {}",
                    task.label,
                    refusal.named_in(&run_set.state).message
                ),
            )
        })?;
        let mut visited = HashSet::with_capacity(keys.len());
        for key in keys {
            let position = positions.get(key.as_str()).copied().ok_or_else(|| {
                PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!(
                        "{} runs at point {key}, which the prepared points do not contain",
                        task.label
                    ),
                )
            })?;
            visited.insert(position);
        }
        resolved.insert(task.instance_id, visited);
    }
    Ok(resolved)
}
