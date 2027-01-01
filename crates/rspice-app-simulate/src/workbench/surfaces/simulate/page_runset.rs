//! Corners & sweeps.
//!
//! The page is two tables. The axes table lists what the run set varies, one
//! row per axis with its values as written, and one column per named corner,
//! with the corner's tick in the first row and its value on each axis under
//! it. The point table under it lists every point those make, each with the
//! tick that runs it. Every edit is a transaction against the plan's run set
//! and one step of Undo, so what the page shows and what a run executes are
//! the same declaration read twice.
//!
//! The run set also holds what the Monte Carlo and Optimization pages set up
//! and which of the three Run uses; those pages draw from here, and each
//! page edits its part whichever mode Run uses.

use std::collections::HashMap;
use std::sync::Arc;

use egui::Ui;

use crate::simulation::plan::AnalysisKind;
use crate::state::SimulationPage;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::app_state::model::TestContentKey;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight, record_plan_refusal};
use rspice_simulation_contract::run_set::{
    self, RunMode, RunSetAction, RunSetCorner, RunSetDimension, RunSetState, RunSetTargets,
    RunSetValidation,
};

use super::page_kit;
use super::participation::PlanParticipation;
use super::run_points::{PointTable, SupplyShares, axis_units};

mod axes;
mod bar;
mod exchange;
mod kept_trials;
mod monte_carlo;
mod optimization;
mod points;
mod sources;

pub use sources::{AxisSource, SupplyLevels, axis_sources, supply_shares};
#[cfg(test)]
mod tests;

pub(crate) use axes::add_trial_corner;
#[cfg(test)]
pub(crate) use axes::selected_corner;
pub(super) use bar::{BarPresses, bar, hold_presses, mode_note};

/// What the page keeps between frames. Runtime-only: a half-typed cell, a
/// filter or a menu is never plan data.
#[derive(Debug, Clone, Default)]
pub struct RunSetPage {
    /// The expansion of the declared space, kept until what it was made
    /// from changes.
    memo: RunSetExpansionMemo,
    axes: axes::AxesTable,
    points: points::PointsTable,
    optimization: optimization::OptimizationPage,
    monte_carlo: monte_carlo::MonteCarloPage,
    /// What was pressed on the page's buttons in Simulate's bar this frame,
    /// applied once the tables have been drawn.
    pressed: BarPresses,
}

impl RunSetPage {
    /// Which points each enabled analysis runs at: the participation the
    /// page's expansion was priced with, so the Analyses page and this one
    /// read one expansion, made again only when what it was made from
    /// changes.
    pub(super) fn participation(&mut self, model: &Model) -> Arc<PlanParticipation> {
        Arc::clone(&self.memo.read(model).expansion.participation)
    }
}

/// What one of the run set's pages last refused and still shows, with why,
/// and which page that is.
pub(super) fn refused_field(page: &RunSetPage) -> Option<(SimulationPage, String)> {
    let on = |page: SimulationPage| move |reason: String| (page, reason);
    axes::refused_field(&page.axes)
        .map(on(SimulationPage::RunSet))
        .or_else(|| {
            monte_carlo::refused_field(&page.monte_carlo).map(on(SimulationPage::MonteCarlo))
        })
        .or_else(|| {
            optimization::refused_field(&page.optimization).map(on(SimulationPage::Optimization))
        })
}

/// Corners & sweeps: the axes and corners, and the points they make,
/// whichever mode Run uses.
pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    show_page(ui, cx, |ui, cx| {
        let frame = RunSetFrame::resolve_with(cx.model, &mut cx.state.run_set.memo);
        let design = trial_design_of(cx.model);
        axes::show(ui, cx, &frame, design);
        let supplies =
            axes::supply_facts(&cx.model.sim_setup.run_set, &frame.expansion.participation);
        let warnings = frame.validation.warnings.iter();
        let notes: Vec<&str> = supplies
            .iter()
            .map(String::as_str)
            .chain(warnings.map(|warning| warning.message.as_str()))
            .collect();
        table_notes(ui, &notes);
        axes::trial_warnings(ui, &cx.model.sim_setup.run_set, design);
        points::show(ui, cx, &frame);
    });
}

/// What the table above does not say of its rows, a sentence each: they
/// start where its first column does and stand clear of its last rule.
fn table_notes(ui: &mut Ui, notes: &[&str]) {
    if notes.is_empty() {
        return;
    }
    let inset = egui::vec2(
        rspice_ui_kit::panels::PANEL_INSET,
        crate::ui::tokens::FORM_ROW_GAP,
    );
    egui::Frame::NONE.inner_margin(inset).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = crate::ui::tokens::FORM_ROW_GAP;
        for note in notes {
            let _ = page_kit::note_line(ui, note, page_kit::Tone::Dim);
        }
    });
}

