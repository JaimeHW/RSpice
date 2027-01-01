//! The settings of a run's analyses at the points that give them others.
//!
//! Every point of a run solves the run's tasks. Where a row of Corners &
//! sweeps sets a variable an analysis's field reads, the field is another
//! number there, and so the point's task holds other settings: its request,
//! its card, and the cards it carries for the analyses that read it. Which
//! tasks a run has, what each of them is and what depends on what never
//! differ from point to point.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::{AnalysisSpec, PreparationError, PreparationStage, PreparedTask, TaskDeck};
use crate::capture_ledger::CaptureWorkload;
use crate::point_values::PointValues;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_simulation_contract::run_set::{self, NominalPoint, RunSetState};
use rspice_vocabulary::product::AnalysisInstanceId;

/// The tasks of the points whose values move a field of an analysis.
#[derive(Debug, Clone, Default)]
pub(crate) struct PointSettings {
    /// What each set of values makes of the run's tasks, at the position of
    /// each; `None` for a task it leaves as it is.
    variants: Vec<Vec<Option<PreparedTask>>>,
    /// The variant each of those points runs, by the point's key.
    of_point: HashMap<String, usize>,
}

/// Points whose tasks fix the same number of values before they solve.
pub(crate) struct PointsOfASize<'a> {
    /// The request of each of the run's tasks there, at its position.
    pub(crate) specs: Vec<&'a AnalysisSpec>,
    pub(crate) workload: CaptureWorkload,
}

impl PointSettings {
    /// What the points of `run_set` make of `tasks`, the run's own, where
    /// `values` says some move a field. `prepare` makes the tasks of the
    /// analyses it is given of a plan whose fields hold a point's numbers.
    pub(crate) fn of(
        values: &PointValues<'_>,
        run_set: &RunSetState,
        tasks: &[PreparedTask],
        prepare: &mut dyn FnMut(
            SimulationPlan,
            &HashSet<AnalysisInstanceId>,
        ) -> Result<Vec<PreparedTask>, Vec<String>>,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<Self, PreparationError> {
        // A space that does not expand is refused by what expands it.
        let Some(points) = run_set::resolve(run_set) else {
            return Ok(Self::default());
        };
        let analyses = values.analyses(run_set);
        let places = places(tasks);
        let mut settings = Self::default();
        let mut variant_of = HashMap::new();
        for point in &points {
            PreparationError::check_abort(abort)?;
            let given = values.given(point);
            let variant = match variant_of.get(&given.key()) {
                Some(variant) => *variant,
                None => {
                    let plan = values.plan_at(&given);
                    let worked_out = prepare(plan.plan.clone(), &analyses)
                        .map_err(|errors| plan.explained(errors).join("; "))
                        .and_then(|own| in_place_of(tasks, &places, &analyses, own))
                        .map_err(|error| {
                            let row = values.only_row(run_set);
                            let message = match row {
                                Some(row) => format!(
                                    "The row {} cannot run {}: {error}",
                                    row.name,
                                    point.label()
                                ),
                                None => format!("The point {} cannot run: {error}", point.label()),
                            };
                            PreparationError::new(PreparationStage::AnalysisPlan, message).about(
                                crate::preparation::PreparationSubject::RunSet {
                                    dimension_id: row.map(|row| row.id.clone()),
                                },
                            )
                        })?;
                    settings.variants.push(worked_out);
                    let variant = settings.variants.len() - 1;
                    variant_of.insert(given.key(), variant);
                    variant
                }
            };
            settings.of_point.insert(point.point_key(), variant);
        }
        Ok(settings)
    }

    /// Every task a point runs in place of one of the run's own.
    pub(super) fn tasks(&self) -> impl Iterator<Item = &PreparedTask> {
        self.variants.iter().flatten().flatten()
    }

    /// What the point with the key `point` makes of the run's tasks, by the
    /// position of each, where it makes anything of them.
    pub(super) fn at(&self, point: Option<&str>) -> Option<&[Option<PreparedTask>]> {
        let variant = self.of_point.get(point?)?;
        self.variants.get(*variant).map(Vec::as_slice)
    }

    /// The points of `run_set` parted by how many values their tasks fix
    /// before they solve, each part with the workload its points are: every
    /// point of a run that moves no field is in the one part. `profile` is
    /// how the run reads the ends of a frequency sweep.
    pub(crate) fn by_size<'a>(
        &'a self,
        tasks: &'a [PreparedTask],
        run_set: &RunSetState,
        nominal: &NominalPoint,
        profile: rspice_core::analysis::ac::AcSweepProfile,
    ) -> Vec<PointsOfASize<'a>> {
        let own = tasks.iter().map(|task| &task.task.spec).collect::<Vec<_>>();
        let sizes = |specs: &[&AnalysisSpec]| {
            specs
                .iter()
                .map(|spec| crate::output_contract::fixed_point_count(spec, profile))
                .collect::<Vec<_>>()
        };
        let mut part_of = HashMap::from([(sizes(&own), 0)]);
        let mut parts = vec![own.clone()];
        let part_of_variant = self
            .variants
            .iter()
            .map(|variant| {
                let specs = variant
                    .iter()
                    .zip(&own)
                    .map(|(task, own)| task.as_ref().map_or(*own, |task| &task.task.spec))
                    .collect::<Vec<_>>();
                *part_of.entry(sizes(&specs)).or_insert_with(|| {
                    parts.push(specs);
                    parts.len() - 1
                })
            })
            .collect::<Vec<_>>();
        let workloads = crate::capture_ledger::plan_capture_workloads(
            run_set,
            nominal,
            tasks.iter().map(|task| (task.instance_id, &task.run_at)),
            parts.len(),
            &|point| {
                self.of_point
                    .get(point)
                    .map_or(0, |variant| part_of_variant[*variant])
            },
        );
        parts
            .into_iter()
            .zip(workloads)
            .map(|(specs, workload)| PointsOfASize { specs, workload })
            .collect()
    }
}

