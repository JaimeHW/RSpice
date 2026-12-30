//! Compare the active result with a baseline dataset, signal by signal,
//! against an absolute and relative tolerance.

use egui::{Context, RichText, Ui};
use rspice_results::waveform_comparison::ComparisonAlignmentDraft;
use rspice_ui_kit::{
    theme::{self, FontWeight},
    tokens::{self, Tokens},
    widgets::{
        CommandForm, DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize, Outcome,
        PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, paint_outcome_mark,
        table::{
            CELL_PAD, Cell, Column, DataTable, LineHeights, SortKey, TableState,
            fitted_standard_width,
        },
    },
};
use rspice_vocabulary::product::DatasetId;

use super::labels_and_selection;

/// The comparison being set up, then its outcome once it has run.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareDraft {
    pub baseline: Option<DatasetId>,
    /// The signals to compare: the plotted ones when the form opens.
    pub signals: Vec<String>,
    pub alignment: ComparisonAlignmentDraft,
    /// The signal a threshold or correlation alignment reads.
    pub signal: String,
    pub threshold: String,
    pub maximum_lag: String,
    pub absolute_tolerance: String,
    pub relative_tolerance: String,
    /// Set once Compare has run; the form then shows the outcome.
    pub outcome: Option<CompareOutcome>,
    /// How the outcome's table is sorted, and the row chosen in it.
    pub table: TableState,
}

impl Default for CompareDraft {
    fn default() -> Self {
        Self {
            baseline: None,
            signals: Vec::new(),
            alignment: ComparisonAlignmentDraft::AbsoluteXAxis,
            signal: String::new(),
            threshold: "0".to_owned(),
            maximum_lag: "128".to_owned(),
            absolute_tolerance: "0".to_owned(),
            relative_tolerance: "0".to_owned(),
            outcome: None,
            table: TableState::default(),
        }
    }
}

/// What the form offers, resolved by the host against the retained datasets.
pub struct CompareChoices {
    /// The candidate: the result being compared.
    pub candidate: String,
    pub baselines: Vec<(DatasetId, String)>,
    /// The signals the result and the baseline share: the ones that can be
    /// compared, and that an alignment can be read from.
    pub signals: Vec<String>,
    /// Why Compare is refused, when it is.
    pub refusal: Option<String>,
    /// Why the comparison last asked failed, said in the form until it is
    /// asked again.
    pub failure: Option<String>,
    /// Why the outcome's Plot difference is refused, when it is.
    pub plot_refusal: Option<String>,
    /// How many of its signals a running comparison has compared, of how
    /// many; `None` when none is running.
    pub running: Option<(usize, usize)>,
}

/// Whether a signal keeps to the tolerance everywhere it was compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
}

impl Verdict {
    /// The word the Result column states.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "Pass",
            Self::Fail => "Fail",
        }
    }

    const fn outcome(self) -> Outcome {
        match self {
            Self::Pass => Outcome::Passed,
            Self::Fail => Outcome::Failed,
        }
    }
}

/// A value as the table writes it, with the number its column sorts by.
#[derive(Debug, Clone, PartialEq)]
pub struct Figure {
    pub text: String,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SignalOutcome {
    pub name: String,
    /// How far from the baseline the signal gets, in its own unit.
    pub largest_difference: Figure,
    /// The X it gets that far at; `None` for a signal that does not differ.
    pub at: Option<Figure>,
    /// The tolerance it was held to, in its own unit.
    pub tolerance: String,
    pub verdict: Verdict,
}

/// What a comparison found, as its window states it.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareOutcome {
    /// The two runs: `Run 2 compared with Run 1`.
    pub title: String,
    /// The analysis and the stretch of X compared: `Transient, 0 to 50 µs`.
    pub compared: String,
    /// What either run has beyond that stretch, where one has more.
    pub not_compared: Option<String>,
    /// Every compared signal, the ones outside the tolerance first.
    pub signals: Vec<SignalOutcome>,
}