/// The Monte Carlo page: how the trials are drawn, and what they vary.
pub(super) fn show_monte_carlo(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    show_page(ui, cx, monte_carlo::show);
}

/// The Optimization page: what is tuned, and toward which goals.
pub(super) fn show_optimization(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    show_page(ui, cx, optimization::show);
}

/// One of the run set's pages drawn by `body`, then what was pressed in its
/// bar applied.
fn show_page(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    body: impl FnOnce(&mut Ui, &mut Cx<'_, SimulateFeature>),
) {
    exchange::poll(ui.ctx(), cx);
    kept_trials::poll(ui.ctx(), cx);
    let pressed = std::mem::take(&mut cx.state.run_set.pressed);
    body(ui, cx);
    // After the tables, so a cell the press took the keyboard from has been
    // committed first.
    bar::apply(ui.ctx(), cx, pressed);
}

/// Make `mode` what Run does with the open test, as one step of Undo.
pub fn set_run_mode(cx: &mut Cx<'_, SimulateFeature>, mode: RunMode) {
    if cx.model.sim_setup.run_set.mode != mode {
        let _ = commit_one(cx, RunSetAction::SetMode(mode));
    }
}

/// Why Run will not run the test in `mode`, in a few words, where that is
/// known before a run is prepared: corners and sweeps that make no points,
/// and an optimization's setup. A Monte Carlo set-up with no statistical
/// parameter of its own still draws the model files' own statistics.
pub(crate) fn not_ready(model: &Model, mode: RunMode) -> Option<String> {
    match mode {
        RunMode::SweepsAndCorners => corners_refusal(model).map(|(why, _)| why),
        RunMode::Optimization => optimization::not_ready(model).map(|why| why.words()),
        RunMode::MonteCarlo => None,
    }
}

/// Where a press on why `mode` will not run opens, as the press says it:
/// `Open Variables at rload`. Nothing where it runs.
pub(crate) fn fix_words(model: &Model, mode: RunMode) -> Option<String> {
    match mode {
        RunMode::SweepsAndCorners => corners_refusal(model).map(|(_, row)| {
            let page = SimulationPage::RunSet.label();
            match row.and_then(|id| {
                model
                    .sim_setup
                    .run_set
                    .dimension(&id)
                    .map(|row| row.name.clone())
            }) {
                Some(name) => format!("Open {page} at {name}"),
                None => format!("Open {page} at its rows"),
            }
        }),
        RunMode::Optimization => {
            optimization::not_ready(model).map(|why| optimization::fix_words(&why))
        }
        RunMode::MonteCarlo => None,
    }
}

/// Make ready the place that fixes why `mode` will not run, and return the
/// page it is on: the mode's own page where it runs.
pub(crate) fn fix_page(cx: &mut Cx<'_, SimulateFeature>, mode: RunMode) -> SimulationPage {
    match mode {
        RunMode::SweepsAndCorners => {
            if let Some((_, Some(row))) = corners_refusal(cx.model) {
                cx.state.selected_run_set_dimension = Some(row);
            }
            SimulationPage::RunSet
        }
        RunMode::Optimization => optimization::fix_page(cx),
        RunMode::MonteCarlo => SimulationPage::of_run_mode(mode),
    }
}

/// Why the rows of Corners & sweeps make no points to run, as the run set's
/// own check of them says it in a few words, `paired rows don't match`, or,
/// where the check gives none, to the end of its first clause; with the row
/// it is about, where it names one. The check reads the rows alone, not the
/// design's sources and variables they name, which the check before a run
/// reads: that walks the whole design, too much for a line the toolbar draws
/// whichever page is open.
fn corners_refusal(model: &Model) -> Option<(String, Option<String>)> {
    let error = model.swept_rows().refusal.clone()?;
    let words = error
        .short
        .map_or_else(|| first_clause(&error.message), str::to_owned);
    Some((words, error.dimension_id))
}

/// A refusal's first clause as a line goes on after a mode's name: without
/// what follows its first stop, and with a small first letter where its
/// first word is an ordinary one, not a name such as `W1` or `AC`.
fn first_clause(message: &str) -> String {
    let end = ["; ", ". "]
        .iter()
        .filter_map(|stop| message.find(stop))
        .min()
        .unwrap_or(message.len());
    let clause = message[..end].trim().trim_end_matches(['.', ';']);
    let mut letters = clause.chars();
    let Some(first) = letters.next() else {
        return String::new();
    };
    let rest = letters.as_str();
    let word = rest.split(' ').next().unwrap_or_default();
    if word.chars().all(|letter| letter.is_ascii_lowercase()) {
        first.to_lowercase().chain(rest.chars()).collect()
    } else {
        clause.to_owned()
    }
}

/// Run's refusal of the mode it uses, where [`not_ready`] says why: the
/// same words the run chip's popover shows on that mode's row. Corners &
/// sweeps that make no points are refused by the check Run makes before a
/// run, in the same refusal whole, whose press opens the row it is about.
pub(crate) fn run_refusal(model: &Model) -> Option<String> {
    let mode = model.sim_setup.run_set.mode;
    if mode == RunMode::SweepsAndCorners {
        return None;
    }
    not_ready(model, mode).map(|why| format!("{} will not run: {why}.", mode.label()))
}

/// The page an edit of the run set from `before` to `after` changed, as the
/// setup's history names its step: `None` for a change of run mode.
fn edited_page(before: &RunSetState, after: &RunSetState) -> Option<SimulationPage> {
    if before.mode != after.mode {
        None
    } else if before.monte_carlo != after.monte_carlo {
        Some(SimulationPage::MonteCarlo)
    } else if before.optimization != after.optimization {
        Some(SimulationPage::Optimization)
    } else {
        Some(SimulationPage::RunSet)
    }
}

/// The run set as Corners & sweeps draws it: its axes and corners as a sweep
/// would run them, whichever mode Run uses.
pub(crate) fn swept(state: &RunSetState) -> std::borrow::Cow<'_, RunSetState> {
    if state.mode == RunMode::SweepsAndCorners {
        std::borrow::Cow::Borrowed(state)
    } else {
        let mut swept = state.clone();
        swept.mode = RunMode::SweepsAndCorners;
        std::borrow::Cow::Owned(swept)
    }
}

