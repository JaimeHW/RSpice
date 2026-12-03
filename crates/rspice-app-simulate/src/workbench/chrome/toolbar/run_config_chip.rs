//! The toolbar's run chip: what Run runs, and where the reader picks it.
//!
//! The chip names what a press of Run will do: the test, over how many
//! analyses it runs and where. While a check or a run goes it says how far
//! it has got; a check's finding says what to change, and pressing it opens
//! that row; once a run ends it says how, until the test or the project
//! changes. Otherwise a press opens a popover that picks what Run runs where
//! the reader is, without a trip to the Simulate workspace: the run mode,
//! each with what it would run, or why it will not and a press that opens
//! where that is fixed; which of the project's tests is active, where it has
//! more than one; which of its analyses take part; and the nominal point a
//! plain Run runs at. It never changes what an analysis is: a row opens the
//! analysis on the Analyses page, where it is edited, and the analysis
//! catalogue stands under a rule at its foot.
//!
//! The chip is measured, painted, and announced from one derivation of its
//! copy, because its width, its two clipped lines, and its accessibility label
//! all describe the same plan. Naming that plan from a literal was how the chip
//! kept announcing a fixture plan after a rename, while the live summary beside
//! it made the stale name read as authoritative.

use egui::{Rect, Ui, Vec2, pos2, vec2};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::run_set::{RunMode, RunSetDimensionKind};

use super::{pvt_temperature_label, reference_processes};
use crate::product::{AnalysisInstanceId, ProcessCorner, SimulationPlanId};
use crate::state::{PreflightIssue, PreflightRemediation, TaskProgress};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, LineHeights, RowKey, TABLE_EDGE_INSET, TableState,
    fitted_width, scroll_room,
};
use crate::ui::widgets::{
    Button, PROBLEM_MARK_SIDE, Problem, SegmentedWidth, compact_height, menu_popup_at,
    name_control, paint_busy_mark, paint_problem_mark, segmented,
};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{WorkbenchIcon, elide_middle, elide_text};
use crate::workbench::framework::command_registry::CommandAvailability;
use crate::workbench::layout::RUN_CONFIG_CHIP_MAX_WIDTH;

