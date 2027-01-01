//! The toolbar's run chip: what Run runs, and where the reader picks it.
//!
//! The chip names what a press of Run will do: the test, over how many
//! analyses it runs and where. While a check or a run goes it says how far
//! it has got; a check's finding says what to change, and pressing it opens
//! that row; once a run ends it says how, until the test or the project
//! changes. Otherwise a press opens a popover that picks what Run runs where
//! the reader is, without a trip to the Simulate workspace: the run mode,
//! each with what it would run, or why it will not and a press that opens
//! where that is fixed; which of the project's tests is open; and the
//! nominal point a plain Run runs at. Its foot makes a new test or opens the
//! test's setup. Which analyses a test runs is the setup's to say: Design's
//! Setup tab and Simulate's Analyses page.
//!
//! The chip is measured, painted, and announced from one derivation of its
//! copy, because its width, its two clipped lines, and its accessibility label
//! all describe the same plan. Naming that plan from a literal was how the chip
//! kept announcing a fixture plan after a rename, while the live summary beside
//! it made the stale name read as authoritative.

use egui::{Rect, Ui, Vec2, pos2, vec2};
use rspice_simulation_contract::run_set::{
    MonteCarloSetup, RunMode, RunSetDimensionKind, RunSetState,
};

use rspice_app_state::workbench::app_state::sim_setup::ReferencePvtPoint;
use rspice_results::number_format::grouped_count;
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, StatedUnit, UiNumberLocale};

use super::{pvt_temperature_label, sections_label};
use crate::product::SimulationPlanId;
use crate::state::{PreflightIssue, PreflightRemediation, TaskProgress};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Column, DataTable, LineHeights, TABLE_EDGE_INSET};
use crate::ui::widgets::{
    Button, CHECK_BOX_SIDE, PROBLEM_MARK_SIDE, Problem, compact_field_refusal, compact_height,
    compact_mono_input_with_unit, menu_popup_at, menu_scroll_area, paint_accent_radio_mark,
    paint_busy_mark, paint_problem_mark,
};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{WorkbenchIcon, elide_middle, elide_text};
use crate::workbench::framework::command_registry::CommandAvailability;
use crate::workbench::layout::RUN_CONFIG_CHIP_MAX_WIDTH;

/// What the reader asked of the run chip this frame. None of it changes what
/// a test runs.
#[derive(Debug, Clone)]
pub(in crate::workbench) enum RunChipRequest {
    /// Make this the mode Run runs the test in.
    Mode(RunMode),
    /// Open the Setup page of this mode: its row's menu.
    SetUp(RunMode),
    /// Open the place that fixes why this mode will not run: a press on
    /// why, on its row.
    Fix(RunMode),
    /// Make a new test, open it and name it, as the tests list's New test
    /// does.
    NewTest,
    /// Open the test's setup: Simulate's Setup pages, or in Design the
    /// Setup tab beside the drawing.
    EditSetup,
    /// Make this plan the one Run runs.
    ActivatePlan(SimulationPlanId),
    /// Make this temperature in °C the reference a plain Run runs at.
    Reference(f64),
    /// What the reader typed for the reference temperature is not one: why.
    Unreadable(String),
    /// Open the row a check's finding is about, where it is changed.
    Repair(PreflightRemediation),
    /// The greyed chip was pressed: why it is unavailable.
    Refused(String),
    /// Read the drawing's values at the point this analysis of the run
    /// shown was solved at.
    DrawingPoint(usize),
}

/// The point the values on the drawing are read at, where the run shown was
/// solved at several.
pub(in crate::workbench) struct DrawnPoint {
    pub run: u64,
    pub name: String,
}

impl DrawnPoint {
    /// The drawing's, as `model` stands; none where the run has one point.
    pub(in crate::workbench) fn of(model: &Model) -> Option<Self> {
        let point = model.simulation.point_shown_of_several()?;
        let run = model.simulation.active_run()?;
        Some(Self {
            run: run.id,
            name: crate::state::point_name(run, point),
        })
    }
}

/// What the run chip says, as the session stands.
pub(in crate::workbench) enum ChipState<'a> {
    /// Nothing going: the test and what Run runs.
    Idle,
    /// A check is reading the test.
    Checking,
    /// The check's first finding: what is wrong and what to change.
    Finding(&'a PreflightIssue),
    /// A run is going, at the task it has reached once one has started.
    Running(Option<&'a TaskProgress>),
    /// The test's last run finished: its number, its tasks and their time,
    /// and, for a Monte Carlo run that stopped once its yield was known, the
    /// trials it ran of those it would have.
    Finished {
        run: u64,
        /// The name it has beside its number, if it has one.
        name: Option<&'a str>,
        tasks: usize,
        seconds: f64,
        known_after: Option<(usize, u32)>,
        /// How many of its specifications it does not meet, where there are
        /// any: said in place of its tasks and their time.
        unmet: Option<rspice_results::run::UnmetSpecifications>,
    },
    /// The test's last run failed: how many of its tasks, and the first
    /// error its log holds.
    Failed {
        run: u64,
        name: Option<&'a str>,
        failed: usize,
        tasks: usize,
        why: Option<String>,
    },
    /// The test's last run was stopped: how many of its tasks had finished.
    Stopped {
        run: u64,
        name: Option<&'a str>,
        finished: usize,
        tasks: usize,
    },
}

/// What the chip leads with.
#[derive(Clone, Copy)]
enum ChipLead {
    Icon(WorkbenchIcon),
    Busy,
    Problem(Problem),
}

/// The popover's heads and its words.
const MODE_HEAD: &str = "Run mode";
const PLAN_HEAD: &str = "Test";
/// The head over the points the drawing's values can be read at, and the
/// words before the one they are.
const DRAWING_HEAD: &str = "Values on the drawing";
const DRAWN_AT: &str = "Values at";
/// The point a plain Run runs at, as ADE names it.
const NOMINAL_HEAD: &str = "Nominal";
/// What the Nominal head adds while Run uses Monte Carlo: every trial loads
/// the sections the test chooses at the nominal temperature and draws its
/// statistics there.
const NOMINAL_NOTE: &str = "trials vary around it";
/// What it adds instead where the test declares corners or steps a model
/// file's sections: the trials are drawn at every point of that space, not
/// around the nominal point alone.
const CORNERS_NOTE: &str = "trials vary around each corner";
const TEMPERATURE: &str = "Temperature";
/// The Nominal field's name, as a reader's screen reader says it.
const TEMPERATURE_FIELD: &str = "Nominal temperature in \u{00b0}C";
const CELSIUS: &str = "\u{00b0}C";
/// The chip's line where Run would run no analysis.
const NO_ANALYSIS_INCLUDED: &str = "No analysis included";
/// The foot's button that makes a new test, as the tests list's does.
const NEW_TEST: &str = "New test";
/// The foot's button to the test's setup: Simulate's Setup pages, or in
/// Design the Setup tab beside the drawing.
const EDIT_SETUP: &str = "Edit setup";
/// What a press of the chip offers, where it opens the popover.
const CHOOSE: &str =
    "Choose the run mode, the test and the nominal point that the Run button uses.";
/// The widest the chip grows: room for a single run's line to name two
/// model sections at a whole temperature, `Single run · −40 °C · 2
/// sections`. A finding longer than that wraps onto two lines inside it.
const CHIP_WIDTH: f32 = 264.0;
/// The popover's width, and the air between it and the chip over it, as the
/// approved design draws them.
const POPOVER_WIDTH: f32 = 340.0;
const POPOVER_GAP: f32 = 6.0;
/// Air between the footer's buttons, and over and under them.
const FOOTER_GAP: f32 = 8.0;
const FOOTER_PAD: f32 = 8.0;
/// The Nominal rows' label column, and the air between a label and its
/// control.
const LABEL_WIDTH: f32 = 84.0;
const LABEL_GAP: f32 = 8.0;
/// What the popover keeps clear of the screen's edges.
const SCREEN_MARGIN: f32 = 8.0;
/// A pick-one row's radio mark, a check box's size, and the air from it to
/// the row's name: a table's own, so the names stand where a table's do.
const MODE_MARK_SIDE: f32 = CHECK_BOX_SIDE;
const MODE_MARK_GAP: f32 = 6.0;
/// The mode names' column, and the air between a name and what it would
/// run.
const MODE_NAME_WIDTH: f32 = 118.0;
const MODE_GAP: f32 = 8.0;
/// The chevron after why a mode will not run, and the air before it.
const CHEVRON_SIDE: f32 = 11.0;
const CHEVRON_GAP: f32 = 4.0;
/// Every string the run chip measures, paints, and announces, and what it
/// leads with.
struct RunConfigChipCopy {
    lead: ChipLead,
    title: String,
    summary: String,
    /// The second line says why Run will not run: in the warning tone.
    warns: bool,
    /// Why Run will not run in the mode, alone and as a sentence starts:
    /// what the second line says where the mode and why do not fit
    /// together, `Paired rows don't match`.
    alone: Option<String>,
    accessibility: String,
    /// A press opens the popover, which the chevron says; a finding's press
    /// opens its row instead.
    opens_popover: bool,
    /// The end of the second line that stays whole when the line is
    /// shortened: where a failed run's error is told.
    kept_tail: Option<&'static str>,
    /// The title takes the second line too where one line is too short
    /// for it: a finding, whose sentence is the chip's whole point. What
    /// to change stands under it only whole; otherwise it is read in the
    /// hover.
    wraps: bool,
}

/// Where a failed run's chip sends the reader for the whole error.
const SEE_RUNS: &str = " \u{00b7} Runs tab";

impl RunConfigChipCopy {
    /// Say the point the drawing's values are read at: under a finished
    /// run's name, in place of its tasks and their time, and in what the
    /// chip says when it is pointed at.
    fn with_drawn_point(mut self, state: &ChipState<'_>, drawn: Option<&DrawnPoint>) -> Self {
        let Some(drawn) = drawn else {
            return self;
        };
        if matches!(state, ChipState::Finding(_)) {
            return self;
        }
        self.accessibility = format!(
            "{} The drawing shows run {} at {}.",
            self.accessibility, drawn.run, drawn.name
        );
        if matches!(state, ChipState::Finished { unmet: None, .. }) {
            self.summary = format!("{DRAWN_AT} {}", drawn.name);
        }
        self
    }
}

fn run_config_chip_copy(
    model: &Model,
    modes: &ModeRuns,
    state: &ChipState<'_>,
) -> RunConfigChipCopy {
    let test = model.sim_setup.active_plan_name().as_str().to_owned();
    let runs = || idle_line(model, modes);
    // A line that says nothing is wrong.
    let plain = |line: String| (line, false, None);
    let (lead, title, (summary, warns, alone)) = match state {
        ChipState::Idle => (ChipLead::Icon(WorkbenchIcon::Sliders), test.clone(), runs()),
        // The busy mark says it goes on; an ellipsis after the name would
        // read as a name cut short.
        ChipState::Checking => (ChipLead::Busy, format!("Checking {test}"), runs()),
        ChipState::Finding(issue) => (
            ChipLead::Problem(Problem::Failure),
            sentence_words(issue.headline.as_deref().unwrap_or(&issue.observed)),
            plain(sentence_words(
                issue.required.as_deref().unwrap_or_default(),
            )),
        ),
        ChipState::Running(progress) => (
            ChipLead::Busy,
            progress.map_or_else(|| format!("Running {test}"), TaskProgress::line),
            match (progress, progress.and_then(TaskProgress::time_left)) {
                (_, Some(left)) => plain(format!("{test} \u{00b7} {left}")),
                // Before its first task the title names the test; under it,
                // what the run runs.
                (None, None) => runs(),
                (Some(_), None) => plain(test.clone()),
            },
        ),
        ChipState::Finished {
            run,
            name,
            tasks,
            seconds,
            known_after,
            unmet,
        } => (
            match unmet {
                Some(unmet) if unmet.fails() => ChipLead::Problem(Problem::Failure),
                Some(_) => ChipLead::Problem(Problem::Warning),
                None => ChipLead::Icon(WorkbenchIcon::Check),
            },
            // A run with a name of its own is named by it, not its test's.
            format!("Run {run} \u{00b7} {}", name.unwrap_or(&test)),
            plain(unmet.map_or_else(
                || {
                    format!(
                        "{} \u{00b7} {}",
                        known_after.map_or_else(
                            || counted(*tasks, "task", "tasks"),
                            |(ran, trials)| {
                                format!(
                                    "Yield known after {} of {} trials",
                                    grouped_count(ran),
                                    grouped_count(trials as usize)
                                )
                            },
                        ),
                        rspice_vocabulary::quantity::format_elapsed(*seconds)
                    )
                },
                |unmet| capitalised(&unmet.words()),
            )),
        ),
        ChipState::Failed {
            run,
            failed,
            tasks,
            why,
            ..
        } => (
            ChipLead::Problem(Problem::Failure),
            if *tasks > 1 {
                format!("Run {run} \u{00b7} {failed} of {tasks} tasks failed")
            } else {
                format!("Run {run} failed")
            },
            plain(why.as_deref().map_or_else(
                || "See the Runs tab".to_owned(),
                |why| format!("{}{SEE_RUNS}", sentence_words(why)),
            )),
        ),
        ChipState::Stopped {
            run,
            finished,
            tasks,
            ..
        } => (
            ChipLead::Icon(WorkbenchIcon::Stop),
            format!("Run {run} stopped"),
            plain(if *tasks > 1 {
                format!("{finished} of {tasks} finished{SEE_RUNS}")
            } else {
                "See the Runs tab".to_owned()
            }),
        ),
    };
    let opens_popover = !matches!(state, ChipState::Finding(_));
    let kept_tail = Some(SEE_RUNS).filter(|tail| summary.ends_with(tail));
    let accessibility = match state {
        ChipState::Idle => match sections_read(model) {
            Some(sections) => {
                format!("Test {title}: {summary}. The run reads {sections}. {CHOOSE}")
            }
            None => format!("Test {title}: {summary}. {CHOOSE}"),
        },
        // A finding that says all there is to say has nothing under it.
        ChipState::Finding(_) if summary.is_empty() => format!("{title}; open what to change"),
        ChipState::Finding(_) => format!("{title}: {summary}; open what to change"),
        ChipState::Failed {
            run,
            name: Some(name),
            ..
        }
        | ChipState::Stopped {
            run,
            name: Some(name),
            ..
        } => format!("{title}, Run {run} \u{00b7} {name}, {summary}. {CHOOSE}"),
        _ => format!("{title}, {summary}. {CHOOSE}"),
    };
    RunConfigChipCopy {
        lead,
        title,
        summary,
        warns,
        alone,
        accessibility,
        opens_popover,
        kept_tail,
        wraps: matches!(state, ChipState::Finding(_)),
    }
}

/// `count` with the noun it counts.
fn counted(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", grouped_count(count))
    }
}