/// The design's digest as it stands, where a corner holds a trial whose run
/// kept the digest of the design it ran: what says whether the circuit has
/// changed since. Read only where there is such a corner to judge.
fn trial_design_of(model: &Model) -> Option<crate::product::ContentDigest> {
    model
        .sim_setup
        .run_set
        .corners
        .iter()
        .any(|corner| {
            corner
                .sample
                .as_ref()
                .is_some_and(|sample| sample.design.is_some())
        })
        .then(|| model.test_design_digest())
        .flatten()
}

/// Everything one frame of the page derives, derived once and kept between
/// frames until what it was made from changes ([`RunSetExpansionMemo`]).
#[derive(Clone)]
pub struct RunSetFrame {
    expansion: Arc<RunSetExpansion>,
    /// The run set checked against the plan and the design.
    pub validation: Arc<RunSetValidation>,
    boxes: Arc<BoxRefusals>,
}

/// Why pressing a box would leave an analysis running nowhere, by what the
/// box is of: a row's and a corner's by its id, a point's by its key. Empty
/// while no analysis is scoped to points.
#[derive(Debug, Default)]
struct BoxRefusals {
    axes: HashMap<String, String>,
    corners: HashMap<String, String>,
    points: HashMap<String, String>,
}

impl BoxRefusals {
    /// Each row's and each corner's box tried flipped, and the box of the
    /// last point of an analysis cleared, on a copy of the run set.
    fn of(model: &Model) -> Self {
        if !super::participation::any_scoped_to_points(model) {
            return Self::default();
        }
        let state = &model.sim_setup.run_set;
        let refused = |action| leaves_an_analysis_nowhere(model, [action]);
        Self {
            axes: state
                .dimensions
                .iter()
                .filter_map(|axis| {
                    let why = refused(RunSetAction::SetEnabled {
                        id: axis.id.clone(),
                        enabled: !axis.enabled,
                    })?;
                    Some((axis.id.clone(), why))
                })
                .collect(),
            corners: state
                .corners
                .iter()
                .filter_map(|corner| {
                    let why = refused(RunSetAction::SetCornerEnabled {
                        id: corner.id.clone(),
                        enabled: !corner.enabled,
                    })?;
                    Some((corner.id.clone(), why))
                })
                .collect(),
            points: super::participation::last_scoped_points(model)
                .into_iter()
                .filter_map(|key| {
                    let why = refused(RunSetAction::SwitchPoints {
                        keys: vec![key.clone()],
                        on: false,
                    })?;
                    Some((key, why))
                })
                .collect(),
        }
    }
}

/// What the page reads of the declared space, from one expansion of it.
struct RunSetExpansion {
    /// Every point the axes and corners make, ticked or not: the point
    /// table's rows. `None` where the declaration does not expand exactly,
    /// which the validation says why.
    points: Option<PointTable>,
    /// How many of them run: the points whose tick is on.
    on: usize,
    /// Moves with every expansion, so a sorted point table reads its rows
    /// again when a value or a tick changes.
    generation: u64,
    /// Which of the points that run each enabled analysis runs at.
    participation: Arc<PlanParticipation>,
    workload: Result<super::workload::PlanWorkload, String>,
}

