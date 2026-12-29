//! Reference: the run Verify reads, against a reference run of the same plan.
//!
//! One table of every check the two runs share — each measurement and, when
//! the plan compares them, each waveform — stating the reference value, the
//! current one, the change, the tolerance and whether the change is inside
//! it. A tolerance is edited in its cell and is the plan's as soon as it is
//! entered; a rule whose target neither run holds is a row with a problem
//! mark, deleted from its menu or with Delete. A selected waveform row opens
//! its overlay under the table.
//!
//! A run of several points has a row for each check at each of them, grouped
//! as Corners groups them, and a tolerance is the check's at all of them.
//!
//! The comparison is built again only when the run read, the reference or the
//! plan's tolerances change, never on a frame that changed none of them. It
//! renders what [`super::reference_rows`] decides and never re-derives a
//! verdict; the waveforms are compared off the frame, and their rows fill in
//! as they are.

use std::collections::HashMap;

use rspice_results::number_format::grouped_count;
use rspice_results::result_presentation::AnalysisPresentationKey;

use crate::product::{DatasetId, RunId, SimulationPlanId};
use crate::state::{
    RegressionSpecificationPolicy, RegressionTargetKind, RegressionTargetSelector,
    RegressionToleranceRule, SimulationRun, SimulationRunLifecycle,
};
use crate::workbench::state::ReferenceToleranceDraft;

use super::checks::row_menu;
use super::reference_plot::{self, ReferencePlot, Shown};
use super::reference_rows::{
    Comparing, ReferenceRow, ReferenceTally, RegressionVerdict, Runs, Section, Values,
    coverage_words, reference_rows, section,
};
use super::toolbar::{PageToolbar, RunChoice, RunRole, Summary, ToolbarAction, empty_line};
use super::verdict::{Verdict, VerdictCell};
use super::*;
use crate::ui::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, Group, LineHeights, RowKey, SortKey,
};

/// Least and greatest height of the overlay under the table.
const DETAIL_MIN_H: f32 = 220.0;
const DETAIL_MAX_H: f32 = 320.0;
/// The toolbar's one action.
const EXPORT: &str = "Export JUnit / TAP";
/// How soon a page looks again at a comparison that is still being made.
pub(crate) const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_millis(50);

/// The Reference view's comparison, kept between frames and built again only
/// when what it compares changes.
#[derive(Debug, Clone, Default)]
pub struct ReferenceComparison {
    /// The runs the reference may be, and what they were found for.
    references: Option<References>,
    /// What the comparison was built for.
    basis: Option<Basis>,
    /// The pair compared, or why there is none.
    pair: Option<Result<Compared, NoPair>>,
    /// The rows, in the order the table lists them, and the band over each
    /// run of them; no band where the runs solved one point.
    rows: Vec<ReferenceRow>,
    keys: Vec<RowKey>,
    groups: Vec<Group>,
    tally: ReferenceTally,
    /// The waveforms still being compared.
    comparing: Option<Comparing>,
    /// How many times the comparison has been built.
    builds: u64,
}

/// Two are one while they state the same.
impl PartialEq for ReferenceComparison {
    fn eq(&self, other: &Self) -> bool {
        self.references == other.references
            && self.basis == other.basis
            && self.pair == other.pair
            && self.rows == other.rows
    }
}

/// The runs a reference commit accepts against the run read now.
#[derive(Debug, Clone, PartialEq)]
struct References {
    plan: Option<SimulationPlanId>,
    current: Option<Subject>,
    retained: Vec<(RunId, SimulationRunLifecycle)>,
    /// Each run by its index in the retained runs, and its label; newest
    /// first.
    runs: Vec<(usize, String)>,
}

/// A run as a comparison knows it: one still under way takes on results, and
/// is another subject with each.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Subject {
    run: RunId,
    dataset: DatasetId,
    lifecycle: SimulationRunLifecycle,
    analyses: usize,
}

impl Subject {
    fn of(run: &SimulationRun) -> Self {
        Self {
            run: run.run_id,
            dataset: run.dataset_id,
            lifecycle: run.lifecycle,
            analyses: run.analyses.len(),
        }
    }
}

/// What a comparison compares: when none of it changed, neither did the
/// comparison. The plan's revision is not among it, for most edits of a test
/// change nothing here.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pairing {
    plan: Option<SimulationPlanId>,
    policy: RegressionSpecificationPolicy,
    reference: Option<(RunId, Option<Subject>)>,
    current: Option<Subject>,
}

