//! The Verify workspace's navigator: one row per view, each its name and
//! what the view found, short, and the plan's runs under them.
//!
//! Every result is counted from what its view draws — the specification
//! sheet, its points and trials, the run's checks, the regression receipt —
//! so the navigator cannot state a count its view does not. A row leads with
//! what its view found: the problem's mark when something fails or warns, a
//! muted tick when something was judged and nothing fails, and a faint dash
//! when there is nothing to judge. A run the design or its test has changed
//! since passes nothing of the design as it is, so it takes no tick. Hovering
//! a row shows its result in full.

use egui::Ui;

use crate::product::RunId;
use rspice_results::number_format::grouped_count;
use rspice_results::number_format::yield_to_digits;
use rspice_results::specification_verdict::SpecificationVerdictStatus;
use rspice_results::verification::{CheckCounts, Checks, JointYield, Sheet};

use crate::state::{SimulationRun, SimulationRunLifecycle};
use crate::ui::panels::PANEL_SECTION_H;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Problem;
use crate::workbench::app_state::Model;
use crate::workbench::slots::SimulateState;
use crate::workbench::surfaces::verify::specifications::{counts_line, counts_problem};
use crate::workbench::surfaces::verify::{
    corners_line, failing_points, monte_carlo_gate, reference_eligibility, reference_run,
    verification_run, yields_below_gate,
};

use super::super::super::design_system::section_header;
use super::FLOW_ROW_HEIGHT;
use super::flow_row::flow_row;
use crate::state::VerificationPage;

/// Room the Runs section needs under the views before the navigator scrolls:
/// its header and two runs.
const RUNS_HEIGHT: f32 = PANEL_SECTION_H + 2.0 * FLOW_ROW_HEIGHT;

/// Whether a navigator `available_height` tall keeps its scroll bar showing:
/// the views and the runs under them need more.
pub fn verification_navigator_requires_scroll(available_height: f32) -> bool {
    let flow_height = VerificationPage::NAVIGATION.len() as f32 * FLOW_ROW_HEIGHT;
    available_height < flow_height + RUNS_HEIGHT
}

/// What the Verify workspace's navigator reads: the model, and the view and
/// regression receipt the session holds.
pub(in crate::workbench) struct VerifyNavigator<'a> {
    pub(in crate::workbench) model: &'a Model,
    pub(in crate::workbench) simulate: &'a SimulateState,
}

/// What the reader asked of the navigator, carried out once it has drawn.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::workbench) struct VerifyNavigatorAsk {
    /// The view to open.
    pub(in crate::workbench) open: Option<VerificationPage>,
    /// The retained run, by index, to make the one Verify judges.
    pub(in crate::workbench) run: Option<usize>,
    /// The run to make the plan's reference.
    pub(in crate::workbench) reference: Option<RunId>,
    /// The retained run, by index, to open in Results.
    pub(in crate::workbench) results: Option<usize>,
}

/// Draw the views and the runs, and say what the reader asked of them.
pub(in crate::workbench) fn verify(
    ui: &mut Ui,
    navigator: &VerifyNavigator<'_>,
) -> VerifyNavigatorAsk {
    let mut ask = VerifyNavigatorAsk::default();
    let mut active = navigator.simulate.verification_page;
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.border),
    );
    for page in VerificationPage::NAVIGATION {
        let flow = verification_flow_presentation(navigator.model, navigator.simulate, page);
        if flow_row(ui, &flow, active == page).clicked() {
            active = page;
            ask.open = Some(page);
        }
    }
    runs(ui, navigator, &mut ask);
    ask
}

/// The retained runs that answer the active plan's limits, by their index,
/// newest first.
fn plan_runs(model: &Model) -> Vec<(usize, &SimulationRun)> {
    let plan_id = model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id());
    let mut runs = model
        .simulation
        .retained
        .runs
        .iter()
        .enumerate()
        .filter(|(_, run)| run.evidence_domain(plan_id).answers_a_plan_limit())
        .collect::<Vec<_>>();
    runs.sort_by_key(|(_, run)| std::cmp::Reverse(run.id));
    runs
}

