//! Per-instance run-set participation, as the Simulation Studio's surfaces
//! read it.
//!
//! Four surfaces have to agree about which points an analysis visits: the Run
//! Set page's forecast, its resolved point table, the specification registry's
//! coverage advisory, and the Analyses page's own control. None of them answers
//! by multiplying the whole plan by the whole matrix, which is exactly the
//! arithmetic participation exists to stop.
//!
//! [`PlanParticipation`] resolves it from the working plan and the working run
//! set, once for each change of either (Corners & sweeps keeps it with its
//! expansion, and the Analyses page reads that one), through the same
//! [`rspice_simulation_contract::run_set::participating_point_keys`] the prepared
//! expansion uses. Nothing here decides participation; it only reports what
//! that resolver returned, so a surface cannot disagree with the queue.

use std::collections::HashSet;

use egui::Ui;

use crate::product::AnalysisInstanceId;
use crate::state::SimulationPage;
use crate::ui::tokens;
use crate::ui::widgets::{Problem, SegmentedWidth, problem_line, search_field, segmented};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
use rspice_simulation_contract::run_set::RunSetState;

use super::page_runset::supply_shares;
use super::run_points::{PointTable, SupplyShares, axis_units, table_width, tick_table};
use rspice_simulation_contract::run_set::{self, RunSetPoint};

/// One enabled analysis instance and the points it visits.
pub struct InstanceParticipation {
    pub(super) id: AnalysisInstanceId,
    /// What the plan calls this instance. Carried rather than derived from the
    /// kind, because two analyses of one kind narrowed to different points are
    /// exactly the pair a reader has to tell apart.
    pub(super) display_name: String,
    pub(super) run_at: AnalysisRunAt,
    /// The resolved point identities, in declared order. Empty only when the
    /// participation refused, in which case `refusal` says why.
    pub(super) keys: Vec<String>,
    /// The points of the declared space it runs at, as a person chooses
    /// them: `keys` itself, but in a Monte Carlo run, which runs every trial
    /// at each of these, the points without their trials.
    pub(super) chosen: Vec<String>,
    /// Why this participation does not resolve against the declared space.
    pub(super) refusal: Option<String>,
}

/// The whole plan's participation against the working run set.
pub struct PlanParticipation {
    /// Every point the run set resolves, in declared order. Empty when the
    /// declaration does not expand exactly, which is a refusal the Run Set page
    /// already reports on its own terms.
    pub point_keys: Vec<String>,
    /// The points of the declared space, as a person chooses among them:
    /// `point_keys` itself, but in a Monte Carlo run, which runs every trial
    /// at each of these, the points without their trials.
    pub space_keys: Vec<String>,
    /// The nominal point's identity, where the run does not leave it out.
    pub nominal_key: Option<String>,
    pub instances: Vec<InstanceParticipation>,
    /// Whether the run set declares any axis at all. With none, every analysis
    /// runs once and participation is not a question the page can ask.
    pub(super) has_axes: bool,
    /// The unit each axis's values are read in, by the axis's identity: the
    /// point table shows them as the Corners & sweeps page does.
    units: Vec<(String, &'static str)>,
    /// What each source of a Supply row is set to, which the point table has
    /// a column for.
    pub(super) supplies: SupplyShares,
    /// The sections the test reads on each row left to it, by row.
    pub(super) test_sections: Vec<(String, String)>,
}

impl PlanParticipation {
    /// Resolve the working plan against the working run set.
    ///
    /// Takes the application state rather than the application: nothing here
    /// reads a frame, a controller or a document, and a resolver that took the
    /// whole app could not be called from a place holding only the state.
    pub fn resolve(model: &Model) -> Self {
        let points: Vec<RunSetPoint<'_>> =
            run_set::resolve(&model.sim_setup.run_set).unwrap_or_default();
        Self::from_points(model, &points)
    }