#[derive(Debug, Clone, PartialEq)]
struct Basis {
    pairing: Pairing,
    rules: Vec<RegressionToleranceRule>,
}

/// The two runs of a comparison.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Compared {
    runs: Runs,
    reference: DatasetId,
    current: DatasetId,
}

/// The tolerance rules the active plan holds.
fn plan_rules(model: &Model) -> &[RegressionToleranceRule] {
    model
        .sim_setup
        .analysis_plan
        .as_ref()
        .and_then(|plan| model.workspace.content.plan_data(plan.id()))
        .map(|payload| payload.regression_tolerances.as_slice())
        .unwrap_or_default()
}

/// The runs a reference commit accepts against the run read now, by their
/// index in the retained runs, newest first.
pub(super) fn reference_runs(model: &Model) -> Vec<usize> {
    // None is accepted against a run that is itself no complete run of the
    // plan. This is asked again at every analysis a run under way gains, so
    // the others are not read whole for it.
    let judged = model.sim_setup.analysis_plan.as_ref().is_some_and(|plan| {
        model
            .simulation
            .active_run()
            .is_some_and(|run| validate_regression_run_for_plan(run, plan.id()).is_ok())
    });
    if !judged {
        return Vec::new();
    }
    let runs = &model.simulation.retained.runs;
    let mut eligible = (0..runs.len())
        .filter(|index| regression_baseline_eligibility(model, runs[*index].run_id).is_ok())
        .collect::<Vec<_>>();
    eligible.sort_by(|left, right| runs[*right].id.cmp(&runs[*left].id));
    eligible
}

/// Build the comparison again if what it compares changed since it was built,
/// and take in what has been compared since the last frame. Whether some of
/// it is still being compared, so that the page looks again.
pub(crate) fn refresh(cx: &mut Cx<'_, SimulateFeature>) -> bool {
    let mut comparison = std::mem::take(&mut cx.state.verification.reference);
    comparison.refresh(cx.model, cx.state);
    let comparing = comparison.comparing.is_some();
    cx.state.verification.reference = comparison;
    comparing
}

impl ReferenceComparison {
    /// How the comparison stands, and the reference run's number; `None`
    /// while the run read and its reference make no pair.
    pub(crate) fn tally(&self) -> Option<(ReferenceTally, u64)> {
        self.compared()
            .map(|compared| (self.tally, compared.runs.reference))
    }

    fn compared(&self) -> Option<&Compared> {
        self.pair.as_ref()?.as_ref().ok()
    }

    fn refresh(&mut self, model: &Model, simulate: &SimulateState) {
        self.find_references(model);
        let pairing = Pairing {
            plan: model
                .sim_setup
                .analysis_plan
                .as_ref()
                .map(crate::simulation::plan::SimulationPlan::id),
            policy: active_regression_specification_policy(model),
            reference: active_regression_baseline(model, simulate).map(|id| {
                (
                    id,
                    model
                        .simulation
                        .retained
                        .run_by_stable_id(id)
                        .map(Subject::of),
                )
            }),
            current: model.simulation.active_run().map(Subject::of),
        };
        let rules = plan_rules(model);
        if self
            .basis
            .as_ref()
            .is_none_or(|basis| basis.pairing != pairing || basis.rules != rules)
        {
            let same_runs = self.basis.as_ref().is_some_and(|basis| {
                (basis.pairing.reference, basis.pairing.current)
                    == (pairing.reference, pairing.current)
            });
            self.basis = Some(Basis {
                pairing,
                rules: rules.to_vec(),
            });
            self.builds += 1;
            self.build(model, simulate, pairing.policy, same_runs);
        }
        if let (Some(comparing), Some(Ok(compared))) = (&mut self.comparing, &self.pair) {
            if !comparing.advance(&mut self.rows, compared.runs) {
                self.comparing = None;
            }
            self.tally = ReferenceTally::of(&self.rows);
        }
    }

    fn find_references(&mut self, model: &Model) {
        let plan = model
            .sim_setup
            .analysis_plan
            .as_ref()
            .map(crate::simulation::plan::SimulationPlan::id);
        let current = model.simulation.active_run().map(Subject::of);
        let runs = &model.simulation.retained.runs;
        let known = |run: &SimulationRun| (run.run_id, run.lifecycle);
        if self.references.as_ref().is_some_and(|found| {
            found.plan == plan
                && found.current == current
                && found.retained.iter().copied().eq(runs.iter().map(known))
        }) {
            return;
        }
        self.references = Some(References {
            plan,
            current,
            retained: runs.iter().map(known).collect(),
            runs: reference_runs(model)
                .into_iter()
                .map(|index| (index, runs[index].label.clone()))
                .collect(),
        });
    }