impl CompareOutcome {
    /// Whether every signal keeps to the tolerance, and the sentence that
    /// says so.
    #[must_use]
    pub fn verdict(&self) -> (Verdict, String) {
        let count = self.signals.len();
        let outside = self
            .signals
            .iter()
            .filter(|signal| signal.verdict == Verdict::Fail)
            .count();
        let (verdict, place) = if outside == 0 {
            (Verdict::Pass, "within")
        } else {
            (Verdict::Fail, "outside")
        };
        let subject = match (outside, count) {
            (_, 1) => "The signal is".to_owned(),
            (0 | 2, 2) => "Both signals are".to_owned(),
            (0, _) => format!("All {count} signals are"),
            (1, _) => format!("1 of {count} signals is"),
            (outside, _) if outside == count => format!("All {count} signals are"),
            (outside, _) => format!("{outside} of {count} signals are"),
        };
        (verdict, format!("{subject} {place} the tolerance."))
    }
}

/// Show the form, or the outcome once Compare has run. `Primary` on the form
/// asks the host to run the comparison, and `Cancelled` while it runs asks
/// the host to stop it; on the outcome `Primary` closes, `Secondary` asks
/// for each difference from the baseline drawn on the result's strip, and
/// `Ghost` asks for the comparison as a text report.
pub fn show(ctx: &Context, draft: &mut CompareDraft, choices: &CompareChoices) -> DialogChoice {
    if let Some(outcome) = &draft.outcome {
        return show_outcome(ctx, outcome, &mut draft.table, choices);
    }
    let refusal = choices.refusal.as_deref();
    let progress = choices
        .running
        .map(|(done, total)| format!("Compared {done} of {total} signals\u{2026}"));
    let running = progress.is_some();
    CommandForm::new("Compare datasets", "Compare")
        .describe(
            "Compare the result with a baseline dataset, signal by signal, within a tolerance.",
        )
        // Room for a run named by its deck and when it ran.
        .reading_column()
        .primary_enabled(refusal.is_none() && !running)
        .fields_enabled(!running)
        .cancel_label(if running { "Stop" } else { "Cancel" })
        .status(match (&progress, refusal) {
            (Some(progress), _) => Ok(Some(progress.as_str())),
            (None, refusal) => refusal.or(choices.failure.as_deref()).map_or(Ok(None), Err),
        })
        .show(ctx, |rows| {
            rows.value("Result", &choices.candidate);
            let (labels, current) = labels_and_selection(&choices.baselines, draft.baseline);
            if let Some(index) =
                rows.select("Baseline", "rspice.compare.baseline", &current, &labels)
            {
                draft.baseline = Some(choices.baselines[index].0);
            }
            if !choices.signals.is_empty() {
                let mut chosen = choices
                    .signals
                    .iter()
                    .map(|signal| draft.signals.contains(signal))
                    .collect::<Vec<_>>();
                let mut items = choices
                    .signals
                    .iter()
                    .zip(chosen.iter_mut())
                    .map(|(signal, on)| (signal.as_str(), on))
                    .collect::<Vec<_>>();
                if rows.checks("Signals", &mut items) {
                    draft.signals = choices
                        .signals
                        .iter()
                        .zip(&chosen)
                        .filter(|(_, on)| **on)
                        .map(|(signal, _)| signal.clone())
                        .collect();
                }
            }
            let alignments = [
                ComparisonAlignmentDraft::AbsoluteXAxis,
                ComparisonAlignmentDraft::FirstThresholdCrossing,
                ComparisonAlignmentDraft::CrossCorrelation,
            ];
            let mut alignment = alignments
                .iter()
                .position(|candidate| *candidate == draft.alignment)
                .unwrap_or(0);
            if rows.segmented_columns(
                "Align by",
                "rspice.compare.alignment",
                &["X value", "Threshold", "Correlation"],
                &mut alignment,
            ) {
                draft.alignment = alignments[alignment];
            }
            if draft.alignment != ComparisonAlignmentDraft::AbsoluteXAxis
                && let Some(index) = rows.select(
                    "Signal",
                    "rspice.compare.signal",
                    &draft.signal,
                    &choices.signals,
                )
            {
                draft.signal = choices.signals[index].clone();
            }
            match draft.alignment {
                ComparisonAlignmentDraft::FirstThresholdCrossing => {
                    rows.text(
                        "Threshold",
                        egui::Id::new("rspice.compare.threshold"),
                        &mut draft.threshold,
                        "0.5",
                    );
                }
                ComparisonAlignmentDraft::CrossCorrelation => {
                    rows.text(
                        "Max lag",
                        egui::Id::new("rspice.compare.lag"),
                        &mut draft.maximum_lag,
                        "samples",
                    );
                }
                ComparisonAlignmentDraft::AbsoluteXAxis => {}
            }
            rows.text(
                "Abs tol",
                egui::Id::new("rspice.compare.absolute"),
                &mut draft.absolute_tolerance,
                "1m",
            );
            rows.text(
                "Rel tol",
                egui::Id::new("rspice.compare.relative"),
                &mut draft.relative_tolerance,
                "1e-3",
            );
            None
        })
}