    /// The same report, against points the caller has already expanded.
    ///
    /// Expanding the declared space costs the size of the space, so a route
    /// that has one list in hand must not pay for another. The Run Set page
    /// composes once for its point table and hands the retained half here;
    /// [`Self::resolve`] is this with that expansion done for the caller.
    pub(super) fn from_points(model: &Model, points: &[RunSetPoint<'_>]) -> Self {
        let state = &model.sim_setup.run_set;
        let nominal = model.nominal();
        let has_axes = state.enabled_dimensions().next().is_some();
        let point_keys: Vec<String> = points.iter().map(RunSetPoint::point_key).collect();
        // A Monte Carlo run's points are its trials at each point of the
        // space; a person chooses among the points.
        let trials = state.mode == run_set::RunMode::MonteCarlo;
        let space = if trials {
            run_set::resolve_space(state).unwrap_or_default()
        } else {
            Vec::new()
        };
        let space: &[RunSetPoint<'_>] = if trials { &space } else { points };
        let space_keys: Vec<String> = space.iter().map(RunSetPoint::point_key).collect();
        let nominal_key = run_set::nominal_point_key(points, &nominal.point);
        let instances = model
            .sim_setup
            .enabled_analysis_instances()
            .map(|instance| {
                let run_at = instance.run_at().clone();
                let display_name = instance.display_name().to_owned();
                match run_set::participating_point_keys(&run_at, points, &nominal.point) {
                    Ok(keys) => InstanceParticipation {
                        id: instance.id(),
                        display_name,
                        chosen: if trials {
                            run_set::participating_point_keys(&run_at, space, &nominal.point)
                                .unwrap_or_default()
                        } else {
                            keys.clone()
                        },
                        run_at,
                        keys,
                        refusal: None,
                    },
                    // Named against the declaration before a reader sees it:
                    // the resolver can only spell an orphaned point as the
                    // value identity the selection stores, and this report is
                    // what the point table prints.
                    Err(refusal) => InstanceParticipation {
                        id: instance.id(),
                        display_name,
                        run_at,
                        keys: Vec::new(),
                        chosen: Vec::new(),
                        refusal: Some(refusal.named_in(state).message),
                    },
                }
            })
            .collect();
        let unit_of = axis_units(model);
        let units = state
            .dimensions
            .iter()
            .filter_map(|dimension| Some((dimension.id.clone(), unit_of(dimension)?)))
            .collect();
        Self {
            point_keys,
            space_keys,
            nominal_key,
            instances,
            has_axes,
            units,
            supplies: supply_shares(model),
            test_sections: super::page_runset::test_sections(model),
        }
    }

    /// The unit `dimension`'s values are read in.
    fn unit_of(&self, dimension: &run_set::RunSetDimension) -> Option<&'static str> {
        self.units
            .iter()
            .find(|(id, _)| *id == dimension.id)
            .map(|(_, unit)| *unit)
    }

    /// Whether one instance's queue contains `key`.
    ///
    /// The same resolution [`Self::analyses_at`] counts —
    /// [`rspice_simulation_contract::run_set::participating_point_keys`], whose refusal
    /// is what [`InstanceParticipation::refusal`] holds — read the same way, so
    /// one row of the point table cannot say two things about one instance. A
    /// refused participation visits nothing: it resolves to no point of the
    /// declared space at all.
    ///
    /// A refused instance answers `false` everywhere. Answering `true` to keep
    /// a per-point cost conservative would give a row whose "At" cell excluded
    /// the instance, whose "Tasks" cell charged for it, and whose hover named
    /// neither. The conservative number is taken where the budget is actually
    /// checked ([`super::workload::PlanWorkload`] prices a refused instance at
    /// the whole matrix, because pricing it at zero is how a budget silently
    /// shrinks), and the point table states that under itself rather than
    /// folding it into a cell.
    ///
    /// A run set with no axes runs everything once, so its single point holds
    /// every instance.
    pub fn instance_visits(&self, id: AnalysisInstanceId, key: &str) -> bool {
        if !self.has_axes {
            return true;
        }
        self.instances
            .iter()
            .find(|entry| entry.id == id)
            .is_none_or(|entry| {
                entry.refusal.is_none() && entry.keys.iter().any(|held| held == key)
            })
    }

    pub(super) fn for_instance(&self, id: AnalysisInstanceId) -> Option<&InstanceParticipation> {
        self.instances.iter().find(|entry| entry.id == id)
    }

    /// The enabled instances whose participation does not resolve at all.
    ///
    /// Named rather than only counted: a row that says one analysis was refused
    /// without saying which tells the reader there is a problem and not where.
    pub fn refused(&self) -> Vec<&str> {
        self.instances
            .iter()
            .filter(|entry| entry.refusal.is_some())
            .map(|entry| entry.display_name.as_str())
            .collect()
    }

    /// The enabled analyses that run at one point, by kind code.
    ///
    /// Used by the point table, where the count is the cell and the names are
    /// the hover: a row that says "4/6" without naming the two that are absent
    /// tells the reader there is a problem and not where.
    pub fn analyses_at(&self, key: &str) -> usize {
        self.instances
            .iter()
            .filter(|entry| entry.refusal.is_none() && entry.keys.iter().any(|held| held == key))
            .count()
    }
}

/// Scope one analysis to `run_at` from the Analyses page, as one step of the
/// setup's Undo. The run set's own edits settle scopes through
/// [`commit_run_at`] inside their own step.
pub(super) fn set_run_at(
    cx: &mut Cx<'_, SimulateFeature>,
    id: AnalysisInstanceId,
    run_at: AnalysisRunAt,
) -> Result<(), String> {
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let committed = commit_run_at(cx, id, run_at);
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    committed
}

/// Where the Points row of the analyses `ids` keeps why the points last
/// chosen there were refused.
fn run_at_refusal_slot(ids: &[AnalysisInstanceId]) -> egui::Id {
    egui::Id::new("analysis-run-at-refused").with(ids)
}

/// Keep, for the Points row of the analyses `ids`, the outcome of the
/// points last chosen there: why they were refused, said under the row, or
/// nothing once a choice holds.
pub(super) fn keep_run_at_outcome(
    ctx: &egui::Context,
    ids: &[AnalysisInstanceId],
    outcome: Result<(), String>,
) {
    let slot = run_at_refusal_slot(ids);
    match outcome {
        Ok(()) => ctx.data_mut(|data| data.remove::<String>(slot)),
        Err(error) => {
            let line = super::lifecycle::failure_line(&error);
            ctx.data_mut(|data| data.insert_temp(slot, line));
        }
    }
}

/// Why the points last chosen on the Points row of the analyses `ids` were
/// refused, if they were.
pub(super) fn run_at_refusal(ctx: &egui::Context, ids: &[AnalysisInstanceId]) -> Option<String> {
    ctx.data(|data| data.get_temp::<String>(run_at_refusal_slot(ids)))
}

/// Scope every analysis in `ids` to `run_at` from the editor of several
/// analyses, as one step of the setup's Undo. One already there is left
/// alone.
pub(super) fn set_runs_at(
    cx: &mut Cx<'_, SimulateFeature>,
    ids: &[AnalysisInstanceId],
    run_at: &AnalysisRunAt,
) -> Result<(), String> {
    let moving = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .map(|plan| {
            ids.iter()
                .copied()
                .filter(|id| {
                    plan.instance(*id)
                        .is_some_and(|instance| instance.run_at() != run_at)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let committed = moving
        .iter()
        .try_for_each(|id| commit_run_at(cx, *id, run_at.clone()));
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    committed
}

/// Commit one analysis's run-set participation.
///
/// Deliberately the same shape as [`super::lifecycle::commit_numeric_override`]:
/// participation is a plan mutation like any other, so it goes through
/// `set_run_at`'s transaction, leaves a receipt, refreshes the projections and
/// invalidates preflight through the one path every editor uses. That is what
/// satisfies the staleness contract by construction — an authorized preflight
/// cannot be followed by a narrowing and then a dispatch of a queue nothing
/// checked.
pub(super) fn commit_run_at(
    cx: &mut Cx<'_, SimulateFeature>,
    id: AnalysisInstanceId,
    run_at: AnalysisRunAt,
) -> Result<(), String> {
    let result = match cx.model.sim_setup.stable_analysis_plan_mut() {
        Ok(plan) => plan.set_run_at(id, run_at).map_err(|error| {
            rspice_simulation_contract::plan_dependency::error_sentence(plan, &error)
        }),
        Err(error) => Err(error),
    };
    match result {
        Ok(receipt) => {
            super::lifecycle::invalidate_after_analysis_edit(cx);
            cx.model
                .record_plan_receipt(super::lifecycle::receipt_line(&receipt));
            Ok(())
        }
        Err(error) => {
            crate::workbench::simulate::record_plan_refusal(
                cx,
                super::lifecycle::failure_line(&error),
            );
            Err(error)
        }
    }
}

// -------------------------------------------------- the instance's control

/// How the Points row names each mode, as the list's Runs at column does.
pub(super) const RUN_AT_CHOICES: [&str; 3] = ["All points", "Nominal", "Chosen"];

/// The filter's width beside the modes over the point table.
const FILTER_WIDTH: f32 = 160.0;

/// What the Points row shows for `entry`: the mode, and for chosen points
/// how many of the run set's `matrix` points are chosen.
pub(super) fn run_at_value(entry: &InstanceParticipation, matrix: usize) -> String {
    match entry.run_at {
        AnalysisRunAt::AllPoints => RUN_AT_CHOICES[0].to_owned(),
        AnalysisRunAt::NominalPoint => RUN_AT_CHOICES[1].to_owned(),
        AnalysisRunAt::SelectedPoints(_) => {
            format!("{}: {} of {matrix}", RUN_AT_CHOICES[2], entry.chosen.len())
        }
    }
}

/// The Analyses page's own participation control, the Points row under the
/// editor's Run at band. It opens over the editor: the three modes, a filter,
/// and the run set's point table with a box on every point the analysis runs
/// at. A box pressed chooses the points; a mode pressed sets the mode.
///
/// It sits with the editor rather than in the analysis form because it is not
/// a property of the analysis kind: every kind has one, none of them spell it
/// differently, and a copy per form is thirty-odd places for the three options
/// to drift apart.
///
/// The row is only drawn where it means something. With no run-set axis
/// enabled every analysis runs exactly once, and a three-way choice about which
/// of one point to run at would be a control whose every setting is the same
/// run.
pub(super) fn participation_row(
    ui: &mut Ui,
    resolved: &PlanParticipation,
    run_set: &RunSetState,
    id: AnalysisInstanceId,
) -> Option<AnalysisRunAt> {
    if !resolved.has_axes {
        return None;
    }
    let matrix = resolved.space_keys.len();
    let entry = resolved.for_instance(id)?;
    let current = run_at_value(entry, matrix);
    // The panel opens from the editor's left edge, never wider than it.
    let editor = ui.max_rect().x_range();
    // Built while the panel is open, once a frame, rather than on every
    // frame the row is drawn.
    let built = std::cell::OnceCell::new();
    let table = || {
        built.get_or_init(|| {
            PointTable::of_in(
                run_set,
                &|dimension| resolved.unit_of(dimension),
                &resolved.supplies,
            )
            .with_test_sections(&resolved.test_sections)
        })
    };
    let picked = rspice_ui_kit::panels::property_row_control(ui, "Points", |ui| {
        let width = super::analysis_form::choice_width(ui);
        crate::ui::widgets::select_panel(
            ui,
            "analysis-run-at",
            "Points",
            &current,
            width,
            |ui| {
                let wide = panel_width(ui, table()).min(editor.span());
                egui::Rangef::new(editor.min, editor.min + wide)
            },
            |ui, room| point_panel(ui, id, entry, table(), room),
        )
        .1
        .flatten()
    });
    if let Some(refusal) = entry.refusal.as_deref() {
        problem_line(ui, Problem::Failure, refusal);
    } else if let Some(refused) = run_at_refusal(ui.ctx(), &[id]) {
        problem_line(ui, Problem::Failure, &refused);
    }
    picked
}

/// How wide the Points row's panel stands: as wide as its widest row, the
/// modes beside the filter or the point table with every column at its
/// words' width.
fn panel_width(ui: &Ui, table: &PointTable) -> f32 {
    let gap = tokens::FORM_ROW_GAP;
    // The row's margin on each side, and the gap between the two.
    let modes = gap * 2.0
        + crate::ui::widgets::segmented_natural_width(ui, &RUN_AT_CHOICES)
        + gap * 2.0
        + FILTER_WIDTH;
    modes.max(table_width(ui, table))
}

/// What the Points row opens: the modes and the filter on one line, then
/// the point table under them, `room` tall at most.
fn point_panel(
    ui: &mut Ui,
    id: AnalysisInstanceId,
    entry: &InstanceParticipation,
    table: &PointTable,
    room: f32,
) -> Option<AnalysisRunAt> {
    let filter_id = egui::Id::new("analysis-run-at-filter").with(id);
    let mut query = ui
        .data_mut(|data| data.get_temp::<String>(filter_id))
        .unwrap_or_default();
    let mode = match entry.run_at {
        AnalysisRunAt::AllPoints => 0,
        AnalysisRunAt::NominalPoint => 1,
        AnalysisRunAt::SelectedPoints(_) => 2,
    };
    let mut picked = None;
    let top = ui.cursor().top();
    egui::Frame::NONE
        .inner_margin(egui::Margin::same(tokens::FORM_ROW_GAP as i8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::FORM_ROW_GAP * 2.0;
                let mut chosen = mode;
                if segmented(
                    ui,
                    "analysis-run-at-mode",
                    &RUN_AT_CHOICES,
                    &mut chosen,
                    SegmentedWidth::Natural,
                ) && chosen != mode
                {
                    picked = Some(match chosen {
                        0 => AnalysisRunAt::AllPoints,
                        1 => AnalysisRunAt::NominalPoint,
                        // The points it runs at now, to take from or add to.
                        _ => AnalysisRunAt::SelectedPoints(entry.chosen.clone()),
                    });
                }
                search_field(
                    ui,
                    filter_id.with("field"),
                    "Filter points",
                    "Filter",
                    FILTER_WIDTH,
                    &mut query,
                );
            });
        });
    ui.data_mut(|data| data.insert_temp(filter_id, query.clone()));
    let shown = table.matching(&query);
    let mut ticked = entry.chosen.clone();
    let used = ui.cursor().top() - top;
    let changed = tick_table(
        ui,
        "workbench.simulate.run_at_points",
        table,
        &shown,
        &mut ticked,
        (room - used).max(0.0),
    );
    // The last box cannot be cleared: an analysis that runs at no point
    // produces nothing. Said under the table until the next choice.
    let refused_id = filter_id.with("refused");
    if changed {
        let refused = ticked.is_empty();
        ui.data_mut(|data| data.insert_temp(refused_id, refused));
        if !refused {
            picked = Some(AnalysisRunAt::SelectedPoints(ticked));
        }
    }
    if picked.is_some() {
        ui.data_mut(|data| data.insert_temp(refused_id, false));
    } else if ui.data_mut(|data| data.get_temp::<bool>(refused_id).unwrap_or(false)) {
        problem_line(
            ui,
            Problem::Failure,
            "An analysis runs at one point at least: tick another first, or choose Nominal.",
        );
    }
    picked
}

// ------------------------------------------- reconciling a run-set edit

/// One instance's selection, narrowed to the points an edited run set kept.
pub struct PendingPrune {
    pub(super) id: AnalysisInstanceId,
    /// What the selection becomes.
    pub(super) kept: AnalysisRunAt,
    /// The line the receipt carries, naming the points that were dropped.
    pub(super) receipt_line: String,
}

/// Bring every point selection back into agreement with an edited run set.
///
/// A run-set edit can remove a point an instance was scoped to. Leaving the
/// stale identity behind would make the instance refuse at every later
/// preflight with a message about a point nobody can find, so the edit settles
/// it at the moment the points that are disappearing can still be named.
///
/// Two outcomes, and which one applies is decided by what is left rather than
/// by how much was removed. A selection that keeps at least one point is
/// *pruned*, and the receipt names the dropped points — the operator's
/// declaration survives the edit as closely as the new space allows. A
/// selection that would keep nothing is a *refusal*: applying it would leave an
/// analysis that runs nowhere, which is a disabled analysis, and no run-set
/// edit should silently disable one.
///
/// An analysis that is switched off runs nowhere already, so it refuses
/// nothing: one that would keep no point goes back to every point, and the
/// receipt says so.
///
/// Nothing here is silent. Every path either names what it dropped or refuses.
///
/// This decides and does not apply. Every instance is judged before any of them
/// is changed, because a refusal found on the fourth analysis must not leave the
/// first three already pruned — and separating the two also keeps the whole
/// judgement readable from the state alone.
/// How many dropped points a refusal names before it counts the rest.
///
/// A supply axis switched off drops every point at once, and the whole list is
/// neither readable nor the thing the operator has to decide. Enough to
/// recognize which corner of the space went, then the count.
const NAMED_DROPPED_POINTS: usize = 4;

/// The points `keys` name, spelled the way the point table's `Point` column
/// spells them.
///
/// The refusal names points as the table does, never by their keys
/// (`dimension-003-value-1e-12` and its siblings), which name a row the
/// operator can see on the page under a completely different name and leave
/// them nothing to act on.
fn dropped_point_names(state: &run_set::RunSetState, keys: &[String]) -> String {
    let named = keys
        .iter()
        .take(NAMED_DROPPED_POINTS)
        .map(|key| run_set::point_key_label(state, key))
        .collect::<Vec<_>>()
        .join(", ");
    match keys.len().checked_sub(NAMED_DROPPED_POINTS) {
        Some(rest) if rest > 0 => format!("{named}, and {rest} more"),
        _ => named,
    }
}

/// The analyses scoped to points the edited run set no longer makes: each
/// is narrowed to what is left, or the edit is refused where nothing is.
/// `before` is the run set as it was before the edit, which still declares
/// the points that went, so the refusal can name them.
pub fn reconcile_selections(
    model: &Model,
    before: &run_set::RunSetState,
) -> Result<Vec<PendingPrune>, String> {
    reconcile_selections_in(model, before, &model.sim_setup.run_set)
}

/// Whether an enabled analysis runs only at points it was scoped to: only
/// then can an edit of the run set leave one running nowhere.
pub(super) fn any_scoped_to_points(model: &Model) -> bool {
    model
        .sim_setup
        .enabled_analysis_instances()
        .any(|instance| matches!(instance.run_at(), AnalysisRunAt::SelectedPoints(_)))
}

/// The points the run set makes that are the last an enabled analysis is
/// scoped to: clearing one's box would leave that analysis running nowhere.
pub(super) fn last_scoped_points(model: &Model) -> HashSet<String> {
    if !any_scoped_to_points(model) {
        return HashSet::new();
    }
    let Some(points) = run_set::resolve_space(&model.sim_setup.run_set) else {
        return HashSet::new();
    };
    let declared: HashSet<String> = points.iter().map(RunSetPoint::space_key).collect();
    let mut last = HashSet::new();
    for instance in model.sim_setup.enabled_analysis_instances() {
        let AnalysisRunAt::SelectedPoints(keys) = instance.run_at() else {
            continue;
        };
        let mut kept = keys.iter().filter(|key| declared.contains(*key));
        if let (Some(only), None) = (kept.next(), kept.next()) {
            last.insert(only.clone());
        }
    }
    last
}

/// [`reconcile_selections`] against `after`, an edited copy of the run set
/// not yet committed: what a control asks before its press.
pub(super) fn reconcile_selections_in(
    model: &Model,
    before: &run_set::RunSetState,
    after: &run_set::RunSetState,
) -> Result<Vec<PendingPrune>, String> {
    // A selection names points of the declared space, which a Monte Carlo
    // run draws its trials at, never the trials themselves.
    let Some(points) = run_set::resolve_space(after) else {
        // A space that does not expand exactly names no points, so there is
        // nothing to judge a selection against. The Run Set page already
        // refuses such a declaration on its own terms.
        return Ok(Vec::new());
    };
    let declared: HashSet<String> = points.iter().map(RunSetPoint::space_key).collect();

    let mut prunes = Vec::new();
    let Some(plan) = model.sim_setup.analysis_plan.as_ref() else {
        return Ok(prunes);
    };
    for instance in plan.instances() {
        let AnalysisRunAt::SelectedPoints(keys) = instance.run_at() else {
            continue;
        };
        let (kept, dropped): (Vec<String>, Vec<String>) =
            keys.iter().cloned().partition(|key| declared.contains(key));
        if dropped.is_empty() {
            continue;
        }
        let named = dropped_point_names(before, &dropped);
        if kept.is_empty() && !instance.enabled() {
            prunes.push(PendingPrune {
                id: instance.id(),
                receipt_line: format!(
                    "\"{}\", which is switched off, lost every point it was scoped to ({named}) \
                     and is set to run at all points",
                    instance.display_name(),
                ),
                kept: AnalysisRunAt::AllPoints,
            });
            continue;
        }
        if kept.is_empty() {
            return Err(format!(
                "This edit removes every point \"{}\" runs at ({named}). It would leave that \
                 analysis running nowhere. Let it run at more points first, or switch it off.",
                instance.display_name(),
            ));
        }
        prunes.push(PendingPrune {
            id: instance.id(),
            receipt_line: format!(
                "\"{}\" dropped {} point{} it was scoped to ({named}) and now runs at {}",
                instance.display_name(),
                dropped.len(),
                if dropped.len() == 1 { "" } else { "s" },
                kept.len(),
            ),
            kept: AnalysisRunAt::SelectedPoints(kept),
        });
    }
    Ok(prunes)
}