/// What an expansion is made from: the axes, the corners and how they
/// combine, the nominal point among them, the plan's analyses, named by the
/// plan and the revision that set them, since every change to an analysis
/// moves it, the unit each axis is read in, which a variable's quantity
/// decides, what each source of a Supply row is set to, which the drawing
/// decides, and the sections the test reads on a row left to it.
#[derive(Clone, PartialEq)]
struct ExpansionSource {
    mode: RunMode,
    dimensions: Vec<RunSetDimension>,
    corners: Vec<RunSetCorner>,
    composition: run_set::RunSetComposition,
    nominal: run_set::NominalPoint,
    analyses: Option<(
        rspice_vocabulary::product::SimulationPlanId,
        rspice_vocabulary::product::ObjectRevision,
    )>,
    units: Vec<Option<&'static str>>,
    supplies: SupplyShares,
    test_sections: Vec<(String, String)>,
}

impl ExpansionSource {
    fn analyses_of(
        model: &Model,
    ) -> Option<(
        rspice_vocabulary::product::SimulationPlanId,
        rspice_vocabulary::product::ObjectRevision,
    )> {
        let plan = model.sim_setup.stable_analysis_plan().ok()?;
        Some((plan.id(), plan.revision()))
    }

    fn units_of(model: &Model) -> Vec<Option<&'static str>> {
        let unit_of = axis_units(model);
        model
            .sim_setup
            .run_set
            .dimensions
            .iter()
            .map(unit_of)
            .collect()
    }

    fn of(model: &Model) -> Self {
        let state = &model.sim_setup.run_set;
        Self {
            mode: state.mode,
            dimensions: state.dimensions.clone(),
            corners: state.corners.clone(),
            composition: state.composition.clone(),
            nominal: model.nominal().point.clone(),
            analyses: Self::analyses_of(model),
            units: Self::units_of(model),
            supplies: supply_shares(model),
            test_sections: test_sections(model),
        }
    }

    /// Whether `model` holds what this source holds, compared where it lies.
    fn is_in(&self, model: &Model) -> bool {
        let state = &model.sim_setup.run_set;
        self.mode == state.mode
            && self.dimensions == state.dimensions
            && self.corners == state.corners
            && self.composition == state.composition
            && self.nominal == model.nominal().point
            && self.analyses == Self::analyses_of(model)
            && self.units == Self::units_of(model)
            && self.supplies == supply_shares(model)
            && self.test_sections == test_sections(model)
    }
}

/// The page's expansion and what is read from it, kept between frames until
/// what they were made from changes: an expansion costs the size of the
/// space, and drawing 10,000 points expanded them again on every frame for
/// more than a second.
#[derive(Clone, Default)]
pub struct RunSetExpansionMemo {
    held: Option<HeldFrame>,
    /// How many expansions have been made.
    made: u64,
}

/// The last frame derived. The run set is checked against the design's own
/// sources, variables and model files, so its check is made again when any of
/// them moves; the expansion and the boxes only when what it is made from
/// does.
#[derive(Clone)]
struct HeldFrame {
    content: TestContentKey,
    source: ExpansionSource,
    frame: RunSetFrame,
}

impl std::fmt::Debug for RunSetExpansionMemo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunSetExpansionMemo")
            .field("held", &self.held.is_some())
            .field("made", &self.made)
            .finish()
    }
}

impl RunSetExpansionMemo {
    /// What `model`'s run set derives: what is held, where nothing it was
    /// made from has changed since.
    fn read(&mut self, model: &Model) -> &RunSetFrame {
        let content = model.test_content_key();
        let held = match self.held.take() {
            Some(held) if held.content == content => held,
            Some(held) if held.source.is_in(model) => {
                let validation =
                    plan_run_set_validation_from(model, &held.frame.expansion.workload);
                HeldFrame {
                    content,
                    source: held.source,
                    frame: RunSetFrame {
                        validation: Arc::new(validation),
                        ..held.frame
                    },
                }
            }
            _ => {
                self.made += 1;
                let expansion = RunSetExpansion::of(model, self.made);
                let validation = plan_run_set_validation_from(model, &expansion.workload);
                HeldFrame {
                    content,
                    source: ExpansionSource::of(model),
                    frame: RunSetFrame {
                        expansion: Arc::new(expansion),
                        validation: Arc::new(validation),
                        boxes: Arc::new(BoxRefusals::of(model)),
                    },
                }
            }
        };
        &self.held.insert(held).frame
    }
}

impl RunSetFrame {
    /// One frame's derivation with nothing kept from an earlier frame.
    pub fn resolve(model: &Model) -> Self {
        Self::resolve_with(model, &mut RunSetExpansionMemo::default())
    }

    /// One frame's derivation, reading what `memo` holds where it is still
    /// this run set's.
    pub fn resolve_with(model: &Model, memo: &mut RunSetExpansionMemo) -> Self {
        memo.read(model).clone()
    }

    /// Every point the axes and corners make, ticked or not; `None` where
    /// the declaration does not expand exactly.
    #[must_use]
    pub fn points(&self) -> Option<&PointTable> {
        self.expansion.points.as_ref()
    }