    /// Make the rows, keeping from the last ones what was compared under the
    /// same tolerance where `same_runs` are compared, and start on the rest.
    fn build(
        &mut self,
        model: &Model,
        simulate: &SimulateState,
        policy: RegressionSpecificationPolicy,
        same_runs: bool,
    ) {
        if let Some(comparing) = self.comparing.take() {
            comparing.cancel();
        }
        let rows = std::mem::take(&mut self.rows);
        let kept = if same_runs {
            std::mem::take(&mut self.keys)
                .into_iter()
                .zip(rows)
                .filter(|(_, row)| matches!(row.values, Values::Waveform { found: Some(_), .. }))
                .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };
        self.keys.clear();
        self.groups.clear();
        self.tally = ReferenceTally::default();
        let (reference, current) = match regression_run_pair(model, simulate) {
            Ok(pair) => pair,
            Err(why) => {
                self.pair = Some(Err(why));
                return;
            }
        };
        self.rows = reference_rows(reference, current, plan_rules(model), policy);
        self.keys = row_keys(&self.rows);
        for (row, key) in self.rows.iter_mut().zip(&self.keys) {
            if let Some(known) = kept.get(key)
                && row.rule == known.rule
            {
                *row = known.clone();
            }
        }
        self.groups = sections(&self.rows);
        self.tally = ReferenceTally::of(&self.rows);
        self.comparing = Comparing::start(&self.rows, reference, current);
        self.pair = Some(Ok(Compared {
            runs: Runs {
                reference: reference.id,
                current: current.id,
            },
            reference: reference.dataset_id,
            current: current.dataset_id,
        }));
    }

    /// Whether the runs solved more than one point, so a row names its own.
    fn has_points(&self) -> bool {
        !self.groups.is_empty()
    }

    /// Wait until every waveform is compared, for a test that reads the rows.
    #[cfg(test)]
    pub(super) fn settle(&mut self, model: &Model, simulate: &SimulateState) {
        let started = std::time::Instant::now();
        self.refresh(model, simulate);
        while self.comparing.is_some() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "the waveforms are compared"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
            self.refresh(model, simulate);
        }
    }
}

/// What each row is known by when the rows change: what it compares, and at
/// which point.
fn row_keys(rows: &[ReferenceRow]) -> Vec<RowKey> {
    let mut seen = HashMap::<String, usize>::new();
    rows.iter()
        .map(|row| {
            let kind = match row.values {
                Values::Measurement { .. } => "measurement",
                Values::Waveform { .. } => "waveform",
                Values::Gap { .. } => "gap",
            };
            let mut identity = row.target.as_ref().map_or_else(
                || format!("{kind} {}", row.name),
                |target| {
                    format!(
                        "{kind} {:?} {} {} {}",
                        target.source_domain,
                        target.source_instance_id,
                        target.name,
                        target.occurrence
                    )
                },
            );
            if let Some(point) = row.point.as_ref().and_then(|point| point.name.as_deref()) {
                identity.push_str(" @ ");
                identity.push_str(point);
            }
            let count = seen.entry(identity.clone()).or_default();
            *count += 1;
            RowKey::Text(if *count == 1 {
                identity
            } else {
                format!("{identity} #{count}")
            })
        })
        .collect()
}

/// The band over each section's rows, as Corners groups its points; none
/// where every row is of the nominal point.
fn sections(rows: &[ReferenceRow]) -> Vec<Group> {
    let mut groups = Vec::new();
    let mut last = None;
    for (index, row) in rows.iter().enumerate() {
        let own = row.point.as_ref().map(|point| section(point.kind));
        if index > 0 && last == Some(own) {
            continue;
        }
        last = Some(own);
        groups.push(Group::new(
            match own {
                Some(Section::Nominal) => "Nominal",
                Some(Section::Corners) => "Corners",
                Some(Section::SweepPoints) => "Sweep points",
                Some(Section::Trials) => "Trials",
                None => "No target",
            },
            index,
        ));
    }
    if rows.iter().any(|row| {
        row.point
            .as_ref()
            .is_some_and(|point| section(point.kind) != Section::Nominal)
    }) {
        groups
    } else {
        Vec::new()
    }
}