/// The plan's retained runs, newest first, each with its verdict and when it
/// started whether or not Verify is judging it, and the reference marked on
/// the same line. The run Verify judges takes the views' verdict, which the
/// limits as they stand give it; another its own. A run's menu makes it the
/// reference or opens it in Results. Only the rows in view are worked out:
/// a project can keep hundreds of runs.
fn runs(ui: &mut Ui, navigator: &VerifyNavigator<'_>, ask: &mut VerifyNavigatorAsk) {
    let model = navigator.model;
    let runs = plan_runs(model);
    if runs.is_empty() {
        return;
    }
    section_header(ui, "Runs", None);
    let active = model.simulation.active_run_index();
    let reference = reference_run(model);
    let row = Tokens::get(ui.ctx()).metrics.row_h + ui.spacing().item_spacing.y;
    let in_view = rows_in_view(ui, row, runs.len());
    ui.add_space(in_view.start as f32 * row);
    let below = (runs.len() - in_view.end) as f32 * row;
    for &(index, run) in &runs[in_view] {
        let selected = active == Some(index);
        let judged = selected
            .then(|| model.simulation.verification_sheet())
            .flatten();
        let changed = model.changed_since(run);
        let flow = run_flow(
            run,
            reference == Some(run.run_id),
            judged,
            changed.as_deref(),
        );
        let response = ui
            .push_id(("verify.runs", run.run_id), |ui| {
                flow_row(ui, &flow, selected)
            })
            .inner;
        if response.clicked() && !selected {
            ask.run = Some(index);
        }
        crate::ui::widgets::context_menu_popup(&response).show(|ui| {
            ui.set_min_width(180.0);
            let eligible = reference_eligibility(model, run.run_id);
            let set = ui.add_enabled(
                eligible.is_ok() && reference != Some(run.run_id),
                egui::Button::new("Set as reference"),
            );
            let set = match &eligible {
                Err(reason) => set.on_disabled_hover_text(reason),
                Ok(()) => set,
            };
            if set.clicked() {
                ask.reference = Some(run.run_id);
                ui.close();
            }
            if ui.button("Open in Results").clicked() {
                ask.results = Some(index);
                ui.close();
            }
        });
    }
    ui.add_space(below);
}

/// Which of `count` rows, each `height` tall from the cursor down, can be
/// seen in the scroll area the navigator stands in.
fn rows_in_view(ui: &Ui, height: f32, count: usize) -> std::ops::Range<usize> {
    let seen = ui.clip_rect();
    let top = ui.cursor().top();
    let rows = |to: f32| ((to - top) / height).max(0.0);
    let first = (rows(seen.top()).floor() as usize).min(count);
    first..(rows(seen.bottom()).ceil() as usize).clamp(first, count)
}

/// A run's row: its name; its verdict in the mark, `judged` giving it for
/// the run Verify judges; when it started, after "Reference" for the plan's
/// reference, "Failed" or "Stopped" for a run that did not finish and "Out of
/// date" for one something has changed since, which `changed` says; and, on
/// hover, its full label, how it ended and what has changed. The list has no
/// room for two of those words and the time: the time stays in the label.
pub(in crate::workbench) fn run_flow(
    run: &SimulationRun,
    reference: bool,
    judged: Option<&Sheet>,
    changed: Option<&str>,
) -> VerificationFlowPresentation {
    let (word, mark) = run_verdict(run, judged);
    let changed = changed.filter(|_| mark != FlowMark::Busy);
    let mut result = Vec::new();
    if reference {
        result.push("Reference".to_owned());
    }
    match run.lifecycle {
        SimulationRunLifecycle::Failed => result.push("Failed".to_owned()),
        SimulationRunLifecycle::Aborted | SimulationRunLifecycle::Interrupted => {
            result.push("Stopped".to_owned());
        }
        _ => {}
    }
    if changed.is_some() {
        result.push("Out of date".to_owned());
    }
    if result.len() < 2 {
        result.extend(run_time(run));
    }
    let mut sentence = format!("{} \u{b7} {word}", run.label);
    if reference {
        sentence.push_str(" \u{b7} reference");
    }
    VerificationFlowPresentation {
        label: run.name().to_owned(),
        result: result.join(" \u{b7} "),
        nothing: false,
        sentence,
        mark,
    }
    .of_run(changed)
}