    /// How many of the points run.
    #[must_use]
    pub fn points_on(&self) -> usize {
        self.expansion.on
    }
}

impl RunSetExpansion {
    fn of(model: &Model, generation: u64) -> Self {
        let state = swept(&model.sim_setup.run_set);
        let state = state.as_ref();
        // The one expansion, made only where the machine holds the space it
        // makes; where it does not, the check says so with the numbers and
        // the table has no rows. `run_set::retained` subtracts the
        // exclusions from this list rather than composing a second one.
        let composed = run_set::space_refusal(state, &machine_here())
            .is_none()
            .then(|| run_set::compose(state))
            .flatten();
        let retained = composed
            .as_ref()
            .and_then(|points| run_set::retained(state, points))
            .unwrap_or_default();
        let participation = PlanParticipation::from_points(model, &retained);
        let workload = super::workload::PlanWorkload::resolve_with(model, state, &participation);
        Self {
            points: composed.as_deref().map(|points| {
                PointTable::from_points(points, &axis_units(model), &participation.supplies)
                    .with_test_sections(&participation.test_sections)
                    .with_nominal(participation.nominal_key.as_deref())
            }),
            on: retained.len(),
            generation,
            participation: Arc::new(participation),
            workload,
        }
    }
}

/// The run set as several actions edit it before any of them lands: a
/// control that is more than one action (a duplicate, an import, a box
/// pressed on many rows) is one step of Undo, and lands whole or not at all.
pub(super) struct RunSetEdit<'t> {
    state: RunSetState,
    targets: &'t RunSetTargets,
}

impl RunSetEdit<'_> {
    /// The run set as edited so far.
    pub(super) const fn state(&self) -> &RunSetState {
        &self.state
    }

    /// Apply `action`, or say why the run set refused it.
    pub(super) fn apply(&mut self, action: RunSetAction) -> Result<(), String> {
        let transaction = run_set::dispatch_for_plan(&mut self.state, action, self.targets);
        if transaction.was_adopted() {
            Ok(())
        } else {
            Err(transaction.refusal.map_or_else(
                || "The corners and sweeps were not changed.".to_owned(),
                |refusal| refusal.message,
            ))
        }
    }
}