pub(super) fn reference_view(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    if refresh(cx) {
        ui.ctx().request_repaint_after(LOOK_AGAIN);
    }
    let comparison = &cx.state.verification.reference;
    let reference = active_regression_baseline(cx.model, cx.state);
    let candidates = comparison
        .references
        .as_ref()
        .map(|found| found.runs.clone())
        .unwrap_or_default();
    let runs = RunChoice {
        selected: reference
            .and_then(|id| {
                cx.model
                    .simulation
                    .retained
                    .runs
                    .iter()
                    .position(|run| run.run_id == id)
            })
            .filter(|index| candidates.iter().any(|(candidate, _)| candidate == index)),
        candidates,
        role: RunRole::Reference,
    };
    let summary = comparison.tally().map(|(tally, reference)| {
        let form = |text: String| {
            if tally.outside > 0 {
                Summary::failing(text)
            } else {
                Summary::plain(text)
            }
        };
        let words = tally.words();
        form(format!("{words} \u{00b7} against Run {reference}"))
            .or_shorter(vec![form(words)])
            .of_run(cx.model.changed_since_shown_run())
    });
    let actions = [ToolbarAction::new(EXPORT)
        .enabled(comparison.compared().is_some() && comparison.comparing.is_none())
        .disabled_reason(if comparison.compared().is_some() {
            "The waveforms are still being compared."
        } else {
            "There is no comparison to export."
        })];
    let output = PageToolbar {
        title: VerificationPage::Reference.label(),
        runs: &runs,
        summary,
        actions: &actions,
        views: None,
    }
    .show(ui);
    if let Some(index) = output.run
        && Some(index) != runs.selected
    {
        let result = choose_reference(cx, index);
        record_action(&mut cx.state.verification, result);
    }
    if output.action == Some(0)
        && let Err(problem) = export(cx)
    {
        cx.state.verification.action_problem = Some(problem);
    }
    action_problem_line(ui, cx.model, cx.state);

    let session = &mut cx.state.verification;
    let comparison = &session.reference;
    let Some(compared) = comparison.compared().copied() else {
        let _ = empty_line(ui, &empty_text(comparison), None);
        return;
    };
    let rows = &comparison.rows;
    if rows.is_empty() {
        let _ = empty_line(
            ui,
            "The two runs share no measurement or waveform to compare.",
            None,
        );
        return;
    }

    let points = comparison.has_points();
    let tolerance = tolerance_column(points);
    // A check is a row at each point, so the row being edited is known by its
    // key.
    let row_of = |key: &RowKey| comparison.keys.iter().position(|own| own == key);
    let mut draft = session.reference_edit.take().filter(|draft| {
        row_of(&draft.row).is_some_and(|row| {
            rows[row].editable() && rows[row].target.as_ref() == Some(&draft.target)
        })
    });
    let editor = draft.as_mut().and_then(|draft| {
        Some(CellEditor {
            row: row_of(&draft.row)?,
            column: tolerance,
            text: &mut draft.text,
            focus: std::mem::take(&mut draft.focus),
        })
    });
    let overlay = session
        .reference_table
        .selected_row()
        .and_then(|row| rows.get(row))
        .is_some_and(|row| matches!(row.values, Values::Waveform { .. }));
    let body = ui.available_height();
    let detail = if overlay {
        (body * 0.45).clamp(DETAIL_MIN_H, DETAIL_MAX_H)
    } else {
        0.0
    };
    let columns = reference_columns(points);
    let response = DataTable::new("verify.reference", &columns, rows.len())
        .state(&mut session.reference_table)
        .keys(&comparison.keys)
        .groups(&comparison.groups)
        .freeze(1 + usize::from(points))
        .pin_when_narrow(tolerance + 1)
        .editing(editor)
        .max_height((body - detail - 1.0).max({
            let lines = LineHeights::grid(&Tokens::get(ui.ctx()));
            lines.head + lines.row
        }))
        .show(ui, |index| row_cells(&rows[index], points, compared.runs));
    if response.selection_changed {
        ui.ctx().request_repaint();
    }

    let mut entered = None;
    match response.edited {
        Some(EditOutcome::Cancel) => draft = None,
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some(open) = draft.take()
                && open.text.trim() != open.seed.trim()
            {
                entered = Some(open);
            }
        }
        None => {}
    }
    if let Some((index, column)) = response.edit
        && column == tolerance
        && let Some(row) = rows.get(index).filter(|row| row.editable())
        && let Some(target) = row.target.clone()
    {
        let seed = row
            .rule
            .as_ref()
            .map(format_tolerance_rule)
            .unwrap_or_default();
        draft = Some(ReferenceToleranceDraft {
            row: comparison.keys[index].clone(),
            target,
            text: seed.clone(),
            seed,
            focus: true,
        });
    }

    let mut deleted = None;
    let request = response
        .context_menu
        .filter(|request| rows.get(request.cell.row).is_some_and(ReferenceRow::orphan));
    if let Some((row, _)) = row_menu(ui, "verify.reference", request, |_| vec![("Delete", ())]) {
        deleted = Some(row);
    }
    let selected = session.reference_table.selected_row();
    if response.delete
        && let Some(row) = selected.filter(|row| rows.get(*row).is_some_and(ReferenceRow::orphan))
    {
        deleted = Some(row);
    }
    let deleted = deleted.and_then(|row| rows.get(row)?.target.clone());
    let named = |target: &RegressionTargetSelector| {
        rows.iter()
            .find(|row| row.target.as_ref() == Some(target))
            .map_or_else(|| target.name.clone(), |row| row.name.clone())
    };
    let entered = entered.map(|open| {
        let name = named(&open.target);
        (open, name)
    });

    if let Some((index, row)) = selected.and_then(|index| Some((index, rows.get(index)?)))
        && let Values::Waveform {
            reference,
            current,
            x_unit,
            ..
        } = &row.values
        && let Some((reference_run, current_run)) =
            runs_of(cx.model, comparison).filter(|(reference_run, current_run)| {
                reference_run.dataset_id == compared.reference
                    && current_run.dataset_id == compared.current
            })
    {
        let (of_reference, of_current) = (
            &reference_run.analyses[reference.analysis],
            &current_run.analyses[current.analysis],
        );
        let shown = Shown {
            row: &comparison.keys[index],
            results: (
                AnalysisPresentationKey::new(compared.reference, of_reference),
                AnalysisPresentationKey::new(compared.current, of_current),
            ),
            reference: &of_reference.waveforms[reference.waveform],
            current: &of_current.waveforms[current.waveform],
            point: row.point_name().filter(|_| points),
            x_unit,
            unit: &row.unit,
            rule: row.rule.as_ref(),
        };
        waveform_detail(ui, &mut session.reference_plot, &shown);
    }
    session.reference_edit = draft;

    if let Some((open, name)) = entered {
        match set_tolerance(cx, &open.target, &name, &open.text) {
            Ok(()) => {
                record_action(&mut cx.state.verification, Ok(()));
                ui.ctx().request_repaint();
            }
            Err(problem) => {
                record_action(
                    &mut cx.state.verification,
                    Err(format!("The tolerance of {name} was not set: {problem}.")),
                );
                cx.state.verification.reference_edit = Some(ReferenceToleranceDraft {
                    focus: true,
                    ..open
                });
            }
        }
    }
    if let Some(target) = deleted {
        let result = delete_rule(cx, &target);
        record_action(&mut cx.state.verification, result);
        ui.ctx().request_repaint();
    }
}