/// `text` shortened to `room` at the end of a word, with an ellipsis, so
/// the chip never cuts a word in two; a first word wider than the room is
/// shortened as any text is.
fn elide_words(ui: &egui::Ui, text: &str, font: &egui::FontId, room: f32) -> String {
    let width = |words: &str| {
        ui.painter()
            .layout_no_wrap(words.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    if width(text) <= room {
        return text.to_owned();
    }
    let mut end = text.len();
    while let Some(space) = text[..end].rfind(' ') {
        end = space;
        let head = text[..end].trim_end_matches([' ', '\u{00b7}', ':', ',', ';']);
        if head.is_empty() {
            break;
        }
        let shortened = format!("{head}\u{2026}");
        if width(&shortened) <= room {
            return shortened;
        }
    }
    elide_text(ui, text, font, room)
}

/// The chip's second line, shortened at a word to `room`, keeping whole the
/// tail that says where a failed run's error is read; in the warning tone
/// where it says why Run will not run, and that alone where the mode and why
/// do not fit together.
fn paint_summary(
    ui: &egui::Ui,
    copy: &RunConfigChipCopy,
    font: egui::FontId,
    room: f32,
    rect: egui::Rect,
) {
    let t = Tokens::get(ui.ctx());
    let ink = if copy.warns {
        t.color.warn
    } else {
        t.color.text_faint
    };
    let line = match copy
        .kept_tail
        .and_then(|tail| Some((copy.summary.strip_suffix(tail)?, tail)))
    {
        // The error shortens; where to read all of it stays.
        Some((head, tail)) => {
            let tail_width = ui
                .painter()
                .layout_no_wrap(tail.to_owned(), font.clone(), ink)
                .size()
                .x;
            format!("{}{tail}", elide_words(ui, head, &font, room - tail_width))
        }
        None => {
            let whole = ui
                .painter()
                .layout_no_wrap(copy.summary.clone(), font.clone(), ink)
                .size()
                .x;
            match &copy.alone {
                Some(alone) if whole > room => elide_words(ui, alone, &font, room),
                _ => elide_words(ui, &copy.summary, &font, room),
            }
        }
    };
    ui.painter().text(
        egui::Pos2::new(rect.left() + 31.0, rect.center().y + 7.0),
        egui::Align2::LEFT_CENTER,
        line,
        font,
        ink,
    );
}

/// `text` over two lines of `room`, broken between words, the second
/// shortened at a word where even two are too few; `None` where it fits
/// on one, or where its first word alone is wider than the room.
fn two_lines(
    ui: &egui::Ui,
    text: &str,
    font: &egui::FontId,
    room: f32,
) -> Option<(String, String)> {
    let width = |words: &str| {
        ui.painter()
            .layout_no_wrap(words.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    if width(text) <= room {
        return None;
    }
    let words = text.split(' ').collect::<Vec<_>>();
    let first = (1..words.len())
        .take_while(|count| width(&words[..*count].join(" ")) <= room)
        .last()?;
    Some((
        words[..first].join(" "),
        elide_words(ui, &words[first..].join(" "), font, room),
    ))
}

/// A sentence as a chip line says it: without its closing full stop.
fn sentence_words(sentence: &str) -> String {
    let sentence = sentence.trim();
    sentence.strip_suffix('.').unwrap_or(sentence).to_owned()
}

/// Where the next Run of a Monte Carlo campaign that keeps its trials
/// resumes: the first of its trials the last run of the same campaign did
/// not keep, past its first. Read from what the setup draws; a changed
/// deck, which only preparing the run reads, starts afresh when Run finds
/// it, and the Console says so.
fn resumes_at(model: &Model, setup: &MonteCarloSetup) -> Option<u64> {
    if !setup.retain_trials {
        return None;
    }
    let runs = &model.simulation.retained.runs;
    let run = runs.iter().find(|run| {
        run.facts
            .as_ref()
            .and_then(|facts| facts.monte_carlo.as_ref())
            .is_some_and(|kept| setup.draws(kept))
    })?;
    let first = u64::from(setup.first_trial);
    let at = crate::workbench::simulate::run_trials::run_trials(runs, run).first_unsolved(first);
    (first + 1..first + u64::from(setup.trials))
        .contains(&at)
        .then_some(at)
}

/// The chip's second line while nothing goes, whether it says why Run will
/// not run, which it says in the warning tone, and why alone, for a chip too
/// narrow for the mode and why together. Where Run would run no analysis,
/// that is all it says.
fn idle_line(model: &Model, modes: &ModeRuns) -> (String, bool, Option<String>) {
    if model
        .sim_setup
        .enabled_analysis_instances()
        .next()
        .is_none()
    {
        return (NO_ANALYSIS_INCLUDED.to_owned(), true, None);
    }
    let mode = model.sim_setup.run_set.mode;
    let Some((mode, runs)) = modes.iter().find(|(each, _)| *each == mode) else {
        return (mode.label().to_owned(), false, None);
    };
    let (line, warns) = mode_line(model, *mode, runs);
    (line, warns, runs.as_ref().err().map(|why| capitalised(why)))
}

/// What Run would run in each mode, or why it will not, in the order the
/// popover lists them: read once a frame, for the chip's line, its width
/// and the popover's rows.
type ModeRuns = [(RunMode, Result<String, String>)];

fn modes_runs(model: &Model) -> Vec<(RunMode, Result<String, String>)> {
    RunMode::ALL
        .iter()
        .map(|mode| (*mode, mode_runs(model, *mode)))
        .collect()
}

/// The chip's second line for `mode`, and whether it says why Run will not
/// run in it: the mode, then what Run would run in it or why it will not,
/// `runs`. A corners-and-sweeps Run of one point is a single run, which the
/// line says rather than name a sweep.
fn mode_line(model: &Model, mode: RunMode, runs: &Result<String, String>) -> (String, bool) {
    match runs {
        Ok(_)
            if mode == RunMode::SweepsAndCorners && single_run(model, &model.sim_setup.run_set) =>
        {
            (
                format!("{SINGLE_RUN} \u{00b7} {}", nominal_point(model)),
                false,
            )
        }
        Ok(runs) => (format!("{} \u{00b7} {runs}", mode.label()), false),
        Err(why) => (format!("{} \u{00b7} {why}", mode.label()), true),
    }
}

/// What the chip's line calls a corners-and-sweeps Run of one point.
pub(in crate::workbench) const SINGLE_RUN: &str = "Single run";

/// How a test runs, as the chip's line names it but without the point a
/// single run runs at: `Single run`, or the mode and what a run in it runs,
/// `Monte Carlo, 200 trials`. `run_set` is the test's own. It is read from
/// the setup alone, so a list of tests validates none of them: why Run will
/// not run the open test in its mode is the chip's to say.
pub(in crate::workbench) fn test_run_words(model: &Model, run_set: &RunSetState) -> String {
    let mode = run_set.mode;
    if mode == RunMode::SweepsAndCorners && single_run(model, run_set) {
        SINGLE_RUN.to_owned()
    } else {
        format!("{}, {}", mode.label(), mode_size(model, run_set, mode))
    }
}

/// What Run would run in `mode`, said short: an optimization by its steps;
/// Monte Carlo by its trials, or the trial a kept campaign resumes at;
/// corners and sweeps by their points, or as a single run. Or why Run will
/// not run the test in that mode, where that is known before a run is
/// prepared.
fn mode_runs(model: &Model, mode: RunMode) -> Result<String, String> {
    if let Some(why) = crate::workbench::surfaces::simulate::page_runset::not_ready(model, mode) {
        return Err(why);
    }
    Ok(mode_size(model, &model.sim_setup.run_set, mode))
}

/// What a run of `run_set` in `mode` runs, said short, as [`mode_runs`]
/// says it where Run would run it.
fn mode_size(model: &Model, run_set: &RunSetState, mode: RunMode) -> String {
    match mode {
        RunMode::Optimization => counted(run_set.optimization.steps as usize, "step", "steps"),
        RunMode::MonteCarlo => {
            let setup = &run_set.monte_carlo;
            match resumes_at(model, setup) {
                Some(at) => format!("resuming at trial {at} of {}", setup.trials),
                None => counted(setup.trials as usize, "trial", "trials"),
            }
        }
        RunMode::SweepsAndCorners if single_run(model, run_set) => "single run".to_owned(),
        RunMode::SweepsAndCorners => {
            counted(configured_pvt_count(model, run_set), "point", "points")
        }
    }
}

/// Whether a corners-and-sweeps Run of `run_set` runs one point, on no
/// model file's or temperature row: the nominal point.
fn single_run(model: &Model, run_set: &RunSetState) -> bool {
    configured_pvt_count(model, run_set) == 1
        && run_set
            .enabled_dimension_of(RunSetDimensionKind::ModelSection)
            .is_none()
        && run_set
            .enabled_dimension_of(RunSetDimensionKind::Temperature)
            .is_none()
}

/// The nominal point as the chip's line says it: its temperature, then the
/// model sections it reads where a ticked file has any, `27 \u{00b0}C \u{00b7}
/// ff` or `27 \u{00b0}C \u{00b7} 2 sections`.
fn nominal_point(model: &Model) -> String {
    let temperature = pvt_temperature_label(
        model.sim_setup.reference_pvt.temperature_celsius,
        model.preferences.quantity_presentation_policy(),
    );
    // A count stays whole with what it counts where the line is shortened.
    match sections_label(model) {
        Some(sections) => format!(
            "{temperature} \u{00b7} {}",
            sections.replace(' ', "\u{00a0}")
        ),
        None => temperature,
    }
}

/// Each ticked model file with sections and the section a press of Run
/// reads from it, `section ff of process.lib and section typical of
/// design.lib`, as the chip's hover says them; `None` where no ticked file
/// has sections, or where a model file's row of the run set names each
/// point's sections.
fn sections_read(model: &Model) -> Option<String> {
    let run_set = &model.sim_setup.run_set;
    if run_set
        .enabled_dimension_of(RunSetDimensionKind::ModelSection)
        .is_some()
    {
        return None;
    }
    let sections = model.sections_in_effect();
    let files = sections
        .files()
        .iter()
        .map(|file| format!("section {} of {}", file.section, file.file))
        .collect::<Vec<_>>();
    match files.split_last() {
        None => None,
        Some((last, [])) => Some(last.clone()),
        Some((last, rest)) => Some(format!("{} and {last}", rest.join(", "))),
    }
}

/// `words` with a capital first letter, as a row's sentence starts.
fn capitalised(words: &str) -> String {
    let mut letters = words.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// Chip box for measured copy: the lead's gutter, the wider of the two
/// lines, and the chevron's gutter where a press opens the popover, capped at
/// what the toolbar reserves for it.
fn run_config_chip_width(title_width: f32, summary_width: f32, chevron: bool) -> f32 {
    let tail = if chevron { 22.0 } else { 12.0 };
    (31.0 + title_width.max(summary_width) + tail).min(RUN_CONFIG_CHIP_MAX_WIDTH)
}

/// Draw the run chip over `model` as `state` has it, enabled as `add`, the
/// dispatcher's answer for Add analysis, says: both need an open test. A
/// press opens the popover that picks the run mode, the test and the
/// nominal point, or, on a finding, the row it is about; a press on the
/// greyed chip asks for why it is greyed. Over a drawing whose values come
/// from one of several points, `drawn` names it, and the popover picks
/// another. Returns what the reader asked of it.
pub(in crate::workbench) fn run_config_selector(
    ui: &mut egui::Ui,
    model: &Model,
    locale: UiNumberLocale,
    (state, drawn): (&ChipState<'_>, Option<&DrawnPoint>),
    add: CommandAvailability,
    height: f32,
) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    let modes = modes_runs(model);
    let copy = run_config_chip_copy(model, &modes, state).with_drawn_point(state, drawn);
    let availability = add;
    let repair = match state {
        ChipState::Finding(issue) => Some(issue.remediation.clone()),
        _ => None,
    };
    let enabled =
        (repair.is_some() || availability == CommandAvailability::Available) && ui.is_enabled();
    // As wide as what it says, so no dead space follows its lines, and no
    // wider than a finding's two wrapped lines need.
    let measure = |text: &str, font: egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, t.color.text)
            .size()
            .x
    };
    let width = run_config_chip_width(
        measure(&copy.title, theme::sans(tokens::FS_1, FontWeight::Medium)),
        measure(
            &copy.summary,
            theme::mono(tokens::FS_0, FontWeight::Regular),
        ),
        copy.opens_popover,
    )
    .min(CHIP_WIDTH);
    // A greyed chip still answers a press, a touch included, by saying why.
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, &copy.accessibility)
    });
    let popover = ui.make_persistent_id("workbench.run_chip.popover");
    let open = egui::Popup::is_id_open(ui.ctx(), popover);

    let hovered = enabled && (response.hovered() || open);
    ui.painter().rect(
        rect,
        t.radius,
        if hovered {
            t.color.bg_hover
        } else {
            t.color.bg_inset
        },
        egui::Stroke::new(
            1.0,
            if hovered {
                t.color.border_strong
            } else {
                t.color.border
            },
        ),
        egui::StrokeKind::Inside,
    );
    let lead = egui::Rect::from_center_size(
        egui::Pos2::new(rect.left() + 16.0, rect.center().y),
        Vec2::splat(16.0),
    );
    match copy.lead {
        ChipLead::Icon(icon) => icon.paint(
            ui.painter(),
            lead,
            if enabled {
                t.color.text_dim
            } else {
                t.color.text_faint
            },
        ),
        ChipLead::Busy => paint_busy_mark(ui.painter(), lead),
        ChipLead::Problem(problem) => paint_problem_mark(
            ui.painter(),
            egui::Rect::from_center_size(lead.center(), Vec2::splat(PROBLEM_MARK_SIDE)),
            problem,
        ),
    }
    // The chip shortens its lines with an ellipsis rather than cut a glyph
    // at the chevron's gutter.
    let room = rect.width() - 31.0 - if copy.opens_popover { 22.0 } else { 12.0 };
    let title_font = theme::sans(tokens::FS_1, FontWeight::Medium);
    let summary_font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let title_color = if enabled {
        t.color.text
    } else {
        t.color.text_faint
    };
    let wrapped = copy
        .wraps
        .then(|| two_lines(ui, &copy.title, &title_font, room))
        .flatten();
    let (title, summary) = match wrapped {
        Some((first, second)) => (first, Some(second)),
        None => (elide_words(ui, &copy.title, &title_font, room), None),
    };
    // What to change stands under a finding only whole; where it does not
    // fit, the finding stands alone and the hover says what to change. It
    // stands alone too where it says all there is to say.
    let alone = copy.wraps
        && summary.is_none()
        && (copy.summary.is_empty()
            || ui
                .painter()
                .layout_no_wrap(copy.summary.clone(), summary_font.clone(), title_color)
                .size()
                .x
                > room);
    let title_y = if alone {
        rect.center().y
    } else {
        rect.center().y - 6.5
    };
    ui.painter().text(
        egui::Pos2::new(rect.left() + 31.0, title_y),
        egui::Align2::LEFT_CENTER,
        title,
        title_font.clone(),
        title_color,
    );
    if let Some(second) = summary {
        ui.painter().text(
            egui::Pos2::new(rect.left() + 31.0, rect.center().y + 7.0),
            egui::Align2::LEFT_CENTER,
            second,
            title_font,
            title_color,
        );
    } else if !alone {
        paint_summary(ui, &copy, summary_font, room, rect);
    }
    if copy.opens_popover {
        // Up while the popover hangs open under the chip.
        let chevron = if open {
            WorkbenchIcon::ChevronUp
        } else {
            WorkbenchIcon::ChevronDown
        };
        chevron.paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::Pos2::new(rect.right() - 10.0, rect.center().y),
                Vec2::splat(11.0),
            ),
            t.color.text_faint,
        );
    }
    theme::paint_focus_ring_outset(ui, &response, rect);
    let mut request = None;
    if response.clicked() {
        match (enabled, repair, &availability) {
            (true, Some(remediation), _) => request = Some(RunChipRequest::Repair(remediation)),
            (true, None, _) => egui::Popup::toggle_id(ui.ctx(), popover),
            (false, _, CommandAvailability::Disabled(reason)) => {
                request = Some(RunChipRequest::Refused((*reason).to_owned()));
            }
            (false, ..) => {}
        }
    }
    if egui::Popup::is_id_open(ui.ctx(), popover) {
        let rows = PopoverRows::of(model, locale, &modes, drawn);
        // Within the room left of the chip's right edge, which the
        // popover's right edge stands under.
        let room = rect.right() - ui.ctx().content_rect().left() - SCREEN_MARGIN;
        let opening = !open;
        // The design's width is the popover's outside, its frame's line
        // included.
        let frame = egui::Frame::popup(ui.style()).inner_margin(0.0);
        let width = (POPOVER_WIDTH - 2.0 * frame.stroke.width)
            .min(room)
            .max(1.0);
        egui::Popup::from_response(&response)
            .id(popover)
            .open_memory(None)
            .align(egui::RectAlign::BOTTOM_END)
            .gap(POPOVER_GAP)
            .width(width)
            .frame(frame)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(width);
                request = popover_body(ui, &rows, opening);
                if matches!(
                    request,
                    Some(
                        RunChipRequest::NewTest
                            | RunChipRequest::EditSetup
                            | RunChipRequest::SetUp(_)
                            | RunChipRequest::Fix(_)
                    )
                ) {
                    ui.close();
                }
            });
        // Escape hands the keyboard back to the chip it came from.
        if !egui::Popup::is_id_open(ui.ctx(), popover)
            && ui.input(|input| input.key_pressed(egui::Key::Escape))
        {
            response.request_focus();
        }
    }
    if enabled {
        response.on_hover_text(&copy.accessibility);
    } else if let CommandAvailability::Disabled(reason) = availability {
        response.on_hover_text(reason);
    }
    request
}

