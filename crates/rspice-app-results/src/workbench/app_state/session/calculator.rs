//! Waveform calculator session state.
//!
//! The expression, its recall history, and what the last evaluation found.
//! `AppState` owns this so the calculator keeps its place while the user
//! works elsewhere; the floating tool that renders it lives at
//! `workbench::results::calculator`, which reaches down here for the
//! model and hangs its egui half off this type as a second inherent impl.

use std::sync::Arc;

use rspice_results_ui::document_dialogs::measurement::MeasurementPreview;

use crate::analysis::calculator::ast::{CalculatorConstant, CalculatorExpr};
use crate::analysis::calculator::{
    CalcValue, ComplexValue, HeldRuns, RealValue, SimulationContext, evaluator, parser,
};
use crate::product::DatasetId;
use crate::state::{RetainedTrace, SimulationState};
use crate::ui::plot::{CursorPair, fmt_si_significant};
use crate::workbench::documents::result_document::waves::measurement_unit;
use crate::workbench::results_job::{JobContext, JobOutcome, JobState, JobStop, ResultsJob};
use rspice_results::calculator::datasets::{RunDatasets, named_runs};
use rspice_results::calculator::kept;
use rspice_results::family_measurements::{self, MemberSource};
use rspice_results::result_presentation::KeptExpression;

/// How many samples held in memory an evaluation reads on the frame. More,
/// or any the results store keeps, are read by a job.
const FRAME_SAMPLES: usize = 200_000;

/// A successful evaluation: the rounded readout, and the exact number behind
/// it.
///
/// Both, because they answer different questions. The readout is for reading;
/// the `f64` is what click-to-copy puts on the clipboard, so a number taken
/// from here can be pasted somewhere that needs every bit of it.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::workbench) struct CalcResult {
    /// What the readout row shows.
    pub(in crate::workbench) readout: String,
    /// The exact value the readout rounds.
    pub(in crate::workbench) exact: f64,
    /// Present for a complex result, so exact copying retains both components.
    pub(in crate::workbench) exact_imaginary: Option<f64>,
    /// Whether `exact` is the whole result or the last sample of a series,
    /// so the copy affordance can say which it is handing over.
    pub(in crate::workbench) exact_is_last_sample: bool,
}

impl CalcResult {
    /// Scientific notation carrying enough digits to round-trip the `f64`,
    /// matching how the Results workspace spells an exact retained value.
    pub(in crate::workbench) fn exact_text(&self) -> Option<String> {
        if !self.exact.is_finite() || self.exact_imaginary.is_some_and(|value| !value.is_finite()) {
            return None;
        }
        Some(match self.exact_imaginary {
            Some(imaginary) => format!("complex({:.17e},{imaginary:.17e})", self.exact),
            None => format!("{:.17e}", self.exact),
        })
    }

    /// `value` with its readout, in `unit`.
    fn read(value: CalcValue, unit: &str, digits: usize) -> Self {
        match value {
            CalcValue::Real(RealValue::Scalar(value)) => Self {
                readout: format!("= {}", fmt_si_significant(value, unit, digits)),
                exact: value,
                exact_imaginary: None,
                exact_is_last_sample: false,
            },
            CalcValue::Real(RealValue::Waveform(x, y)) => {
                let last = y.last().copied().unwrap_or(f64::NAN);
                Self {
                    readout: format!(
                        "= waveform · {} pts · last {}",
                        x.len(),
                        if last.is_finite() {
                            fmt_si_significant(last, unit, digits)
                        } else {
                            "unavailable".to_owned()
                        }
                    ),
                    exact: last,
                    exact_imaginary: None,
                    exact_is_last_sample: true,
                }
            }
            CalcValue::Complex(ComplexValue::Scalar(value)) => {
                Self::complex(value, None, unit, digits)
            }
            CalcValue::Complex(ComplexValue::Waveform(x, y)) => {
                let last = y
                    .last()
                    .copied()
                    .unwrap_or(num_complex::Complex64::new(f64::NAN, f64::NAN));
                Self::complex(last, Some(x.len()), unit, digits)
            }
        }
    }

    fn complex(
        value: num_complex::Complex64,
        samples: Option<usize>,
        unit: &str,
        digits: usize,
    ) -> Self {
        let number = if !value.re.is_finite() || !value.im.is_finite() {
            "unavailable".to_owned()
        } else {
            format!(
                "{} {} j{}",
                fmt_si_significant(value.re, unit, digits),
                if value.im.is_sign_negative() {
                    "−"
                } else {
                    "+"
                },
                fmt_si_significant(value.im.abs(), unit, digits)
            )
        };
        Self {
            readout: samples.map_or_else(
                || format!("= {number}"),
                |count| format!("= complex waveform · {count} pts · last {number}"),
            ),
            exact: value.re,
            exact_imaginary: Some(value.im),
            exact_is_last_sample: samples.is_some(),
        }
    }
}

/// What an evaluation found. It says so of the expression and the data it
/// read alone: beside any other it is not shown.
#[derive(Debug, Clone)]
pub(in crate::workbench) struct Evaluation {
    of: ReadFrom,
    pub(in crate::workbench) outcome: Result<CalcResult, String>,
    /// The unit the values read in, empty where none can be stated.
    pub(in crate::workbench) unit: String,
    /// Where in the expression a syntax error stands, by character.
    pub(in crate::workbench) error_at: Option<usize>,
    /// One value per member of the family the expression was evaluated
    /// over, when the analysis belongs to one.
    pub(in crate::workbench) members: Option<MemberResults>,
}

/// The expression an evaluation read, and over what.
#[derive(Debug, Clone, PartialEq)]
struct ReadFrom {
    expression: String,
    shown: ShownResult,
    /// Where the cursors stood, for an expression that names one.
    cursors: Option<CursorPair>,
    /// Whether it read a kept expression by its name.
    through_kept: bool,
}

/// The result on the page, which the calculator reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::workbench) struct ShownResult {
    run: Option<DatasetId>,
    analysis: Option<usize>,
    data_version: u64,
}