/// What the reader asked of the run chip this frame. None of it changes what
/// an analysis is or whether the plan holds it.
#[derive(Debug, Clone)]
pub(in crate::workbench) enum RunChipRequest {
    /// Make this the mode Run runs the test in.
    Mode(RunMode),
    /// Open the Setup page of this mode: its row's menu.
    SetUp(RunMode),
    /// Open the place that fixes why this mode will not run: a press on
    /// why, on its row.
    Fix(RunMode),
    /// Open the analysis catalogue, the Analyses page's add flow.
    AddAnalysis,
    /// Open the test's setup beside the drawing, on Design's Setup tab.
    EditSetup,
    /// Make this plan the one Run runs.
    ActivatePlan(SimulationPlanId),
    /// Run includes this analysis (true) or leaves it out (false).
    Include(AnalysisInstanceId, bool),
    /// Open this analysis where it is edited: on Design's Setup tab in
    /// Design, on Simulate › Analyses elsewhere.
    Open(AnalysisInstanceId),
    /// Make (process, temperature in °C) the reference a plain Run runs at.
    Reference(ProcessCorner, f64),
    /// What the reader typed for the reference temperature is not one: why.
    Unreadable(String),
    /// Open the row a check's finding is about, where it is changed.
    Repair(PreflightRemediation),
    /// The greyed chip was pressed: why it is unavailable.
    Refused(String),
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
const ANALYSIS_HEAD: &str = "Analysis";
/// The point a plain Run runs at, as ADE names it.
const NOMINAL_HEAD: &str = "Nominal";
/// What the Nominal head adds while Run uses Monte Carlo: every trial loads
/// the nominal process's models at the nominal temperature and draws its
/// statistics there.
const NOMINAL_NOTE: &str = "trials vary around it";
const TEMPERATURE: &str = "Temperature";
const PROCESS: &str = "Process";
const CELSIUS: &str = "\u{00b0}C";
const NO_ANALYSIS: &str = "This test runs no analysis.";
/// The chip's line where Run would run no analysis.
const NO_ANALYSIS_INCLUDED: &str = "No analysis included";
const ADD_ANALYSIS: &str = "Add analysis\u{2026}";
/// Design's foot button to the test's setup beside the drawing.
const EDIT_SETUP: &str = "Edit setup";
/// What a press of the chip offers, where it opens the popover.
const CHOOSE: &str = "choose the run mode, the test, the analyses and the nominal point Run runs";
/// Air between the footer's buttons, and over and under them.
const FOOTER_GAP: f32 = 8.0;
const FOOTER_PAD: f32 = 6.0;
/// Air between a Reference row's label and its control, and between a typed
/// temperature and its unit.
const LABEL_GAP: f32 = 8.0;
const UNIT_GAP: f32 = 4.0;
/// A field's text inset from its ends.
const FIELD_PAD: f32 = 8.0;
/// What the popover keeps clear of the screen's edges.
const SCREEN_MARGIN: f32 = 8.0;
/// A mode row's check mark, where an analysis row's check box stands, and
/// the air from it to the mode's name.
const MODE_MARK_SIDE: f32 = 14.0;
const MODE_MARK_GAP: f32 = 6.0;
/// Air between a mode's name and what it would run.
const MODE_GAP: f32 = 12.0;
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

fn run_config_chip_copy(
    model: &Model,
    modes: &ModeRuns,
    state: &ChipState<'_>,
) -> RunConfigChipCopy {
    let test = model.sim_setup.active_plan_name().as_str().to_owned();
    let runs = || idle_line(model, modes);
    // A line that says nothing is wrong.
    let plain = |line: String| (line, false);
    let (lead, title, (summary, warns)) = match state {
        ChipState::Idle => (ChipLead::Icon(WorkbenchIcon::Sliders), test.clone(), runs()),
        // The busy mark says it goes on; an ellipsis after the name would
        // read as a name cut short.
        ChipState::Checking => (ChipLead::Busy, format!("Checking {test}"), runs()),
        ChipState::Finding(issue) => (
            ChipLead::Problem(Problem::Failure),
            sentence_words(issue.headline.as_deref().unwrap_or(&issue.observed)),
            plain(sentence_words(&issue.required)),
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
        } => (
            ChipLead::Icon(WorkbenchIcon::Check),
            // A run with a name of its own is named by it, not its test's.
            format!("Run {run} \u{00b7} {}", name.unwrap_or(&test)),
            plain(format!(
                "{} \u{00b7} {}",
                known_after.map_or_else(
                    || counted(*tasks, "task", "tasks"),
                    |(ran, trials)| format!("Yield known after {ran} of {trials} trials"),
                ),
                rspice_vocabulary::quantity::format_elapsed(*seconds)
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
    };
    let opens_popover = !matches!(state, ChipState::Finding(_));
    let kept_tail = Some(SEE_RUNS).filter(|tail| summary.ends_with(tail));
    let accessibility = match state {
        ChipState::Idle => format!("Test {title}, {summary}; {CHOOSE}"),
        ChipState::Finding(_) => format!("{title}: {summary}; open what to change"),
        ChipState::Failed {
            run,
            name: Some(name),
            ..
        } => format!("{title}, Run {run} \u{00b7} {name}, {summary}; {CHOOSE}"),
        _ => format!("{title}, {summary}; {CHOOSE}"),
    };
    RunConfigChipCopy {
        lead,
        title,
        summary,
        warns,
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
        format!("{count} {many}")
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
/// where it says why Run will not run.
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
        None => elide_words(ui, &copy.summary, &font, room),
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
fn resumes_at(model: &Model) -> Option<u64> {
    let setup = &model.sim_setup.run_set.monte_carlo;
    if !setup.retain_trials {
        return None;
    }
    let run = model.simulation.retained.runs.iter().find(|run| {
        run.facts
            .as_ref()
            .and_then(|facts| facts.monte_carlo.as_ref())
            .is_some_and(|kept| setup.campaign(kept.deck_digest.clone()) == *kept)
    })?;
    let kept = run
        .analyses
        .iter()
        .filter(|analysis| analysis.error_message.is_none())
        .filter_map(|analysis| Some(analysis.provenance()?.pvt_point()?.trial()?.number))
        .collect::<std::collections::BTreeSet<_>>();
    let first = u64::from(setup.first_trial);
    (first..first + u64::from(setup.trials))
        .find(|trial| !kept.contains(trial))
        .filter(|at| *at > first)
}

/// The chip's second line while nothing goes, and whether it says why Run
/// will not run, which it says in the warning tone. Where Run would run no
/// analysis, that is all it says.
fn idle_line(model: &Model, modes: &ModeRuns) -> (String, bool) {
    if model
        .sim_setup
        .enabled_analysis_instances()
        .next()
        .is_none()
    {
        return (NO_ANALYSIS_INCLUDED.to_owned(), true);
    }
    let mode = model.sim_setup.run_set.mode;
    modes.iter().find(|(each, _)| *each == mode).map_or_else(
        || (mode.label().to_owned(), false),
        |(mode, runs)| mode_line(model, *mode, runs),
    )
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
        Ok(_) if mode == RunMode::SweepsAndCorners && single_run(model) => (
            format!("Single run \u{00b7} {}", nominal_point(model)),
            false,
        ),
        Ok(runs) => (format!("{} \u{00b7} {runs}", mode.label()), false),
        Err(why) => (format!("{} \u{00b7} {why}", mode.label()), true),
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
    let run_set = &model.sim_setup.run_set;
    Ok(match mode {
        RunMode::Optimization => counted(run_set.optimization.steps as usize, "step", "steps"),
        RunMode::MonteCarlo => {
            let setup = &run_set.monte_carlo;
            match resumes_at(model) {
                Some(at) => format!("resuming at trial {at} of {}", setup.trials),
                None => counted(setup.trials as usize, "trial", "trials"),
            }
        }
        RunMode::SweepsAndCorners if single_run(model) => "single run".to_owned(),
        RunMode::SweepsAndCorners => counted(configured_pvt_count(model), "point", "points"),
    })
}

/// Whether a corners-and-sweeps Run runs one point, on no process or
/// temperature axis: the nominal point.
fn single_run(model: &Model) -> bool {
    let run_set = &model.sim_setup.run_set;
    configured_pvt_count(model) == 1
        && run_set
            .enabled_dimension_of(RunSetDimensionKind::ProcessSection)
            .is_none()
        && run_set
            .enabled_dimension_of(RunSetDimensionKind::Temperature)
            .is_none()
}

/// The nominal point as the chip's line says it: its temperature, then its
/// process where the nominal offers one, `27 \u{00b0}C TT`.
fn nominal_point(model: &Model) -> String {
    let nominal = model.sim_setup.reference_pvt;
    let temperature = pvt_temperature_label(
        nominal.temperature_celsius,
        model.preferences.quantity_presentation_policy(),
    );
    if reference_processes(model).is_empty() {
        temperature
    } else {
        format!("{temperature} {}", nominal.process.short_name())
    }
}

/// `words` with a capital first letter, as a row's sentence starts.
fn capitalised(words: &str) -> String {
    let mut letters = words.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// `Transient · 1 ms`, `AC · 1 Hz to 1 GHz`, `Operating point`: a kind with
/// main numbers by them, any other kind by its name.
fn analysis_name(draft: &AnalysisDraft) -> String {
    match draft {
        AnalysisDraft::OperatingPoint(_) => "Operating point".to_owned(),
        AnalysisDraft::Transient(setup) => {
            format!("Transient \u{00b7} {}", spelled(&setup.stop, "s"))
        }
        AnalysisDraft::Ac(setup) => format!(
            "AC \u{00b7} {} to {}",
            spelled(&setup.fstart, "Hz"),
            spelled(&setup.fstop, "Hz")
        ),
        other => other.kind().label().to_owned(),
    }
}

/// What a popover row says after [`analysis_name`]: a transient's step, an
/// AC sweep's points. `None` for a kind its name says whole, or a number the
/// plan leaves blank.
fn analysis_detail(draft: &AnalysisDraft) -> Option<String> {
    let given = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
    match draft {
        AnalysisDraft::Transient(setup) => {
            given(&setup.step).map(|step| format!("step {}", spelled(&step, "s")))
        }
        AnalysisDraft::Ac(setup) => given(&setup.points).map(|points| match setup.sweep {
            0 => format!("{points} points/decade"),
            1 => format!("{points} points/octave"),
            _ => format!("{points} points"),
        }),
        _ => None,
    }
}

/// `text` as a reader writes the quantity, `1 ms`, or as typed when it is not
/// a number, such as a design variable.
fn spelled(text: &str, unit: &str) -> String {
    rspice_app_state::quantity::parse_engineering_value(text).map_or_else(
        |_| text.trim().to_owned(),
        |value| rspice_results::verification::format_bound(value, unit),
    )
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
/// press opens the popover that picks the test and the analyses Run runs,
/// or, on a finding, the row it is about; a press on the greyed chip asks
/// for why it is greyed. Returns what the reader asked of it.
pub(in crate::workbench) fn run_config_selector(
    ui: &mut egui::Ui,
    model: &Model,
    state: &ChipState<'_>,
    add: CommandAvailability,
    in_design: bool,
    height: f32,
) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    let modes = modes_runs(model);
    let copy = run_config_chip_copy(model, &modes, state);
    let availability = add;
    let repair = match state {
        ChipState::Finding(issue) => Some(issue.remediation.clone()),
        _ => None,
    };
    let enabled =
        (repair.is_some() || availability == CommandAvailability::Available) && ui.is_enabled();
    let title_width = ui
        .painter()
        .layout_no_wrap(
            copy.title.clone(),
            theme::sans(tokens::FS_0, FontWeight::Medium),
            t.color.text,
        )
        .size()
        .x;
    let summary_width = ui
        .painter()
        .layout_no_wrap(
            copy.summary.clone(),
            theme::mono(tokens::FS_0, FontWeight::Regular),
            t.color.text_faint,
        )
        .size()
        .x;
    // As wide as the second line says any of the modes, so choosing another
    // leaves the toolbar where it stands.
    let modes_width = modes
        .iter()
        .map(|(mode, runs)| {
            ui.painter()
                .layout_no_wrap(
                    mode_line(model, *mode, runs).0,
                    theme::mono(tokens::FS_0, FontWeight::Regular),
                    t.color.text_faint,
                )
                .size()
                .x
        })
        .fold(summary_width, f32::max);
    let width = run_config_chip_width(title_width, modes_width, copy.opens_popover);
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
    // At its cap the chip shortens its lines with an ellipsis rather than
    // cutting a glyph at the chevron's gutter.
    let room = rect.width() - 31.0 - if copy.opens_popover { 22.0 } else { 12.0 };
    let title_font = theme::sans(tokens::FS_0, FontWeight::Medium);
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
    // fit, the finding stands alone and the hover says what to change.
    let alone = copy.wraps
        && summary.is_none()
        && ui
            .painter()
            .layout_no_wrap(copy.summary.clone(), summary_font.clone(), title_color)
            .size()
            .x
            > room;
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
        WorkbenchIcon::ChevronDown.paint(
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
        let rows = PopoverRows::of(model, &modes);
        // As wide as its rows, within the room left of the chip's right edge,
        // which the popover's right edge stands under.
        let room = rect.right() - ui.ctx().content_rect().left() - SCREEN_MARGIN;
        let commands = Commands {
            add: add == CommandAvailability::Available,
            setup: in_design,
            opening: !open,
        };
        let width = rows.width(ui, commands).min(room).max(1.0);
        egui::Popup::from_response(&response)
            .id(popover)
            .open_memory(None)
            .align(egui::RectAlign::BOTTOM_END)
            .width(width)
            .frame(egui::Frame::popup(ui.style()).inner_margin(0.0))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(width);
                request = popover_body(ui, &rows, commands);
                if matches!(
                    request,
                    Some(
                        RunChipRequest::AddAnalysis
                            | RunChipRequest::EditSetup
                            | RunChipRequest::Open(_)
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

/// What the popover's foot can do, and whether it opened this frame.
#[derive(Clone, Copy)]
struct Commands {
    add: bool,
    /// The popover offers Edit setup: Design's Setup tab, beside the drawing.
    setup: bool,
    /// The popover opened this frame: the keyboard goes into it, and its
    /// tables start from the active plan.
    opening: bool,
}

/// A plan the popover offers.
struct PlanRow {
    id: SimulationPlanId,
    name: String,
    active: bool,
}

/// One analysis of the active plan, in the popover.
struct AnalysisRow {
    id: AnalysisInstanceId,
    name: String,
    detail: Option<String>,
    included: bool,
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

/// What a plain Run runs at, in the popover.
struct ReferenceRow {
    process: ProcessCorner,
    celsius: f64,
    /// The processes the reader can pick among, fast to slow; empty where
    /// no model library defines a corner, and the popover shows no process.
    processes: Vec<ProcessCorner>,
}

/// What the popover lists: the run modes, the plans Run can run, the active
/// plan's analyses in plan order, a prerequisite among them as the Analyses
/// page lists it, and the nominal point a plain Run runs at.
struct PopoverRows {
    modes: Vec<ModeRow>,
    plans: Vec<PlanRow>,
    analyses: Vec<AnalysisRow>,
    reference: ReferenceRow,
    /// Run uses Monte Carlo, whose trials vary around the nominal point.
    monte_carlo: bool,
}

impl PopoverRows {
    /// The open test and every other test of the project, by name, so
    /// picking one leaves every row where it was.
    fn of(model: &Model, modes: &ModeRuns) -> Self {
        let setup = &model.sim_setup;
        let plan = setup.stable_analysis_plan().ok();
        let mut plans: Vec<PlanRow> = plan
            .map(|plan| PlanRow {
                id: plan.id(),
                name: setup.active_plan_name().to_string(),
                active: true,
            })
            .into_iter()
            .chain(setup.inactive_plans().iter().map(|stored| PlanRow {
                id: stored.id(),
                name: stored.name().to_string(),
                active: false,
            }))
            .collect();
        plans.sort_by_cached_key(|row| row.name.to_lowercase());
        let analyses = plan.map_or_else(Vec::new, |plan| {
            plan.instances()
                .iter()
                .map(|instance| AnalysisRow {
                    id: instance.id(),
                    name: analysis_name(instance.draft()),
                    detail: analysis_detail(instance.draft()),
                    included: instance.enabled(),
                })
                .collect()
        });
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
        Self {
            modes,
            plans,
            analyses,
            reference: ReferenceRow {
                process: reference.process,
                celsius: reference.temperature_celsius,
                processes: reference_processes(model),
            },
            monte_carlo: setup.run_set.mode == RunMode::MonteCarlo,
        }
    }

    /// The Test section shows only where there is another test to pick.
    fn picks_plan(&self) -> bool {
        self.plans.len() > 1
    }

    /// A plan's row: its name, and which plan is active.
    fn plan_cell(&self, row: usize) -> Cell {
        let plan = &self.plans[row];
        let cell = Cell::text(plan.name.as_str());
        if plan.active {
            cell.state("Active", None)
        } else {
            cell
        }
    }

    /// An analysis's row: whether Run includes it, its kind and main numbers.
    fn analysis_cell(&self, row: usize) -> Cell {
        let analysis = &self.analyses[row];
        let cell = Cell::text(analysis.name.as_str()).check(analysis.included);
        match &analysis.detail {
            Some(detail) => cell.suffix(detail.as_str()),
            None => cell,
        }
    }

    /// The Analysis column, its head saying how many of them Run includes.
    fn analysis_column(&self) -> Column {
        let column = Column::name(ANALYSIS_HEAD, 0.0).unsortable();
        if self.analyses.is_empty() {
            return column;
        }
        let on = self
            .analyses
            .iter()
            .filter(|analysis| analysis.included)
            .count();
        column.note(format!("{on} of {} on", self.analyses.len()))
    }

    /// The Nominal section's head, where the section holds a process as
    /// well as the temperature; a temperature alone stands on one row
    /// without a head.
    fn nominal_column(&self) -> Option<Column> {
        (!self.reference.processes.is_empty()).then(|| {
            let column = Column::name(NOMINAL_HEAD, 0.0).unsortable();
            if self.monte_carlo {
                column.note(NOMINAL_NOTE)
            } else {
                column
            }
        })
    }

    /// The width every row, head, line and button shows whole in.
    fn width(&self, ui: &mut Ui, commands: Commands) -> f32 {
        let t = Tokens::get(ui.ctx());
        // A table's only column has the table's edge inset on both sides of
        // its words where a column has its pads.
        let edges = 2.0 * (TABLE_EDGE_INSET - CELL_PAD);
        let analyses: Vec<Cell> = (0..self.analyses.len())
            .map(|row| self.analysis_cell(row))
            .collect();
        let mut rows = fitted_width(ui, &self.analysis_column().head_words(), &analyses);
        if self.picks_plan() {
            let plans: Vec<Cell> = (0..self.plans.len())
                .map(|row| self.plan_cell(row))
                .collect();
            rows = rows.max(fitted_width(ui, PLAN_HEAD, &plans));
        }
        // The tables keep their words clear of the scroll bar's room, which
        // the popover adds rather than take it from the words.
        let rows = rows + edges + scroll_room(ui);
        let empty = ui
            .painter()
            .layout_no_wrap(
                NO_ANALYSIS.to_owned(),
                theme::sans(tokens::FS_0, FontWeight::Regular),
                t.color.text_faint,
            )
            .size()
            .x
            + 2.0 * TABLE_EDGE_INSET;
        let labels = footer_labels(commands);
        let buttons: f32 = labels
            .iter()
            .map(|label| Button::new(label).compact().measured_width(ui))
            .sum();
        let footer = buttons + (labels.len() as f32 - 1.0) * FOOTER_GAP + 2.0 * TABLE_EDGE_INSET;
        rows.max(empty)
            .max(footer)
            .max(self.reference_width(ui))
            .max(self.modes_width(ui))
            .ceil()
    }

    /// The widest mode's name, and the widest of what the modes would run
    /// or why they will not, a reason's chevron included.
    fn mode_columns(&self, ui: &Ui) -> (f32, f32) {
        let t = Tokens::get(ui.ctx());
        let measured = |text: &str, font: egui::FontId| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font, t.color.text)
                .size()
                .x
        };
        let sans = theme::sans(tokens::FS_0, FontWeight::Regular);
        let mono = theme::mono(tokens::FS_0, FontWeight::Regular);
        self.modes
            .iter()
            .fold((0.0_f32, 0.0_f32), |(names, runs), row| {
                let said = match &row.runs {
                    Ok(runs) => measured(runs, mono.clone()),
                    Err(why) => {
                        measured(&capitalised(why), sans.clone()) + CHEVRON_GAP + CHEVRON_SIDE
                    }
                };
                (
                    names.max(measured(row.mode.label(), sans.clone())),
                    runs.max(said),
                )
            })
    }

    /// The width the mode rows show whole in: the check mark's column, the
    /// names, and what each would run or why it will not.
    fn modes_width(&self, ui: &Ui) -> f32 {
        let (names, runs) = self.mode_columns(ui);
        2.0 * TABLE_EDGE_INSET + MODE_MARK_SIDE + MODE_MARK_GAP + names + MODE_GAP + runs
    }

    /// The Nominal rows' labels, whole.
    fn reference_labels(&self) -> &'static [&'static str] {
        if self.reference.processes.is_empty() {
            &[TEMPERATURE]
        } else {
            &[TEMPERATURE, PROCESS]
        }
    }

    /// The width the Nominal rows' labels show whole in.
    fn reference_label_width(&self, ui: &Ui) -> f32 {
        let t = Tokens::get(ui.ctx());
        self.reference_labels()
            .iter()
            .map(|label| {
                ui.painter()
                    .layout_no_wrap(
                        (*label).to_owned(),
                        theme::sans(tokens::FS_0, FontWeight::Regular),
                        t.color.text_dim,
                    )
                    .size()
                    .x
            })
            .fold(0.0, f32::max)
            .ceil()
    }

    /// The width the Nominal section shows whole in: its head, its labels,
    /// then the coldest temperature the nominal takes and its unit, or every
    /// process with its padding, whichever is wider.
    fn reference_width(&self, ui: &Ui) -> f32 {
        let t = Tokens::get(ui.ctx());
        let measured = |text: &str, font: egui::FontId| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font, t.color.text)
                .size()
                .x
        };
        let field = 2.0 * FIELD_PAD
            + measured("\u{2212}273.15", theme::field_mono())
            + UNIT_GAP
            + measured(CELSIUS, theme::field_mono());
        let processes: f32 = self
            .reference
            .processes
            .iter()
            .map(|process| {
                2.0 * FIELD_PAD
                    + measured(
                        process.short_name(),
                        theme::sans(tokens::FS_0, FontWeight::Regular),
                    )
            })
            .sum();
        let head = self.nominal_column().map_or(0.0, |column| {
            fitted_width(ui, &column.head_words(), &[]) + 2.0 * (TABLE_EDGE_INSET - CELL_PAD)
        });
        (2.0 * TABLE_EDGE_INSET + self.reference_label_width(ui) + LABEL_GAP + field.max(processes))
            .max(head)
    }
}

/// The popover's tables and foot. Returns what the reader asked of them.
fn popover_body(ui: &mut Ui, rows: &PopoverRows, commands: Commands) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let mode = mode_section(ui, rows, commands.opening);
    let footer_h = compact_height(&t.metrics) + 2.0 * FOOTER_PAD;
    let nominal_head = if rows.nominal_column().is_some() {
        LineHeights::grid(&t).head
    } else {
        0.0
    };
    let reference_h = nominal_head + t.metrics.row_h * rows.reference_labels().len() as f32;
    // Below the chip the tables have the rest of the screen, less the
    // Nominal rows and the foot: the plans up to half of it, the analyses
    // what the plans leave.
    let room = (ui.ctx().content_rect().bottom()
        - ui.cursor().top()
        - reference_h
        - footer_h
        - SCREEN_MARGIN)
        .max(LineHeights::grid(&t).row * 4.0);
    let top = ui.cursor().top();
    let mut request = None;

    // One test has nothing to pick, and the chip names it.
    if rows.picks_plan() {
        let plan_columns = [Column::name(PLAN_HEAD, 0.0).unsortable()];
        // A plan is picked by a click, or by Enter on the row the arrows reached.
        let keys: Vec<RowKey> = rows
            .plans
            .iter()
            .map(|plan| RowKey::from(format!("{:?}", plan.id)))
            .collect();
        let memory = ui.id().with("workbench.run_chip.plans");
        let active = rows.plans.iter().position(|plan| plan.active);
        let mut state = table_state(ui, memory, commands.opening, active, &keys);
        let response = DataTable::new("workbench.run_chip.plans", &plan_columns, rows.plans.len())
            .max_height(room * 0.5)
            .state(&mut state)
            .keys(&keys)
            .show(ui, |row| vec![rows.plan_cell(row)]);
        ui.data_mut(|data| data.insert_temp(memory, state));
        if let Some(plan) = response
            .activate
            .or(response.clicked)
            .and_then(|row| rows.plans.get(row))
            .filter(|plan| !plan.active)
        {
            request = Some(RunChipRequest::ActivatePlan(plan.id));
        }
    }

    let analysis_columns = [rows.analysis_column()];
    let keys: Vec<RowKey> = rows
        .analyses
        .iter()
        .map(|analysis| RowKey::from(analysis.id.to_string()))
        .collect();
    let memory = ui.id().with("workbench.run_chip.analyses");
    let mut state = table_state(ui, memory, commands.opening, None, &keys);
    let response = DataTable::new(
        "workbench.run_chip.analyses",
        &analysis_columns,
        rows.analyses.len(),
    )
    .state(&mut state)
    .keys(&keys)
    .max_height((room - (ui.cursor().top() - top)).max(LineHeights::grid(&t).row * 2.0))
    .show(ui, |row| vec![rows.analysis_cell(row)]);
    ui.data_mut(|data| data.insert_temp(memory, state));
    // A row's check box is whether Run includes it; the rest of the row opens
    // it where it is edited.
    if let Some((row, included)) = response.checked
        && let Some(analysis) = rows.analyses.get(row)
    {
        request = Some(RunChipRequest::Include(analysis.id, included));
    } else if let Some(analysis) = response
        .activate
        .or(response.clicked)
        .and_then(|row| rows.analyses.get(row))
    {
        request = Some(RunChipRequest::Open(analysis.id));
    }
    if rows.analyses.is_empty() {
        empty_line(ui, NO_ANALYSIS);
    }
    if let Some(asked) = reference_section(ui, rows) {
        request = Some(asked);
    }
    footer(ui, commands).or(request).or(mode)
}

/// What the run mode's rows keep while the popover stays open: the row the
/// keyboard is on, whether the arrows moved it there, and the row whose
/// menu is up, and where.
#[derive(Debug, Clone, Copy, Default)]
struct ModeKeys {
    row: usize,
    arrowed: bool,
    menu: Option<(usize, egui::Pos2)>,
}

/// The run mode's rows, first in the popover: each mode, a check mark on
/// the one Run uses, and what Run would run in it, or why it will not. A
/// press on a row makes Run use that mode, a mode that will not run
/// included, which Run then refuses with its reason; a press on the reason
/// opens where it is fixed, and the row's menu opens the mode's page. The
/// rows are one stop for the keyboard, which the popover opens on: Up and
/// Down move along them and Enter chooses. Returns what the reader asked of
/// them.
fn mode_section(ui: &mut Ui, rows: &PopoverRows, opening: bool) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    // A table of no rows: the section's head band is the tables' own.
    let columns = [Column::name(MODE_HEAD, 0.0).unsortable()];
    let _ = DataTable::new("workbench.run_chip.modes", &columns, 0).show(ui, |_| Vec::new());
    let ids: Vec<egui::Id> = (0..rows.modes.len())
        .map(|row| ui.id().with(("workbench.run_chip.mode", row)))
        .collect();
    let memory = ui.id().with("workbench.run_chip.mode_keys");
    let chosen = rows.modes.iter().position(|row| row.chosen).unwrap_or(0);
    let start = ModeKeys {
        row: chosen,
        ..ModeKeys::default()
    };
    let mut keys = if opening {
        ui.memory_mut(|memory| memory.request_focus(ids[chosen]));
        start
    } else {
        ui.data(|data| data.get_temp::<ModeKeys>(memory))
            .unwrap_or(start)
    };
    // Up and Down move the keyboard along the rows and stop at their ends.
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
            ui.memory_mut(|memory| memory.request_focus(ids[next]));
        }
    }
    let (names, _) = rows.mode_columns(ui);
    let sans = theme::sans(tokens::FS_0, FontWeight::Regular);
    let mono = theme::mono(tokens::FS_0, FontWeight::Regular);
    let height = LineHeights::grid(&t).row;
    let mut request = None;
    for (index, row) in rows.modes.iter().enumerate() {
        let name = row.mode.label();
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
        // One stop for Tab: only the row the keyboard is on takes it.
        let sense = if index == keys.row {
            egui::Sense::click()
        } else {
            egui::Sense::CLICK
        };
        let response = ui.interact(rect, ids[index], sense);
        let said = match &row.runs {
            Ok(runs) => runs.clone(),
            Err(why) => capitalised(why),
        };
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::RadioButton,
                true,
                row.chosen,
                format!("{name}: {said}"),
            )
        });
        // The row's last point is its rule.
        let band = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 1.0));
        // The wash is the keyboard's; the check mark says which mode Run uses.
        let keyboard =
            response.has_focus() && (keys.arrowed || theme::focus_is_visible(ui.ctx(), &response));
        if keyboard {
            ui.painter().rect_filled(band, 0.0, t.color.accent_dim);
        } else if response.hovered() {
            ui.painter().rect_filled(band, 0.0, t.color.bg_hover);
        }
        let mut left = band.left() + TABLE_EDGE_INSET;
        if row.chosen {
            WorkbenchIcon::Check.paint(
                ui.painter(),
                Rect::from_center_size(
                    pos2(left + MODE_MARK_SIDE * 0.5, band.center().y),
                    Vec2::splat(MODE_MARK_SIDE),
                ),
                t.color.accent,
            );
        }
        left += MODE_MARK_SIDE + MODE_MARK_GAP;
        ui.painter().text(
            pos2(left, band.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            sans.clone(),
            t.color.text,
        );
        left += names + MODE_GAP;
        match &row.fix {
            Some(fix) if row.runs.is_err() => {
                if mode_fix(ui, ids[index], band, left, &said, fix) {
                    request = Some(RunChipRequest::Fix(row.mode));
                }
            }
            _ => {
                ui.painter().text(
                    pos2(left, band.center().y),
                    egui::Align2::LEFT_CENTER,
                    &said,
                    mono.clone(),
                    t.color.text_faint,
                );
            }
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
            if !row.chosen {
                request = Some(RunChipRequest::Mode(row.mode));
            }
        }
        if response.secondary_clicked() {
            keys.menu = response.interact_pointer_pos().map(|at| (index, at));
        }
    }
    if let Some((index, at)) = keys.menu
        && let Some(row) = rows.modes.get(index)
    {
        // The popover keeps its own open state; the menu keeps its in a
        // flag, so opening it leaves the popover open.
        let id = ui.id().with(("workbench.run_chip.mode_menu", index));
        let mut open = true;
        let label = format!("Open {} setup", row.mode.label());
        let _ = menu_popup_at(
            id,
            ui.ctx().clone(),
            egui::PopupAnchor::Position(at),
            egui::LayerId::new(egui::Order::Foreground, id),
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
            keys.menu = None;
        }
    }
    ui.data_mut(|data| data.insert_temp(memory, keys));
    request
}

