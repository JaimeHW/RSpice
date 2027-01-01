//! Reference: the run Verify reads, against a reference run of the same plan.
//!
//! One table with a row for each signal the two runs share — each
//! measurement and, when the plan compares them, each waveform — stating its
//! largest change, what share of its range that is, where it is, the
//! tolerance and whether the change is inside it. What is outside its
//! tolerance leads, the largest share first. Where the runs solved several
//! points, a row unfolds to a line for each, and the tolerance is the
//! signal's at all of them. A tolerance is edited in its cell and is the
//! plan's as soon as it is entered; a rule whose target neither run holds is
//! a row with a problem mark, deleted from its menu or with Delete. The
//! selected waveform is drawn over its reference on the dock's Plot page.
//!
//! The comparison is built again only when the run read, the reference or the
//! plan's tolerances change, never on a frame that changed none of them. It
//! renders what [`super::reference_rows`] decides and never re-derives a
//! verdict; the waveforms are compared off the frame, and their rows fill in
//! as they are.

use std::collections::BTreeSet;

use rspice_results::number_format::grouped_count;
use rspice_results::result_presentation::AnalysisPresentationKey;

use crate::product::{DatasetId, RunId, SimulationPlanId};
use crate::state::{
    RegressionSpecificationPolicy, RegressionTargetKind, RegressionTargetSelector,
    RegressionToleranceRule, SimulationRun, SimulationRunLifecycle,
};
use crate::workbench::state::ReferenceToleranceDraft;

use super::checks::row_menu;
use super::reference_plot::{self, Shown};
use super::reference_rows::{
    Comparing, ReferenceRow, RegressionVerdict, Runs, Values, coverage_words, reference_rows,
};
use super::reference_signals::{
    Field, Line, Lines, ReferenceTally, Signal, Signals, Standing, change_at, missing_kinds,
};
use super::toolbar::{
    PageToolbar, RunChoice, RunRole, Summary, ToolbarAction, ToolbarViews, empty_line,
};
use super::*;
use crate::ui::widgets::Outcome;
use crate::ui::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, TextRun, Tone,
};

/// The toolbar's one action.
const EXPORT: &str = "Export\u{2026}";
/// What the toolbar's filter shows.
const VIEWS: [&str; 2] = ["All", "Outside"];
/// The share column's width: its bar beside its figures.
const SHARE_W: f32 = 132.0;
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
    /// A row for each signal at each point, the nominal point's first.
    rows: Vec<ReferenceRow>,
    /// Whether a row is of a waveform, which the dock's Plot page draws.
    has_waveforms: bool,
    /// The rows by the signal they are of, and what each comes to.
    signals: Signals,
    /// Raised each time a row or a signal changes.
    revision: u64,
    /// What the compared things are called in the toolbar's sentence.
    noun: &'static str,
    /// The waveforms still being compared.
    comparing: Option<Comparing>,
    /// How many times the comparison has been built.
    builds: u64,
}

/// What the Reference view shows of its comparison: the filter, the signals
/// that are unfolded, and the lines they come to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReferenceView {
    outside_only: bool,
    open: BTreeSet<String>,
    lines: Lines,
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
    /// Every retained run, and its label, which carries its name.
    retained: Vec<(RunId, SimulationRunLifecycle, String)>,
    /// Newest first.
    runs: Vec<Candidate>,
}

/// A run the reference may be, as the toolbar offers it.
#[derive(Debug, Clone, PartialEq)]
struct Candidate {
    /// Its index in the retained runs.
    index: usize,
    /// Its name; its whole label where another candidate, or the run it is
    /// compared with, has the same name.
    name: String,
    /// When it started, where its name does not say it.
    started: String,
}

impl Candidate {
    fn all(
        runs: &[SimulationRun],
        indices: &[usize],
        current: Option<&SimulationRun>,
    ) -> Vec<Self> {
        let alike = |run: &SimulationRun| {
            indices
                .iter()
                .map(|&index| &runs[index])
                .chain(current)
                .filter(|other| other.name() == run.name())
                .count()
        };
        indices
            .iter()
            .map(|&index| {
                let run = &runs[index];
                if alike(run) > 1 {
                    return Self {
                        index,
                        name: run.label.clone(),
                        started: String::new(),
                    };
                }
                Self {
                    index,
                    name: run.name().to_owned(),
                    started: run.start_stamp().unwrap_or_default(),
                }
            })
            .collect()
    }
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
    comparison.refresh(cx.model);
    let comparing = comparison.comparing.is_some();
    cx.state.verification.reference = comparison;
    comparing
}