/// How wide the outcome stands over names of any ordinary length: longer
/// ones widen it, up to its size's own width.
const OUTCOME_WIDTH: f32 = 560.0;
/// The surface's border, which its width counts on both sides.
const SURFACE_BORDER: f32 = 1.0;

/// The outcome: its verdict and what was compared, then every signal, edge to
/// edge, and what was left out where the runs' ranges differ.
fn show_outcome(
    ctx: &Context,
    outcome: &CompareOutcome,
    table: &mut TableState,
    choices: &CompareChoices,
) -> DialogChoice {
    let (columns, columns_width) = outcome_columns(ctx, &outcome.signals);
    let (verdict, sentence) = outcome.verdict();
    let mut save = false;
    let mut dialog = Dialog::new(&outcome.title, "Done")
        .size(DialogSize::Transaction)
        .width_from_content((columns_width + 2.0 * SURFACE_BORDER).max(OUTCOME_WIDTH))
        .description(&sentence)
        .flush_body()
        .overlay_scrollbar()
        .leading("Save report\u{2026}", &mut save)
        .secondary("Plot difference")
        .secondary_enabled(choices.plot_refusal.is_none());
    if let Some(refusal) = &choices.plot_refusal {
        dialog = dialog.hint(refusal).hint_tone(DialogHintTone::Error);
    }
    let choice = dialog.show(ctx, |ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        inset(ui, |ui| {
            verdict_line(ui, verdict, &sentence);
            ui.add_space(tokens::SP_2);
            quiet_line(ui, &outcome.compared);
        });
        outcome_table(ui, &columns, outcome, table);
        if let Some(rest) = &outcome.not_compared {
            inset(ui, |ui| quiet_line(ui, rest));
        }
    });
    if save { DialogChoice::Ghost } else { choice }
}

/// Lines of text over or under the table, which runs to the dialog's edges.
fn inset(ui: &mut Ui, lines: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(
            DIALOG_BODY_INSET as i8,
            tokens::SP_5 as i8,
        ))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            lines(ui);
        });
}

fn verdict_line(ui: &mut Ui, verdict: Verdict, sentence: &str) {
    ui.horizontal(|ui| {
        let (mark, _) = ui.allocate_exact_size(
            egui::vec2(PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE),
            egui::Sense::hover(),
        );
        paint_outcome_mark(
            ui.painter(),
            egui::Rect::from_min_size(mark.min, egui::Vec2::splat(PROBLEM_MARK_SIDE)),
            verdict.outcome(),
        );
        ui.label(
            RichText::new(sentence)
                .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                .color(Tokens::get(ui.ctx()).color.text),
        );
    });
}

fn quiet_line(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(theme::sans(tokens::FS_1, FontWeight::Regular))
            .color(Tokens::get(ui.ctx()).color.text_dim),
    );
}

const DIFFERENCE: &str = "Largest difference";
const AT: &str = "At";
const TOLERANCE: &str = "Tolerance";
const RESULT: &str = "Result";

/// The cells of one signal, in the columns' order.
fn outcome_cells(signal: &SignalOutcome) -> [Cell; 5] {
    let figure =
        |figure: &Figure| Cell::quantity(&figure.text).sort_by(SortKey::Number(figure.value));
    [
        Cell::text(&signal.name),
        figure(&signal.largest_difference),
        signal.at.as_ref().map_or_else(Cell::absent, figure),
        Cell::quantity(&signal.tolerance),
        Cell::text(signal.verdict.label()).outcome(signal.verdict.outcome()),
    ]
}

