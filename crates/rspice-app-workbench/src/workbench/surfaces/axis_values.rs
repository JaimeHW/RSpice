//! The values of one axis of the run set, as the reader edits them: listed
//! one to a row, or, for an axis of quantities, a range From and To in so
//! many points, at a fixed step or so many points a decade, with the values
//! it runs listed under it read only; and the points the run set makes with
//! them, counted as they are typed. The Sweep value card on the canvas and
//! the Values cell of the Corners & sweeps page both edit an axis's values
//! here, on an in-place entry card, so the two read and behave as one.

use egui::{Id, Response};
use rspice_simulation_contract::run_set::{
    self, PRINCIPAL_VALUE, RangeSpacing, RunSetDimensionKind, RunSetState, RunSetTargets,
    RunSetValue, RunSetValueType, WrittenValues,
};
use rspice_ui_kit::widgets::{
    CanvasEntryRows, MenuRowReason, ValueList, menu_button, menu_scroll_area, value_rows,
};

use crate::workbench::app_state::session::shortcuts::report_escape_owner;

#[cfg(test)]
mod tests;

/// How many points a range the reader has not set yet runs.
const RANGE_POINTS: usize = 5;
/// How many of the values a range runs stand before they scroll: enough to
/// see how they are spaced, few enough that the card stays on a short
/// canvas.
const RANGE_ROWS_SHOWN: usize = 5;

/// How a range spaces its points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spacing {
    /// So many points, evenly, From and To among them.
    Linear,
    /// A fixed step from From, To among them when a whole number of steps
    /// reaches it.
    Step,
    /// So many points a decade, from From.
    Log,
}

impl Spacing {
    const ALL: [Self; 3] = [Self::Linear, Self::Step, Self::Log];
    const WORDS: [&'static str; 3] = ["Linear", "Step", "Log"];
}

/// What the editor holds for an axis of `kind`: its values listed one to a
/// row, or a range from `from` to `to`, spaced as `spacing` says by `points`
/// or `step`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValuesDraft {
    pub kind: RunSetDimensionKind,
    pub range: bool,
    pub values: Vec<String>,
    pub from: String,
    pub to: String,
    /// How many points a linear range runs, or a log range runs a decade.
    pub points: String,
    /// The step of a stepped range.
    pub step: String,
    pub spacing: Spacing,
}

impl ValuesDraft {
    /// The editor over the values an axis of `kind` is written with, or,
    /// with none, over `own`, the list's first row.
    #[must_use]
    pub fn of(written: Option<&WrittenValues>, own: &str, kind: RunSetDimensionKind) -> Self {
        let mut draft = Self {
            kind,
            range: false,
            values: vec![own.to_owned()],
            from: own.to_owned(),
            to: String::new(),
            points: RANGE_POINTS.to_string(),
            step: String::new(),
            spacing: Spacing::Linear,
        };
        match written {
            None => {}
            Some(WrittenValues::List { values }) => draft.values.clone_from(values),
            Some(
                written @ WrittenValues::Range {
                    start,
                    stop,
                    spacing,
                },
            ) => {
                draft.range = true;
                draft.from.clone_from(start);
                draft.to.clone_from(stop);
                match spacing {
                    RangeSpacing::Count { count } => draft.points = count.to_string(),
                    RangeSpacing::PerDecade { points } => {
                        draft.points = points.to_string();
                        draft.spacing = Spacing::Log;
                    }
                    RangeSpacing::Step { step } => {
                        draft.step.clone_from(step);
                        draft.spacing = Spacing::Step;
                        // Linear, if the reader turns to it, starts on the
                        // points the step makes.
                        if let Ok(count) = written.count(kind) {
                            draft.points = count.to_string();
                        }
                    }
                }
            }
        }
        draft
    }