/// A plan the popover offers.
struct PlanRow {
    id: SimulationPlanId,
    name: String,
    active: bool,
}

/// A run mode the popover offers.
struct ModeRow {
    mode: RunMode,
    /// The mode Run runs the test in.
    chosen: bool,
    /// What Run would run in it, or why it will not.
    runs: Result<String, String>,
    /// Where a press on why it will not run opens, as the press says it.
    fix: Option<String>,
}

/// What a plain Run runs at, in the popover: the temperature, and the
/// sections the test chooses on its Models card.
struct ReferenceRow {
    celsius: f64,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
}

/// The points of the run shown that the drawing's values can be read at,
/// each with one of its analyses there.
struct DrawingRows {
    run: u64,
    points: Vec<(usize, String)>,
    shown: usize,
}

/// What the popover lists: the run modes, the plans Run can run, the points
/// the drawing's values can be read at, and the nominal point a plain Run
/// runs at.
struct PopoverRows {
    modes: Vec<ModeRow>,
    plans: Vec<PlanRow>,
    drawing: Option<DrawingRows>,
    reference: ReferenceRow,
    /// Run uses Monte Carlo, whose trials vary around the nominal point.
    monte_carlo: bool,
    /// The test declares corners or steps a model file's sections, so the
    /// trials are drawn at each of them.
    over_corners: bool,
}