impl ShownResult {
    pub(in crate::workbench) fn of(simulation: &SimulationState) -> Self {
        Self {
            run: simulation.active_run().map(|run| run.dataset_id),
            analysis: simulation.view.active_analysis_idx,
            data_version: simulation.view.data_version,
        }
    }
}

impl ReadFrom {
    fn holds(&self, expression: &str, simulation: &SimulationState, cursors: CursorPair) -> bool {
        self.expression == expression
            && self.shown == ShownResult::of(simulation)
            && self.cursors.is_none_or(|read| read == cursors)
    }
}

/// An evaluation under way away from the frame.
#[derive(Debug, Clone)]
struct Running {
    of: ReadFrom,
    job: ResultsJob<Evaluation>,
}

/// The signals `expr` names of the result it is evaluated over.
fn named_signals<'e>(expr: &'e CalculatorExpr, named: &mut Vec<&'e str>) {
    match expr {
        CalculatorExpr::WaveformRef {
            signal,
            dataset: None,
        } => named.push(signal),
        CalculatorExpr::BinaryOp { left, right, .. } => {
            named_signals(left, named);
            named_signals(right, named);
        }
        CalculatorExpr::UnaryOp { operand, .. } => named_signals(operand, named),
        // `analog` names a digital net or bus, read from its events.
        CalculatorExpr::FunctionCall { name, .. } if name.eq_ignore_ascii_case("analog") => {}
        CalculatorExpr::FunctionCall { args, .. } => {
            for argument in args {
                named_signals(argument, named);
            }
        }
        CalculatorExpr::WaveformRef { .. }
        | CalculatorExpr::Number(_)
        | CalculatorExpr::Constant(_)
        | CalculatorExpr::Keyword(_) => {}
    }
}

/// What an evaluation reads of the results, held apart from them: the
/// signals the expression names, of the analysis shown and of each member of
/// its family, and the runs it names with `@`. A stored series is a window of
/// its store, so holding it reads nothing.
#[derive(Debug)]
struct Operands {
    waveforms: Vec<RetainedTrace>,
    runs: Option<HeldRuns>,
    members: Option<HeldMembers>,
}

/// A family's members, each by the name the legend gives it.
#[derive(Debug)]
struct HeldMembers {
    noun: String,
    each: Vec<(String, HeldMember)>,
}

/// [`MemberSource`], held.
#[derive(Debug)]
enum HeldMember {
    Waveforms(Vec<RetainedTrace>),
    Row(Arc<[RetainedTrace]>, usize),
    Scalars(Vec<(String, f64)>),
    Failed(String),
}

impl HeldMember {
    fn source(&self) -> MemberSource<'_, RetainedTrace> {
        match self {
            Self::Waveforms(waveforms) => MemberSource::Waveforms(waveforms),
            Self::Row(waveforms, row) => MemberSource::Row {
                waveforms,
                row: *row,
            },
            Self::Scalars(values) => MemberSource::Scalars(values.clone()),
            Self::Failed(reason) => MemberSource::Failed(reason.clone()),
        }
    }
}

/// Those of `waveforms` that `names` read, in their order, after the first,
/// whose X the constants and a scalar are read on.
fn read_of(waveforms: &[RetainedTrace], names: &[&str]) -> Vec<RetainedTrace> {
    let mut places: std::collections::BTreeSet<usize> =
        waveforms.first().map(|_| 0).into_iter().collect();
    for name in names {
        let found = rspice_results::calculator::retained::find_waveform(waveforms, name);
        places.extend(found.and_then(|found| {
            waveforms
                .iter()
                .position(|waveform| std::ptr::eq(waveform.as_ref(), found))
        }));
    }
    places
        .into_iter()
        .map(|place| waveforms[place].clone())
        .collect()
}

impl Operands {
    fn gather(simulation: &SimulationState, expr: &CalculatorExpr) -> Self {
        let mut names = Vec::new();
        named_signals(expr, &mut names);
        let runs = (!named_runs(expr).is_empty())
            .then(|| simulation.active_run().zip(simulation.active_analysis()))
            .flatten()
            .map(|(run, analysis)| {
                HeldRuns::hold(RunDatasets::of(
                    run,
                    analysis,
                    &simulation.retained.runs,
                    None,
                ))
            });
        Self {
            waveforms: read_of(&simulation.view.waveforms, &names),
            runs,
            members: HeldMembers::gather(simulation, &names),
        }
    }

    /// Whether a frame can read them all: none is stored, and together they
    /// are few.
    fn within_a_frame(&self) -> bool {
        let members = self.members.iter().flat_map(|members| &members.each);
        let mut left = FRAME_SAMPLES;
        std::iter::once(&self.waveforms[..])
            .chain(members.filter_map(|(_, member)| match member {
                HeldMember::Waveforms(waveforms) => Some(&waveforms[..]),
                // Each reads one row of the waveforms they share.
                HeldMember::Row(..) | HeldMember::Scalars(_) | HeldMember::Failed(_) => None,
            }))
            .flatten()
            .all(|waveform| {
                let fits =
                    !waveform.x.is_stored() && !waveform.y.is_stored() && waveform.y.len() <= left;
                left = left.saturating_sub(waveform.y.len());
                fits
            })
            && self.runs.is_none()
    }

    /// The value per member of the family and the value over the analysis
    /// shown.
    fn evaluate(
        &self,
        expr: &CalculatorExpr,
        cursors: CursorPair,
        job: &JobContext,
    ) -> Result<(Option<MemberResults>, Result<CalcValue, String>), JobStop> {
        let each = self
            .members
            .as_ref()
            .map_or(0, |members| members.each.len());
        job.step("Evaluating", each as u64 + 1);
        let mut rows = Vec::with_capacity(each);
        for (label, member) in self.members.iter().flat_map(|members| &members.each) {
            job.check()?;
            let value = family_measurements::evaluate_member(expr, &member.source());
            rows.push((label.clone(), value));
            job.done(rows.len() as u64);
        }
        let ctx = SimulationContext::held(&self.waveforms, self.runs.as_ref(), job)
            .with_cursors(cursors.a, cursors.b);
        let value = evaluator::evaluate(expr, &ctx).map_err(|error| error.to_string());
        // An expression no member reduces to a number is read once.
        let members = self
            .members
            .as_ref()
            .filter(|_| rows.iter().any(|(_, value)| value.is_ok()))
            .map(|members| MemberResults {
                noun: members.noun.clone(),
                rows,
            });
        Ok((members, value))
    }
}