/// How `run` ended, in the word its line used to say, and the mark that
/// leads its row: the problem when a specification fails or the run failed,
/// a tick when it completed and nothing fails, the running indicator while
/// it runs, and a dash when it stopped before it was judged. A completed run
/// that `judged` judges takes its verdict.
fn run_verdict(run: &SimulationRun, judged: Option<&Sheet>) -> (&'static str, FlowMark) {
    match run.lifecycle {
        SimulationRunLifecycle::Completed | SimulationRunLifecycle::Imported => {
            let (word, sealed) = sealed_verdict(run);
            let mark = judged
                .filter(|sheet| sheet.is_judged())
                .map_or(sealed, |sheet| {
                    counts_problem(sheet).map_or(FlowMark::Passed, FlowMark::Problem)
                });
            (word, mark)
        }
        SimulationRunLifecycle::Failed => ("failed", FlowMark::Problem(Problem::Failure)),
        SimulationRunLifecycle::Aborted => ("cancelled", FlowMark::Nothing),
        SimulationRunLifecycle::Interrupted => ("interrupted", FlowMark::Nothing),
        SimulationRunLifecycle::Preparing
        | SimulationRunLifecycle::Running
        | SimulationRunLifecycle::Cancelling => ("running", FlowMark::Busy),
    }
}

/// The verdict a completed `run` sealed when it ended, and its word.
fn sealed_verdict(run: &SimulationRun) -> (&'static str, FlowMark) {
    match run.specification_verdicts() {
        None => ("completed", FlowMark::Passed),
        Some(_) if run.specification_acceptance_is_blocked() => {
            // One it was cut short of deciding keeps it from being accepted
            // and has not failed.
            let fails = run.unmet_specifications().is_none_or(|unmet| unmet.fails());
            (
                "blocked",
                FlowMark::Problem(if fails {
                    Problem::Failure
                } else {
                    Problem::Warning
                }),
            )
        }
        Some(verdicts) => {
            let status = |wanted: &[SpecificationVerdictStatus]| {
                verdicts
                    .iter()
                    .any(|verdict| wanted.contains(&verdict.status()))
            };
            let mark = if status(&[
                SpecificationVerdictStatus::BoundFailure,
                SpecificationVerdictStatus::MeasurementFailure,
            ]) {
                FlowMark::Problem(Problem::Failure)
            } else if status(&[SpecificationVerdictStatus::MissingEvidence]) {
                FlowMark::Problem(Problem::Warning)
            } else {
                FlowMark::Passed
            };
            ("accepted", mark)
        }
    }
}

/// When `run` started on the reader's clock, `1 Dec, 2:37 PM`; `None` for a
/// start the clock cannot place.
pub(in crate::workbench) fn run_time(run: &SimulationRun) -> Option<String> {
    use rspice_app_state::time_compat::{checked_unix_time_ms, local_date_time};
    if !(run.timestamp.is_finite() && run.timestamp >= 0.0) {
        return None;
    }
    let at = local_date_time((run.timestamp * 1_000.0) as u64)?;
    let this_year = checked_unix_time_ms()
        .ok()
        .and_then(local_date_time)
        .map(|now| now.year());
    Some(short_stamp(
        (at.year(), u8::from(at.month()), at.day()),
        (at.hour(), at.minute()),
        this_year,
    ))
}