impl PopoverRows {
    /// Every test of the project in the tests list's order, so picking one
    /// leaves every row where it was.
    fn of(
        model: &Model,
        locale: UiNumberLocale,
        modes: &ModeRuns,
        drawn: Option<&DrawnPoint>,
    ) -> Self {
        let setup = &model.sim_setup;
        let open = setup.stable_analysis_plan().ok().map(|plan| plan.id());
        let plans: Vec<PlanRow> = setup
            .plan_order()
            .into_iter()
            .filter_map(|id| {
                Some(PlanRow {
                    id,
                    name: setup.plan_name(id)?.to_string(),
                    active: open == Some(id),
                })
            })
            .collect();
        let reference = setup.reference_pvt;
        let modes = modes
            .iter()
            .map(|(mode, runs)| ModeRow {
                mode: *mode,
                chosen: *mode == setup.run_set.mode,
                runs: runs.clone(),
                fix: runs
                    .is_err()
                    .then(|| {
                        crate::workbench::surfaces::simulate::page_runset::fix_words(model, *mode)
                    })
                    .flatten(),
            })
            .collect();
        let run = model.simulation.active_run();
        let drawing = drawn.zip(run).map(|(drawn, run)| {
            let points: Vec<_> = model
                .simulation
                .points_of_the_run_shown()
                .into_iter()
                .map(|(at, point)| (at, crate::state::point_name(run, point)))
                .collect();
            let shown = points
                .iter()
                .position(|(_, name)| *name == drawn.name)
                .unwrap_or(0);
            DrawingRows {
                run: drawn.run,
                points,
                shown,
            }
        });
        Self {
            modes,
            plans,
            drawing,
            reference: ReferenceRow {
                celsius: reference.temperature_celsius,
                policy: model.preferences.quantity_presentation_policy(),
                locale,
            },
            monte_carlo: setup.run_set.mode == RunMode::MonteCarlo,
            over_corners: setup.run_set.enabled_corners().next().is_some()
                || setup
                    .run_set
                    .enabled_dimension_of(RunSetDimensionKind::ModelSection)
                    .is_some(),
        }
    }

    /// The Nominal section's head: in Monte Carlo it says where the trials
    /// vary: around the point, or around each corner the test declares.
    fn nominal_column(&self) -> Column {
        let column = Column::reading(NOMINAL_HEAD, 0.0).unsortable();
        match (self.monte_carlo, self.over_corners) {
            (false, _) => column,
            (true, false) => column.end_text(NOMINAL_NOTE),
            (true, true) => column.end_text(CORNERS_NOTE),
        }
    }

    /// The mode names' column: the design's, or the widest name where the
    /// interface's type sets one wider.
    fn mode_names_width(&self, ui: &Ui) -> f32 {
        let t = Tokens::get(ui.ctx());
        self.modes
            .iter()
            .map(|row| {
                ui.painter()
                    .layout_no_wrap(row.mode.label().to_owned(), row_font(), t.color.text)
                    .size()
                    .x
            })
            .fold(MODE_NAME_WIDTH, f32::max)
    }

    /// The Nominal rows' labels, whole.
    fn reference_labels(&self) -> &'static [&'static str] {
        &[TEMPERATURE]
    }

    /// The Nominal labels' column: the design's, or the widest label where
    /// the interface's type sets one wider.
    fn reference_label_width(&self, ui: &Ui) -> f32 {
        let t = Tokens::get(ui.ctx());
        self.reference_labels()
            .iter()
            .map(|label| {
                ui.painter()
                    .layout_no_wrap((*label).to_owned(), row_font(), t.color.text_dim)
                    .size()
                    .x
                    .ceil()
            })
            .fold(LABEL_WIDTH, f32::max)
    }
}

/// The words of the popover's rows: a standard table's, a size up from its
/// heads.
fn row_font() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