/// Why a mode will not run, `said` from `left` on its row's `band`, in the
/// warning tone and with a chevron after it: a press on it opens where it
/// is fixed, which `fix` says. Returns whether it was pressed.
fn mode_fix(ui: &mut Ui, row: egui::Id, band: Rect, left: f32, said: &str, fix: &str) -> bool {
    let t = Tokens::get(ui.ctx());
    let words = ui.painter().layout_no_wrap(
        said.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.warn,
    );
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
        .on_hover_text(format!("{fix}."))
        .clicked()
}

/// The Nominal section, what a plain Run runs at: its temperature, and its
/// process where a model library defines corners to pick among, under the
/// Nominal head; a temperature alone stands on one row with no head over
/// it. Returns the nominal the reader asked for, or why what they typed is
/// not one.
fn reference_section(ui: &mut Ui, rows: &PopoverRows) -> Option<RunChipRequest> {
    let reference = &rows.reference;
    if let Some(column) = rows.nominal_column() {
        // A table of no rows: the section's head band is the tables' own.
        let columns = [column];
        let _ =
            DataTable::new("workbench.run_chip.reference", &columns, 0).show(ui, |_| Vec::new());
    }
    let label_width = rows.reference_label_width(ui);
    let field = reference_row(ui, TEMPERATURE, label_width);
    let typed = temperature_field(ui, field, reference.celsius);
    let picked = if reference.processes.is_empty() {
        None
    } else {
        let field = reference_row(ui, PROCESS, label_width);
        process_choice(ui, field, reference)
    };
    match (typed, picked) {
        (Some(Err(words)), _) => Some(RunChipRequest::Unreadable(words)),
        (None, None) => None,
        (typed, picked) => Some(RunChipRequest::Reference(
            picked.unwrap_or(reference.process),
            typed.and_then(Result::ok).unwrap_or(reference.celsius),
        )),
    }
}