/// Edit the run set by the actions `edit` applies, which returns the line
/// the plan's log describes the change by, as one step of Undo. Nothing
/// lands when any of them is refused; the refusal is said in a notice
/// and returned.
///
/// Every run-set mutation routes here so it moves the working revision,
/// leaves a receipt, and invalidates any frozen forecast rather than
/// silently racing it. An edit that removes a point some analysis is scoped
/// to is settled here, where the disappearing points can still be named —
/// see [`super::participation::reconcile_selections`]. The pre-edit space is
/// kept so a refusal restores it exactly: the space and the selections that
/// address it move together or not at all.
pub(super) fn commit_edit(
    cx: &mut Cx<'_, SimulateFeature>,
    edit: impl FnOnce(&mut RunSetEdit<'_>) -> Result<String, String>,
) -> Result<(), String> {
    commit_edit_refused_by(cx, edit, record_plan_refusal)
}

/// [`commit_edit`], with a refusal said by `refuse` in place of the status
/// line: an import, whose refusal is a notice.
pub(super) fn commit_edit_refused_by(
    cx: &mut Cx<'_, SimulateFeature>,
    edit: impl FnOnce(&mut RunSetEdit<'_>) -> Result<String, String>,
    refuse: impl Fn(&mut Cx<'_, SimulateFeature>, String),
) -> Result<(), String> {
    let targets = run_set_targets(cx.model);
    let mut space = RunSetEdit {
        state: cx.model.sim_setup.run_set.clone(),
        targets: &targets,
    };
    let line = match edit(&mut space) {
        Ok(line) => line,
        Err(reason) => {
            refuse(cx, reason.clone());
            return Err(reason);
        }
    };
    // The space and the analysis scopes it re-scopes are one step of Undo.
    let step = cx
        .model
        .setup_snapshot(SetupParts::RUN_SET.and(SetupParts::ANALYSES));
    let before = std::mem::replace(&mut cx.model.sim_setup.run_set, space.state);
    let page = edited_page(&before, &cx.model.sim_setup.run_set);
    // Judged against the edited space, then applied — the decision reads the
    // whole plan before any instance changes, so a refusal on the fourth
    // analysis cannot leave the first three already pruned.
    let prunes = match super::participation::reconcile_selections(cx.model, &before) {
        Ok(prunes) => prunes,
        Err(reason) => {
            cx.model.sim_setup.run_set = before;
            let reason = match page {
                Some(page) => format!("{reason} Nothing on {} changed.", page.label()),
                None => format!("{reason} The run mode did not change."),
            };
            refuse(cx, reason.clone());
            return Err(reason);
        }
    };
    let mut pruned = Vec::with_capacity(prunes.len());
    for prune in prunes {
        if super::participation::commit_run_at(cx, prune.id, prune.kept).is_ok() {
            pruned.push(prune.receipt_line);
        }
    }
    match cx
        .model
        .sim_setup
        .commit_active_plan_configuration_change(line)
    {
        Ok(receipt) => {
            cx.model
                .record_setup_change(page.map_or("Run mode", SimulationPage::label), step);
            invalidate_preflight(cx);
            let mut line = receipt.status_line();
            if !pruned.is_empty() {
                line.push_str(&format!(
                    " Point selections re-scoped: {}.",
                    pruned.join("; ")
                ));
            }
            cx.model.record_plan_receipt(line);
            Ok(())
        }
        Err(error) => {
            cx.model.sim_setup.run_set = before;
            let reason = error.to_string();
            refuse(cx, reason.clone());
            Err(reason)
        }
    }
}

/// Why applying `actions` to the run set would leave an analysis running at
/// none of the points it is scoped to, tried on a copy before the press, so
/// the control that makes the edit is greyed with it. `None` at once while
/// no analysis is scoped to points, and when the run set itself refuses an
/// action: the press still says that.
pub(super) fn leaves_an_analysis_nowhere(
    model: &Model,
    actions: impl IntoIterator<Item = RunSetAction>,
) -> Option<String> {
    if !super::participation::any_scoped_to_points(model) {
        return None;
    }
    // None of these edits names a variable, a source or a model file, so none
    // is checked against the design's.
    let targets = RunSetTargets::unchecked();
    let mut space = RunSetEdit {
        state: model.sim_setup.run_set.clone(),
        targets: &targets,
    };
    for action in actions {
        space.apply(action).ok()?;
    }
    super::participation::reconcile_selections_in(model, &model.sim_setup.run_set, &space.state)
        .err()
}

/// Apply one action to the plan's run set, as one step of Undo, or say why
/// it was refused.
pub(super) fn commit_one(
    cx: &mut Cx<'_, SimulateFeature>,
    action: RunSetAction,
) -> Result<(), String> {
    commit_edit(cx, |edit| {
        let before = edit.state().clone();
        let attempted = action.clone();
        edit.apply(action)?;
        Ok(attempted.describe(&before, edit.state()))
    })
}

/// Apply one action to the plan's run set, as one step of Undo. A refusal
/// is said on the status line in the words that fix it.
pub fn commit(cx: &mut Cx<'_, SimulateFeature>, action: RunSetAction) {
    let _ = commit_one(cx, action);
}

/// Sweep `parameter` of the part `part` over the values `values` writes, as
/// the canvas's Sweep value asks: the axis already setting it takes the new
/// values, or a new axis named `name` is added for it. `None` removes that
/// axis. One step of Undo either way; a refusal is said in a notice
/// and returned.
pub(crate) fn sweep_part(
    cx: &mut Cx<'_, SimulateFeature>,
    part: &rspice_vocabulary::hierarchy_path::InstancePath,
    parameter: &str,
    name: &str,
    values: Option<&str>,
) -> Result<(), String> {
    commit_edit(cx, |edit| {
        let before = edit.state().clone();
        let held = before
            .dimensions
            .iter()
            .find(|dimension| dimension.target.instance_parameter() == Some((part, parameter)))
            .map(|dimension| dimension.id.clone());
        let Some(text) = values else {
            let id = held.ok_or_else(|| format!("{name} is not swept."))?;
            let action = RunSetAction::RemoveDimension { id };
            edit.apply(action.clone())?;
            return Ok(action.describe(&before, edit.state()));
        };
        let id = match held {
            Some(id) => id,
            None => {
                edit.apply(RunSetAction::AddDimension(
                    run_set::RunSetDimensionKind::InstanceParameter,
                ))?;
                let id = edit
                    .state()
                    .dimensions
                    .last()
                    .map(|dimension| dimension.id.clone())
                    .ok_or_else(|| "The axis was not added.".to_owned())?;
                edit.apply(RunSetAction::SetTarget {
                    id: id.clone(),
                    text: format!("{part}:{parameter}"),
                })?;
                edit.apply(RunSetAction::Rename {
                    id: id.clone(),
                    name: name.to_owned(),
                })?;
                id
            }
        };
        let action = RunSetAction::SetValues {
            id: id.clone(),
            text: text.to_owned(),
        };
        edit.apply(action.clone())?;
        // An axis switched off sweeps nothing; Run is asked to sweep it.
        if edit
            .state()
            .dimensions
            .iter()
            .any(|dimension| dimension.id == id && !dimension.enabled)
        {
            edit.apply(RunSetAction::SetEnabled { id, enabled: true })?;
        }
        Ok(action.describe(&before, edit.state()))
    })
}

/// The analysis in this plan's retained dataset that holds a retained family,
/// or why no point on this page can be opened in one.
///
/// Only the metadata's presence is checked, not the expanded manifest: this
/// runs every time the point menu is drawn, and expanding a thousand-trial
/// Monte Carlo family to answer "is there one" would be a cost paid for
/// nothing.
pub fn family_target(model: &Model) -> Result<usize, &'static str> {
    let run = super::output_evidence::selected_plan_dataset(model).ok_or_else(|| {
        if model.simulation.active_run().is_some() {
            "The active dataset was not produced by this test, so its family does not describe \
             these points."
        } else {
            "No run has been retained, so there is no family to open a point in."
        }
    })?;
    // The active analysis first: the family dock renders whichever analysis is
    // selected, so preferring it keeps the hop on what the reader was already
    // looking at when that analysis has a family of its own.
    let active = model
        .simulation
        .view
        .active_analysis_idx
        .filter(|index| {
            run.analyses
                .get(*index)
                .is_some_and(|analysis| analysis.family_metadata.is_some())
        })
        .or_else(|| {
            run.analyses
                .iter()
                .position(|analysis| analysis.family_metadata.is_some())
        });
    active.ok_or(
        "The retained dataset holds no analysis with a family, so there are no members to slice.",
    )
}

/// Land in the family view narrowed to one declared point.
///
/// The family view's initial selection is its typed filter, so the point's
/// coordinates are compiled into one, clause per axis the retained family
/// actually declares. Coordinates the family does not know about are dropped
/// rather than made into a clause that fails to compile — and if nothing is
/// left, the hop refuses instead of landing on the whole family and calling
/// that the point.
pub fn open_point_in_family(
    cx: &mut Cx<'_, SimulateFeature>,
    analysis_index: usize,
    coordinates: &[(String, String, String)],
) {
    let Some(query) = family_query_for_point(cx, analysis_index, coordinates) else {
        return;
    };
    if !cx.model.simulation.select_analysis(analysis_index) {
        cx.wb.prompt_warning(
            "The retained analysis that holds the family could not be selected, so the family \
             view was left unchanged.",
        );
        return;
    }
    // Results first, so the form opens somewhere the reader can see it rather
    // than behind this page. The filter is taken once the form's command has
    // run, because opening the form seeds it from the policy in force — a
    // carried point has to survive that seeding, not race it.
    cx.wb.activate(crate::workbench::state::Workspace::Results);
    cx.wb
        .outbox
        .push(crate::workbench::framework::requests::SetFamilyFilter(
            query,
        ));
    cx.execute(ids::FAMILY_SLICING);
}

/// Compile one point into the family view's filter, or say why it cannot be.
pub fn family_query_for_point(
    cx: &mut Cx<'_, SimulateFeature>,
    analysis_index: usize,
    coordinates: &[(String, String, String)],
) -> Option<String> {
    match family_query(cx.model, analysis_index, coordinates) {
        Ok(query) => Some(query),
        Err(why) => {
            cx.wb.prompt_warning(why);
            None
        }
    }
}

/// [`family_query_for_point`]'s query, or why the point has no member to
/// open: what the point menu greys Open in Results for.
pub(crate) fn family_query(
    model: &Model,
    analysis_index: usize,
    coordinates: &[(String, String, String)],
) -> Result<String, String> {
    let manifest = model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id())
        .and_then(|plan_id| model.simulation.active_run_for_plan(plan_id))
        .and_then(|run| run.analyses.get(analysis_index))
        .and_then(|analysis| {
            rspice_results::family_projection::FamilyManifest::from_metadata(
                analysis.analysis_type,
                analysis.family_metadata.as_ref(),
            )
            .ok()
            .flatten()
        });
    let Some(manifest) = manifest else {
        return Err(
            "The retained analysis is no longer a family, so this point could not be opened in \
             the family view."
                .to_owned(),
        );
    };
    let clauses: Vec<String> = coordinates
        .iter()
        .filter_map(|(id, name, lexical)| {
            let dimension = manifest
                .dimension(id)
                .or_else(|| manifest.dimension(name))?;
            Some(format!("{} = {lexical}", dimension.id))
        })
        .collect();
    if clauses.is_empty() {
        return Err(
            "The retained family declares none of this point's axes, so there is no member to \
             open. The dataset was produced from a different declared space."
                .to_owned(),
        );
    }
    let query = clauses.join(" · ");
    match manifest.matching_source_indices(&query) {
        Ok(indices) if indices.is_empty() => Err(format!(
            "The retained family holds no member at {query}, so there is nothing to open."
        )),
        Ok(_) => Ok(query),
        Err(error) => Err(format!(
            "This point could not be expressed against the retained family: {error}"
        )),
    }
}

/// The sections the test reads of each model file whose row in the run set is
/// left empty, by the row's name, in the words of the Models page.
pub(super) fn test_sections(model: &Model) -> Vec<(String, String)> {
    let run_set = &model.sim_setup.run_set;
    run_set
        .dimensions
        .iter()
        .filter(|row| row.written().follows_test(row.kind()))
        .filter_map(|row| {
            let library = model
                .model_library_manager
                .get_library(row.target.model_file()?)?;
            let read = crate::state::model_library::corners_read(
                library,
                &model.sim_setup.model_file_choices,
            )
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            (!read.is_empty()).then(|| (row.name.clone(), read.join(" + ")))
        })
        .collect()
}

/// What an axis of this plan may name: the test's variables, the
/// independent sources drawn on the testbench and the model files the test
/// reads, with their sections.
pub fn run_set_targets(model: &Model) -> run_set::RunSetTargets {
    let test_variables = model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| model.variables_of_test(plan.id()));
    let variables = test_variables.as_ref().map(|test_variables| {
        test_variables
            .iter()
            .map(|variable| variable.name.clone())
            .collect()
    });
    let quantities = test_variables
        .as_ref()
        .map(|test_variables| run_set::quantities_of(test_variables))
        .unwrap_or_default();
    let sources = axis_sources(model)
        .into_iter()
        .filter(|source| source.on_testbench)
        .map(|source| source.reference)
        .collect();
    let model_files = model
        .files_read()
        .into_iter()
        .map(|library| run_set::ModelFileTarget {
            name: library.name.clone(),
            sections: model.plan_model_sections(&library.name),
        })
        .collect();
    run_set::RunSetTargets {
        variables,
        sources: Some(sources),
        parts: None,
        model_files: Some(model_files),
        quantities,
        machine: machine_here(),
    }
}