/// Each column as wide as its widest words, the names taking what the dialog
/// has to spare; and the width of them all.
fn outcome_columns(ctx: &Context, signals: &[SignalOutcome]) -> ([Column; 5], f32) {
    // A `Ui` of its own, for the font cache alone: nothing is allocated in it
    // and nothing is painted from it.
    let probe = Ui::new(
        ctx.clone(),
        egui::Id::new("rspice.compare.measure"),
        egui::UiBuilder::new()
            .max_rect(ctx.content_rect())
            .invisible(),
    );
    let mut cells: [Vec<Cell>; 5] = Default::default();
    for signal in signals {
        for (column, cell) in cells.iter_mut().zip(outcome_cells(signal)) {
            column.push(cell);
        }
    }
    let heads = ["Signal", DIFFERENCE, AT, TOLERANCE, RESULT];
    let edge = DIALOG_BODY_INSET - CELL_PAD;
    let mut widths: [f32; 5] =
        std::array::from_fn(|at| fitted_standard_width(&probe, heads[at], &cells[at]));
    widths[0] += edge;
    widths[4] += edge;
    (
        [
            // It gives way to the values where the dialog is at its widest.
            Column::reading(heads[0], widths[0].min(LEAST_NAME)),
            Column::number(DIFFERENCE, widths[1]),
            Column::number(AT, widths[2]),
            Column::number(TOLERANCE, widths[3]),
            Column::words(RESULT, widths[4]),
        ],
        widths.iter().sum(),
    )
}

/// The least width a long name is cut to.
const LEAST_NAME: f32 = 160.0;
/// The most rows the table shows before it scrolls inside the dialog.
const MOST_ROWS: f32 = 16.0;

fn outcome_table(
    ui: &mut Ui,
    columns: &[Column; 5],
    outcome: &CompareOutcome,
    state: &mut TableState,
) {
    let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
    // The line under the table stays in view, so the table leaves it room.
    let below = if outcome.not_compared.is_some() {
        2.0 * tokens::SP_5 + lines.row
    } else {
        0.0
    };
    // Whole rows, so no strip of one is left at the end.
    let shown = Dialog::body_ceiling(ui).map_or(MOST_ROWS, |end| {
        ((end - below - ui.cursor().top() - lines.head) / lines.row).floor()
    });
    let mut table = DataTable::new("rspice.compare.outcome", columns, outcome.signals.len())
        .state(state)
        .standard_rows()
        .edge_inset(DIALOG_BODY_INSET)
        .max_height(lines.head + shown.clamp(1.0, MOST_ROWS) * lines.row);
    if outcome.not_compared.is_none() {
        table = table.ends_on_rule();
    }
    table.show(ui, |row| outcome_cells(&outcome.signals[row]).into());
}

#[cfg(test)]
mod tests {
    use super::{CompareOutcome, Figure, SignalOutcome, Verdict};

    /// The verdict is one sentence whatever number of signals was compared
    /// and however many of them fail.
    #[test]
    fn the_verdict_reads_as_a_sentence_for_every_count() {
        let outcome = |outside: usize, count: usize| CompareOutcome {
            title: String::new(),
            compared: String::new(),
            not_compared: None,
            signals: (0..count)
                .map(|at| SignalOutcome {
                    name: format!("V(n{at})"),
                    largest_difference: Figure {
                        text: "0 V".to_owned(),
                        value: 0.0,
                    },
                    at: None,
                    tolerance: "0 V".to_owned(),
                    verdict: if at < outside {
                        Verdict::Fail
                    } else {
                        Verdict::Pass
                    },
                })
                .collect(),
        };
        for (outside, count, sentence) in [
            (0, 1, "The signal is within the tolerance."),
            (0, 2, "Both signals are within the tolerance."),
            (0, 7, "All 7 signals are within the tolerance."),
            (1, 1, "The signal is outside the tolerance."),
            (1, 2, "1 of 2 signals is outside the tolerance."),
            (2, 2, "Both signals are outside the tolerance."),
            (2, 7, "2 of 7 signals are outside the tolerance."),
            (7, 7, "All 7 signals are outside the tolerance."),
        ] {
            let (verdict, said) = outcome(outside, count).verdict();
            assert_eq!(said, sentence);
            assert_eq!(verdict == Verdict::Fail, outside > 0);
        }
    }
}