impl ReferenceComparison {
    /// How the comparison stands, and the reference run's number; `None`
    /// while the run read and its reference make no pair.
    pub(crate) fn tally(&self) -> Option<(ReferenceTally, u64)> {
        self.compared()
            .map(|compared| (self.signals.tally(), compared.runs.reference))
    }

    fn compared(&self) -> Option<&Compared> {
        self.pair.as_ref()?.as_ref().ok()
    }

    fn refresh(&mut self, model: &Model) {
        self.find_references(model);
        let pairing = Pairing {
            plan: model
                .sim_setup
                .analysis_plan
                .as_ref()
                .map(crate::simulation::plan::SimulationPlan::id),
            policy: active_regression_specification_policy(model),
            reference: active_regression_baseline(model).map(|id| {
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
            self.build(model, pairing.policy, same_runs);
        }
        if let (Some(comparing), Some(Ok(compared))) = (&mut self.comparing, &self.pair) {
            let mut answered = Vec::new();
            if !comparing.advance(&mut self.rows, compared.runs, &mut answered) {
                self.comparing = None;
            }
            if !answered.is_empty() {
                self.signals.take(&self.rows, &answered);
                self.revision += 1;
            }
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
        if self.references.as_ref().is_some_and(|found| {
            found.plan == plan
                && found.current == current
                && found.retained.len() == runs.len()
                && found
                    .retained
                    .iter()
                    .zip(runs.iter())
                    .all(|((id, lifecycle, label), run)| {
                        *id == run.run_id && *lifecycle == run.lifecycle && *label == run.label
                    })
        }) {
            return;
        }
        self.references = Some(References {
            plan,
            current,
            retained: runs
                .iter()
                .map(|run| (run.run_id, run.lifecycle, run.label.clone()))
                .collect(),
            runs: Candidate::all(runs, &reference_runs(model), model.simulation.active_run()),
        });
    }

    /// Make the rows, keeping from the last ones what was compared under the
    /// same tolerance where `same_runs` are compared, and start on the rest.
    fn build(&mut self, model: &Model, policy: RegressionSpecificationPolicy, same_runs: bool) {
        if let Some(comparing) = self.comparing.take() {
            comparing.cancel();
        }
        let known = std::mem::take(&mut self.rows);
        self.has_waveforms = false;
        self.signals = Signals::default();
        self.revision += 1;
        let (reference, current) = match regression_run_pair(model) {
            Ok(pair) => pair,
            Err(why) => {
                self.pair = Some(Err(why));
                return;
            }
        };
        self.rows = reference_rows(reference, current, plan_rules(model), policy);
        if same_runs {
            // The same runs give the same rows in the same order, but for
            // those of rules with no target, which stand last.
            for (row, known) in self.rows.iter_mut().zip(known) {
                if matches!(known.values, Values::Waveform { found: Some(_), .. })
                    && row.pending()
                    && (&row.target, &row.point, &row.rule)
                        == (&known.target, &known.point, &known.rule)
                {
                    *row = known;
                }
            }
        }
        self.has_waveforms = self
            .rows
            .iter()
            .any(|row| matches!(row.values, Values::Waveform { .. }));
        self.signals = Signals::of(&self.rows);
        self.signals.tell_apart(&self.rows, |id| {
            current
                .analyses
                .iter()
                .chain(&reference.analyses)
                .find(|analysis| {
                    analysis
                        .provenance
                        .as_ref()
                        .is_some_and(|own| own.authored_source_instance_id() == id)
                })
                .map(|analysis| analysis.label.clone())
        });
        self.noun = Signals::noun(&self.rows);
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

    /// Whether the runs solved more than one point, so an exported case names
    /// its own.
    fn has_points(&self) -> bool {
        !self.rows.iter().all(ReferenceRow::at_nominal)
    }

    /// The line the inspector and the plot are of: the selected one, or with
    /// none selected the first, for the plot the first of a waveform. None is
    /// taken for the reader while the lines still move as their waveforms are
    /// compared.
    fn subject<'c>(
        &'c self,
        session: &VerificationSessionState,
        plotted: bool,
    ) -> Option<(Line, &'c Signal, &'c ReferenceRow)> {
        self.selected(session).or_else(|| {
            self.compared()?;
            if self.comparing.is_some() {
                return None;
            }
            let lines = &session.reference_view.lines.list;
            lines.iter().find_map(|line| {
                let signal = self.signals.list.get(line.signal())?;
                let row = self.rows.get(line.row(&self.signals))?;
                (!plotted || matches!(row.values, Values::Waveform { .. }))
                    .then_some((*line, signal, row))
            })
        })
    }

    /// The selected line, the signal it is of and the row it states; the line
    /// of a signal states its largest change.
    fn selected<'c>(
        &'c self,
        session: &VerificationSessionState,
    ) -> Option<(Line, &'c Signal, &'c ReferenceRow)> {
        self.compared()?;
        let row = session.reference_table.selected_row()?;
        let line = *session.reference_view.lines.list.get(row)?;
        // The lines are made again as the page is drawn: until then they may
        // be of another comparison, whose signals stood elsewhere.
        if Some(&line.key(&self.signals, &self.rows)?) != session.reference_table.selected_key() {
            return None;
        }
        let signal = self.signals.list.get(line.signal())?;
        Some((line, signal, self.rows.get(line.row(&self.signals))?))
    }

    /// Wait until every waveform is compared, for a test that reads the rows.
    #[cfg(test)]
    pub(super) fn settle(&mut self, model: &Model) {
        let started = std::time::Instant::now();
        self.refresh(model);
        while self.comparing.is_some() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "the waveforms are compared"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
            self.refresh(model);
        }
    }
}

/// The summary line, the filter and Export over the table, and what the
/// reader chose there.
fn toolbar(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let session = &cx.state.verification;
    let comparison = &session.reference;
    let reference = active_regression_baseline(cx.model);
    let current = cx.model.simulation.active_run().map(|run| run.name());
    let named = |name: &str| match current {
        Some(current) => format!("{current} against {name}"),
        None => name.to_owned(),
    };
    let found = comparison
        .references
        .as_ref()
        .map_or(&[][..], |found| found.runs.as_slice());
    let candidates: Vec<(usize, String)> = found
        .iter()
        .map(|candidate| (candidate.index, named(&candidate.name)))
        .collect();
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
        details: found
            .iter()
            .map(|candidate| candidate.started.clone())
            .collect(),
        held: reference.map(|id| {
            let run = cx.model.simulation.retained.run_by_stable_id(id);
            run.map_or_else(|| "A deleted run".to_owned(), |run| run.name().to_owned())
        }),
        role: RunRole::Reference,
    };
    let summary = comparison.tally().map(|(tally, _)| {
        let words = tally.verdict(comparison.noun);
        if tally.outside > 0 {
            Summary::failing(words)
        } else if tally.not_compared > 0 {
            Summary::warning(words)
        } else {
            Summary::plain(words)
        }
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
        tests: TestChoice::of(cx.model),
        runs: &runs,
        summary,
        actions: &actions,
        views: comparison.compared().map(|_| ToolbarViews {
            names: &VIEWS,
            shown: usize::from(session.reference_view.outside_only),
        }),
    }
    .show(ui);
    if let Some(view) = output.view {
        cx.state.verification.reference_view.outside_only = view == 1;
    }
    if let Some(index) = output.run
        && Some(index) != runs.selected
    {
        let result = choose_reference(cx, index);
        record_action(&mut cx.state.verification, result);
    }
    if output.no_run {
        let result = give_up_reference(cx);
        record_action(&mut cx.state.verification, result);
    }
    if output.action == Some(0)
        && let Err(problem) = export(ui.ctx(), cx)
    {
        cx.state.verification.action_problem = Some(problem);
    }
}

pub(super) fn reference_view(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    if refresh(cx) {
        ui.ctx().request_repaint_after(LOOK_AGAIN);
    }
    toolbar(ui, cx);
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
    if comparison.has_waveforms && cx.wb.open_page_plot() {
        ui.ctx().request_repaint();
    }

    let view = &mut session.reference_view;
    view.lines.arrange(
        (rows, &comparison.signals, comparison.revision),
        session.reference_table.sort,
        view.outside_only,
        &view.open,
    );
    if view.lines.list.is_empty() {
        let _ = empty_line(
            ui,
            if comparison.comparing.is_some() {
                "Nothing is outside its tolerance so far."
            } else {
                "Nothing is outside its tolerance."
            },
            None,
        );
        return;
    }
    let lines = &view.lines;
    let shown = Table {
        comparison,
        runs: compared.runs,
        open: &view.open,
    };
    let tolerance = Field::Tolerance.column();
    // The row being edited is known by its key: a line is made again, and
    // moves, as the comparison goes on.
    let line_of = |key: &RowKey| lines.keys.iter().position(|own| own == key);
    let mut draft = session.reference_edit.take().filter(|draft| {
        line_of(&draft.row).is_some_and(|line| {
            let row = &rows[lines.list[line].row(&comparison.signals)];
            row.editable() && row.target.as_ref() == Some(&draft.target)
        })
    });
    let editor = draft.as_mut().and_then(|draft| {
        Some(CellEditor {
            row: line_of(&draft.row)?,
            column: tolerance,
            text: &mut draft.text,
            focus: std::mem::take(&mut draft.focus),
        })
    });
    let columns = reference_columns(comparison);
    let response = DataTable::new("verify.reference", &columns, lines.list.len())
        .state(&mut session.reference_table)
        .keys(&lines.keys)
        .ordered()
        .revision(lines.revision)
        .freeze(1)
        .pin_when_narrow(Field::Result.column())
        .editing(editor)
        .max_height(ui.available_height())
        .show(ui, |index| shown.cells(lines.list[index]));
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
    // The row of the signal whose line a table answer names.
    let signal_row = |index: usize| match lines.list.get(index)? {
        Line::Signal(signal) => rows.get(comparison.signals.list[*signal].rows[0]),
        Line::Point { .. } => None,
    };
    if let Some((index, column)) = response.edit
        && column == tolerance
        && let Some(row) = signal_row(index)
        && let Some(target) = row.target.clone()
    {
        let seed = row
            .rule
            .as_ref()
            .map(format_tolerance_rule)
            .unwrap_or_default();
        draft = Some(ReferenceToleranceDraft {
            row: lines.keys[index].clone(),
            target,
            text: seed.clone(),
            seed,
            focus: true,
        });
    }

    let orphan = |index: usize| signal_row(index).is_some_and(ReferenceRow::orphan);
    let mut deleted = None;
    let request = response
        .context_menu
        .filter(|request| orphan(request.cell.row));
    if let Some((index, _)) = row_menu(ui, "verify.reference", request, |_| vec![("Delete", ())]) {
        deleted = Some(index).filter(|index| orphan(*index));
    }
    if response.delete {
        deleted = deleted.or(session
            .reference_table
            .selected_row()
            .filter(|index| orphan(*index)));
    }
    let deleted = deleted.and_then(|index| signal_row(index)?.target.clone());
    let entered = entered.map(|open| {
        let name = rows
            .iter()
            .find(|row| row.target.as_ref() == Some(&open.target))
            .map_or_else(|| open.target.name.clone(), |row| row.name.clone());
        (open, name)
    });

    if let Some((index, opens)) = response.expand
        && let Some(signal) = lines.list.get(index).map(|line| line.signal())
    {
        let key = comparison.signals.list[signal].key.clone();
        // The selection stays in view: a point's goes to its signal's line
        // as the line folds.
        let parent = lines
            .list
            .iter()
            .position(|line| *line == Line::Signal(signal));
        if !opens
            && let Some(parent) = parent
            && session
                .reference_table
                .selected_row()
                .and_then(|row| lines.list.get(row))
                .is_some_and(|line| line.signal() == signal)
        {
            session
                .reference_table
                .select(parent, Some(lines.keys[parent].clone()));
        }
        if opens {
            view.open.insert(key);
        } else {
            view.open.remove(&key);
        }
        ui.ctx().request_repaint();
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

/// Whether the Reference view holds a comparison the dock's Plot page draws:
/// it is the page Verify shows, and two runs are compared.
pub fn offers_plot(simulate: &SimulateState) -> bool {
    simulate.verification_page == VerificationPage::Reference
        && simulate.verification.reference.has_waveforms
}

/// The dock's Plot page while the Reference view is shown: the selected
/// waveform over its reference, at the point of its largest change where the
/// line of the signal is selected.
pub fn plot_page(ui: &mut Ui, model: &Model, simulate: &mut SimulateState) {
    let session = &mut simulate.verification;
    let mut plot = std::mem::take(&mut session.reference_plot);
    let comparison = &session.reference;
    let subject = comparison.subject(session, true);
    let shown = subject.and_then(|(_, signal, row)| {
        let compared = comparison.compared()?;
        let Values::Waveform {
            reference,
            current,
            x_unit,
            ..
        } = &row.values
        else {
            return None;
        };
        let (reference_run, current_run) =
            runs_of(model, comparison).filter(|(reference_run, current_run)| {
                reference_run.dataset_id == compared.reference
                    && current_run.dataset_id == compared.current
            })?;
        let (of_reference, of_current) = (
            &reference_run.analyses[reference.analysis],
            &current_run.analyses[current.analysis],
        );
        Some(Shown {
            waveforms: (reference.waveform, current.waveform),
            kind: of_current.analysis_type.short_label(),
            results: (
                AnalysisPresentationKey::new(compared.reference, of_reference),
                AnalysisPresentationKey::new(compared.current, of_current),
            ),
            runs: (compared.runs.reference, compared.runs.current),
            reference: &of_reference.waveforms[reference.waveform],
            current: &of_current.waveforms[current.waveform],
            point: row.point_name().filter(|_| signal.unfolds()),
            x_unit,
            unit: &row.unit,
            rule: row.rule.as_ref(),
        })
    });
    let nothing = match subject {
        Some((_, _, row)) if matches!(row.values, Values::Measurement { .. }) => {
            "A measurement has no curve. Select a waveform to see it over its reference."
        }
        Some(_) => "It was not compared, so there is nothing to plot.",
        None => "Select a waveform to see it over its reference.",
    };
    reference_plot::page(ui, &mut plot, shown.as_ref(), nothing);
    session.reference_plot = plot;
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
    commit_regression_baseline(cx, Some(run_id))
        .map_err(|why| format!("The reference was not changed. {why}"))?;
    refresh(cx);
    Ok(())
}

/// Leave the plan with no reference. Its tolerances stay for the next one.
fn give_up_reference(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    commit_regression_baseline(cx, None)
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
    commit_regression_tolerance(cx, target, rule, name)?;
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
fn export(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    if refresh(cx) {
        return Err("The waveforms are still being compared.".to_owned());
    }
    let (junit, tap) = documents(cx.model, &cx.state.verification.reference)?;
    let package = regression_ci_package(&junit, &tap)?;
    let session = &mut cx.state.verification;
    super::export::save(ctx, session, super::export::REFERENCE, package);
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

/// The change from `reference` to `current`, no finer than the coarser of
/// the two as printed.
fn change_text(reference: f64, current: f64, unit: &str) -> String {
    difference_text(
        current - reference,
        reference.abs().max(current.abs()),
        unit,
    )
}

fn reference_columns(comparison: &ReferenceComparison) -> Vec<Column> {
    let several = comparison.signals.list.iter().any(Signal::unfolds);
    let place = Column::name("Where", 88.0);
    let tolerance = Column::name("Tolerance", 96.0);
    vec![
        Column::name(
            if comparison.noun == "signal" {
                "Signal"
            } else {
                "Measurement"
            },
            120.0,
        ),
        Column::number("Largest change", 104.0).tooltip(if several {
            "Of the points outside the tolerance, or of all points when none is"
        } else {
            "The current run less the reference, where they are furthest apart"
        }),
        Column::words("Of its range", SHARE_W).tooltip(
            "The change as a share of the range of values the reference run holds, zero included",
        ),
        if several {
            place.tooltip("The point of the largest change")
        } else {
            place
        },
        if several {
            tolerance.tooltip("A tolerance applies at every point")
        } else {
            tolerance
        },
        Column::words("Result", 136.0),
    ]
}

/// The change of `row` as its cell states it: a measurement's with its sign.
fn row_change(row: &ReferenceRow) -> Option<String> {
    match &row.values {
        Values::Measurement { reference, current } => {
            Some(change_text(*reference, *current, &row.unit))
        }
        Values::Waveform { .. } => row.change().map(|change| format_value(change, &row.unit)),
        Values::Gap { .. } => None,
    }
}

/// Where along its sweep `row` changes most: "at 802 µs"; `None` where it
/// does not change, and for a measurement.
fn row_place(row: &ReferenceRow) -> Option<String> {
    let Values::Waveform { x_unit, .. } = &row.values else {
        return None;
    };
    let x = change_at(row).filter(|_| row.change().is_some_and(|change| change > 0.0))?;
    Some(format!("at {}", format_value(x, x_unit)))
}

/// A share as its cell states it: its bar and its figure to one place, so
/// every bar of the column is one length.
fn share_cell(share: Option<f64>, fails: bool) -> Cell {
    let Some(share) = share else {
        return Cell::absent();
    };
    let percent = share * 100.0;
    let figure = if percent > 0.0 && percent < 0.05 {
        "< 0.1".to_owned()
    } else {
        format!("{percent:.1}")
    };
    let cell = Cell::progress(
        format!("{figure} %"),
        Some(share as f32),
        vec![TextRun::Value(figure), TextRun::Muted(" %".to_owned())],
    );
    if fails { cell.toned(Tone::Error) } else { cell }
}

/// A tolerance as its cell states it, on values in `unit` swept over `x_unit`:
/// "150 mV", "20 mV + 2 %", then the skew and the window it is judged in.
fn tolerance_words(rule: &RegressionToleranceRule, unit: &str, x_unit: &str) -> String {
    let mut words = allowance_words(rule, unit);
    if rule.target.kind == RegressionTargetKind::Waveform {
        if rule.time_skew_allowance > 0.0 {
            words.push_str(&format!(
                " \u{b7} skew {}",
                format_value(rule.time_skew_allowance, x_unit)
            ));
        }
        if let Some(window) = rule.comparison_window {
            words.push_str(&format!(
                " \u{b7} {} \u{2026} {}",
                format_value(window.start, x_unit),
                format_value(window.end, x_unit)
            ));
        }
    }
    words
}

/// The table as a frame draws it: a line's cells are made as it comes into
/// view, from what the comparison came to.
struct Table<'a> {
    comparison: &'a ReferenceComparison,
    runs: Runs,
    open: &'a BTreeSet<String>,
}

impl Table<'_> {
    fn cells(&self, line: Line) -> Vec<Cell> {
        let signals = &self.comparison.signals;
        let signal = &signals.list[line.signal()];
        let row = &self.comparison.rows[line.row(signals)];
        match line {
            Line::Signal(_) => self.signal_cells(signal, row),
            Line::Point { .. } => self.point_cells(signal, row),
        }
    }

    /// A signal's line: what its largest change comes to, over its points.
    fn signal_cells(&self, signal: &Signal, row: &ReferenceRow) -> Vec<Cell> {
        let name = match &signal.analysis {
            Some(analysis) => Cell::runs(vec![
                TextRun::Value(row.name.clone()),
                TextRun::Muted(format!("  {analysis}")),
            ]),
            None => Cell::text(&row.name),
        };
        let name = if signal.unfolds() {
            name.twist(self.open.contains(&signal.key))
        } else if self.comparison.signals.list.iter().any(Signal::unfolds) {
            name.leaf()
        } else {
            name
        };
        // A signal of one point names it where that is not the nominal one;
        // one of several, the point of its largest change.
        let point = row.point_name().filter(|_| {
            if signal.unfolds() {
                row.change().is_some_and(|change| change > 0.0)
            } else {
                !row.at_nominal()
            }
        });
        let place = match (point, row_place(row)) {
            (Some(point), Some(at)) => Cell::text(point).hint(format!("{point}, {at}")),
            (Some(point), None) => Cell::text(point),
            (None, Some(at)) => Cell::text(at),
            (None, None) => Cell::absent(),
        };
        let x_unit = match &row.values {
            Values::Waveform { x_unit, .. } => x_unit.as_str(),
            Values::Measurement { .. } | Values::Gap { .. } => "",
        };
        // A signal one run lacks at a point is still compared at the others,
        // so its tolerance is entered on the signal's line all the same.
        let first = &self.comparison.rows[signal.rows[0]];
        let editable = signal
            .rows
            .iter()
            .any(|row| self.comparison.rows[*row].editable());
        let tolerance = match &first.rule {
            Some(rule) => {
                let words = tolerance_words(rule, &row.unit, x_unit);
                Cell::text(words).hint(format_tolerance_rule(rule))
            }
            None if editable => Cell::text("Set\u{2026}").secondary(),
            None => Cell::absent(),
        };
        vec![
            name,
            row_change(row).map_or_else(Cell::absent, Cell::number),
            share_cell(signal.worst_share(), signal.outside > 0),
            place,
            if editable {
                tolerance.editable()
            } else {
                tolerance
            },
            self.signal_result(signal, row),
        ]
    }

    /// One point of a signal: its mark, its change and where along the sweep
    /// that is.
    fn point_cells(&self, signal: &Signal, row: &ReferenceRow) -> Vec<Cell> {
        let name = Cell::text(row.point_name().unwrap_or("Nominal")).indent(1);
        let standing = Standing::of(row);
        let change = row.change();
        vec![
            match standing {
                Standing::Outside => name.outcome(Outcome::Failed),
                Standing::Passed => name.outcome(Outcome::Passed),
                Standing::NotCompared => name.marked(Problem::Warning),
                Standing::NotJudged | Standing::Pending => name.leaf(),
            },
            row_change(row).map_or_else(Cell::absent, Cell::number),
            share_cell(
                change.and_then(|change| signal.share(change)),
                standing == Standing::Outside,
            ),
            row_place(row).map_or_else(Cell::absent, Cell::text),
            Cell::empty(),
            row_result(row, self.runs, false),
        ]
    }

    /// What a signal came to over its points: how many are outside the
    /// tolerance, or were not compared, where it has several.
    fn signal_result(&self, signal: &Signal, row: &ReferenceRow) -> Cell {
        if !signal.unfolds() {
            return row_result(row, self.runs, true);
        }
        let points = signal.rows.len();
        match signal.standing() {
            Standing::Outside => {
                let verb = if signal.outside == 1 { "fails" } else { "fail" };
                Cell::text(format!("{} of {points} points {verb}", signal.outside))
                    .toned(Tone::Error)
            }
            Standing::NotCompared => {
                let kinds = missing_kinds(&self.comparison.rows, signal);
                let cell = Cell::problem(
                    format!("{} of {points} points not compared", signal.not_compared),
                    Problem::Warning,
                );
                match kinds.first() {
                    Some((why, _)) => cell.hint(why),
                    None => cell,
                }
            }
            Standing::Pending => {
                let done = points - signal.pending;
                Cell::text(format!("{done} of {points} points compared"))
            }
            Standing::NotJudged => Cell::text(NOT_JUDGED),
            Standing::Passed => Cell::text("Pass"),
        }
    }
}

/// What the Result column says of a target with no tolerance.
const NOT_JUDGED: &str = "Not judged";

/// A row's result: a change outside its tolerance in the error colour, one
/// inside neutral, a target with no tolerance plain, and a target that could
/// not be compared, or a rule with no target, behind a warning mark where the
/// line has none of its own (`marked`).
fn row_result(row: &ReferenceRow, runs: Runs, marked: bool) -> Cell {
    let problem = |words: String| {
        if marked {
            Cell::problem(words, Problem::Warning)
        } else {
            Cell::text(words)
        }
    };
    match (&row.values, &row.verdict) {
        (
            Values::Gap {
                orphan: true,
                detail,
            },
            _,
        ) => problem("No target".to_owned()).hint(detail),
        (Values::Gap { detail, .. }, _) | (_, Some(RegressionVerdict::NotEvaluated(detail))) => {
            problem(format!(
                "Not compared \u{00b7} {}",
                detail.trim_end_matches('.')
            ))
        }
        (_, Some(RegressionVerdict::Pass { .. })) => Cell::text("Pass"),
        (_, Some(RegressionVerdict::Fail { detail, .. })) => {
            Cell::text("Fail").toned(Tone::Error).hint(detail)
        }
        (Values::Waveform { x_unit, .. }, Some(RegressionVerdict::NotConfigured)) => {
            let cell = Cell::text(NOT_JUDGED);
            match row.found().filter(|found| !found.envelope.covered) {
                Some(found) => cell.hint(coverage_words(found, x_unit, runs)),
                None => cell,
            }
        }
        (_, Some(RegressionVerdict::NotConfigured)) => Cell::text(NOT_JUDGED),
        (_, None) => Cell::text("Being compared"),
    }
}

/// The one word a row's result states.
fn result_word(row: &ReferenceRow) -> &'static str {
    match Standing::of(row) {
        Standing::NotCompared if row.orphan() => "No target",
        Standing::NotCompared => "Not compared",
        Standing::Passed => "Pass",
        Standing::Outside => "Fail",
        Standing::NotJudged => NOT_JUDGED,
        Standing::Pending => "Being compared",
    }
}

/// What the inspector states of the line selected in the Reference view.
pub(crate) struct ReferenceFacts {
    pub(crate) title: String,
    pub(crate) result: &'static str,
    pub(crate) rows: Vec<(&'static str, String)>,
    /// Over the points of the signal, where it was compared at several: how
    /// many came to what.
    pub(crate) points: Vec<(&'static str, String)>,
}

/// How many points of `signal` came to what, and what kept the others from
/// being compared.
fn point_counts(rows: &[ReferenceRow], signal: &Signal) -> Vec<(&'static str, String)> {
    let total = signal.rows.len();
    let compared = total - signal.not_compared - signal.pending;
    let mut counts = vec![(
        "Compared",
        format!("{} of {}", grouped_count(compared), grouped_count(total)),
    )];
    for (count, label) in [
        (signal.outside, "Outside tolerance"),
        (signal.passed, "Within tolerance"),
        (signal.not_judged, NOT_JUDGED),
        (signal.pending, "Being compared"),
    ] {
        if count > 0 {
            counts.push((label, grouped_count(count)));
        }
    }
    counts.extend(missing_kinds(rows, signal).into_iter().map(|(why, count)| {
        (
            "Not compared",
            format!(
                "{} \u{b7} {}",
                grouped_count(count),
                why.trim_end_matches('.')
            ),
        )
    }));
    counts
}

/// The facts of the line selected in the Reference view that its cells do
/// not state in full: a signal's at the point of its largest change.
pub(crate) fn selected_reference(session: &VerificationSessionState) -> Option<ReferenceFacts> {
    let comparison = &session.reference;
    let Runs {
        reference: reference_run,
        current: current_run,
    } = comparison.compared()?.runs;
    let (line, signal, row) = comparison.subject(session, false)?;
    let mut rows = Vec::new();
    let unit = row.unit.as_str();
    let of_run = |value: String, run: u64| format!("{value} \u{00b7} Run {run}");
    if let Some(analysis) = &signal.analysis {
        rows.push(("Analysis", analysis.clone()));
    }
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
                    format!("{} samples", grouped_count(reference.points)),
                    reference_run,
                ),
            ));
            rows.push((
                "Current",
                of_run(
                    format!("{} samples", grouped_count(current.points)),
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
        points: match line {
            Line::Signal(_) if signal.unfolds() => point_counts(&comparison.rows, signal),
            Line::Signal(_) | Line::Point { .. } => Vec::new(),
        },
    })
}

#[cfg(test)]
mod tests;