    /// The editor over `text`, values the run set refused: a row for each
    /// entry, so the one that does not read is marked in its own row.
    #[must_use]
    pub fn listing(text: &str, kind: RunSetDimensionKind) -> Self {
        let mut draft = Self::of(None, "", kind);
        draft.values = text
            .split(['\n', ',', ';', '\t'])
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
        draft
    }

    /// Whether the axis's values may be a range: a quantity's may, a process
    /// section's are names, listed one by one.
    #[must_use]
    pub fn takes_range(&self) -> bool {
        self.kind.value_type() == RunSetValueType::Quantity
    }

    /// The values the axis is written with: the list's, the empty rows and
    /// those that do not read left out, or the range.
    #[must_use]
    pub fn text(&self) -> String {
        if self.range {
            let spacing = match self.spacing {
                Spacing::Linear => format!("n={}", self.points.trim()),
                Spacing::Step => self.step.trim().to_owned(),
                Spacing::Log => format!("{}/dec", self.points.trim()),
            };
            format!("{}:{}:{spacing}", self.from.trim(), self.to.trim())
        } else {
            self.values
                .iter()
                .map(|value| value.trim())
                .filter(|value| run_set::read_value(value, self.kind).is_ok())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    /// Why each row of the list does not read as a value, by row; an empty
    /// row reads as nothing and is left out. A range has no rows to mark.
    #[must_use]
    pub fn problems(&self) -> Vec<Option<String>> {
        if self.range {
            return Vec::new();
        }
        self.values
            .iter()
            .map(|value| {
                let value = value.trim();
                (!value.is_empty())
                    .then(|| run_set::read_value(value, self.kind).err())
                    .flatten()
            })
            .collect()
    }

    /// Turn to a range, or back to the list. A range not set yet starts on
    /// the list's first and last values and as many points as it has. An
    /// axis of names stays a list.
    pub fn set_range(&mut self, range: bool) {
        if range && !self.takes_range() {
            return;
        }
        if range && !self.range && self.to.trim().is_empty() {
            let listed: Vec<&str> = self
                .values
                .iter()
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .collect();
            if let [first, .., last] = listed[..] {
                self.from = first.to_owned();
                self.to = last.to_owned();
                self.points = listed.len().to_string();
            }
        }
        self.range = range;
    }

    /// Space the range as `spacing` says. A step not set yet starts on the
    /// one the linear points have, From to To.
    pub fn set_spacing(&mut self, spacing: Spacing) {
        if spacing == Spacing::Step && self.step.trim().is_empty() {
            let read = |text: &str| run_set::read_value(text, self.kind).ok();
            if let (Some(from), Some(to), Ok(points)) = (
                read(&self.from),
                read(&self.to),
                self.points.trim().parse::<usize>(),
            ) && points > 1
            {
                let step = (to - from) / (points - 1) as f64;
                self.step = rspice_results::number_format::spice_coordinate(step, "");
            }
        }
        self.spacing = spacing;
    }

    /// What the run set makes with the draft written on the axis `at` of
    /// `trial`, read against `targets`: the line counting its points, with
    /// the other axes' when any are on ("4 × 4 of C2 = 16 points"), and the
    /// values the axis runs; or why the values cannot be written, a row that
    /// does not read before the run set's refusal, the machine's budget
    /// named when there are too many.
    #[must_use]
    pub fn reckon(&self, mut trial: RunSetState, at: usize, targets: &RunSetTargets) -> Reckoning {
        let problems = self.problems();
        let unread = problems.iter().flatten().next().cloned();
        let written = self.text();
        let counted = if written.is_empty() {
            None
        } else {
            Some(count(&mut trial, at, &written, targets))
        };
        match counted {
            Some(Ok((line, counts, runs))) => Reckoning {
                line,
                counts,
                runs,
                writes: unread.is_none(),
                refusal: unread,
                problems,
            },
            Some(Err(reason)) => Reckoning {
                refusal: Some(unread.unwrap_or(reason)),
                problems,
                ..Reckoning::default()
            },
            None => Reckoning {
                refusal: unread,
                problems,
                ..Reckoning::default()
            },
        }
    }
}

/// What a draft makes, as [`ValuesDraft::reckon`] finds it.
#[derive(Debug, Clone, Default)]
pub struct Reckoning {
    /// The points it makes, naming the other axes it multiplies by; empty
    /// when it makes none.
    pub line: String,
    /// [`Self::line`] with the other axes' counts alone, for a card too
    /// narrow to name them ("4 × 3 × 3 = 36 points").
    pub counts: String,
    /// The values the axis runs.
    pub runs: Vec<RunSetValue>,
    /// Why the values cannot be written, if they cannot.
    pub refusal: Option<String>,
    /// Why each row of a list does not read, by row.
    pub problems: Vec<Option<String>>,
    /// Whether the values may be written as they stand.
    pub writes: bool,
}

/// The axis `at` of `trial` written with `written`, switched as it is, and
/// what the run set then makes: the counting line, naming the other axes and
/// with their counts alone, and the axis's values.
fn count(
    trial: &mut RunSetState,
    at: usize,
    written: &str,
    targets: &RunSetTargets,
) -> Result<(String, String, Vec<RunSetValue>), String> {
    let axis = trial
        .dimensions
        .get_mut(at)
        .ok_or_else(|| "The axis is gone.".to_owned())?;
    axis.set_values_for(written, targets)?;
    let runs = axis.values().to_vec();
    let own = runs.len();
    if let Some(refusal) = run_set::space_refusal(trial, &targets.machine) {
        return Err(refusal);
    }
    let points = |count: usize| {
        if count == 1 {
            "1 point".to_owned()
        } else {
            format!("{count} points")
        }
    };
    let others: Vec<(usize, String)> = trial
        .dimensions
        .iter()
        .enumerate()
        .filter(|(index, dimension)| *index != at && dimension.enabled)
        .map(|(_, dimension)| {
            let name = dimension.target.instance_parameter().map_or_else(
                || dimension.name.clone(),
                |(part, parameter)| {
                    let shown = part.segments().join("/");
                    if parameter == PRINCIPAL_VALUE {
                        shown
                    } else {
                        format!("{shown}:{parameter}")
                    }
                },
            );
            (dimension.values().len(), name)
        })
        .collect();
    let total = run_set::forecast_point_count(trial);
    let product = others.iter().map(|(count, _)| *count).product::<usize>() * own;
    let (line, counts) = if others.is_empty() && total == own {
        (points(own), points(own))
    } else if total == product {
        let mut named = own.to_string();
        let mut counted = own.to_string();
        for (count, name) in &others {
            named.push_str(&format!(" \u{d7} {count} of {name}"));
            counted.push_str(&format!(" \u{d7} {count}"));
        }
        let total = points(total);
        (format!("{named} = {total}"), format!("{counted} = {total}"))
    } else {
        let line = format!("{}; the run set makes {}", points(own), points(total));
        (line.clone(), line)
    };
    Ok((line, counts, runs))
}

/// A value the axis runs as a plot's legend names its point, `1.77828k`,
/// not in the seventeen digits the run reads it to.
fn shown_value(value: &RunSetValue) -> String {
    value.canonical.map_or_else(
        || value.lexical.clone(),
        |number| rspice_results::number_format::spice_coordinate(number, ""),
    )
}

/// The file's sections a model file's row may step, each added to the list
/// as a value of its own; one the list already holds is greyed.
fn offer_sections(ui: &mut egui::Ui, draft: &mut ValuesDraft, sections: &[String]) {
    menu_button(ui, "Add a section\u{2026}", |ui| {
        // As tall as the room under its top, scrolling when the file
        // has more sections than that.
        let room = ui.ctx().content_rect().bottom()
            - ui.next_widget_position().y
            - 2.0 * ui.spacing().interact_size.y;
        menu_scroll_area(room, room)
            .id_salt("axis-values-sections")
            .show(ui, |ui| {
                for section in sections {
                    let listed = draft
                        .values
                        .iter()
                        .any(|value| value.trim().eq_ignore_ascii_case(section));
                    let row = ui
                        .add_enabled(!listed, egui::Button::new(section.as_str()))
                        .menu_row_reason(format!("{section} is in the list."));
                    if row.clicked() {
                        draft.values.retain(|value| !value.trim().is_empty());
                        draft.values.push(section.clone());
                        ui.close();
                    }
                }
            });
    });
}

/// The editor's rows on an entry card: the List | Range switch where the
/// axis takes a range; the list's table, headed by its `quantity` and
/// `unit`, its values named `name` and their row's number, or the range's
/// fields and the same table of the values it runs, read only; then the
/// line counting the points `reckoning` found, on one line: naming the
/// other axes where that fits, their counts alone where it does not, since
/// the table beside the card names them. `caret` names the row of the list
/// that takes the keyboard next. A model file's row offers `sections`, the
/// file's own, under the list, each added as a value of its own. Escape,
/// from any of its fields, is the card's. Returns the field that takes the
/// caret as the card opens, where a range has one.
#[allow(clippy::too_many_arguments)]
pub fn edit(
    rows: &mut CanvasEntryRows<'_>,
    draft: &mut ValuesDraft,
    caret: &mut Option<usize>,
    name: &str,
    quantity: &str,
    unit: &str,
    sections: &[String],
    reckoning: &Reckoning,
) -> Option<Id> {
    let head = if unit.is_empty() {
        quantity.to_owned()
    } else {
        format!("{quantity} ({unit})")
    };
    if draft.takes_range() {
        let mut form = usize::from(draft.range);
        if rows.segmented("axis-values.form", &["List", "Range"], &mut form) {
            draft.set_range(form == 1);
            *caret = (form == 0).then_some(0);
        }
    }
    let (caret_field, typing) = if draft.range {
        let from = rows.quantity("From", &mut draft.from, unit);
        let to = rows.quantity("To", &mut draft.to, unit);
        let mut spacing = Spacing::ALL
            .iter()
            .position(|spacing| *spacing == draft.spacing)
            .unwrap_or_default();
        if rows.choice(
            "Spacing",
            "axis-values.spacing",
            &Spacing::WORDS,
            &mut spacing,
        ) {
            draft.set_spacing(Spacing::ALL[spacing]);
        }
        let by = match draft.spacing {
            Spacing::Linear => rows.quantity("Points", &mut draft.points, ""),
            Spacing::Step => rows.quantity("Step", &mut draft.step, unit),
            Spacing::Log => rows.quantity("Points", &mut draft.points, "per decade"),
        };
        let runs = &reckoning.runs;
        rows.block(|ui| {
            value_rows(
                ui,
                "axis-values.runs",
                &head,
                unit,
                runs.len(),
                RANGE_ROWS_SHOWN,
                |index| shown_value(&runs[index]),
            );
        });
        let caret = from.id;
        (
            Some(caret),
            [from, to, by].into_iter().find(Response::has_focus),
        )
    } else {
        let listed = rows.block(|ui| {
            ValueList::new("axis-values.values", name, &head, "+ Add value")
                .problems(&reckoning.problems)
                .show(ui, &mut draft.values, caret)
        });
        if !sections.is_empty() {
            rows.block(|ui| offer_sections(ui, draft, sections));
        }
        (None, listed.focused)
    };
    rows.derived_flush_fitting(&reckoning.line, &reckoning.counts);
    // Escape is the card's: it closes the card, and whatever is selected
    // behind it stays as it was. Up and Down are the list's, from row to
    // row.
    if let Some(response) = &typing {
        response.ctx.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                    ..Default::default()
                },
            );
        });
        report_escape_owner(response);
    }
    caret_field
}