/// `1 Dec, 2:37 PM`, and `1 Dec 2025, 2:37 PM` when the date is not in
/// `this_year`.
pub(in crate::workbench) fn short_stamp(
    (year, month, day): (i32, u8, u8),
    (hour, minute): (u8, u8),
    this_year: Option<i32>,
) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS[usize::from(month.clamp(1, 12) - 1)];
    let date = if this_year == Some(year) {
        format!("{day} {month}")
    } else {
        format!("{day} {month} {year}")
    };
    let hour_12 = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    let meridiem = if hour < 12 { "AM" } else { "PM" };
    format!("{date}, {hour_12}:{minute:02} {meridiem}")
}

/// What leads a navigator row: what its view or run found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::workbench) enum FlowMark {
    /// Something fails or warns: the problem's own mark.
    Problem(Problem),
    /// Something was judged and nothing fails: a muted tick.
    Passed,
    /// Nothing to judge, or what was judged has changed since: a faint dash.
    Nothing,
    /// The run is under way: the running indicator.
    Busy,
}

/// One view's or run's row: its name, what it found, short, the sentence
/// that says it in full, and the mark it leads with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::workbench) struct VerificationFlowPresentation {
    pub(in crate::workbench) label: String,
    /// What the view or run found, at the row's right end.
    pub(in crate::workbench) result: String,
    /// The result says there is nothing to judge, so it stands faint.
    pub(in crate::workbench) nothing: bool,
    /// The result in full, shown on hover; empty when the result says it
    /// all.
    pub(in crate::workbench) sentence: String,
    pub(in crate::workbench) mark: FlowMark,
}

impl VerificationFlowPresentation {
    /// A row whose view found `result`, said in full by `sentence`.
    fn found(label: &str, result: String, sentence: String, mark: FlowMark) -> Self {
        let sentence = if sentence == result {
            String::new()
        } else {
            sentence
        };
        Self {
            label: label.to_owned(),
            result,
            nothing: false,
            sentence,
            mark,
        }
    }

    /// The same row, of a run something has changed since: hovering it says
    /// what, and it takes no tick.
    fn of_run(mut self, changed: Option<&str>) -> Self {
        let Some(changed) = changed.filter(|_| !self.nothing) else {
            return self;
        };
        if self.mark == FlowMark::Passed {
            self.mark = FlowMark::Nothing;
        }
        let found = if self.sentence.is_empty() {
            &self.result
        } else {
            &self.sentence
        };
        self.sentence = format!("{found} \u{b7} {}", changed.trim_end_matches('.'));
        self
    }

    /// A row whose view has nothing to judge, and says so in `words`.
    fn nothing(label: &str, words: &str) -> Self {
        Self {
            label: label.to_owned(),
            result: words.to_owned(),
            nothing: true,
            sentence: String::new(),
            mark: FlowMark::Nothing,
        }
    }
}

pub(in crate::workbench) fn verification_flow_presentation(
    model: &Model,
    simulate: &SimulateState,
    page: VerificationPage,
) -> VerificationFlowPresentation {
    let label = page.label();
    if model.simulation.retained.runs.is_empty() {
        return VerificationFlowPresentation::nothing(label, "No run yet");
    }
    let sheet = model.simulation.verification_sheet();
    let flow = match page {
        VerificationPage::Specifications => specifications_flow(label, sheet),
        VerificationPage::Corners => corners_flow(label, sheet),
        VerificationPage::MonteCarlo => monte_carlo_flow(label, model, sheet),
        VerificationPage::Checks if verification_run(model).is_none() => {
            VerificationFlowPresentation::nothing(label, "No checks")
        }
        VerificationPage::Checks => checks_flow(label, model.simulation.verification_checks()),
        VerificationPage::Reference => reference_flow(label, model, simulate),
    };
    flow.of_run(model.changed_since_shown_run().as_deref())
}