/// One Nominal row, a row tall: `label` in the label column `label_width`
/// wide, ruled at its foot as a table's row is. Returns where its control
/// goes: the rest of the row, at a compact control's height.
fn reference_row(ui: &mut Ui, label: &str, label_width: f32) -> Rect {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), t.metrics.row_h),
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
        theme::sans(tokens::FS_0, FontWeight::Regular),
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
/// and Escape leaves the reference as it was. Returns the temperature asked
/// for, or why the words are not one.
fn temperature_field(ui: &mut Ui, rect: Rect, celsius: f64) -> Option<Result<f64, String>> {
    let t = Tokens::get(ui.ctx());
    let id = ui.id().with("workbench.run_chip.temperature");
    let draft = id.with("typed");
    let shown = celsius_text(celsius);
    let mut text = if ui.memory(|memory| memory.has_focus(id)) {
        ui.data(|data| data.get_temp::<String>(draft))
            .unwrap_or_else(|| shown.clone())
    } else {
        ui.data_mut(|data| data.remove::<String>(draft));
        shown.clone()
    };
    let font = theme::field_mono();
    let unit = ui
        .painter()
        .layout_no_wrap(CELSIUS.to_owned(), font.clone(), t.color.text_dim);
    let trailing = (FIELD_PAD + unit.size().x + UNIT_GAP)
        .ceil()
        .min(f32::from(i8::MAX)) as i8;
    let mut field = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let response = field.add_sized(
        rect.size(),
        egui::TextEdit::singleline(&mut text)
            .id(id)
            .font(font)
            .text_color(t.color.text)
            .vertical_align(egui::Align::Center)
            .margin(egui::Margin {
                left: FIELD_PAD as i8,
                right: trailing,
                top: 0,
                bottom: 0,
            }),
    );
    let unit_size = unit.size();
    ui.painter().galley(
        pos2(
            response.rect.right() - FIELD_PAD - unit_size.x,
            response.rect.center().y - unit_size.y * 0.5,
        ),
        unit,
        t.color.text_dim,
    );
    name_control(ui, &response, "Nominal temperature in \u{00b0}C");
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(draft, text.clone()));
    } else if !response.lost_focus() {
        // Reached by Tab or a click, the field's words are selected, so the
        // first key typed replaces them.
        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(text.chars().count()),
            )));
        egui::TextEdit::store_state(ui.ctx(), id, state);
    }
    if !response.lost_focus() {
        return None;
    }
    ui.data_mut(|data| data.remove::<String>(draft));
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) || text.trim() == shown {
        return None;
    }
    Some(read_celsius(&text))
}