/// Whether `expr` reads where a cursor stands.
fn names_a_cursor(expr: &CalculatorExpr) -> bool {
    match expr {
        CalculatorExpr::Constant(constant) => matches!(constant, CalculatorConstant::Cursor(_)),
        CalculatorExpr::BinaryOp { left, right, .. } => {
            names_a_cursor(left) || names_a_cursor(right)
        }
        CalculatorExpr::UnaryOp { operand, .. } => names_a_cursor(operand),
        CalculatorExpr::FunctionCall { args, .. } => args.iter().any(names_a_cursor),
        CalculatorExpr::Number(_)
        | CalculatorExpr::WaveformRef { .. }
        | CalculatorExpr::Keyword(_) => false,
    }
}

#[derive(Debug, Default, Clone)]
pub struct CalculatorPanel {
    /// Current expression text.
    pub expression: String,
    /// Successful expressions, most recent first.
    pub(in crate::workbench) history: Vec<String>,
    /// Position while cycling history with ↑/↓ (None = live text).
    pub(in crate::workbench) history_at: Option<usize>,
    /// Live text stashed while cycling history.
    pub(in crate::workbench) stash: String,
    /// What the last evaluation found, read through [`Self::evaluation`].
    last: Option<Evaluation>,
    /// The evaluation under way away from the frame, taken in by
    /// [`Self::settle`].
    running: Option<Running>,
    /// The line under the field, and what it was worded for.
    read_line: Option<ReadLine>,
    /// Signal list filter.
    pub(in crate::workbench) signal_filter: String,
    /// The function search's words.
    pub(in crate::workbench) search: String,
    /// The catalogued measurement whose argument form is open, and its
    /// fields as typed.
    pub(in crate::workbench) form: Option<FunctionForm>,
    /// The project's kept expressions, whose names an expression may read;
    /// the page sets them as it draws, through [`Self::read_kept`].
    kept: Vec<KeptExpression>,
    /// The columns of the shown analysis the signal list draws, and what they
    /// were filtered from.
    listed: Option<(ShownResult, String, Arc<[usize]>)>,
    /// The analyses the list's choice offers of the run shown.
    offered: Option<(ShownResult, Arc<[usize]>)>,
    /// The significant digits results read to: the reader's preference,
    /// which the page sets as it draws. Copying takes the exact value.
    pub(in crate::workbench) digits: Option<usize>,
}

/// The line under the field that says how the expression is read, kept while
/// the result shown and how far the expression was evaluated stay the same:
/// naming a member walks every analysis of the run.
#[derive(Debug, Clone)]
struct ReadLine {
    shown: ShownResult,
    read: Read,
    words: Option<String>,
}

/// How far the expression in the field was evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Read {
    /// Not on the results shown.
    NotYet,
    Refused,
    /// On the analysis shown alone.
    Once,
    /// On every member of a family.
    EachMember,
}

/// A catalogued measurement's argument form: one field per argument.
#[derive(Debug, Clone)]
pub(in crate::workbench) struct FunctionForm {
    pub(in crate::workbench) spec: &'static crate::analysis::calculator::catalogue::MeasureSpec,
    pub(in crate::workbench) arguments: Vec<String>,
    /// What the fields offer to pick from, and the result it was read from.
    pub(in crate::workbench) offers: Option<(ShownResult, Arc<MeasurementPreview>)>,
}

/// What the expression gave on each member of a family.
#[derive(Debug, Clone, Default)]
pub(in crate::workbench) struct MemberResults {
    /// The members' kind, in the plural: corners, points, trials.
    pub(in crate::workbench) noun: String,
    /// Each member's name and value, or why it has none, in family order.
    pub(in crate::workbench) rows: Vec<(String, Result<f64, String>)>,
}

/// Where a waveform result is plotted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlotInto {
    /// The pane of its unit, a new pane when the strip has none.
    #[default]
    Pane,
    /// The active pane, on an axis of its unit.
    ActivePane,
    /// A strip of its own under the others.
    NewStrip,
}

impl PlotInto {
    pub(in crate::workbench) const ALL: [Self; 3] = [Self::Pane, Self::ActivePane, Self::NewStrip];

    pub(in crate::workbench) fn label(self) -> &'static str {
        match self {
            Self::Pane => "Into the pane of its unit",
            Self::ActivePane => "Into the active pane",
            Self::NewStrip => "Into a new strip",
        }
    }
}

/// `text` with each name of `kept` it reads written out, over `analysis`,
/// whose own signals come before a kept name. One that does not parse stays
/// as typed.
pub(in crate::workbench) fn written_out(
    text: &str,
    kept: &[KeptExpression],
    analysis: Option<&crate::state::AnalysisResult>,
) -> String {
    let text = text.trim();
    if kept.is_empty() {
        return text.to_owned();
    }
    kept::expand(text, kept, |name| holds_signal(analysis, name))
        .unwrap_or_else(|_| text.to_owned())
}

/// Whether `analysis` holds a signal named `name`.
fn holds_signal(analysis: Option<&crate::state::AnalysisResult>, name: &str) -> bool {
    analysis.is_some_and(|analysis| {
        rspice_results::calculator::retained::find_waveform(&analysis.waveforms, name).is_some()
    })
}