/// What the page says when there is no pair to compare.
fn empty_text(comparison: &ReferenceComparison) -> String {
    match &comparison.pair {
        Some(Err(NoPair::NoRun)) => {
            "No run yet. Run the test twice to compare one run against the other.".to_owned()
        }
        Some(Err(NoPair::NoReference))
            if comparison
                .references
                .as_ref()
                .is_none_or(|found| found.runs.is_empty()) =>
        {
            "Run the test again to compare against a reference.".to_owned()
        }
        Some(Err(NoPair::Because(why))) => why.clone(),
        Some(Err(NoPair::NoReference) | Ok(_)) | None => {
            "Choose a reference run to compare this run against.".to_owned()
        }
    }
}

/// Make the retained run at `index` the reference, as the plan's.
fn choose_reference(cx: &mut Cx<'_, SimulateFeature>, index: usize) -> Result<(), String> {
    let run_id = cx
        .model
        .simulation
        .retained
        .runs
        .get(index)
        .map(|run| run.run_id)
        .ok_or("That run is no longer retained.")?;
    commit_regression_baseline(cx, run_id)
        .map_err(|why| format!("The reference was not changed. {why}"))?;
    refresh(cx);
    Ok(())
}

/// Enter `text` as the tolerance of the row compared on `target`, called
/// `name`: the plan's at once, in one plan commit, and the comparison built
/// again on it.
fn set_tolerance(
    cx: &mut Cx<'_, SimulateFeature>,
    target: &RegressionTargetSelector,
    name: &str,
    text: &str,
) -> Result<(), String> {
    let rule = parse_tolerance_rule(text, target)?;
    if let Some(receipt) = commit_regression_tolerance(cx, target, rule, name)? {
        cx.model.record_plan_receipt(receipt);
    }
    refresh(cx);
    Ok(())
}