impl PreparedTask {
    /// Run with the settings of `own`, this task as a point makes it.
    pub(super) fn take_settings_of(&mut self, own: &Self) {
        self.task.clone_from(&own.task);
        self.label.clone_from(&own.label);
        self.touchstone_export.clone_from(&own.touchstone_export);
        self.bound_observation_cards
            .clone_from(&own.bound_observation_cards);
        self.bound_state_readers
            .clone_from(&own.bound_state_readers);
        self.transient_resumes.clone_from(&own.transient_resumes);
        self.transient_state.clone_from(&own.transient_state);
    }

    /// Whether the run's deck holds this task's card: an FFT card, an
    /// authored table and a card around a transient's state are their own
    /// task's alone.
    pub(crate) fn is_carded_in_the_run_deck(&self) -> bool {
        !matches!(self.task.spec, AnalysisSpec::Fft { .. })
            && self.authored_ac_data_cards().is_none()
            && !self.reads_transient_state()
    }
}

/// Where each task stands, by the analysis that makes it and its place among
/// that analysis's tasks.
fn places(tasks: &[PreparedTask]) -> HashMap<(AnalysisInstanceId, usize), usize> {
    let mut counts = HashMap::<AnalysisInstanceId, usize>::new();
    tasks
        .iter()
        .enumerate()
        .map(|(position, task)| {
            let count = counts.entry(task.authored_instance_id).or_default();
            *count += 1;
            ((task.authored_instance_id, *count - 1), position)
        })
        .collect()
}