/// The machine this page runs on, which bounds how many points the run set
/// may make; a browser cannot say, and the engine's fixed count bounds it.
fn machine_here() -> run_set::RunSetMachine {
    rspice_simulation::execution::run_set_machine(
        rspice_simulation::execution::run_memory::machine_memory(),
    )
}

fn enabled_analysis_kinds(model: &Model) -> Vec<AnalysisKind> {
    model
        .sim_setup
        .enabled_analysis_instances()
        .map(|instance| instance.kind())
        .collect()
}

/// The exact queue cardinality of the plan over its declared space.
///
/// A projection of [`super::workload::PlanWorkload`], which is where the
/// per-analysis arithmetic lives. The scalar and the per-analysis rows are the
/// same sum read at two altitudes rather than two derivations of one queue.
pub fn exact_plan_task_count(model: &Model) -> Result<Option<usize>, String> {
    super::workload::PlanWorkload::resolve(model)?
        .total_tasks()
        .map(Some)
}

/// The most tasks any one point of the declared space actually costs.
///
/// The worst point, not the plan: summing every enabled instance's rate
/// answers a different question — what a point would cost if every analysis
/// ran at it — so a plan whose transient is nominal-only would price its
/// worst point at 8 tasks when no point in the matrix cost more than 7. The
/// cost of one point is [`super::workload::PlanWorkload::tasks_at_point`].
/// `None` where the space does not expand exactly.
#[cfg(any(test, feature = "test-support"))]
pub fn worst_point_task_cost(model: &Model) -> Option<usize> {
    let participation = super::participation::PlanParticipation::resolve(model);
    let workload = super::workload::PlanWorkload::resolve_with(
        model,
        &model.sim_setup.run_set,
        &participation,
    )
    .ok()?;
    participation
        .point_keys
        .iter()
        .map(|key| workload.tasks_at_point(&participation, key))
        .max()
}