/// A section's head band, a table's own: a table of no rows under
/// `column`, a reading column, so its words take the popover's width rather
/// than stopping at their own.
fn section_head(ui: &mut Ui, id: &str, column: Column) {
    let columns = [column];
    let _ = DataTable::new(id, &columns, 0)
        .standard_rows()
        .in_popover()
        .show(ui, |_| Vec::new());
}

/// The popover's sections and foot. Returns what the reader asked of them.
fn popover_body(ui: &mut Ui, rows: &PopoverRows, opening: bool) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    let lines = LineHeights::standard(&t);
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let mode = mode_section(ui, rows, opening);
    let footer_h = compact_height(&t.metrics) + 2.0 * FOOTER_PAD;
    let reference_h = lines.head + lines.row * rows.reference_labels().len() as f32;
    // Below the chip the tests have the rest of the screen, less their head,
    // the Nominal section and the foot. The drawing's points share it: their
    // head and at most half the rows.
    let heads = lines.head * if rows.drawing.is_some() { 2.0 } else { 1.0 };
    let room = (ui.ctx().content_rect().bottom()
        - ui.cursor().top()
        - heads
        - reference_h
        - footer_h
        - SCREEN_MARGIN)
        .max(lines.row * 3.0);
    let points_h = rows.drawing.as_ref().map_or(0.0, |drawing| {
        (lines.row * drawing.points.len() as f32)
            .min(lines.row * POINT_ROWS)
            .min(room * 0.5)
    });
    let test = test_section(ui, rows, room - points_h, opening);
    let point = rows
        .drawing
        .as_ref()
        .and_then(|drawing| drawing_section(ui, drawing, points_h, opening));
    let reference = reference_section(ui, rows, opening);
    footer(ui).or(reference).or(point).or(test).or(mode)
}

/// How many of the run's points show before their list scrolls.
const POINT_ROWS: f32 = 6.0;

/// The points of the run shown, under a head that names the run: each with
/// its radio mark, filled on the one the drawing's values are read at. The
/// rows scroll within `height`. Returns the point the reader picked, which
/// Results then shows as well.
fn drawing_section(
    ui: &mut Ui,
    drawing: &DrawingRows,
    height: f32,
    opening: bool,
) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    section_head(
        ui,
        "workbench.run_chip.drawing",
        Column::reading(DRAWING_HEAD, 0.0)
            .unsortable()
            .end_text(format!("Run {}", drawing.run)),
    );
    let picks: Vec<Pick<'_>> = drawing
        .points
        .iter()
        .enumerate()
        .map(|(at, (_, name))| Pick {
            name,
            label: name.clone(),
            chosen: at == drawing.shown,
        })
        .collect();
    let row = LineHeights::standard(&t).row;
    let mut area = menu_scroll_area(row * picks.len() as f32, height);
    if opening {
        // The point shown is in sight, a row above it as well.
        area = area.vertical_scroll_offset(row * drawing.shown.saturating_sub(1) as f32);
    }
    let picked = area
        .id_salt("workbench.run_chip.drawing")
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            pick_rows(
                ui,
                "workbench.run_chip.point",
                &picks,
                None,
                (false, opening),
                |_, _, _, _| {},
            )
        })
        .inner;
    picked
        .pressed
        .and_then(|row| drawing.points.get(row))
        .map(|(at, _)| RunChipRequest::DrawingPoint(*at))
}

/// What a section of pick-one rows keeps while the popover stays open: the
/// row the keyboard is on, and whether the arrows moved it there.
#[derive(Debug, Clone, Copy, Default)]
struct PickKeys {
    row: usize,
    arrowed: bool,
}

/// One row of a pick-one section: its name, what it says to a screen
/// reader, and whether it is the one picked.
struct Pick<'a> {
    name: &'a str,
    label: String,
    chosen: bool,
}

/// What the reader did to a section of pick-one rows this frame: the row
/// they picked, and where they asked for a row's menu.
#[derive(Default)]
struct Picked {
    pressed: Option<usize>,
    menu: Option<(usize, egui::Pos2)>,
}

/// Pick-one rows, the run modes' or the tests': on each a radio mark,
/// filled amber on the chosen row, then its name in a column `names` wide,
/// or as wide as the row leaves where `names` is `None`. `after` paints the
/// rest of a row from where that column ends, given the row's id and its
/// band. No row is washed for being chosen: the wash is the pointer's or
/// the keyboard's. The rows are one stop for the keyboard, which `keyboard`
/// takes there when the popover opens: Up and Down move along them and
/// Enter picks.
fn pick_rows(
    ui: &mut Ui,
    salt: &str,
    picks: &[Pick<'_>],
    names: Option<f32>,
    (keyboard, opening): (bool, bool),
    mut after: impl FnMut(&mut Ui, egui::Id, Rect, f32),
) -> Picked {
    let t = Tokens::get(ui.ctx());
    let ids: Vec<egui::Id> = (0..picks.len())
        .map(|row| ui.id().with((salt, row)))
        .collect();
    let memory = ui.id().with((salt, "keys"));
    let chosen = picks.iter().position(|pick| pick.chosen).unwrap_or(0);
    let start = PickKeys {
        row: chosen,
        ..PickKeys::default()
    };
    let mut keys = if opening {
        if keyboard && let Some(id) = ids.get(chosen) {
            ui.memory_mut(|memory| memory.request_focus(*id));
        }
        start
    } else {
        ui.data(|data| data.get_temp::<PickKeys>(memory))
            .unwrap_or(start)
    };
    // Up and Down move the keyboard along the rows and stop at their ends.
    let mut moved = false;
    if let Some(at) = ids
        .iter()
        .position(|id| ui.memory(|memory| memory.has_focus(*id)))
    {
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                ids[at],
                egui::EventFilter {
                    horizontal_arrows: false,
                    vertical_arrows: true,
                    tab: false,
                    escape: false,
                },
            );
        });
        let (up, down) = ui.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            )
        });
        keys.arrowed |= up || down;
        let next = if up {
            at.checked_sub(1)
        } else if down {
            Some(at + 1).filter(|next| *next < ids.len())
        } else {
            None
        };
        if let Some(next) = next {
            keys.row = next;
            moved = true;
            ui.memory_mut(|memory| memory.request_focus(ids[next]));
        }
    }
    let height = LineHeights::standard(&t).row;
    let mut picked = Picked::default();
    for (index, pick) in picks.iter().enumerate() {
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
        // A run may list thousands of points: only the rows in sight, and
        // the one the keyboard is on, are drawn.
        if index != keys.row && !ui.is_rect_visible(rect) {
            continue;
        }
        // One stop for Tab: only the row the keyboard is on takes it.
        let sense = if index == keys.row {
            egui::Sense::click()
        } else {
            egui::Sense::CLICK
        };
        let response = ui.interact(rect, ids[index], sense);
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::RadioButton,
                true,
                pick.chosen,
                &pick.label,
            )
        });
        if moved && index == keys.row {
            response.scroll_to_me(None);
        }
        // The row's last point is its rule.
        let band = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 1.0));
        // Read every frame, so it sees what moved the focus.
        let visible = theme::focus_is_visible(ui.ctx(), &response);
        let focused = response.has_focus() && (keys.arrowed || visible);
        if focused {
            ui.painter().rect_filled(band, 0.0, t.color.accent_dim);
        } else if response.hovered() {
            ui.painter().rect_filled(band, 0.0, t.color.bg_hover);
        }
        // Tab brings the ring as well: the rows are one stop among the
        // popover's controls.
        if visible {
            theme::paint_focus_ring(ui, &response, band);
        }
        let mut left = band.left() + TABLE_EDGE_INSET;
        paint_accent_radio_mark(
            ui.painter(),
            Rect::from_center_size(
                pos2(left + MODE_MARK_SIDE * 0.5, band.center().y),
                Vec2::splat(MODE_MARK_SIDE),
            ),
            pick.chosen,
            response.hovered(),
        );
        left += MODE_MARK_SIDE + MODE_MARK_GAP;
        let room = (band.right() - TABLE_EDGE_INSET - left).max(1.0);
        let font = row_font();
        ui.painter().text(
            pos2(left, band.center().y),
            egui::Align2::LEFT_CENTER,
            elide_words(ui, pick.name, &font, names.unwrap_or(room).min(room)),
            font,
            t.color.text,
        );
        if let Some(names) = names {
            after(ui, ids[index], band, left + names + MODE_GAP);
        }
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );
        if response.clicked() {
            // A press takes the keyboard to the row, without its wash.
            if ui.input(|input| input.pointer.any_click()) {
                keys.arrowed = false;
                response.request_focus();
            }
            keys.row = index;
            if !pick.chosen {
                picked.pressed = Some(index);
            }
        }
        if response.secondary_clicked() {
            picked.menu = response.interact_pointer_pos().map(|at| (index, at));
        }
    }
    ui.data_mut(|data| data.insert_temp(memory, keys));
    picked
}