/// Delete the rule on `target`, whose target neither run holds.
fn delete_rule(
    cx: &mut Cx<'_, SimulateFeature>,
    target: &RegressionTargetSelector,
) -> Result<(), String> {
    remove_orphaned_regression_rules(cx, std::slice::from_ref(target))
        .map_err(|error| format!("The rule was not deleted: {error}."))?;
    refresh(cx);
    Ok(())
}

/// Write the comparison's JUnit and TAP documents, as it stands under the
/// tolerances in force.
fn export(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    if refresh(cx) {
        return Err("The waveforms are still being compared.".to_owned());
    }
    let (junit, tap) = documents(cx.model, &cx.state.verification.reference)?;
    export_regression_ci(cx, &junit, &tap);
    Ok(())
}

/// The JUnit and the TAP document of `comparison`.
fn documents(model: &Model, comparison: &ReferenceComparison) -> Result<(String, String), String> {
    let (reference, current) =
        runs_of(model, comparison).ok_or("There is no comparison to export.")?;
    let plan = model
        .sim_setup
        .analysis_plan
        .as_ref()
        .ok_or("No test is open.")?;
    RegressionReceipt::of(plan, plan_rules(model), reference, current)
        .and_then(|receipt| {
            regression_ci_documents(
                &receipt,
                &regression_export_cases(&comparison.rows, comparison.has_points()),
            )
        })
        .map_err(|error| format!("JUnit / TAP export failed: {error}."))
}

/// The reference and the current run of `comparison`.
fn runs_of<'m>(
    model: &'m Model,
    comparison: &ReferenceComparison,
) -> Option<(&'m SimulationRun, &'m SimulationRun)> {
    comparison.compared()?;
    let (reference, _) = comparison.basis.as_ref()?.pairing.reference?;
    Some((
        model.simulation.retained.run_by_stable_id(reference)?,
        model.simulation.active_run()?,
    ))
}

/// The column a reader edits; the Result column stands after it.
const fn tolerance_column(points: bool) -> usize {
    5 + points as usize
}

fn reference_columns(points: bool) -> Vec<Column> {
    let mut columns = vec![
        Column::name("Check", 88.0),
        Column::number("Reference", 88.0),
        Column::number("Current", 88.0),
        Column::number("\u{0394}", 96.0).tooltip("Current minus reference"),
        Column::number("\u{0394} %", 64.0).tooltip("The change as a share of the reference"),
        // A waveform's rule is a whole phrase, "abs 20m + rel 2 % · skew 20n
        // · 0 … 3u": the column grows to it, and never past it, so the result
        // stays in view beside a shorter one or none.
        Column::name("Tolerance", 120.0),
        Column::words("Result", 112.0),
    ];
    if points {
        columns.insert(1, Column::name("Point", 72.0));
        columns[tolerance_column(points)] =
            Column::name("Tolerance", 120.0).tooltip("A tolerance applies at every point");
    }
    columns
}

/// The change from `reference` to `current`, no finer than the coarser of
/// the two as printed.
fn change_text(reference: f64, current: f64, unit: &str) -> String {
    difference_text(
        current - reference,
        reference.abs().max(current.abs()),
        unit,
    )
}