/// Why the strips cannot draw `text` over the analysis shown, as far as the
/// text alone tells: its syntax, or a signal the analysis does not hold.
/// Nothing is read of a waveform.
pub(in crate::workbench) fn unreadable(simulation: &SimulationState, text: &str) -> Option<String> {
    let expr = match parser::try_parse(text) {
        Ok(expr) => expr,
        Err(error) => return Some(format!("syntax error: {error}")),
    };
    let analysis = simulation.active_analysis()?;
    let mut names = Vec::new();
    named_signals(&expr, &mut names);
    names
        .into_iter()
        .find(|name| {
            let constant = ["TIME", "T", "FREQ", "FREQUENCY"]
                .iter()
                .any(|constant| name.eq_ignore_ascii_case(constant));
            !constant
                && rspice_results::calculator::retained::canonical_ground_value(name, None)
                    .is_none()
                && rspice_results::calculator::retained::find_waveform(&analysis.waveforms, name)
                    .is_none()
        })
        .map(|name| format!("{name} is not a signal of {}.", analysis.label))
}

impl CalculatorPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// The significant digits a result reads to: the reader's preference,
    /// or its default before the page has drawn.
    pub(in crate::workbench) fn digits(&self) -> usize {
        self.digits.unwrap_or_else(|| {
            usize::from(rspice_results::display_preferences::DisplayedSignificantDigits::DEFAULT)
        })
    }

    /// What the expression in the field was found to be over the results
    /// shown and the cursors as they stand; `None` until it is evaluated on
    /// them.
    pub(in crate::workbench) fn evaluation(
        &self,
        simulation: &SimulationState,
        cursors: CursorPair,
    ) -> Option<&Evaluation> {
        self.last
            .as_ref()
            .filter(|found| found.of.holds(&self.expression, simulation, cursors))
    }

    /// Evaluate the current expression against the live waveform set: here
    /// when a frame can read what it names, else by a job, whose result
    /// [`Self::settle`] takes in.
    ///
    /// A syntax error is an error, never a number. The parser used to
    /// recover a malformed expression to the literal `0`, so a typo evaluated
    /// cleanly, printed `= 0.0000` in the success colour, and joined the
    /// recall history — a wrong answer indistinguishable from a right one.
    pub fn evaluate(&mut self, simulation: &SimulationState, cursors: CursorPair) {
        self.last = None;
        self.stop();
        let text = self.expression.trim();
        if text.is_empty() {
            return;
        }
        let mut found = Evaluation {
            of: ReadFrom {
                expression: self.expression.clone(),
                shown: ShownResult::of(simulation),
                cursors: None,
                through_kept: false,
            },
            outcome: Err(String::new()),
            unit: String::new(),
            error_at: None,
            members: None,
        };
        let written = self.written_out(simulation);
        found.of.through_kept = written != text;
        // The text as typed is read first: an error stands in it.
        let expr = match parser::try_parse(text).and_then(|_| parser::try_parse(&written)) {
            Ok(expr) => expr,
            Err(error) => {
                // Where the error stands, in the expression as typed.
                let lead = self.expression.len() - self.expression.trim_start().len();
                found.error_at = Some(self.expression[..lead].chars().count() + error.position());
                found.outcome = Err(format!("syntax error: {error}"));
                self.take_in(found);
                return;
            }
        };
        found.of.cursors = names_a_cursor(&expr).then_some(cursors);
        if let Some(analysis) = simulation.active_analysis() {
            let x_unit = analysis.waveform_coordinate_unit().unwrap_or("");
            found.unit = measurement_unit(&written, analysis, x_unit).unwrap_or_default();
        }
        let of = found.of.clone();
        let operands = Operands::gather(simulation, &expr);
        let digits = self.digits();
        let within_a_frame = operands.within_a_frame();
        let work = move |job: &JobContext| {
            let (members, value) = operands.evaluate(&expr, cursors, job)?;
            found.members = members;
            found.outcome = value.map(|value| CalcResult::read(value, &found.unit, digits));
            Ok(found)
        };
        if within_a_frame {
            if let Ok(found) = work(&JobContext::detached()) {
                self.take_in(found);
            }
            return;
        }
        self.running = Some(Running {
            of,
            job: ResultsJob::start("calculator", work),
        });
        self.settle(simulation, cursors);
    }

    /// Hold what an evaluation found. One that gave a value joins the recent
    /// expressions.
    fn take_in(&mut self, found: Evaluation) {
        if found.outcome.is_ok() {
            self.recall(found.of.expression.trim().to_owned());
        }
        self.last = Some(found);
    }

    /// Put `expression` first among the recent ones.
    pub(in crate::workbench) fn recall(&mut self, expression: String) {
        self.history.retain(|held| *held != expression);
        self.history.insert(0, expression);
        self.history.truncate(16);
    }

    /// Take in an evaluation that ended away from the frame, and let one go
    /// whose expression, result or cursors are no longer those shown. Returns
    /// whether one is still under way.
    pub fn settle(&mut self, simulation: &SimulationState, cursors: CursorPair) -> bool {
        let Some(running) = &self.running else {
            return false;
        };
        if !running.of.holds(&self.expression, simulation, cursors) {
            self.stop();
            return false;
        }
        if !running.job.is_finished() {
            return true;
        }
        let Some(Running { of, job }) = self.running.take() else {
            return false;
        };
        match job.take_outcome() {
            Some(JobOutcome::Done(found)) => self.take_in(found),
            Some(JobOutcome::Failed(reason)) => self.take_in(Evaluation {
                of,
                outcome: Err(reason),
                unit: String::new(),
                error_at: None,
                members: None,
            }),
            Some(JobOutcome::Cancelled) | None => {}
        }
        false
    }

    /// Stop the evaluation under way, if there is one.
    pub(in crate::workbench) fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.job.cancel();
        }
    }

    /// The evaluation under way, in words: how much of a family is read.
    pub(in crate::workbench) fn progress(&self) -> Option<String> {
        let running = self.running.as_ref()?;
        let state = running.job.state();
        let members = matches!(&state, JobState::Running { total, .. } if *total > 1);
        Some(match state.fraction().filter(|_| members) {
            Some(share) => format!("Evaluating\u{2026} {:.0}%", share * 100.0),
            None => "Evaluating\u{2026}".to_owned(),
        })
    }

    /// Read the names of `kept`, the project's kept expressions, from now on.
    /// What was evaluated through one of them is let go when they change.
    pub(in crate::workbench) fn read_kept(&mut self, kept: &[KeptExpression]) {
        if self.kept == kept {
            return;
        }
        kept.clone_into(&mut self.kept);
        if self.last.as_ref().is_some_and(|last| last.of.through_kept) {
            self.last = None;
        }
        if self
            .running
            .as_ref()
            .is_some_and(|under_way| under_way.of.through_kept)
        {
            self.stop();
        }
    }

    /// Read the expression kept as `from` by its new name, `to`, in what the
    /// reader typed: the field and the recent expressions.
    pub(in crate::workbench) fn rename_kept(
        &mut self,
        from: &str,
        to: &str,
        simulation: &SimulationState,
    ) {
        let analysis = simulation.active_analysis();
        let typed = [&mut self.expression, &mut self.stash];
        for text in typed.into_iter().chain(&mut self.history) {
            *text = kept::renamed(text, from, to, |name| holds_signal(analysis, name));
        }
    }

    /// The expression in the field, each kept name it reads written out, so
    /// that it stands by itself wherever it goes. One that does not parse
    /// stays as typed.
    pub(in crate::workbench) fn written_out(&self, simulation: &SimulationState) -> String {
        written_out(&self.expression, &self.kept, simulation.active_analysis())
    }

    /// Where the expression reads its signals from, when that is not what
    /// the signal list's heads say: once on every member of a family, on the
    /// member shown alone, or on one of the several analyses listed. `None`
    /// when a head says it, or nothing was asked.
    pub(in crate::workbench) fn read_otherwise(
        &mut self,
        simulation: &SimulationState,
        cursors: CursorPair,
    ) -> Option<String> {
        if self.expression.trim().is_empty() {
            return None;
        }
        let shown = ShownResult::of(simulation);
        let read = match self.evaluation(simulation, cursors) {
            None => Read::NotYet,
            Some(found) if found.members.is_some() => Read::EachMember,
            Some(found) if found.outcome.is_ok() => Read::Once,
            Some(_) => Read::Refused,
        };
        let held = self
            .read_line
            .take()
            .filter(|line| line.shown == shown && line.read == read);
        let line = self.read_line.insert(held.unwrap_or_else(|| ReadLine {
            shown,
            read,
            words: Self::reads_otherwise(simulation, read),
        }));
        line.words.clone()
    }

    fn reads_otherwise(simulation: &SimulationState, read: Read) -> Option<String> {
        let run = simulation.active_run()?;
        let active = simulation.view.active_analysis_idx?;
        if let Some(family) = rspice_results_ui::waves::family_of(&run.analyses, active) {
            let one = family.plural().trim_end_matches('s');
            return match read {
                Read::EachMember => Some(format!("Read once per {one}")),
                // Which member is read is known once it was, and not of an
                // expression that could not be.
                Read::NotYet | Read::Refused => None,
                Read::Once => {
                    let label = family.members.iter().find(|(at, _)| *at == active);
                    Some(label.map_or_else(
                        || format!("Read at the active {one}"),
                        |(_, label)| format!("Read at the active {one}, {label}"),
                    ))
                }
            };
        }
        if read == Read::EachMember {
            return Some("Read once per member".to_owned());
        }
        let elsewhere = run
            .analyses
            .iter()
            .enumerate()
            .any(|(at, analysis)| at != active && !analysis.waveforms.is_empty());
        let analysis = run.analyses.get(active)?;
        elsewhere.then(|| format!("Read from {}, the active analysis", analysis.label))
    }

    /// The run's analyses that hold signals, by their place in it, found once
    /// per result shown. The members of a family hold the same ones, so the
    /// family stands once: by the member shown, else by its first.
    pub(in crate::workbench) fn offered_analyses(
        &mut self,
        simulation: &SimulationState,
    ) -> Arc<[usize]> {
        let shown = ShownResult::of(simulation);
        if let Some((of, offered)) = &self.offered
            && *of == shown
        {
            return Arc::clone(offered);
        }
        let authored = |analysis: &crate::state::AnalysisResult| {
            analysis
                .provenance()
                .map(|provenance| provenance.authored_source_instance_id())
        };
        let active = simulation.view.active_analysis_idx;
        let of_shown = simulation.active_analysis().and_then(authored);
        let mut seen = std::collections::HashSet::new();
        let offered: Arc<[usize]> = simulation
            .active_run()
            .map_or(&[][..], |run| &run.analyses[..])
            .iter()
            .enumerate()
            .filter(|(_, analysis)| !analysis.waveforms.is_empty())
            .filter(|&(at, analysis)| match authored(analysis) {
                Some(authored) if Some(authored) == of_shown => Some(at) == active,
                Some(authored) => seen.insert(authored),
                None => true,
            })
            .map(|(at, _)| at)
            .collect();
        self.offered = Some((shown, Arc::clone(&offered)));
        offered
    }

    /// The columns of the shown analysis whose names hold the filter's text,
    /// found once per filter and result: an analysis may hold a hundred
    /// thousand.
    pub(in crate::workbench) fn listed_columns(
        &mut self,
        simulation: &SimulationState,
    ) -> Arc<[usize]> {
        let shown = ShownResult::of(simulation);
        if let Some((of, filter, columns)) = &self.listed
            && *of == shown
            && *filter == self.signal_filter
        {
            return Arc::clone(columns);
        }
        let needle = self.signal_filter.to_lowercase();
        let columns: Arc<[usize]> = simulation
            .active_analysis()
            .map_or(&[][..], |analysis| &analysis.waveforms[..])
            .iter()
            .enumerate()
            .filter(|(_, waveform)| {
                needle.is_empty() || waveform.name.to_lowercase().contains(&needle)
            })
            .map(|(column, _)| column)
            .collect();
        self.listed = Some((shown, self.signal_filter.clone(), Arc::clone(&columns)));
        columns
    }

    /// Clear the editor and what was found.
    pub fn clear(&mut self) {
        self.stop();
        self.expression.clear();
        self.last = None;
        self.history_at = None;
    }

    /// Whether anything stands to be cleared.
    pub(in crate::workbench) fn is_clear(&self) -> bool {
        self.expression.trim().is_empty() && self.last.is_none()
    }
}