/// The run mode's rows, first in the popover: each mode with its radio
/// mark, and what Run would run in it, or why it will not. A press on a row
/// makes Run use that mode, a mode that will not run included, which Run
/// then refuses with its reason; a press on the reason opens where it is
/// fixed, and the row's menu opens the mode's page. The keyboard goes to
/// these rows when the popover opens. Returns what the reader asked of
/// them.
fn mode_section(ui: &mut Ui, rows: &PopoverRows, opening: bool) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    section_head(
        ui,
        "workbench.run_chip.modes",
        Column::reading(MODE_HEAD, 0.0).unsortable(),
    );
    let said: Vec<String> = rows
        .modes
        .iter()
        .map(|row| match &row.runs {
            Ok(runs) => runs.clone(),
            Err(why) => capitalised(why),
        })
        .collect();
    let picks: Vec<Pick<'_>> = rows
        .modes
        .iter()
        .zip(&said)
        .map(|(row, said)| Pick {
            name: row.mode.label(),
            label: format!("{}: {said}", row.mode.label()),
            chosen: row.chosen,
        })
        .collect();
    let mono = theme::mono(tokens::FS_1, FontWeight::Regular);
    let mut request = None;
    let mut index = 0;
    let picked = pick_rows(
        ui,
        "workbench.run_chip.mode",
        &picks,
        Some(rows.mode_names_width(ui)),
        (true, opening),
        |ui, id, band, left| {
            let (row, said) = (&rows.modes[index], &said[index]);
            index += 1;
            let room = (band.right() - TABLE_EDGE_INSET - left).max(1.0);
            match &row.fix {
                Some(fix) if row.runs.is_err() => {
                    if mode_fix(ui, id, band, (left, room), said, fix) {
                        request = Some(RunChipRequest::Fix(row.mode));
                    }
                }
                _ => {
                    ui.painter().text(
                        pos2(left, band.center().y),
                        egui::Align2::LEFT_CENTER,
                        elide_words(ui, said, &mono, room),
                        mono.clone(),
                        t.color.text_faint,
                    );
                }
            }
        },
    );
    if let Some(row) = picked.pressed.and_then(|row| rows.modes.get(row)) {
        request = Some(RunChipRequest::Mode(row.mode));
    }
    // The menu keeps its own open state in a flag, so opening it leaves the
    // popover open.
    let menu_at = ui.id().with("workbench.run_chip.mode_menu_at");
    let mut menu = picked
        .menu
        .or_else(|| ui.data(|data| data.get_temp::<(usize, egui::Pos2)>(menu_at)));
    if opening {
        menu = None;
    }
    if let Some((index, at)) = menu
        && let Some(row) = rows.modes.get(index)
    {
        let id = ui.id().with(("workbench.run_chip.mode_menu", index));
        let mut open = true;
        let label = format!("Open {} setup", row.mode.label());
        let _ = menu_popup_at(
            id,
            ui.ctx().clone(),
            egui::PopupAnchor::Position(at),
            ui.layer_id(),
        )
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            if ui.button(&label).clicked() {
                request = Some(RunChipRequest::SetUp(row.mode));
                ui.close();
            }
        });
        if !open || matches!(request, Some(RunChipRequest::SetUp(_))) {
            menu = None;
        }
    }
    ui.data_mut(|data| match menu {
        Some(menu) => {
            data.insert_temp(menu_at, menu);
        }
        None => data.remove::<(usize, egui::Pos2)>(menu_at),
    });
    request
}

/// The project's tests, under the Test head that counts them: each with its
/// radio mark, filled on the open test, by name. A press on another opens
/// it, where the reader is. The rows scroll within `room` where there are more than
/// it holds. Returns the test the reader picked.
fn test_section(
    ui: &mut Ui,
    rows: &PopoverRows,
    room: f32,
    opening: bool,
) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    section_head(
        ui,
        "workbench.run_chip.tests",
        Column::reading(PLAN_HEAD, 0.0)
            .unsortable()
            .end_number(rows.plans.len().to_string()),
    );
    let picks: Vec<Pick<'_>> = rows
        .plans
        .iter()
        .map(|plan| Pick {
            name: plan.name.as_str(),
            label: plan.name.clone(),
            chosen: plan.active,
        })
        .collect();
    let height = LineHeights::standard(&t).row * picks.len() as f32;
    let picked = menu_scroll_area(height, room)
        .id_salt("workbench.run_chip.tests")
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            pick_rows(
                ui,
                "workbench.run_chip.test",
                &picks,
                None,
                (false, opening),
                |_, _, _, _| {},
            )
        })
        .inner;
    picked
        .pressed
        .and_then(|row| rows.plans.get(row))
        .map(|plan| RunChipRequest::ActivatePlan(plan.id))
}

/// Why a mode will not run, `said` from `left` on its row's `band` within
/// `room`, in the warning tone and with a chevron after it: a press on it
/// opens where it is fixed, which `fix` says, and the hover says whole.
/// Returns whether it was pressed.
fn mode_fix(
    ui: &mut Ui,
    row: egui::Id,
    band: Rect,
    (left, room): (f32, f32),
    said: &str,
    fix: &str,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let font = row_font();
    let shown = elide_words(ui, said, &font, room - CHEVRON_GAP - CHEVRON_SIDE);
    let words = ui.painter().layout_no_wrap(shown, font, t.color.warn);
    let size = words.size();
    let reach = Rect::from_min_max(
        pos2(left, band.top()),
        pos2(left + size.x + CHEVRON_GAP + CHEVRON_SIDE, band.bottom()),
    );
    // Over the row, which a press on the rest of it chooses.
    let response = ui.interact(reach, row.with("fix"), egui::Sense::CLICK);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, true, fix));
    let words_top = band.center().y - size.y * 0.5;
    ui.painter()
        .galley(pos2(left, words_top), words, t.color.warn);
    WorkbenchIcon::ChevronRight.paint(
        ui.painter(),
        Rect::from_center_size(
            pos2(reach.right() - CHEVRON_SIDE * 0.5, band.center().y),
            Vec2::splat(CHEVRON_SIDE),
        ),
        t.color.warn,
    );
    if response.hovered() {
        ui.painter().hline(
            left..=left + size.x,
            words_top + size.y - 1.0,
            egui::Stroke::new(1.0, t.color.warn),
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("{said}. {fix}."))
        .clicked()
}

/// The Nominal section, what a plain Run runs at, under the Nominal head:
/// its temperature. The sections it reads are the ones the test chooses on
/// its Models card. Returns the nominal the reader asked for, or why what
/// they typed is not one.
fn reference_section(ui: &mut Ui, rows: &PopoverRows, opening: bool) -> Option<RunChipRequest> {
    let reference = &rows.reference;
    section_head(ui, "workbench.run_chip.reference", rows.nominal_column());
    let label_width = rows.reference_label_width(ui);
    let field = reference_row(ui, TEMPERATURE, label_width);
    let asked = temperature_field(ui, field, reference, opening);
    // Why the nominal temperature typed was refused, under its row, while
    // the field still holds it.
    if let Some((_, reason)) = temperature_refusal(ui.ctx()) {
        let left = ui.cursor().left() + TABLE_EDGE_INSET;
        compact_field_refusal(ui, left, TABLE_EDGE_INSET, &reason);
    }
    match asked? {
        Err(words) => Some(RunChipRequest::Unreadable(words)),
        Ok(celsius) => Some(RunChipRequest::Reference(celsius)),
    }
}

/// Where the nominal temperature last refused is kept: what was typed, and
/// why, until the field holds other words or the popover opens again.
fn temperature_refusal_id() -> egui::Id {
    egui::Id::new("workbench.run_chip.temperature.refused")
}

/// The nominal temperature last refused, and why, if the field still holds
/// it.
fn temperature_refusal(ctx: &egui::Context) -> Option<(String, String)> {
    ctx.data(|data| data.get_temp::<(String, String)>(temperature_refusal_id()))
}

/// Keep the nominal temperature `celsius` refused for `reason`: the field
/// keeps it, ringed, with the reason under its row.
pub(crate) fn refuse_temperature(ctx: &egui::Context, celsius: f64, reason: String) {
    let refused = (celsius_text(celsius), sentence_of(&reason));
    ctx.data_mut(|data| data.insert_temp(temperature_refusal_id(), refused));
}

/// Let go of a refused nominal temperature: the field shows the nominal
/// point again.
pub(crate) fn clear_temperature_refusal(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<(String, String)>(temperature_refusal_id()));
}

/// `clause` as a sentence: a capital first letter and a full stop.
fn sentence_of(clause: &str) -> String {
    let clause = clause.trim().trim_end_matches('.');
    let mut letters = clause.chars();
    letters.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), letters.as_str())
    })
}