fn row_cells(row: &ReferenceRow, with_point: bool, runs: Runs) -> Vec<Cell> {
    let unit = row.unit.as_str();
    let number =
        |value: f64| Cell::number(format_value(value, unit)).sort_by(SortKey::Number(value));
    let tolerance = row
        .rule
        .as_ref()
        .map_or_else(Cell::empty, |rule| Cell::text(format_tolerance_rule(rule)));
    let points = |count: usize| {
        Cell::number(format!("{} pts", grouped_count(count))).sort_by(SortKey::Number(count as f64))
    };
    let (reference, current, delta, percent, tolerance) = match &row.values {
        Values::Measurement { reference, current } => {
            let delta = current - reference;
            let percent = (*reference != 0.0).then(|| delta / reference.abs() * 100.0);
            (
                number(*reference),
                number(*current),
                Cell::number(change_text(*reference, *current, unit))
                    .sort_by(SortKey::Number(delta)),
                percent.map_or_else(Cell::absent, |percent| {
                    Cell::number(format!("{percent:+.2} %")).sort_by(SortKey::Number(percent))
                }),
                tolerance.editable(),
            )
        }
        Values::Waveform {
            reference,
            current,
            x_unit,
            ..
        } => (
            points(reference.points),
            points(current.points),
            row.found()
                .and_then(|found| found.envelope.largest)
                .map_or_else(Cell::absent, |largest| {
                    Cell::number(format!("max {}", format_value(largest.difference, unit)))
                        .hint(format!(
                            "The largest change, at {}",
                            format_value(largest.x, x_unit)
                        ))
                        .sort_by(SortKey::Number(largest.difference))
                }),
            Cell::absent(),
            tolerance.editable(),
        ),
        Values::Gap { .. } => (
            Cell::absent(),
            Cell::absent(),
            Cell::absent(),
            Cell::absent(),
            tolerance,
        ),
    };
    let mut cells = vec![
        Cell::text(&row.name),
        reference,
        current,
        delta,
        percent,
        tolerance,
        result_cell(row, runs),
    ];
    if with_point {
        cells.insert(1, row.point_name().map_or_else(Cell::absent, Cell::text));
    }
    cells
}

/// A row's result: a change outside its tolerance in the error colour, one
/// inside neutral, a target with no tolerance plain, and a target that could
/// not be compared, or a rule with no target, behind a warning mark.
fn result_cell(row: &ReferenceRow, runs: Runs) -> Cell {
    match (&row.values, &row.verdict) {
        (
            Values::Gap {
                orphan: true,
                detail,
            },
            _,
        ) => Cell::problem("No target", Problem::Warning).hint(detail),
        (Values::Gap { detail, .. }, _) | (_, Some(RegressionVerdict::NotEvaluated(detail))) => {
            Cell::problem(
                format!("Not compared \u{00b7} {}", detail.trim_end_matches('.')),
                Problem::Warning,
            )
        }
        (_, Some(RegressionVerdict::Pass { .. })) => Cell::verdict(Verdict::Pass),
        (_, Some(RegressionVerdict::Fail { detail, .. })) => {
            Cell::verdict(Verdict::Fail).hint(detail)
        }
        (Values::Waveform { x_unit, .. }, Some(RegressionVerdict::NotConfigured)) => {
            let cell = Cell::text("No tolerance");
            match row.found().filter(|found| !found.envelope.covered) {
                Some(found) => cell.hint(coverage_words(found, x_unit, runs)),
                None => cell,
            }
        }
        (_, Some(RegressionVerdict::NotConfigured)) => Cell::text("No tolerance"),
        (_, None) => Cell::text("Being compared"),
    }
}

/// The one word a row's result states.
fn result_word(row: &ReferenceRow) -> &'static str {
    match (&row.values, &row.verdict) {
        (Values::Gap { orphan: true, .. }, _) => "No target",
        (Values::Gap { .. }, _) | (_, Some(RegressionVerdict::NotEvaluated(_))) => "Not compared",
        (_, Some(RegressionVerdict::Pass { .. })) => "Pass",
        (_, Some(RegressionVerdict::Fail { .. })) => "Fail",
        (_, Some(RegressionVerdict::NotConfigured)) => "No tolerance",
        (_, None) => "Being compared",
    }
}