/// A reference temperature as the field shows it: plain digits, `27`,
/// `-40`, `27.5`.
fn celsius_text(celsius: f64) -> String {
    format!("{celsius}")
}

/// The temperature in °C that `text` states, a number with or without the
/// unit after it, or why it states none.
fn read_celsius(text: &str) -> Result<f64, String> {
    let trimmed = text.trim();
    let number = ["\u{00b0}C", "\u{2103}", "C", "c", "\u{00b0}"]
        .iter()
        .find_map(|unit| trimmed.strip_suffix(unit))
        .unwrap_or(trimmed)
        .trim()
        .replace('\u{2212}', "-");
    rspice_app_state::quantity::parse_engineering_value(&number)
        .map_err(|_| format!("\u{201c}{trimmed}\u{201d} is not a temperature in \u{00b0}C"))
}

/// The reference process as one segmented group filling `rect`. Returns the
/// process the reader picked, when it is another.
fn process_choice(ui: &mut Ui, rect: Rect, reference: &ReferenceRow) -> Option<ProcessCorner> {
    let labels: Vec<&str> = reference
        .processes
        .iter()
        .map(|process| process.short_name())
        .collect();
    let mut chosen = reference
        .processes
        .iter()
        .position(|process| *process == reference.process)?;
    let mut field = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // The group stands at the row's control height, as the field above it.
    field.spacing_mut().interact_size.y = rect.height();
    segmented(
        &mut field,
        "workbench.run_chip.process",
        &labels,
        &mut chosen,
        SegmentedWidth::Equal,
    )
    .then(|| reference.processes[chosen])
    .filter(|process| *process != reference.process)
}

