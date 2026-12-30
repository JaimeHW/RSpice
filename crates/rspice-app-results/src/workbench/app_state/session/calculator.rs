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
    CalcValue, ComplexValue, RealValue, SimulationContext, evaluator, parser,
};
use crate::product::DatasetId;
use crate::state::SimulationState;
use crate::ui::plot::{CursorPair, fmt_si_significant};
use crate::workbench::documents::result_document::waves::measurement_unit;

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
    /// The line under the field, and what it was worded for.
    read_line: Option<ReadLine>,
    /// Signal list filter.
    pub(in crate::workbench) signal_filter: String,
    /// The function search's words.
    pub(in crate::workbench) search: String,
    /// The catalogued measurement whose argument form is open, and its
    /// fields as typed.
    pub(in crate::workbench) form: Option<FunctionForm>,
    /// Expressions kept under a name, the first kept first. The data
    /// browser's Expressions tab lists them.
    pub(in crate::workbench) kept: Vec<KeptExpression>,
    /// Where a waveform result is plotted.
    pub(in crate::workbench) plot_into: PlotInto,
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

/// An expression kept under a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::workbench) struct KeptExpression {
    pub(in crate::workbench) name: String,
    pub(in crate::workbench) text: String,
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
pub(in crate::workbench) enum PlotInto {
    /// The pane of its unit, a new pane when the strip has none.
    #[default]
    Pane,
    /// The active pane, whatever its unit.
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

    /// Evaluate the current expression against the live waveform set.
    ///
    /// A syntax error is an error, never a number. The parser used to
    /// recover a malformed expression to the literal `0`, so a typo evaluated
    /// cleanly, printed `= 0.0000` in the success colour, and joined the
    /// recall history — a wrong answer indistinguishable from a right one.
    pub fn evaluate(&mut self, simulation: &SimulationState, cursors: CursorPair) {
        self.last = None;
        let text = self.expression.trim();
        if text.is_empty() {
            return;
        }
        let mut found = Evaluation {
            of: ReadFrom {
                expression: self.expression.clone(),
                shown: ShownResult::of(simulation),
                cursors: None,
            },
            outcome: Err(String::new()),
            unit: String::new(),
            error_at: None,
            members: None,
        };
        match parser::try_parse(text) {
            Ok(expr) => {
                found.of.cursors = names_a_cursor(&expr).then_some(cursors);
                found.members = family_values(simulation, &expr);
                if let Some(analysis) = simulation.active_analysis() {
                    let x_unit = analysis.waveform_coordinate_unit().unwrap_or("");
                    found.unit = measurement_unit(text, analysis, x_unit).unwrap_or_default();
                }
                let ctx = SimulationContext::new(simulation).with_cursors(cursors.a, cursors.b);
                found.outcome = evaluator::evaluate(&expr, &ctx)
                    .map(|value| CalcResult::read(value, &found.unit, self.digits()))
                    .map_err(|error| error.to_string());
            }
            Err(error) => {
                // Where the error stands, in the expression as typed.
                let lead = self.expression.len() - self.expression.trim_start().len();
                found.error_at = Some(self.expression[..lead].chars().count() + error.position());
                found.outcome = Err(format!("syntax error: {error}"));
            }
        }
        let read = found.outcome.is_ok();
        self.last = Some(found);
        if read {
            let owned = text.to_owned();
            self.history.retain(|h| h != &owned);
            self.history.insert(0, owned);
            self.history.truncate(16);
        }
    }

    /// Keep the expression in the field under the next free name. One already
    /// kept stays under the name it has.
    pub(in crate::workbench) fn keep(&mut self) {
        let text = self.expression.trim();
        if text.is_empty() || self.keeps(text) {
            return;
        }
        // Past the highest name in use, so a name taken off the list by its
        // removal is not mistaken for the one that had it before.
        let highest = self
            .kept
            .iter()
            .filter_map(|kept| kept.name.strip_prefix('E')?.parse::<usize>().ok())
            .max()
            .unwrap_or(0);
        self.kept.push(KeptExpression {
            name: format!("E{}", highest + 1),
            text: text.to_owned(),
        });
    }

    /// Whether `text` is kept.
    pub(in crate::workbench) fn keeps(&self, text: &str) -> bool {
        self.kept.iter().any(|kept| kept.text == text)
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

    /// Clear the editor and what was found.
    pub fn clear(&mut self) {
        self.expression.clear();
        self.last = None;
        self.history_at = None;
    }

    /// Whether anything stands to be cleared.
    pub(in crate::workbench) fn is_clear(&self) -> bool {
        self.expression.trim().is_empty() && self.last.is_none()
    }
}

/// `expr` evaluated once on every member of the family the active analysis
/// belongs to; `None` for a lone analysis, or an expression no member reduces
/// to a number.
fn family_values(simulation: &SimulationState, expr: &CalculatorExpr) -> Option<MemberResults> {
    use rspice_results::family_measurements;
    let run = simulation.active_run()?;
    let analysis = simulation.active_analysis()?;
    let mut members =
        family_measurements::family_members(
            analysis,
            run.analyses.iter().map(
                |sibling| -> &rspice_results::analysis_result::AnalysisResult<
                    crate::state::RetainedTrace,
                > { sibling },
            ),
        )?;
    // A member is named as the legend names its curves, so a row of the
    // table and a chip of the plot read alike: "temp=-40 °C, rload=1k",
    // where a corner's own label names only the corner.
    let legend = simulation
        .view
        .active_analysis_idx
        .and_then(|index| rspice_results_ui::waves::family_of(&run.analyses, index));
    if let Some(legend) = &legend {
        // Each member's label, by the waveforms its analysis keeps.
        let labels: std::collections::HashMap<*const crate::state::RetainedTrace, &String> = legend
            .members
            .iter()
            .filter_map(|(at, label)| {
                let waveforms = &run.analyses.get(*at)?.waveforms;
                (!waveforms.is_empty()).then_some((waveforms.as_ptr(), label))
            })
            .collect();
        for member in &mut members {
            let family_measurements::MemberSource::Waveforms(waveforms) = member.source else {
                continue;
            };
            if let Some(label) = labels.get(&waveforms.as_ptr()) {
                (*label).clone_into(&mut member.label);
            }
        }
    }
    let measured = family_measurements::evaluate_members(expr, &members);
    if measured.values().is_empty() {
        return None;
    }
    // "6 corners" names the members "corners".
    let noun = legend.map_or_else(|| "members".to_owned(), |legend| legend.plural().to_owned());
    Some(MemberResults {
        noun,
        rows: measured
            .members
            .into_iter()
            .map(|member| (member.label, member.value))
            .collect(),
    })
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

    /// A name taken off the list is not given to the next expression kept,
    /// and an expression is kept once.
    #[test]
    fn a_kept_expression_takes_a_name_of_its_own() {
        let mut panel = CalculatorPanel::new();
        for text in ["V(a)", "V(b)", "V(b)", "  V(c) "] {
            panel.expression = text.to_owned();
            panel.keep();
        }
        panel.kept.remove(0);
        panel.expression = "V(d)".to_owned();
        panel.keep();
        let kept: Vec<(&str, &str)> = panel
            .kept
            .iter()
            .map(|kept| (kept.name.as_str(), kept.text.as_str()))
            .collect();
        assert_eq!(kept, [("E2", "V(b)"), ("E3", "V(c)"), ("E4", "V(d)")]);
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