/// `own`, the tasks a point makes of `analyses`, each in place of the task of
/// `tasks` it stands in for.
fn in_place_of(
    tasks: &[PreparedTask],
    at: &HashMap<(AnalysisInstanceId, usize), usize>,
    analyses: &HashSet<AnalysisInstanceId>,
    own: Vec<PreparedTask>,
) -> Result<Vec<Option<PreparedTask>>, String> {
    let of_own = places(&own);
    let missing = at
        .iter()
        .filter(|(place, _)| analyses.contains(&place.0) && !of_own.contains_key(*place))
        .map(|(_, position)| *position)
        .min();
    if let Some(position) = missing {
        return Err(other_results(&tasks[position].label));
    }
    let mut stand_ins = vec![None; tasks.len()];
    let mut identities = HashMap::with_capacity(own.len());
    for (place, position) in &of_own {
        let task = &own[*position];
        let Some(stands_in_for) = at.get(place) else {
            return Err(other_results(&task.label));
        };
        identities.insert(task.instance_id, tasks[*stands_in_for].instance_id);
    }
    for (place, position) in of_own {
        let mut task = own[position].clone();
        for reader in &mut task.bound_state_readers {
            if let Some(identity) = identities.get(&reader.reader) {
                reader.reader = *identity;
            }
        }
        stand_ins[at[&place]] = Some(task);
    }
    Ok(stand_ins)
}

fn other_results(analysis: &str) -> String {
    format!(
        "{analysis} gives other results there than at the test's own values, and a run keeps the \
         same ones at every point"
    )
}

/// What the cards of a run's analyses follow in the deck its design writes.
const ANALYSIS_CARDS: &str = "* Analysis commands";

/// Where a deck holds the card of each of the run's tasks.
pub(super) struct CardLines(Vec<Option<Range<usize>>>);

impl CardLines {
    /// The card of each of `tasks` in `deck`, which holds them in the order
    /// of the tasks. A task that shares its card with the one it is made with
    /// has the same line.
    pub(super) fn of(deck: &TaskDeck, tasks: &[PreparedTask]) -> Self {
        let text = deck.shared();
        // A note on the drawing may hold a card of its own, ahead of these.
        let mut from = text.rfind(ANALYSIS_CARDS).unwrap_or(0);
        let mut last: Option<(&str, Range<usize>)> = None;
        Self(
            tasks
                .iter()
                .map(|task| {
                    let card = task.task.analysis_line.trim_end();
                    if card.is_empty() || !task.is_carded_in_the_run_deck() {
                        return None;
                    }
                    let line = line_of(text, card, from);
                    match line {
                        Some(line) => {
                            from = line.end;
                            last = Some((card, line.clone()));
                            Some(line)
                        }
                        None => last
                            .as_ref()
                            .filter(|(held, _)| *held == card)
                            .map(|(_, line)| line.clone()),
                    }
                })
                .collect(),
        )
    }

    /// Put the card of each of `settings` in place of the card of the task it
    /// stands in for, in `deck`.
    pub(super) fn write(
        &self,
        deck: &mut TaskDeck,
        tasks: &[PreparedTask],
        settings: &[Option<PreparedTask>],
    ) -> Result<(), PreparationError> {
        for ((task, own), line) in tasks.iter().zip(settings).zip(&self.0) {
            let Some(own) = own
                .as_ref()
                .filter(|own| own.task.analysis_line != task.task.analysis_line)
                .filter(|_| task.is_carded_in_the_run_deck())
            else {
                continue;
            };
            let Some(line) = line else {
                return Err(PreparationError::new(
                    PreparationStage::Netlist,
                    format!("The run's netlist does not hold the card of {}", task.label),
                ));
            };
            deck.set_line(line.clone(), own.task.analysis_line.trim_end().to_owned());
        }
        Ok(())
    }
}

/// The whole lines of `text` from `from` on that are `card`.
fn line_of(text: &str, card: &str, from: usize) -> Option<Range<usize>> {
    let mut from = from;
    while let Some(at) = text.get(from..)?.find(card).map(|at| from + at) {
        let end = at + card.len();
        let starts = at == 0 || text[..at].ends_with('\n');
        let ends = text[end..].is_empty() || text[end..].starts_with(['\n', '\r']);
        if starts && ends {
            return Some(at..end);
        }
        from = end;
    }
    None
}