impl HeldMembers {
    /// What `names` read of every member of the family the active analysis
    /// belongs to; `None` for a lone analysis.
    fn gather(simulation: &SimulationState, names: &[&str]) -> Option<Self> {
        let run = simulation.active_run()?;
        let analysis = simulation.active_analysis()?;
        let members = family_measurements::family_members(
            analysis,
            run.analyses.iter().map(
                |sibling| -> &rspice_results::analysis_result::AnalysisResult<RetainedTrace> {
                    sibling
                },
            ),
        )?;
        // A member is named as the legend names its curves, so a row of the
        // table and a chip of the plot read alike: "temp=-40 °C, rload=1k",
        // where a corner's own label names only the corner.
        let legend = simulation
            .view
            .active_analysis_idx
            .and_then(|index| rspice_results_ui::waves::family_of(&run.analyses, index));
        // Each member's label, by the waveforms its analysis keeps.
        let labels: std::collections::HashMap<*const RetainedTrace, &String> = legend
            .iter()
            .flat_map(|legend| &legend.members)
            .filter_map(|(at, label)| {
                let waveforms = &run.analyses.get(*at)?.waveforms;
                (!waveforms.is_empty()).then_some((waveforms.as_ptr(), label))
            })
            .collect();
        // The members of one analysis share its waveforms, held once.
        let mut shared: Option<Arc<[RetainedTrace]>> = None;
        let each = members
            .into_iter()
            .map(|member| {
                let mut label = member.label;
                let source = match member.source {
                    MemberSource::Waveforms(waveforms) => {
                        if let Some(named) = labels.get(&waveforms.as_ptr()) {
                            (*named).clone_into(&mut label);
                        }
                        HeldMember::Waveforms(read_of(waveforms, names))
                    }
                    MemberSource::Row { waveforms, row } => {
                        let held = shared.get_or_insert_with(|| read_of(waveforms, names).into());
                        HeldMember::Row(Arc::clone(held), row)
                    }
                    MemberSource::Scalars(values) => HeldMember::Scalars(values),
                    MemberSource::Failed(reason) => HeldMember::Failed(reason),
                };
                (label, source)
            })
            .collect();
        Some(Self {
            // "6 corners" names the members "corners".
            noun: legend.map_or_else(|| "members".to_owned(), |legend| legend.plural().to_owned()),
            each,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AnalysisResult, AnalysisType, RetainedTrace, SimulationRun};

    /// What the field holds, evaluated.
    fn evaluated(
        panel: &mut CalculatorPanel,
        simulation: &SimulationState,
        cursors: CursorPair,
    ) -> Result<CalcResult, String> {
        panel.evaluate(simulation, cursors);
        panel
            .evaluation(simulation, cursors)
            .expect("evaluation reports something")
            .outcome
            .clone()
    }

    #[test]
    fn complex_copy_round_trips_both_components_and_invalid_samples_are_not_copyable() {
        let simulation = simulation_with_a_ramp();
        let mut panel = CalculatorPanel::new();
        panel.expression = "complex(1/3,-1/7)".to_owned();
        let original = evaluated(&mut panel, &simulation, CursorPair::default()).unwrap();
        panel.expression = original.exact_text().unwrap();
        let copied = evaluated(&mut panel, &simulation, CursorPair::default()).unwrap();
        assert_eq!(copied.exact, original.exact);
        assert_eq!(copied.exact_imaginary, original.exact_imaginary);
        for text in ["1/(V(out)-2)", "complex(1,1)/(V(out)-2)"] {
            panel.expression = text.to_owned();
            let result = evaluated(&mut panel, &simulation, CursorPair::default()).unwrap();
            assert!(result.readout.ends_with("unavailable"));
            assert!(result.exact_text().is_none());
        }
    }

    fn simulation_with_a_ramp() -> SimulationState {
        let mut simulation = SimulationState::default();
        simulation.view.waveforms = vec![RetainedTrace::new(
            "V(out)",
            vec![0.0, 1.0, 2.0],
            vec![0.0, 1.0, 2.0],
            "#00aaff",
        )];
        simulation
    }

    /// The calculator reads the cursors where the reader placed them:
    /// `xA` and `xB` in an expression are their positions on the x-axis.
    #[test]
    fn the_cursor_names_read_the_placed_cursors() {
        let simulation = simulation_with_a_ramp();
        let mut panel = CalculatorPanel::new();
        panel.expression = "yval(V(out), xB) - yval(V(out), xA)".to_owned();
        let cursors = CursorPair {
            a: Some(0.5),
            b: Some(1.75),
        };
        let result = evaluated(&mut panel, &simulation, cursors).expect("read");
        assert_eq!(result.exact, 1.25);
        let error = evaluated(&mut panel, &simulation, CursorPair::default()).unwrap_err();
        assert!(error.contains("cursor B is not placed"), "{error}");
    }

    /// A value is read beside the expression, the run and the cursors it was
    /// worked out from, and beside nothing else.
    #[test]
    fn a_value_is_shown_for_what_it_was_computed_from_alone() {
        let run = |id, last| {
            let mut run = SimulationRun::new(id);
            run.add_analysis(
                AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                    RetainedTrace::new("V(out)", vec![0.0, 2.0], vec![0.0, last], "#00aaff"),
                    RetainedTrace::new("I(R1)", vec![0.0, 2.0], vec![0.5, 0.5], "#ffaa00"),
                ]),
            );
            run
        };
        let mut simulation = SimulationState::default();
        simulation.retained.runs = vec![run(1, 4.0), run(2, 6.0)].into();
        assert!(simulation.select_run(0));
        let none = CursorPair::default();
        let placed = CursorPair {
            a: Some(1.0),
            b: None,
        };
        let mut panel = CalculatorPanel::new();
        // 4 V at the end times 0.5 A.
        panel.expression = "yval(V(out)*I(R1), 2)".to_owned();
        let read = evaluated(&mut panel, &simulation, none).expect("read");
        assert_eq!(read.exact, 2.0);
        assert!(read.readout.ends_with(" W"), "{}", read.readout);
        // Nothing in it reads a cursor, so moving one leaves the value.
        assert!(panel.evaluation(&simulation, placed).is_some());
        panel.expression = "yval(V(out), 2)".to_owned();
        assert!(panel.evaluation(&simulation, none).is_none(), "edited");
        panel.expression = "yval(V(out)*I(R1), 2)".to_owned();
        assert!(panel.evaluation(&simulation, none).is_some(), "as it was");
        assert!(simulation.select_run(1));
        assert!(panel.evaluation(&simulation, none).is_none(), "another run");

        panel.expression = "yval(V(out), xA)".to_owned();
        let read = evaluated(&mut panel, &simulation, placed).expect("read");
        assert_eq!(read.exact, 3.0);
        assert!(read.readout.ends_with(" V"), "{}", read.readout);
        assert!(panel.evaluation(&simulation, none).is_none(), "cursor gone");

        panel.expression = "cross(V(out), 3, 1)".to_owned();
        let read = evaluated(&mut panel, &simulation, none).expect("read");
        assert_eq!(read.exact, 1.0);
        assert!(read.readout.ends_with(" s"), "{}", read.readout);
    }