/// "2 of 5 fail", "1 of 5 not measured", "1 of 5 not decided", "1 of 5 near"
/// or "5 pass", said in full as the sheet's counts are.
fn specifications_flow(label: &str, sheet: Option<&Sheet>) -> VerificationFlowPresentation {
    let Some(sheet) = sheet.filter(|sheet| !sheet.rows.is_empty()) else {
        return VerificationFlowPresentation::nothing(label, "No specifications");
    };
    if !sheet.is_judged() {
        let mut flow = VerificationFlowPresentation::nothing(label, "Not judged");
        flow.sentence = counts_line(sheet);
        return flow;
    }
    // A row with no limit is tracked, not judged: it neither passes nor
    // fails, so it is no part of what passes.
    let counts = sheet.summary.counts;
    let total = counts.judged();
    if total == 0 {
        return VerificationFlowPresentation::found(
            label,
            format!("{} tracked", counts.tracked),
            counts_line(sheet),
            FlowMark::Nothing,
        );
    }
    let result = if counts.fail + counts.error > 0 {
        format!("{} of {total} fail", counts.fail + counts.error)
    } else if counts.not_measured > 0 {
        let part = sheet.rows.iter().filter(|row| row.is_part_measured());
        let words = if part.count() == counts.not_measured {
            "not fully measured"
        } else {
            "not measured"
        };
        format!("{} of {total} {words}", counts.not_measured)
    } else if counts.not_decided > 0 {
        format!("{} of {total} not decided", counts.not_decided)
    } else if counts.near > 0 {
        format!("{} of {total} near", counts.near)
    } else {
        format!("{total} pass")
    };
    // A pass near its limit is marked as its own row is.
    let near = (counts.near > 0).then_some(Problem::Warning);
    let mark = counts_problem(sheet)
        .or(near)
        .map_or(FlowMark::Passed, FlowMark::Problem);
    VerificationFlowPresentation::found(label, result, counts_line(sheet), mark)
}

/// "1 of 7 fail" or "7 points": the points the run ran at, and how many of
/// them some specification fails or errs at. It is ticked once every
/// specification with a limit passes or is waived. A run of one point has
/// none to compare.
fn corners_flow(label: &str, sheet: Option<&Sheet>) -> VerificationFlowPresentation {
    let Some(sheet) = sheet.filter(|sheet| sheet.points.len() > 1) else {
        return VerificationFlowPresentation::nothing(label, "No corners");
    };
    let points = sheet.points.len();
    let result = match failing_points(sheet) {
        0 => sheet.points_words(),
        failing => format!(
            "{} of {} fail",
            grouped_count(failing),
            grouped_count(points)
        ),
    };
    let mark = match counts_problem(sheet) {
        Some(problem) => FlowMark::Problem(problem),
        None if sheet.summary.counts.judged() > 0 => FlowMark::Passed,
        None => FlowMark::Nothing,
    };
    VerificationFlowPresentation::found(label, result, corners_line(sheet), mark)
}

/// How many trials the run was to draw.
fn planned_trials(sheet: &Sheet) -> usize {
    sheet
        .rows
        .iter()
        .filter_map(|row| row.statistics.as_ref())
        .map(|statistics| statistics.planned)
        .max()
        .unwrap_or_default()
}

/// "92.5 % · 40 trials", or "92.5 % · 40 of 400 trials" where the rest have
/// not run: the share of trials that pass every specification
/// with a limit, or how many trials ran when no one share can be stated. It
/// fails exactly when the view's toolbar does: a yield that does not hold
/// under the plan's Monte Carlo gate.
fn monte_carlo_flow(
    label: &str,
    model: &Model,
    sheet: Option<&Sheet>,
) -> VerificationFlowPresentation {
    let Some(sheet) = sheet else {
        return VerificationFlowPresentation::nothing(label, "No trials");
    };
    let failing = !yields_below_gate(sheet, &monte_carlo_gate(model)).is_empty();
    let problem = failing.then_some(FlowMark::Problem(Problem::Failure));
    match sheet.joint_yield {
        Some(JointYield::Counted { passing, total, .. }) if total > 0 => {
            let share = yield_to_digits(passing as f64 / total as f64 * 100.0, 3);
            let planned = planned_trials(sheet);
            let trials = if planned > total {
                format!("{} of {}", grouped_count(total), grouped_count(planned))
            } else {
                grouped_count(total)
            };
            VerificationFlowPresentation::found(
                label,
                format!("{share:.1} % \u{b7} {trials} trials"),
                format!("{share:.1} % joint yield \u{b7} {trials} trials"),
                problem.unwrap_or(if planned > total {
                    FlowMark::Nothing
                } else {
                    FlowMark::Passed
                }),
            )
        }
        _ => sheet
            .rows
            .iter()
            .filter_map(|row| row.statistics.as_ref())
            .map(|statistics| statistics.draws)
            .max()
            .filter(|trials| *trials > 0)
            .map_or_else(
                || VerificationFlowPresentation::nothing(label, "No trials"),
                |trials| {
                    let trials = format!("{} trials", grouped_count(trials));
                    VerificationFlowPresentation::found(
                        label,
                        trials.clone(),
                        trials,
                        problem.unwrap_or(FlowMark::Nothing),
                    )
                },
            ),
    }
}