/// The plan's run-set validation, pricing the workload for the caller.
///
/// Test-only: the route prices the workload once at its entry and hands it
/// to [`plan_run_set_validation_from`], which is the one that runs on a
/// frame.
#[cfg(any(test, feature = "test-support"))]
pub fn plan_run_set_validation(model: &Model) -> RunSetValidation {
    plan_run_set_validation_from(model, &super::workload::PlanWorkload::resolve(model))
}

/// The same validation, against a workload the frame already priced.
///
/// The point count is a product rather than a walk, but every point switched
/// off is looked up, the rows are checked against the design's sources, and
/// the exact queue cardinality it is given is the workload, which pricing
/// expands the declared space for.
fn plan_run_set_validation_from(
    model: &Model,
    workload: &Result<super::workload::PlanWorkload, String>,
) -> RunSetValidation {
    let kinds = enabled_analysis_kinds(model);
    let targets = run_set_targets(model);
    let state = swept(&model.sim_setup.run_set);
    let exact = workload
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|workload| workload.total_tasks().map(Some));
    match exact {
        Ok(exact_task_count) => {
            run_set::validate_for_plan(&state, &kinds, exact_task_count, &targets)
        }
        Err(error) => {
            let mut validation = run_set::validate_for_plan(&state, &kinds, None, &targets);
            validation.push_global_error("RUNSET-PLAN-WORKLOAD", error);
            validation
        }
    }
}