    /// A stored transient is read by a job: pressing Evaluate reads none of
    /// it, the value arrives when the job ends, and one the reader moved on
    /// from never does.
    #[test]
    fn a_stored_result_is_evaluated_away_from_the_frame() {
        use crate::workbench::documents::result_document::test_fixtures::stored_transient;
        use crate::workbench::results_job::hold_jobs_for_tests;
        let time: Vec<f64> = (0..1_000).map(f64::from).collect();
        let (analysis, columns) = stored_transient(
            time.clone(),
            vec![
                ("V(out)".to_owned(), time.clone()),
                ("V(in)".to_owned(), time),
            ],
            Some([7; 32]),
        );
        let mut run = SimulationRun::new(1);
        run.add_analysis(analysis);
        let mut simulation = SimulationState::default();
        simulation.retained.runs = vec![run].into();
        assert!(simulation.select_run(0));
        let cursors = CursorPair::default();
        let mut panel = CalculatorPanel::new();
        panel.expression = "max(V(out))".to_owned();

        hold_jobs_for_tests(true);
        panel.evaluate(&simulation, cursors);
        assert!(panel.evaluation(&simulation, cursors).is_none());
        assert_eq!(panel.progress().as_deref(), Some("Evaluating\u{2026}"));
        assert!(columns.iter().all(|column| column.rows_read() == 0));

        let job = panel.running.as_ref().expect("a job reads it").job.clone();
        job.release();
        assert!(job.wait(std::time::Duration::from_secs(60)));
        assert!(!panel.settle(&simulation, cursors));
        let found = panel.evaluation(&simulation, cursors).expect("evaluated");
        assert!(
            matches!(&found.outcome, Ok(value) if value.exact == 999.0),
            "{:?}",
            found.outcome
        );
        assert_eq!(columns[2].rows_read(), 0, "V(in) is not named");
        assert_eq!(panel.history, ["max(V(out))"]);

        panel.expression = "min(V(out))".to_owned();
        panel.evaluate(&simulation, cursors);
        let left = panel.running.as_ref().expect("a job reads it").job.clone();
        panel.expression = "min(V(in))".to_owned();
        assert!(!panel.settle(&simulation, cursors));
        assert!(left.is_cancelled());
        assert!(panel.progress().is_none());
        hold_jobs_for_tests(false);
    }