/// What the inspector states of the row selected in the Reference view.
pub(crate) struct ReferenceFacts {
    pub(crate) title: String,
    pub(crate) result: &'static str,
    pub(crate) rows: Vec<(&'static str, String)>,
}

/// The facts of the row selected in the Reference view that its cells do not
/// state in full.
pub(crate) fn selected_reference(session: &VerificationSessionState) -> Option<ReferenceFacts> {
    let comparison = &session.reference;
    let Runs {
        reference: reference_run,
        current: current_run,
    } = comparison.compared()?.runs;
    let row = comparison
        .rows
        .get(session.reference_table.selected_row()?)?;
    let mut rows = Vec::new();
    let unit = row.unit.as_str();
    let of_run = |value: String, run: u64| format!("{value} \u{00b7} Run {run}");
    if let Some(point) = row.point_name().filter(|_| comparison.has_points()) {
        rows.push(("Point", point.to_owned()));
    }
    match &row.values {
        Values::Measurement { reference, current } => {
            rows.push((
                "Reference",
                of_run(format_value(*reference, unit), reference_run),
            ));
            rows.push(("Current", of_run(format_value(*current, unit), current_run)));
            let delta = current - reference;
            let change = if *reference == 0.0 {
                change_text(*reference, *current, unit)
            } else {
                format!(
                    "{} ({:+.2} %)",
                    change_text(*reference, *current, unit),
                    delta / reference.abs() * 100.0
                )
            };
            rows.push(("Change", change));
        }
        Values::Waveform {
            reference,
            current,
            x_unit,
            ..
        } => {
            rows.push((
                "Reference",
                of_run(
                    format!("{} points", grouped_count(reference.points)),
                    reference_run,
                ),
            ));
            rows.push((
                "Current",
                of_run(
                    format!("{} points", grouped_count(current.points)),
                    current_run,
                ),
            ));
            if let Some(found) = row.found() {
                if let Some(largest) = found.envelope.largest {
                    rows.push((
                        "Largest change",
                        format!(
                            "{} at {}",
                            format_value(largest.difference, unit),
                            format_value(largest.x, x_unit)
                        ),
                    ));
                }
                if !found.envelope.covered {
                    rows.push((
                        "Coverage",
                        coverage_words(
                            found,
                            x_unit,
                            Runs {
                                reference: reference_run,
                                current: current_run,
                            },
                        ),
                    ));
                }
            }
        }
        Values::Gap { detail, .. } => rows.push(("Problem", detail.clone())),
    }
    match &row.rule {
        Some(rule) => {
            // A waveform's skew and window have rows of their own, so the
            // tolerance states only the allowance.
            let text = format_tolerance_rule(rule);
            let allowance = text.split(" \u{00b7} ").next().unwrap_or_default();
            rows.push(("Tolerance", allowance.to_owned()));
            if rule.target.kind == RegressionTargetKind::Waveform {
                rows.push((
                    "Time skew",
                    crate::simulation::dialog::options::format_si_value(rule.time_skew_allowance),
                ));
                rows.push(("Window", format_regression_window(rule.comparison_window)));
            }
        }
        None => rows.push(("Tolerance", "None".to_owned())),
    }
    match &row.verdict {
        Some(
            RegressionVerdict::Pass { allowed_delta, .. }
            | RegressionVerdict::Fail {
                delta: Some((_, allowed_delta)),
                ..
            },
        ) => {
            // A tolerance that follows the value allows another change at
            // each place, so a failing waveform names the place it is of.
            let at = match (
                &row.values,
                row.found().and_then(|found| found.envelope.outside),
            ) {
                (Values::Waveform { x_unit, .. }, Some(outside)) => {
                    format!(" at {}", format_value(outside.x, x_unit))
                }
                _ => String::new(),
            };
            rows.push((
                "Allowed change",
                format!("{}{at}", format_value(*allowed_delta, unit)),
            ));
        }
        Some(RegressionVerdict::NotEvaluated(detail)) => {
            rows.push(("Not compared", detail.clone()));
        }
        Some(RegressionVerdict::Fail { delta: None, .. } | RegressionVerdict::NotConfigured)
        | None => {}
    }
    Some(ReferenceFacts {
        title: row.name.clone(),
        result: result_word(row),
        rows,
    })
}

/// The selected waveform's overlay, in a pane directly under the table.
fn waveform_detail(ui: &mut Ui, plot: &mut ReferencePlot, shown: &Shown<'_>) {
    let t = Tokens::get(ui.ctx());
    let top = ui.cursor().top();
    let left = ui.max_rect().left();
    let width = ui.available_width();
    ui.painter().hline(
        left..=left + width,
        top + 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    ui.add_space(1.0);
    let height = ui.available_height().clamp(DETAIL_MIN_H, DETAIL_MAX_H);
    let pane = egui::Rect::from_min_size(egui::pos2(left, top + 1.0), egui::vec2(width, height));
    let _ = ui.allocate_exact_size(pane.size(), egui::Sense::hover());
    #[cfg(any(test, feature = "test-support"))]
    super::raster::probe(ui, "split", pane);
    ui.painter().rect_filled(pane, 0.0, t.color.bg_panel);
    let mut plot_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(pane)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    plot_ui.set_clip_rect(pane.intersect(ui.clip_rect()));
    reference_plot::show(&mut plot_ui, plot, shown);
}

#[cfg(test)]
mod tests;