/// One Nominal row, a standard row tall: `label` in the label column
/// `label_width` wide, ruled at its foot as a table's row is. Returns where
/// its control goes: the rest of the row, at a compact control's height.
fn reference_row(ui: &mut Ui, label: &str, label_width: f32) -> Rect {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), LineHeights::standard(&t).row),
        egui::Sense::hover(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    let height = compact_height(&t.metrics);
    // The row's last point is its rule; the control takes the rest, with
    // equal air over and under it.
    let top = rect.top() + ((rect.height() - 1.0 - height) * 0.5).max(0.0);
    let field = Rect::from_min_max(
        pos2(
            rect.left() + TABLE_EDGE_INSET + label_width + LABEL_GAP,
            top,
        ),
        pos2(rect.right() - TABLE_EDGE_INSET, top + height),
    );
    ui.painter().text(
        pos2(rect.left() + TABLE_EDGE_INSET, field.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        row_font(),
        t.color.text_dim,
    );
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    field
}

/// The nominal temperature's field, in °C, filling `rect`. It holds what
/// the reader types while they type; Enter, Tab or a click away asks for it,
/// and Escape leaves the reference as it was. Each opening of the popover
/// starts from the reference. Returns the temperature asked for, or why the
/// words are not one.
fn temperature_field(
    ui: &mut Ui,
    rect: Rect,
    reference: &ReferenceRow,
    opening: bool,
) -> Option<Result<f64, String>> {
    let draft = ui.id().with("workbench.run_chip.temperature");
    if opening {
        ui.data_mut(|data| data.remove::<String>(draft));
        clear_temperature_refusal(ui.ctx());
    }
    let shown = celsius_text(reference.celsius);
    let refused = temperature_refusal(ui.ctx());
    let mut text = ui
        .data(|data| data.get_temp::<String>(draft))
        .or_else(|| refused.as_ref().map(|(text, _)| text.clone()))
        .unwrap_or_else(|| shown.clone());
    let mut field = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("workbench.run_chip.temperature")
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let response = compact_mono_input_with_unit(
        &mut field,
        TEMPERATURE_FIELD,
        &mut text,
        rect.width(),
        CELSIUS,
    );
    let t = Tokens::get(ui.ctx());
    if refused.as_ref().is_some_and(|(words, _)| *words == text) {
        ui.painter().rect_stroke(
            response.rect,
            t.radius,
            egui::Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
    } else if refused.is_some() {
        // Other words than the refused ones: the refusal no longer applies.
        clear_temperature_refusal(ui.ctx());
    }
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(draft, text.clone()));
    } else {
        ui.data_mut(|data| data.remove::<String>(draft));
        if !response.lost_focus() {
            // Reached by Tab or a click, the field's words are selected, so
            // the first key typed replaces them.
            let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(text.chars().count()),
                )));
            egui::TextEdit::store_state(ui.ctx(), response.id, state);
        }
    }
    if !response.lost_focus() {
        return None;
    }
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        clear_temperature_refusal(ui.ctx());
        return None;
    }
    if text.trim() == shown || refused.is_some_and(|(words, _)| words == text) {
        return None;
    }
    let read = StatedUnit::of(CELSIUS)
        .read(&text, reference.policy, reference.locale)
        .map_err(|error| error.to_string())
        .and_then(|celsius| ReferencePvtPoint::at(celsius).map(|point| point.temperature_celsius));
    if let Err(words) = &read {
        let refused = (text.clone(), sentence_of(words));
        ui.data_mut(|data| data.insert_temp(temperature_refusal_id(), refused));
    }
    Some(read)
}

/// A reference temperature as the field shows it: plain digits, `27`,
/// `-40`, `27.5`.
fn celsius_text(celsius: f64) -> String {
    format!("{celsius}")
}

/// The foot under the sections' last rule: New test, then Edit setup, each
/// as wide as its words, at the popover's right. Returns which was pressed.
fn footer(ui: &mut Ui) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    let height = compact_height(&t.metrics);
    let (band, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), height + 2.0 * FOOTER_PAD),
        egui::Sense::hover(),
    );
    // Laid from the right edge leftwards: Edit setup last in the row.
    let mut right = band.right() - TABLE_EDGE_INSET;
    let mut place = |ui: &Ui, label: &str| {
        let width = Button::new(label).compact().measured_width(ui);
        right -= width;
        let rect = Rect::from_min_size(pos2(right, band.top() + FOOTER_PAD), vec2(width, height));
        right -= FOOTER_GAP;
        rect
    };
    let setup_rect = place(ui, EDIT_SETUP);
    let new_rect = place(ui, NEW_TEST);
    let button = |ui: &mut Ui, rect: Rect, label: &str| {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            Button::new(label)
                .compact()
                .min_width(rect.width())
                .show(ui)
        })
        .inner
    };
    let new = button(ui, new_rect, NEW_TEST);
    let setup = button(ui, setup_rect, EDIT_SETUP);
    if new.clicked() {
        Some(RunChipRequest::NewTest)
    } else {
        setup.clicked().then_some(RunChipRequest::EditSetup)
    }
}

/// Draw the chip that stands in for the plan chip where Run runs a deck:
/// the deck's file name over "Deck", enabled as `show`, the dispatcher's
/// answer for Show deck, says. Returns whether the reader pressed it.
pub(in crate::workbench) fn deck_chip(
    ui: &mut egui::Ui,
    deck: &str,
    show: CommandAvailability,
    height: f32,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let enabled = show == CommandAvailability::Available && ui.is_enabled();
    let accessibility = format!("Deck {deck}; show the deck Run runs");
    let summary = "Deck";
    let measure = |text: &str, font: egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, t.color.text)
            .size()
            .x
    };
    let width = run_config_chip_width(
        measure(deck, theme::sans(tokens::FS_0, FontWeight::Medium)),
        measure(summary, theme::mono(tokens::FS_0, FontWeight::Regular)),
        true,
    );
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(width, height),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, &accessibility)
    });
    let hovered = enabled && response.hovered();
    ui.painter().rect(
        rect,
        t.radius,
        if hovered {
            t.color.bg_hover
        } else {
            t.color.bg_inset
        },
        egui::Stroke::new(
            1.0,
            if hovered {
                t.color.border_strong
            } else {
                t.color.border
            },
        ),
        egui::StrokeKind::Inside,
    );
    WorkbenchIcon::Netlist.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::Pos2::new(rect.left() + 16.0, rect.center().y),
            Vec2::splat(16.0),
        ),
        t.color.text_dim,
    );
    // A long file name keeps its start and its extension, shortened in the
    // middle, and leaves the right inset the chip's width allowed for; hover
    // names it whole.
    let name_font = theme::sans(tokens::FS_0, FontWeight::Medium);
    ui.painter().text(
        egui::Pos2::new(rect.left() + 31.0, rect.center().y - 6.5),
        egui::Align2::LEFT_CENTER,
        elide_middle(ui, deck, &name_font, rect.width() - 31.0 - 22.0),
        name_font,
        t.color.text,
    );
    ui.painter().text(
        egui::Pos2::new(rect.left() + 31.0, rect.center().y + 7.0),
        egui::Align2::LEFT_CENTER,
        summary,
        theme::mono(tokens::FS_0, FontWeight::Regular),
        t.color.text_faint,
    );
    theme::paint_focus_ring_outset(ui, &response, rect);
    let pressed = response.clicked() && enabled;
    response.on_hover_text(&accessibility);
    pressed
}

fn configured_pvt_count(model: &Model, run_set: &RunSetState) -> usize {
    // The run set expands every enabled analysis, so its point count is the
    // whole PVT count; no analysis draft adds points of its own. Corners &
    // sweeps' own points, whichever mode Run uses.
    let points = if std::ptr::eq(run_set, &model.sim_setup.run_set) {
        // The open test's, which the model keeps from frame to frame.
        model.swept_rows().points
    } else {
        crate::workbench::surfaces::simulate::page_runset::swept(run_set).point_count()
    };
    points.max(1)
}

#[cfg(test)]
mod tests {

    use super::*;

    /// The chip is the product's global entry to the test manager, so the
    /// test it names has to be the test that is open — not the name the
    /// fixture project happened to ship with.
    #[test]
    fn the_idle_chip_names_the_open_test_after_a_rename() {
        let mut model = Model::session_start();
        let plan_id = model
            .sim_setup
            .stable_analysis_plan()
            .expect("default plan")
            .id();

        model
            .sim_setup
            .rename_plan(plan_id, "Automotive temperature sweep")
            .expect("rename the active plan");
        let copy = run_config_chip_copy(&model, &modes_runs(&model), &ChipState::Idle);

        assert_eq!(copy.title, "Automotive temperature sweep");
        assert_eq!(copy.summary, "Single run \u{00b7} 27 \u{00b0}C");
        assert_eq!(
            copy.accessibility,
            "Test Automotive temperature sweep: Single run \u{00b7} 27 \u{00b0}C. \
             Choose the run mode, the test and the nominal point that the Run button uses."
        );
        assert!(!copy.accessibility.contains("Default test"));
    }