    /// The signal list holds what the expression reads, the shown analysis's
    /// signals, and is filtered once for the text typed and the result shown.
    #[test]
    fn the_signal_list_is_the_shown_analysis_filtered_once() {
        let trace = |name: &str| RetainedTrace::new(name, vec![0.0, 1.0], vec![0.0, 1.0], "#fff");
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
                .with_waveforms(vec![trace("V(in)"), trace("V(out)")]),
        );
        run.add_analysis(
            AnalysisResult::new(2, AnalysisType::Ac, "AC").with_waveforms(vec![
                trace("V(out)"),
                trace("V(out2)"),
                trace("V(in)"),
            ]),
        );
        let mut simulation = SimulationState::default();
        simulation.retained.runs = vec![run].into();
        assert!(simulation.select_run(0));
        assert!(simulation.select_analysis(0));
        let mut panel = CalculatorPanel::new();
        assert_eq!(panel.listed_columns(&simulation)[..], [0, 1]);
        assert_eq!(panel.offered_analyses(&simulation)[..], [0, 1]);
        panel.signal_filter = "OUT".to_owned();
        let listed = panel.listed_columns(&simulation);
        assert_eq!(listed[..], [1]);
        assert!(Arc::ptr_eq(&listed, &panel.listed_columns(&simulation)));
        assert!(simulation.select_analysis(1));
        assert_eq!(panel.listed_columns(&simulation)[..], [0, 1]);
    }

    /// A kept expression is read by its name, and what was read through it is
    /// let go when it is removed or renamed.
    #[test]
    fn a_kept_expression_is_read_by_its_name() {
        let simulation = simulation_with_a_ramp();
        let kept = [KeptExpression {
            name: "top".to_owned(),
            text: "max(V(out))".to_owned(),
        }];
        let cursors = CursorPair::default();
        let mut panel = CalculatorPanel::new();
        panel.expression = "max(V(out))".to_owned();
        let top = evaluated(&mut panel, &simulation, cursors).expect("a number");
        panel.read_kept(&kept);
        assert!(panel.evaluation(&simulation, cursors).is_some());
        panel.expression = "top*2".to_owned();
        assert_eq!(panel.written_out(&simulation), "(max(V(out)))*2");
        let twice = evaluated(&mut panel, &simulation, cursors).expect("a number");
        assert_eq!(twice.exact, 2.0 * top.exact);
        panel.read_kept(&[]);
        assert!(panel.evaluation(&simulation, cursors).is_none());
        assert!(evaluated(&mut panel, &simulation, cursors).is_err());
    }

    /// The line under the field speaks only when the signal list's head does
    /// not say what the expression reads: a run of one analysis has no line,
    /// one of two names the analysis read, and one stepped over trials says
    /// that a number is read on each, a waveform on the one shown.
    #[test]
    fn the_field_says_what_it_reads_only_where_the_list_does_not() {
        let ramp = |last: f64| {
            vec![RetainedTrace::new(
                "V(out)",
                vec![0.0, 1.0],
                vec![0.0, last],
                "#00aaff",
            )]
        };
        let shown = |analyses: Vec<AnalysisResult>| {
            let mut run = SimulationRun::new(1);
            for analysis in analyses {
                run.add_analysis(analysis);
            }
            let mut simulation = SimulationState::default();
            simulation.retained.runs = vec![run].into();
            assert!(simulation.select_run(0));
            simulation
        };
        let says = |simulation: &SimulationState, text: &str| {
            let mut panel = CalculatorPanel::new();
            panel.expression = text.to_owned();
            panel.evaluate(simulation, CursorPair::default());
            panel.read_otherwise(simulation, CursorPair::default())
        };
        let tran = |id, last| {
            AnalysisResult::new(id, AnalysisType::Transient, "TRAN").with_waveforms(ramp(last))
        };
        let lone = shown(vec![tran(1, 1.0)]);
        assert_eq!(says(&lone, "max(V(out))"), None);
        let two = shown(vec![
            tran(1, 1.0),
            AnalysisResult::new(2, AnalysisType::Ac, "AC").with_waveforms(ramp(2.0)),
        ]);
        assert_eq!(
            says(&two, "max(V(out))").as_deref(),
            Some("Read from TRAN, the active analysis")
        );
        assert_eq!(says(&two, " "), None, "nothing was asked");

        // The trials of one analysis share the instance that made them.
        let instance = crate::product::AnalysisInstanceId::new();
        let trial = |index: usize, last: f64| {
            let provenance = crate::state::AnalysisResultProvenance::new(
                instance,
                crate::product::ObjectRevision::INITIAL,
                crate::product::ContentDigest::from_bytes([3; 32]),
                Vec::new(),
            )
            .and_then(|provenance| {
                provenance.with_family_member(Some(
                    rspice_results::provenance::AnalysisResultFamilyMember::MonteCarloTrial {
                        index,
                    },
                ))
            })
            .expect("a trial's provenance");
            tran(index as u64 + 1, last).with_provenance(provenance)
        };
        let trials = shown(vec![trial(0, 1.0), trial(1, 2.0)]);
        assert_eq!(
            says(&trials, "max(V(out))").as_deref(),
            Some("Read once per trial")
        );
        let waveform = says(&trials, "V(out)*2").expect("the trial shown is named");
        assert!(
            waveform.starts_with("Read at the active trial, "),
            "{waveform}"
        );
    }

    #[test]
    fn a_syntax_error_never_reports_a_numeric_result() {
        let simulation = simulation_with_a_ramp();
        for text in ["V(out) +", "avg(V(out)", "1 2", "V()", "*3"] {
            let mut panel = CalculatorPanel::new();
            panel.expression = text.to_owned();
            let message = match evaluated(&mut panel, &simulation, CursorPair::default()) {
                Ok(value) => panic!(
                    "{text:?} produced a result instead of an error: {}",
                    value.readout
                ),
                Err(message) => message,
            };
            assert!(
                !message.contains('='),
                "{text:?} error must not read as a result: {message}"
            );
            assert!(
                panel.history.is_empty(),
                "{text:?} must not enter the recall history"
            );
        }
    }

    #[test]
    fn the_readout_carries_the_preferred_significant_digits() {
        let simulation = simulation_with_a_ramp();
        let mut panel = CalculatorPanel::new();
        panel.digits = Some(6);
        panel.expression = "1/3".to_owned();
        let result = evaluated(&mut panel, &simulation, CursorPair::default()).expect("1/3");
        assert_eq!(result.readout, "= 0.333333", "six significant digits");
        assert!(
            (result.exact - 1.0 / 3.0).abs() < 1e-15,
            "the exact value is kept"
        );
    }

    #[test]
    fn the_readout_keeps_the_exact_value_for_copying() {
        let simulation = simulation_with_a_ramp();

        // A scalar result copies the result itself.
        let mut panel = CalculatorPanel::new();
        panel.expression = "1/3".to_owned();
        let result = evaluated(&mut panel, &simulation, CursorPair::default()).expect("1/3");
        assert!(!result.exact_is_last_sample);
        assert_eq!(result.exact, 1.0 / 3.0);
        assert_eq!(
            result
                .exact_text()
                .unwrap()
                .parse::<f64>()
                .expect("parses back"),
            1.0 / 3.0,
            "the copied text must round-trip the f64 the readout rounded"
        );
        assert_ne!(
            result.exact_text().unwrap(),
            result.readout,
            "the readout is rounded; the copy is not"
        );

        // A series result copies its last sample, and says so.
        let mut panel = CalculatorPanel::new();
        panel.expression = "V(out) / 3".to_owned();
        let result = evaluated(&mut panel, &simulation, CursorPair::default()).expect("V(out) / 3");
        assert!(result.exact_is_last_sample);
        assert_eq!(
            result.exact,
            2.0 / 3.0,
            "last sample of the ramp over three"
        );
        assert_eq!(
            result
                .exact_text()
                .unwrap()
                .parse::<f64>()
                .expect("parses back"),
            2.0 / 3.0
        );
    }
}