/// A popover table's memory while the popover stays open. Each opening
/// starts afresh, its selection on row `selected`.
fn table_state(
    ui: &Ui,
    memory: egui::Id,
    opening: bool,
    selected: Option<usize>,
    keys: &[RowKey],
) -> TableState {
    if opening {
        let mut state = TableState::default();
        if let Some(row) = selected {
            state.select(row, keys.get(row).cloned());
        }
        state
    } else {
        ui.data(|data| data.get_temp::<TableState>(memory))
            .unwrap_or_default()
    }
}

/// One faint line where a table has no rows, a row tall and ruled as a row.
fn empty_line(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), LineHeights::grid(&t).row),
        egui::Sense::hover(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    ui.painter().text(
        pos2(rect.left() + TABLE_EDGE_INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_faint,
    );
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
}

/// The foot's buttons, in order: Add analysis…, and in Design Edit setup
/// first.
fn footer_labels(commands: Commands) -> &'static [&'static str] {
    if commands.setup {
        &[EDIT_SETUP, ADD_ANALYSIS]
    } else {
        &[ADD_ANALYSIS]
    }
}

/// The foot under the tables' last rule: Add analysis…, and in Design Edit
/// setup before it, each as wide as its words, at the popover's right.
/// Returns which was pressed.
fn footer(ui: &mut Ui, commands: Commands) -> Option<RunChipRequest> {
    let t = Tokens::get(ui.ctx());
    let height = compact_height(&t.metrics);
    let (band, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), height + 2.0 * FOOTER_PAD),
        egui::Sense::hover(),
    );
    // Laid from the right edge leftwards: Add analysis… last in the row.
    let mut right = band.right() - TABLE_EDGE_INSET;
    let mut place = |ui: &Ui, label: &str| {
        let width = Button::new(label).compact().measured_width(ui);
        right -= width;
        let rect = Rect::from_min_size(pos2(right, band.top() + FOOTER_PAD), vec2(width, height));
        right -= FOOTER_GAP;
        rect
    };
    let add_rect = place(ui, ADD_ANALYSIS);
    let setup_rect = commands.setup.then(|| place(ui, EDIT_SETUP));
    let button = |ui: &mut Ui, rect: Rect, label: &str, enabled: bool| {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            Button::new(label)
                .compact()
                .min_width(rect.width())
                .enabled(enabled)
                .show(ui)
        })
        .inner
    };
    let setup = setup_rect.map(|rect| button(ui, rect, EDIT_SETUP, true));
    let add = button(ui, add_rect, ADD_ANALYSIS, commands.add);
    if setup.is_some_and(|setup| setup.clicked()) {
        Some(RunChipRequest::EditSetup)
    } else {
        add.clicked().then_some(RunChipRequest::AddAnalysis)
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

fn configured_pvt_count(model: &Model) -> usize {
    // The run set expands every enabled analysis, so its point count is the
    // whole PVT count; no analysis draft adds points of its own. Corners &
    // sweeps' own points, whichever mode Run uses.
    crate::workbench::surfaces::simulate::page_runset::swept(&model.sim_setup.run_set)
        .point_count()
        .max(1)
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::state::pdk_config::PdkConfig;

    use rspice_app_state::workbench::workspace::restore_model_library_manager;

    /// The chip is the product's global entry to the test manager, so the
    /// test it names has to be the test that is open — not the name the
    /// fixture project happened to ship with.
    #[test]
    fn the_idle_chip_names_the_open_test_after_a_rename() {
        let mut model =
            Model::session_start(PdkConfig::default(), None, restore_model_library_manager);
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
            "Test Automotive temperature sweep, Single run \u{00b7} 27 \u{00b0}C; \
             choose the run mode, the test, the analyses and the nominal point Run runs"
        );
        assert!(!copy.accessibility.contains("Default plan"));
    }

    /// Each state says what it is in two lines: a check going, a finding as
    /// what is wrong over what to change, a run at its task with the time
    /// left, and a run that ended by its number.
    #[test]
    fn the_chip_says_how_a_check_or_a_run_stands() {
        let model = Model::session_start(PdkConfig::default(), None, restore_model_library_manager);
        let test = model.sim_setup.active_plan_name().as_str().to_owned();

        let checking = run_config_chip_copy(&model, &modes_runs(&model), &ChipState::Checking);
        assert_eq!(checking.title, format!("Checking {test}"));
        assert!(matches!(checking.lead, ChipLead::Busy));

        let issue = PreflightIssue {
            check: "Analyses".to_owned(),
            headline: Some("stb1 has no probe".to_owned()),
            observed: "stb1 (Stability): Probe source required".to_owned(),
            required: "Choose the loop's probe to run".to_owned(),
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
            },
        );
        assert_eq!(finished.title, format!("Run 6 \u{00b7} {test}"));
        assert_eq!(finished.summary, "90 tasks \u{00b7} 4 min 12 s");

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

    /// The popover's rows name each analysis by its kind and main numbers.
    #[test]
    fn the_popover_names_each_analysis_by_its_kind() {
        use rspice_simulation_contract::analysis_kind::AnalysisKind;
        let lead =
            |model: &Model| analysis_name(model.sim_setup.leading_analysis_instances()[0].draft());
        let mut model =
            Model::session_start(PdkConfig::default(), None, restore_model_library_manager);
        assert_eq!(lead(&model), "Transient \u{00b7} 1 ms");

        let plan = model.sim_setup.stable_analysis_plan_mut().unwrap();
        let transient = plan.instances()[0].id();
        plan.edit(transient, |draft| {
            if let AnalysisDraft::Transient(setup) = draft {
                "20u".clone_into(&mut setup.stop);
            }
        })
        .unwrap();
        assert_eq!(lead(&model), "Transient \u{00b7} 20 \u{b5}s");

        let plan = model.sim_setup.stable_analysis_plan_mut().unwrap();
        let (ac, _) = plan.insert_at(AnalysisKind::Ac, 0).unwrap();
        plan.repair_dependencies(ac).unwrap();
        assert_eq!(lead(&model), "AC \u{00b7} 1 Hz to 1 GHz");
    }

    #[test]
    fn toolbar_pvt_summary_uses_the_global_run_set_exactly_once() {
        use crate::product::ProcessCorner;
        use rspice_simulation_contract::corner_config::{CornerBaseAnalysis, CornerConfig};

        let mut model =
            Model::session_start(PdkConfig::default(), None, restore_model_library_manager);
        model.sim_setup.run_set =
            crate::simulation::controller::test_execution::pvt::from_corner_config(&CornerConfig {
                process_corners: vec![ProcessCorner::TT, ProcessCorner::SS],
                voltages: vec![1.0],
                supply_source_names: Vec::new(),
                temperatures: vec![-40.0, 27.0, 125.0],
                full_matrix: true,
                points: Vec::new(),
                base_analysis: CornerBaseAnalysis::Op,
            });

        assert_eq!(configured_pvt_count(&model), 6);
    }
}