    /// Each state says what it is in two lines: a check going, a finding as
    /// what is wrong over what to change, a run at its task with the time
    /// left, and a run that ended by its number.
    #[test]
    fn the_chip_says_how_a_check_or_a_run_stands() {
        let model = Model::session_start();
        let test = model.sim_setup.active_plan_name().as_str().to_owned();

        let checking = run_config_chip_copy(&model, &modes_runs(&model), &ChipState::Checking);
        assert_eq!(checking.title, format!("Checking {test}"));
        assert!(matches!(checking.lead, ChipLead::Busy));

        let issue = PreflightIssue {
            check: "Analyses".to_owned(),
            headline: Some("stb1 has no probe".to_owned()),
            observed: "stb1 (Stability): This analysis has no probe.".to_owned(),
            required: Some("Choose the loop's probe to run".to_owned()),
            remediation: PreflightRemediation::SavedOutput { name: None },
        };
        let finding =
            run_config_chip_copy(&model, &modes_runs(&model), &ChipState::Finding(&issue));
        assert_eq!(finding.title, "stb1 has no probe");
        assert_eq!(finding.summary, "Choose the loop's probe to run");
        assert!(!finding.opens_popover, "its press opens the row instead");
        // A finding with no headline is stated by its own sentence.
        let plain = PreflightIssue {
            headline: None,
            observed: "No analysis in this test is switched on.".to_owned(),
            ..issue.clone()
        };
        let plain = run_config_chip_copy(&model, &modes_runs(&model), &ChipState::Finding(&plain));
        assert_eq!(plain.title, "No analysis in this test is switched on");

        let progress = TaskProgress {
            task: 17,
            tasks: 90,
            analysis: "tran1".to_owned(),
            point: Some("SS, 0.9 V, 125 \u{00b0}C".to_owned()),
            left: Some(std::time::Duration::from_secs(170)),
        };
        let running = run_config_chip_copy(
            &model,
            &modes_runs(&model),
            &ChipState::Running(Some(&progress)),
        );
        assert_eq!(
            running.title,
            "17/90 \u{00b7} tran1 \u{00b7} SS, 0.9 V, 125 \u{00b0}C"
        );
        assert_eq!(running.summary, format!("{test} \u{00b7} 3 min left"));

        let finished = run_config_chip_copy(
            &model,
            &modes_runs(&model),
            &ChipState::Finished {
                run: 6,
                name: None,
                tasks: 90,
                seconds: 252.0,
                known_after: None,
                unmet: None,
            },
        );
        assert_eq!(finished.title, format!("Run 6 \u{00b7} {test}"));
        assert_eq!(finished.summary, "90 tasks \u{00b7} 4 min 12 s");
        assert!(matches!(finished.lead, ChipLead::Icon(_)));

        // A run that misses a limit carries the mark the tests list and the
        // status bar give it, and says how many it misses.
        let unmet = |failing, undecided| {
            run_config_chip_copy(
                &model,
                &modes_runs(&model),
                &ChipState::Finished {
                    run: 6,
                    name: None,
                    tasks: 90,
                    seconds: 252.0,
                    known_after: None,
                    unmet: Some(rspice_results::run::UnmetSpecifications {
                        failing,
                        undecided,
                        of: 3,
                    }),
                },
            )
        };
        let missed = unmet(1, 0);
        assert_eq!(missed.title, finished.title);
        assert_eq!(missed.summary, "1 of 3 specifications fails");
        assert!(matches!(missed.lead, ChipLead::Problem(Problem::Failure)));

        // One that was cut short of deciding a limit has not failed it.
        let undecided = unmet(0, 1);
        assert_eq!(undecided.summary, "1 specification not decided");
        assert!(matches!(
            undecided.lead,
            ChipLead::Problem(Problem::Warning)
        ));

        let failed = run_config_chip_copy(
            &model,
            &modes_runs(&model),
            &ChipState::Failed {
                run: 6,
                name: None,
                failed: 3,
                tasks: 90,
                why: Some("Time step too small.".to_owned()),
            },
        );
        assert_eq!(failed.title, "Run 6 \u{00b7} 3 of 90 tasks failed");
        assert_eq!(failed.summary, "Time step too small \u{00b7} Runs tab");

        let stopped = |finished, tasks| {
            run_config_chip_copy(
                &model,
                &modes_runs(&model),
                &ChipState::Stopped {
                    run: 6,
                    name: None,
                    finished,
                    tasks,
                },
            )
        };
        let several = stopped(3, 90);
        assert_eq!(several.title, "Run 6 stopped");
        assert_eq!(several.summary, "3 of 90 finished \u{00b7} Runs tab");
        assert_eq!(stopped(0, 1).summary, "See the Runs tab");

        // A run named after the one it reran is named by that, label and
        // hover alike.
        let rerun = "Rerun of Run 5: TT, 27 \u{00b0}C, r = 1k";
        let finished = run_config_chip_copy(
            &model,
            &modes_runs(&model),
            &ChipState::Finished {
                run: 6,
                name: Some(rerun),
                tasks: 1,
                seconds: 0.5,
                known_after: None,
                unmet: None,
            },
        );
        assert_eq!(finished.title, format!("Run 6 \u{00b7} {rerun}"));
        assert!(finished.accessibility.starts_with(&finished.title));
        let failed = run_config_chip_copy(
            &model,
            &modes_runs(&model),
            &ChipState::Failed {
                run: 6,
                name: Some(rerun),
                failed: 1,
                tasks: 1,
                why: None,
            },
        );
        assert!(
            failed.accessibility.contains(rerun),
            "{}",
            failed.accessibility
        );
    }

    /// The file `bytes` hold, loaded into `model`'s catalogue as `file`,
    /// with `section` chosen for the test on the Models card.
    fn add_file(model: &mut Model, file: &str, bytes: &[u8], section: &str) -> String {
        let name = model
            .model_library_manager
            .load_library_bytes(file, bytes.to_vec(), None)
            .expect("the sectioned file loads");
        model
            .sim_setup
            .model_file_choices
            .push(crate::state::model_library::ModelFileChoice {
                file: name.clone(),
                enabled: true,
                sections: vec![section.to_owned()],
            });
        name
    }

    /// The chip, its hover and Run name the model section a press of Run
    /// reads, as the catalogue and the test stand: none before a file has
    /// sections, the chosen one over a file with no section named after the
    /// nominal process, and a count where two files run different ones.
    #[test]
    fn the_chip_and_run_name_the_section_the_run_reads() {
        use super::super::reference_pvt_label;

        let mut model = Model::session_start();
        let idle =
            |model: &Model| run_config_chip_copy(model, &modes_runs(model), &ChipState::Idle);
        assert_eq!(idle(&model).summary, "Single run \u{00b7} 27 \u{00b0}C");
        assert_eq!(reference_pvt_label(&model), "27 \u{00b0}C");

        let process = add_file(
            &mut model,
            "process.lib",
            b".lib typical\n.model nch NMOS (LEVEL=1 KP=1e-3)\n.endl typical\n\
              .lib ff\n.model nch NMOS (LEVEL=1 KP=2e-3)\n.endl ff\n\
              .lib ss\n.model nch NMOS (LEVEL=1 KP=5e-4)\n.endl ss\n",
            "ff",
        );
        let copy = idle(&model);
        assert_eq!(copy.summary, "Single run \u{00b7} 27 \u{00b0}C \u{00b7} ff");
        assert!(
            copy.accessibility.contains(&format!(
                ". The run reads section ff of {process}. {CHOOSE}"
            )),
            "{}",
            copy.accessibility
        );
        assert_eq!(
            reference_pvt_label(&model),
            "27 \u{00b0}C with model section ff"
        );

        let design = add_file(
            &mut model,
            "design.lib",
            b".lib typical\n.model rd D (IS=1e-14)\n.endl typical\n\
              .lib slow\n.model rd D (IS=1e-15)\n.endl slow\n",
            "typical",
        );
        let copy = idle(&model);
        assert_eq!(
            copy.summary,
            "Single run \u{00b7} 27 \u{00b0}C \u{00b7} 2\u{00a0}sections"
        );
        assert!(
            copy.accessibility.contains(&format!(
                ". The run reads section ff of {process} and section typical of {design}. \
                 {CHOOSE}"
            )),
            "{}",
            copy.accessibility
        );
        assert_eq!(
            reference_pvt_label(&model),
            "27 \u{00b0}C with 2 model sections"
        );
    }

    /// The chip is drawn on every frame, and checks the rows of Corners &
    /// sweeps once for each change of the test.
    #[test]
    fn the_chip_checks_the_rows_once_for_each_change_of_the_test() {
        use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

        let mut model = Model::session_start();
        model.sim_setup.run_set = RunSetState::pvt_fixture();
        let chip = |model: &Model| {
            run_config_chip_copy(model, &modes_runs(model), &ChipState::Idle).summary
        };
        reset();
        let first = chip(&model);
        assert_eq!(chip(&model), first);
        assert_eq!(count(Derivation::RunSetValidation), 1);

        for row in &mut model.sim_setup.run_set.dimensions {
            row.enabled = false;
        }
        assert_ne!(chip(&model), first);
        assert_eq!(count(Derivation::RunSetValidation), 2);
    }

    /// A test's row in the tests list words how the test runs as the chip's
    /// line does, without the point a single run runs at: both read it from
    /// one place.
    #[test]
    fn a_tests_row_words_its_run_mode_as_the_chip_does() {
        use rspice_simulation_contract::corner_config::{CornerBaseAnalysis, CornerConfig};

        let mut model = Model::session_start();
        let chip = |model: &Model| {
            run_config_chip_copy(model, &modes_runs(model), &ChipState::Idle).summary
        };
        let row = |model: &Model| test_run_words(model, &model.sim_setup.run_set);
        assert_eq!(chip(&model), "Single run \u{00b7} 27 \u{00b0}C");
        assert_eq!(row(&model), "Single run");

        model.sim_setup.run_set.mode = RunMode::MonteCarlo;
        model.sim_setup.run_set.monte_carlo.trials = 200;
        assert_eq!(chip(&model), "Monte Carlo \u{00b7} 200 trials");
        assert_eq!(row(&model), "Monte Carlo, 200 trials");

        model.sim_setup.run_set =
            crate::simulation::controller::test_execution::pvt::from_corner_config(&CornerConfig {
                section_sets: Vec::new(),
                voltages: vec![1.0],
                supply_source_names: Vec::new(),
                temperatures: vec![-40.0, 0.0, 27.0, 85.0, 125.0],
                full_matrix: true,
                points: Vec::new(),
                base_analysis: CornerBaseAnalysis::Op,
            });
        assert_eq!(
            mode_size(&model, &model.sim_setup.run_set, RunMode::SweepsAndCorners),
            "5 points"
        );
        assert_eq!(row(&model), "Corners & sweeps, 5 points");
    }

    #[test]
    fn toolbar_pvt_summary_uses_the_global_run_set_exactly_once() {
        use crate::product::ModelSections;
        use rspice_simulation_contract::corner_config::{CornerBaseAnalysis, CornerConfig};

        let reads = |section: &str| ModelSections::chosen().with("models", &[section.to_owned()]);
        let mut model = Model::session_start();
        model.sim_setup.run_set =
            crate::simulation::controller::test_execution::pvt::from_corner_config(&CornerConfig {
                section_sets: vec![reads("TT"), reads("SS")],
                voltages: vec![1.0],
                supply_source_names: Vec::new(),
                temperatures: vec![-40.0, 27.0, 125.0],
                full_matrix: true,
                points: Vec::new(),
                base_analysis: CornerBaseAnalysis::Op,
            });

        assert_eq!(configured_pvt_count(&model, &model.sim_setup.run_set), 6);
    }
}
