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
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};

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

/// The supply a percentage typed on a Supply row is of: the row's first
/// source, and its voltage without its sign where the design states a number.
#[derive(Debug, Clone, PartialEq)]
pub struct Supply {
    pub name: String,
    pub volts: Option<f64>,
}

/// How the values a reader types are read: in the reader's own units and
/// with their decimal mark, where a bare `M` is a million, and, on a Supply
/// row, with a percentage as the voltage it makes: `90%`, `-10%`, or `±10%`
/// for the three it stands for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub policy: QuantityPresentationPolicy,
    pub locale: UiNumberLocale,
    pub supply: Option<Supply>,
}

/// `value` to twelve digits, without the tail a product of decimals leaves:
/// 90% of 3.3 is 2.97.
#[must_use]
pub fn rounded(value: f64) -> String {
    format!("{value:.11e}")
        .parse::<f64>()
        .unwrap_or(value)
        .to_string()
}

impl Reading {
    /// The number before the percent sign `typed` ends in, on a Supply row.
    fn percentage(&self, typed: &str) -> Option<(&Supply, String)> {
        let supply = self.supply.as_ref()?;
        let percent = typed.trim().strip_suffix('%')?;
        Some((supply, percent.trim().replace('\u{2212}', "-")))
    }

    /// One value of an axis of `kind` as the run set reads it.
    pub fn value(&self, typed: &str, kind: RunSetDimensionKind) -> Result<String, String> {
        let Some((supply, percent)) = self.percentage(typed) else {
            return run_set::typed_value(typed, kind, self.policy, self.locale);
        };
        let spread = ["\u{b1}", "+/-", "+-"]
            .iter()
            .find_map(|sign| percent.strip_prefix(sign))
            .map(str::trim_start);
        let amount = percent_of(typed, spread.unwrap_or(&percent))?;
        let volts = supply.volts()?;
        let of = |percent: f64| rounded(volts * percent / 100.0);
        Ok(if spread.is_some() {
            [100.0 - amount, 100.0, 100.0 + amount].map(of).join(", ")
        } else if percent.starts_with(['+', '-']) || amount == 0.0 {
            of(100.0 + amount)
        } else {
            of(amount)
        })
    }

    /// The step of a range as the run set reads it: a percentage is that much
    /// of the supply's voltage.
    fn step(&self, typed: &str, kind: RunSetDimensionKind) -> Result<String, String> {
        let Some((supply, percent)) = self.percentage(typed) else {
            return run_set::typed_step(typed, kind, self.policy, self.locale);
        };
        let amount = percent_of(typed, &percent)?;
        Ok(rounded(supply.volts()? * amount / 100.0))
    }

    /// The values of an axis of `kind`, listed or as the range `from:to:by`,
    /// as the run set reads them. A comma stands between two values of a
    /// list, whatever the reader's decimal mark is.
    pub fn written(&self, typed: &str, kind: RunSetDimensionKind) -> Result<String, String> {
        // Names of sections are not numbers.
        if kind == RunSetDimensionKind::ModelSection {
            return Ok(typed.to_owned());
        }
        if let [from, to, by] = typed.split(':').collect::<Vec<_>>()[..] {
            let (from, to) = (self.value(from, kind)?, self.value(to, kind)?);
            // So many points, or so many a decade, is a count and no step.
            let by = if by.contains(['=', '/']) {
                by.trim().to_owned()
            } else {
                self.step(by, kind)?
            };
            return Ok(format!("{from}:{to}:{by}"));
        }
        let values = typed
            .split(['\n', ',', ';', '\t'])
            .map(|value| self.value(value, kind))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(values.join(", "))
    }
}

impl Supply {
    fn volts(&self) -> Result<f64, String> {
        self.volts.ok_or_else(|| {
            format!(
                "The design does not give {} one voltage to take a percentage of. Type voltages \
                 instead.",
                self.name
            )
        })
    }
}

/// The number `percent` writes, where `typed` is all that was typed.
fn percent_of(typed: &str, percent: &str) -> Result<f64, String> {
    percent
        .parse::<f64>()
        .ok()
        .filter(|percent| percent.is_finite())
        .ok_or_else(|| format!("{} is not a percentage.", typed.trim()))
}

/// What the editor holds for an axis of `kind`: its values listed one to a
/// row, or a range from `from` to `to`, spaced as `spacing` says by `points`
/// or `step`.
#[derive(Debug, Clone, PartialEq)]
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
    pub reading: Reading,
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
            reading: Reading::default(),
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

    /// The editor reading what is typed as `reading` says.
    #[must_use]
    pub fn read_as(mut self, reading: Reading) -> Self {
        self.reading = reading;
        self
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

    /// The values the axis is written with, as the run set reads them: the
    /// list's, the empty rows and those that do not read left out, or the
    /// range.
    #[must_use]
    pub fn text(&self) -> String {
        if self.range {
            let read = |typed: &str| {
                let typed = typed.trim();
                self.reading
                    .value(typed, self.kind)
                    .unwrap_or_else(|_| typed.to_owned())
            };
            let spacing = match self.spacing {
                Spacing::Linear => format!("n={}", self.points.trim()),
                Spacing::Step => {
                    let step = self.step.trim();
                    self.reading
                        .step(step, self.kind)
                        .unwrap_or_else(|_| step.to_owned())
                }
                Spacing::Log => format!("{}/dec", self.points.trim()),
            };
            format!("{}:{}:{spacing}", read(&self.from), read(&self.to))
        } else {
            self.values
                .iter()
                .filter_map(|value| self.entry(value).ok())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    /// A row of the list as the run set reads it, or why it does not read.
    fn entry(&self, typed: &str) -> Result<String, String> {
        let written = self.reading.value(typed.trim(), self.kind)?;
        for value in written.split(", ").filter(|value| !value.is_empty()) {
            run_set::read_point(value, self.kind)?;
        }
        Ok(written)
    }

    /// Why an end or the step of the range does not read, where the reader's
    /// own form is at fault.
    fn range_refusal(&self) -> Option<String> {
        if !self.range {
            return None;
        }
        let step =
            (self.spacing == Spacing::Step).then(|| self.reading.step(&self.step, self.kind));
        [&self.from, &self.to]
            .map(|end| self.reading.value(end, self.kind))
            .into_iter()
            .chain(step)
            .find_map(Result::err)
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
            .map(|value| self.entry(value).err())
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
            let read = |typed: &str| {
                let written = self.reading.value(typed, self.kind).ok()?;
                run_set::read_value(&written, self.kind).ok()
            };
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
        let unread = problems
            .iter()
            .flatten()
            .next()
            .cloned()
            .or_else(|| self.range_refusal());
        let written = self.text();
        // A model file's row left empty reads the test's own sections.
        let blank = written.is_empty() && self.kind != RunSetDimensionKind::ModelSection;
        let counted = if blank {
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
    let points = |count: usize| crate::ui::accessibility::counted(count, "point", "points");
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