/// "4 violations", else "2 warnings", else "9 checks", said in full by
/// [`checks_line`].
pub(in crate::workbench) fn checks_flow(
    label: &str,
    checks: &Checks,
) -> VerificationFlowPresentation {
    let CheckCounts {
        violations,
        warnings,
        undecided,
        total,
    } = checks.counts();
    if total == 0 {
        return VerificationFlowPresentation::nothing(label, "None in this run");
    }
    let (sentence, problem) = checks_line(checks);
    let result = if violations > 0 {
        counted(violations, "violation")
    } else if warnings > 0 {
        counted(warnings, "warning")
    } else if undecided > 0 {
        format!("{undecided} not decided")
    } else {
        counted(total, "check")
    };
    VerificationFlowPresentation::found(
        label,
        result,
        sentence,
        problem.map_or(FlowMark::Passed, FlowMark::Problem),
    )
}

/// `count` of `noun`, the noun plural unless there is one.
fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// "4 violations · 2 warnings · 9 checks": the run's checks counted as the
/// Checks view counts them, a part with nothing to count left out, and no
/// line at all for a run that evaluated no check.
pub(in crate::workbench) fn checks_line(checks: &Checks) -> (String, Option<Problem>) {
    let CheckCounts {
        violations,
        warnings,
        undecided,
        total,
    } = checks.counts();
    if total == 0 {
        return (String::new(), None);
    }
    let mut parts = Vec::new();
    if violations > 0 {
        parts.push(counted(violations, "violation"));
    }
    if warnings > 0 {
        parts.push(counted(warnings, "warning"));
    }
    if undecided > 0 {
        parts.push(format!("{undecided} not decided"));
    }
    parts.push(counted(total, "check"));
    let problem = if violations > 0 {
        Some(Problem::Failure)
    } else if warnings + undecided > 0 {
        Some(Problem::Warning)
    } else {
        None
    };
    (parts.join(" \u{b7} "), problem)
}

/// "1 changed · Run 9": how many checks moved against the reference run, as
/// the Reference view's comparison counts them, or the reference run alone
/// while the run Verify judges and its reference make no pair.
fn reference_flow(
    label: &str,
    model: &Model,
    simulate: &SimulateState,
) -> VerificationFlowPresentation {
    let Some(run) = reference_run(model).and_then(|reference| {
        model
            .simulation
            .retained
            .runs
            .iter()
            .find(|run| run.run_id == reference)
    }) else {
        return VerificationFlowPresentation::nothing(label, "None chosen");
    };
    let named = format!("Run {}", run.id);
    match simulate.verification.reference.tally() {
        Some((tally, _)) => {
            let mark = if tally.outside > 0 {
                FlowMark::Problem(Problem::Failure)
            } else if tally.holds() {
                FlowMark::Passed
            } else {
                FlowMark::Nothing
            };
            VerificationFlowPresentation::found(
                label,
                format!("{} \u{b7} {named}", tally.differ_words()),
                format!("{} \u{b7} against {named}", tally.words()),
                mark,
            )
        }
        None => VerificationFlowPresentation::found(label, named.clone(), named, FlowMark::Nothing),
    }
}
