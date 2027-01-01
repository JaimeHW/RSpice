//! The calculator's parts, which each home lays out its own way: the
//! expression line with its result beside it, the verbs, the function
//! catalogue and its search, a catalogued measurement's argument form, and
//! the value per member of a family.

use std::sync::Arc;

use egui::Ui;
use rspice_ui_kit::arranged::Noted as _;

use crate::analysis::calculator::catalogue::{
    FUNCTIONS, FunctionGroup, FunctionSpec, MEASUREMENTS, MeasureGroup, MeasureSpec, split_call,
};
use crate::state::SimulationState;
use crate::ui::plot::{CursorPair, fmt_si_significant};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::session::calculator::{
    CalcResult, CalculatorPanel, Evaluation, FunctionForm, PlotInto, ShownResult,
};
use crate::workbench::documents::result_document::document_edit::measurement::{
    analog_signals, output_check,
};
use rspice_results_ui::document_dialogs::measurement::{
    MeasurementDraft, MeasurementPreview, argument_rows,
};
use rspice_ui_kit::icons::Icon;
use rspice_ui_kit::panels::elide_text;
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, TABLE_EDGE_INSET, fitted_width,
};
use rspice_ui_kit::widgets::{Button, FormRows, IconButton, search_field};

/// A list row's height and its words' inset from the pane's edges.
const ROW: f32 = 24.0;
const INSET: f32 = 10.0;
/// The narrowest the expression field gets beside its result: a call and
/// its arguments in view while they are typed.
const MIN_FIELD: f32 = 280.0;

/// The room the field keeps at its end for the recent expressions' button,
/// and that button's side.
const RECENT_ROOM: i8 = 26;
const RECENT_SIDE: f32 = 20.0;
/// The widest a recent expression is listed; a longer one is cut, and reads
/// whole on hover.
const RECENT_MOST: f32 = 420.0;

/// What a press asks of the home the calculator stands in: the parts that
/// reach beyond the panel.
#[derive(Default)]
pub(super) struct Asks {
    pub(super) plot: Option<PlotInto>,
    /// Add the expression to the outputs of the open test.
    pub(super) add_to_outputs: bool,
    /// Keep the expression with the project, under a name.
    pub(super) keep: bool,
}

/// One catalogue row: a measurement opens its form; a function goes in at
/// the caret, around the selection when there is one.
#[derive(Clone, Copy)]
enum Entry {
    Measure(&'static MeasureSpec),
    Function(&'static FunctionSpec),
}

impl Entry {
    fn signature(self) -> String {
        match self {
            Self::Measure(spec) => spec.short_signature(),
            Self::Function(spec) => spec.short_signature(),
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Measure(spec) => spec.summary,
            Self::Function(spec) => spec.summary,
        }
    }

    /// Whether `needle` (lower case) is in its name, another spelling of
    /// it, or the words that say what it does.
    fn matches(self, needle: &str) -> bool {
        let (name, aliases, words): (&str, &[&str], [&str; 2]) = match self {
            Self::Measure(spec) => (spec.name, spec.aliases, [spec.summary, spec.description]),
            Self::Function(spec) => (spec.name, spec.aliases, [spec.summary, ""]),
        };
        std::iter::once(name)
            .chain(aliases.iter().copied())
            .chain(words)
            .any(|text| text.to_lowercase().contains(needle))
    }
}

/// The catalogue in its groups, the measurements' six first, then the
/// functions' two.
fn groups() -> Vec<(&'static str, Vec<Entry>)> {
    let measures = MeasureGroup::ALL.into_iter().map(|group| {
        (
            group.label(),
            MEASUREMENTS
                .iter()
                .filter(|spec| spec.group == group)
                .map(Entry::Measure)
                .collect(),
        )
    });
    let functions = [
        (FunctionGroup::Math, "Math"),
        (FunctionGroup::Signal, "Signal"),
    ]
    .into_iter()
    .map(|(group, label)| {
        (
            label,
            FUNCTIONS
                .iter()
                .filter(|spec| spec.group == group)
                .map(Entry::Function)
                .collect(),
        )
    });
    measures.chain(functions).collect()
}

/// One line a list draws: a group's head, or a row.
enum Line<'a> {
    Head(&'a str),
    Row(Entry),
}

impl Evaluation {
    /// The result in words: one value, or a family's spread; or what is
    /// wrong.
    fn words(&self, digits: usize) -> Result<String, String> {
        let result = self.outcome.as_ref().map_err(Clone::clone)?;
        let Some(members) = &self.members else {
            return Ok(result.readout.clone());
        };
        let values = members
            .rows
            .iter()
            .filter_map(|(_, value)| value.as_ref().ok().copied());
        let low = values.clone().fold(f64::INFINITY, f64::min);
        let high = values.fold(f64::NEG_INFINITY, f64::max);
        Ok(format!(
            "{} {} \u{b7} {} to {}",
            members.rows.len(),
            members.noun,
            fmt_si_significant(low, &self.unit, digits),
            fmt_si_significant(high, &self.unit, digits)
        ))
    }
}

impl CalculatorPanel {
    /// The expression field's id, one for every home, so the caret and the
    /// text stay where they were when the calculator moves.
    pub(in crate::workbench) fn expression_id() -> egui::Id {
        egui::Id::new("rspice.calculator.expression")
    }

    /// The expression line: the field, and beside it the result, or what is
    /// wrong and, under the field, where. Enter evaluates.
    pub(super) fn expression_line(
        &mut self,
        ui: &mut Ui,
        width: f32,
        simulation: &SimulationState,
        cursors: CursorPair,
    ) {
        let t = Tokens::get(ui.ctx());
        let c = &t.color;
        let id = Self::expression_id();
        let evaluation = self.evaluation(simulation, cursors);
        let (text, color, font) = match evaluation.map(|found| found.words(self.digits())) {
            Some(Err(error)) => (error, c.err, theme::sans(tokens::FS_1, FontWeight::Regular)),
            Some(Ok(words)) => (
                words,
                c.text,
                theme::mono(tokens::FS_1, FontWeight::Regular),
            ),
            None => (
                self.progress().unwrap_or_default(),
                c.text_dim,
                theme::sans(tokens::FS_1, FontWeight::Regular),
            ),
        };
        // The result reads whole beside the field, which keeps room to type
        // in. A result wider than the room left drops its last parts, so no
        // reading is cut in half; only a first part wider than the room is
        // cut. The whole result reads on hover.
        let room = (width - MIN_FIELD - 8.0).max(0.0);
        let measure = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font.clone(), color)
                .size()
                .x
        };
        let mut shown = text.clone();
        while measure(&shown) > room {
            match shown.rfind(" \u{b7} ") {
                Some(at) => shown.truncate(at),
                None => break,
            }
        }
        let result_width = measure(&shown).min(room).ceil();
        let whole = (shown != text).then_some(text);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let output = egui::TextEdit::singleline(&mut self.expression)
                .id(id)
                .font(theme::field_mono())
                .hint_text("Type an expression, or pick a function")
                .margin(egui::Margin {
                    left: 4,
                    right: RECENT_ROOM,
                    top: 2,
                    bottom: 2,
                })
                .desired_width(width - result_width - 8.0)
                .show(ui);
            let response = output.response.response;
            if response.changed() {
                self.history_at = None;
            }
            self.handle_history_keys(ui, &response);
            self.recent_expressions(ui, response.rect);
            if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                self.evaluate(simulation, cursors);
            }
            // A syntax error is marked under the character it stands at.
            let error_at = self
                .evaluation(simulation, cursors)
                .and_then(|found| found.error_at);
            if let Some(at) = error_at {
                let at = at.min(self.expression.chars().count());
                let mark = output
                    .galley
                    .pos_from_cursor(egui::text::CCursor::new(at))
                    .translate(output.galley_pos.to_vec2());
                let y = response.rect.bottom() - 4.0;
                ui.painter().line_segment(
                    [egui::pos2(mark.left(), y), egui::pos2(mark.left() + 7.0, y)],
                    egui::Stroke::new(2.0, c.err),
                );
            }
            let label = ui.add_sized(
                egui::vec2(result_width, response.rect.height()),
                egui::Label::new(egui::RichText::new(shown).font(font).color(color)).truncate(),
            );
            if let Some(whole) = whole {
                label.on_hover_text(whole);
            }
        });
    }

    /// The expressions evaluated, the latest first, on a menu that opens from
    /// the end of the field `field`. Picking one puts it in the field.
    fn recent_expressions(&mut self, ui: &mut Ui, field: egui::Rect) {
        let mark = egui::Rect::from_center_size(
            egui::pos2(
                field.right() - f32::from(RECENT_ROOM) * 0.5 - 1.0,
                field.center().y,
            ),
            egui::Vec2::splat(RECENT_SIDE),
        );
        let mut end = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("rspice.calculator.recent")
                .max_rect(mark)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let button = IconButton::new(Icon::ChevronDown)
            .side(RECENT_SIDE)
            .plain()
            .enabled(!self.history.is_empty())
            .tooltip("Recent expressions")
            .show(&mut end)
            .on_disabled_hover_text("No expression has been evaluated yet");
        let mut picked = None;
        crate::ui::widgets::menu_popup(&button)
            .align(egui::RectAlign::BOTTOM_END)
            .show(|ui| {
                for expression in &self.history {
                    let shown = elide_text(ui, expression, &mono(), RECENT_MOST);
                    let whole = shown == *expression;
                    let row = ui.button(egui::RichText::new(shown).font(mono()));
                    let row = if whole {
                        row
                    } else {
                        row.on_hover_text(expression)
                    };
                    if row.clicked() {
                        picked = Some(expression.clone());
                        ui.close();
                    }
                }
            });
        if let Some(expression) = picked {
            self.take_up(ui.ctx(), expression);
        }
    }

    /// Hold `expression` in place of what the field held, with the caret
    /// after it and the keyboard on the field.
    pub(in crate::workbench) fn take_up(&mut self, ctx: &egui::Context, expression: String) {
        self.clear();
        self.put_in(ctx, |_| after(expression));
    }

    /// The verbs, laid right to left from the right end of the row. `test`
    /// is the open test an expression is added to as an output, if any;
    /// `plot_refusal` why nothing can be plotted now, if so, `kept` whether
    /// the expression has a name already, and `active_pane_refusal` why the
    /// active pane cannot take it.
    pub(super) fn verbs(
        &mut self,
        ui: &mut Ui,
        simulation: &SimulationState,
        cursors: CursorPair,
        test: Option<&str>,
        plot_refusal: Option<String>,
        kept: bool,
        active_pane_refusal: impl FnOnce(&str) -> Option<String>,
    ) -> Asks {
        let mut asks = Asks::default();
        let empty = self.expression.trim().is_empty();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let plot = Button::new("Plot")
                .compact()
                .menu()
                .enabled(!empty)
                .unavailable(plot_refusal)
                .show(ui);
            crate::ui::widgets::menu_popup(&plot)
                .align(egui::RectAlign::BOTTOM_END)
                .show(|ui| {
                    let refusal = active_pane_refusal(&self.written_out(simulation));
                    for into in PlotInto::ALL {
                        let refusal = refusal.as_deref().filter(|_| into == PlotInto::ActivePane);
                        let row =
                            ui.add_enabled(refusal.is_none(), egui::Button::new(into.label()));
                        let row = match refusal {
                            Some(refusal) => row.on_disabled_hover_text(refusal),
                            None => row,
                        };
                        if row.clicked() {
                            asks.plot = Some(into);
                            ui.close();
                        }
                    }
                });
            // A long evaluation is stopped where it was started.
            if self.progress().is_some() {
                if Button::new("Cancel").compact().show(ui).clicked() {
                    self.stop();
                }
            } else if Button::new("Evaluate")
                .compact()
                .enabled(!empty)
                .show(ui)
                .clicked()
            {
                self.evaluate(simulation, cursors);
            }
            // What the test would refuse is said on the greyed button, and
            // the expression stays in the field.
            let refusal = match test {
                None => Some("Add an analysis first: outputs belong to its test.".to_owned()),
                Some(_) if empty => None,
                Some(_) => output_check(&self.written_out(simulation)).err(),
            };
            let add = Button::new("Add to outputs")
                .compact()
                .enabled(!empty)
                .unavailable(refusal)
                .show(ui);
            let add = match test {
                Some(test) => {
                    add.on_hover_text(format!("Adds the expression to the outputs of {test}"))
                }
                None => add,
            };
            // Simulate takes it straight after, as one step of Undo, and the
            // status bar names the test.
            asks.add_to_outputs = add.clicked();
            // An expression is kept once, under its first name.
            if Button::new("Keep")
                .compact()
                .enabled(!empty && !kept)
                .show(ui)
                .on_hover_text(
                    "Keeps the expression under a name on the data browser's Expressions tab",
                )
                .clicked()
            {
                asks.keep = true;
            }
            if Button::new("Clear")
                .compact()
                .enabled(!self.is_clear())
                .show(ui)
                .clicked()
            {
                self.clear();
            }
            let copy = Button::new("Copy")
                .compact()
                .menu()
                .enabled(!empty)
                .show(ui);
            crate::ui::widgets::menu_popup(&copy)
                .align(egui::RectAlign::BOTTOM_END)
                .show(|ui| {
                    let value = self
                        .evaluation(simulation, cursors)
                        .and_then(|found| found.outcome.as_ref().ok())
                        .and_then(CalcResult::exact_text);
                    if ui
                        .add_enabled(value.is_some(), egui::Button::new("Copy value"))
                        .clicked()
                        && let Some(value) = value
                    {
                        ui.ctx().copy_text(value);
                        ui.close();
                    }
                    if ui.button("Copy expression").clicked() {
                        ui.ctx().copy_text(self.expression.trim().to_owned());
                        ui.close();
                    }
                });
            let width = ui.min_rect().width();
            ui.data_mut(|data| data.insert_temp(Self::verbs_id(), width));
        });
        asks
    }

    fn verbs_id() -> egui::Id {
        egui::Id::new("rspice.calculator.verbs-width")
    }

    /// How wide the verbs were last drawn, so the expression line takes the
    /// rest of the bar; a first frame guesses.
    pub(super) fn verbs_width(ui: &Ui) -> f32 {
        ui.data(|data| data.get_temp(Self::verbs_id()))
            .unwrap_or(440.0)
    }

    /// The catalogue: a search over every name and summary, then the
    /// groups, each row its signature and what it does. A measurement opens
    /// its argument form; a function goes in at the caret.
    pub(super) fn catalogue(&mut self, ui: &mut Ui, height: f32) {
        let width = ui.available_width();
        ui.horizontal(|ui| {
            ui.add_space(INSET);
            search_field(
                ui,
                egui::Id::new("rspice.calculator.search"),
                "Search functions",
                "Search functions",
                width - 2.0 * INSET,
                &mut self.search,
            );
        });
        ui.add_space(6.0);
        let needle = self.search.trim().to_lowercase();
        let mut lines: Vec<Line<'_>> = Vec::new();
        for (head, entries) in groups() {
            let matching: Vec<Entry> = entries
                .into_iter()
                .filter(|entry| needle.is_empty() || entry.matches(&needle))
                .collect();
            if matching.is_empty() {
                continue;
            }
            lines.push(Line::Head(head));
            lines.extend(matching.into_iter().map(Line::Row));
        }
        let mut picked = None;
        let signature_width = lines
            .iter()
            .filter_map(|line| match line {
                Line::Row(entry) => Some(text_width(ui, &entry.signature(), &mono())),
                Line::Head(_) => None,
            })
            .fold(0.0, f32::max);
        egui::ScrollArea::vertical()
            .id_salt("rspice.calculator.catalogue")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, false])
            .show_rows(ui, ROW, lines.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for line in &lines[range] {
                    match line {
                        Line::Head(head) => group_head(ui, head),
                        Line::Row(entry) => {
                            let label =
                                format!("{} \u{2014} {}", entry.signature(), entry.summary());
                            let response = list_row(ui, &label);
                            paint_row(
                                ui,
                                response.rect,
                                &entry.signature(),
                                entry.summary(),
                                signature_width,
                            );
                            if response.clicked() {
                                picked = Some(*entry);
                            }
                        }
                    }
                }
                if lines.is_empty() {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add_space(INSET);
                        ui.weak("No function matches the search");
                    });
                }
            })
            .noted(ui.ctx());
        match picked {
            Some(Entry::Measure(spec)) => self.open_form(spec),
            Some(Entry::Function(spec)) => {
                self.insert_call(ui.ctx(), spec.name, &spec.template());
            }
            None => {}
        }
    }

    /// Open `spec`'s argument form, its fields read from the expression when
    /// it is already one call to it.
    pub(super) fn open_form(&mut self, spec: &'static MeasureSpec) {
        let arguments = split_call(&self.expression)
            .filter(|(held, _)| held.name == spec.name)
            .map(|(_, fields)| fields)
            .unwrap_or_default();
        self.form = Some(FunctionForm {
            spec,
            arguments,
            offers: None,
        });
    }

    /// The open argument form: a typed row per argument with its default and
    /// unit, then the call it writes or why it cannot yet, and Insert.
    /// Returns whether a form is open.
    pub(super) fn form(&mut self, ui: &mut Ui, simulation: &SimulationState) -> bool {
        let Some(form) = self.form.as_mut() else {
            return false;
        };
        let spec = form.spec;
        let mut draft = MeasurementDraft {
            expression: String::new(),
            function: Some(spec),
            arguments: std::mem::take(&mut form.arguments),
            ..Default::default()
        };
        // The signals are listed once for the result shown, not per frame.
        let shown = ShownResult::of(simulation);
        let preview = match &form.offers {
            Some((of, offers)) if *of == shown => Arc::clone(offers),
            _ => {
                let offers = Arc::new(preview(simulation));
                form.offers = Some((shown, Arc::clone(&offers)));
                offers
            }
        };
        let t = Tokens::get(ui.ctx());
        let mut insert = false;
        let mut close = false;
        // The call as the fields stood when this frame began: what the
        // reader sees is what Insert writes.
        let call = spec.call(&draft.arguments);
        egui::ScrollArea::vertical()
            .id_salt("rspice.calculator.form")
            .max_height(ui.available_height())
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(INSET as i8, 0))
                    .show(ui, |ui| {
                        // The function and the form's verbs on one row, so
                        // Insert stays in sight however far the rows run.
                        ui.horizontal(|ui| {
                            // The columns around the form set no spacing;
                            // its verbs stand apart as a bar's do.
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                egui::RichText::new(spec.short_signature())
                                    .font(theme::mono(tokens::FS_1, FontWeight::SemiBold))
                                    .color(t.color.text),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    insert = Button::new("Insert")
                                        .compact()
                                        .enabled(call.is_ok())
                                        .show(ui)
                                        .clicked();
                                    close = Button::new("Close").compact().show(ui).clicked();
                                },
                            );
                        });
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(spec.description)
                                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                                    .color(t.color.text_dim),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        // The call it writes, or why it cannot yet, whole.
                        let (words, color, font) = match &call {
                            Ok(call) => (call.clone(), t.color.text, mono()),
                            Err(reason) => (
                                reason.clone(),
                                t.color.err,
                                theme::sans(tokens::FS_1, FontWeight::Regular),
                            ),
                        };
                        ui.add(
                            egui::Label::new(egui::RichText::new(words).font(font).color(color))
                                .wrap(),
                        );
                        ui.add_space(8.0);
                        argument_rows(&mut FormRows::in_ui(ui), &mut draft, &preview);
                    });
            })
            .noted(ui.ctx());
        if let Some(form) = self.form.as_mut() {
            form.arguments = draft.arguments;
        }
        if insert && let Ok(call) = call {
            // The form edits the call the field holds alone; beside anything
            // else its call goes in at the caret, as a function does.
            if split_call(&self.expression).is_some_and(|(held, _)| held.name == spec.name) {
                self.expression.clear();
            }
            self.put_in(ui.ctx(), |_| after(call));
            self.form = None;
        } else if close {
            self.form = None;
        }
        true
    }

    /// Whether the expression has a value on every member of a family.
    pub(super) fn has_members(&self, simulation: &SimulationState, cursors: CursorPair) -> bool {
        self.evaluation(simulation, cursors)
            .is_some_and(|found| found.members.is_some())
    }

    /// The value on every member of the family, in a table, the family's
    /// spread in one line over it.
    pub(super) fn member_table(
        &self,
        ui: &mut Ui,
        simulation: &SimulationState,
        cursors: CursorPair,
    ) {
        let digits = self.digits();
        let Some(found) = self.evaluation(simulation, cursors) else {
            return;
        };
        let Some(members) = &found.members else {
            return;
        };
        let t = Tokens::get(ui.ctx());
        let unit = found.unit.as_str();
        let values: Vec<f64> = members
            .rows
            .iter()
            .filter_map(|(_, value)| value.as_ref().ok().copied())
            .collect();
        let count = values.len().max(1) as f64;
        let mean = values.iter().sum::<f64>() / count;
        let low = values.iter().copied().fold(f64::INFINITY, f64::min);
        let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        // One band of facts over the table: the spread a designer asks for.
        // It wraps where the column is narrow, a fact never split.
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(INSET as i8, 0))
            .show(ui, |ui| {
                // A wrapped row is as tall as the interact size it was
                // started with: a text line's, not a button's.
                ui.spacing_mut().interact_size.y = 18.0;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);
                    for (label, value) in [
                        ("Minimum", low),
                        ("Maximum", high),
                        ("Mean", mean),
                        ("Spread", high - low),
                    ] {
                        // One widget per fact, so a wrap moves it whole.
                        let mut job = egui::text::LayoutJob::default();
                        job.append(
                            &format!("{label} "),
                            0.0,
                            egui::TextFormat::simple(
                                theme::sans(tokens::FS_1, FontWeight::Regular),
                                t.color.text_dim,
                            ),
                        );
                        job.append(
                            &fmt_si_significant(value, unit, digits),
                            0.0,
                            egui::TextFormat::simple(mono(), t.color.text),
                        );
                        ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                        ui.add_space(12.0);
                    }
                })
            });
        ui.add_space(6.0);
        let head = match members.noun.as_str() {
            "corners" => "Corner",
            "trials" => "Trial",
            _ => "Member",
        };
        let rows: Vec<Vec<Cell>> = members
            .rows
            .iter()
            .map(|(name, value)| {
                vec![
                    Cell::text(name.clone()),
                    match value {
                        Ok(value) => Cell::quantity(fmt_si_significant(*value, unit, digits)),
                        Err(reason) => Cell::faint(reason.clone()),
                    },
                ]
            })
            .collect();
        let names = fitted_width(ui, head, rows.iter().map(|row| &row[0]));
        // The last column's far side keeps the table's edge inset, not a
        // cell's padding.
        let figures =
            fitted_width(ui, "Value", rows.iter().map(|row| &row[1])) + TABLE_EDGE_INSET - CELL_PAD;
        let columns = [Column::name(head, names), Column::number("Value", figures)];
        DataTable::new("rspice.calculator.members", &columns, rows.len())
            .show(ui, |index| rows[index].clone());
    }

    /// The shown analysis's signals, filtered as typed; a press puts the
    /// signal's name in at the caret. Returns the analysis picked instead.
    pub(super) fn signals(&mut self, ui: &mut Ui, simulation: &SimulationState) -> Option<usize> {
        let (insert, picked) = self.signals_pane(ui, simulation);
        if let Some(name) = insert {
            self.put_in(ui.ctx(), |_| after(name));
        }
        picked
    }

    /// Put `name`'s call in at the caret: around the selection when there is
    /// one, else its empty template with the caret inside it.
    fn insert_call(&mut self, ctx: &egui::Context, name: &str, template: &str) {
        self.put_in(ctx, |selected| {
            if selected.is_empty() {
                let inside = template.find('(').map_or(template.len(), |open| open + 1);
                (template.to_owned(), template[..inside].chars().count())
            } else {
                after(format!("{name}({selected})"))
            }
        });
    }

    /// Put what `write` makes of the selected text in its place, or in at
    /// the caret when none is selected, with the caret as many characters
    /// into it as `write` says. The field takes the keyboard.
    fn put_in(&mut self, ctx: &egui::Context, write: impl FnOnce(&str) -> (String, usize)) {
        let id = Self::expression_id();
        let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
        let chars = self.expression.chars().count();
        let (from, to) = state.cursor.char_range().map_or((chars, chars), |range| {
            let [a, b] = [range.primary.index, range.secondary.index].map(|at| at.0.min(chars));
            (a.min(b), a.max(b))
        });
        let byte = |at: usize| {
            self.expression
                .char_indices()
                .nth(at)
                .map_or(self.expression.len(), |(byte, _)| byte)
        };
        let (start, end) = (byte(from), byte(to));
        let (text, caret) = write(&self.expression[start..end]);
        self.expression.replace_range(start..end, &text);
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(from + caret),
            )));
        state.store(ctx, id);
        ctx.memory_mut(|memory| memory.request_focus(id));
    }
}

/// `text`, and the caret after it.
fn after(text: String) -> (String, usize) {
    let end = text.chars().count();
    (text, end)
}

/// What the argument form reads the active result against: its signals and
/// their units, and its x-axis unit.
fn preview(simulation: &SimulationState) -> MeasurementPreview {
    let analysis = simulation.active_analysis();
    let (signals, signal_units) = analysis
        .map_or_else(Vec::new, analog_signals)
        .into_iter()
        .unzip();
    MeasurementPreview {
        pane: analysis.map_or_else(String::new, |analysis| analysis.label.clone()),
        signals,
        signal_units,
        x_unit: analysis
            .and_then(|analysis| analysis.waveform_coordinate_unit())
            .unwrap_or("")
            .to_owned(),
        value: Ok(None),
        refusal: None,
        family: None,
        adds_to: None,
        unread: None,
    }
}

fn mono() -> egui::FontId {
    theme::mono(tokens::FS_1, FontWeight::Regular)
}

fn text_width(ui: &Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x
}

/// A group's head in a list: its name, dim, on the row's pitch.
fn group_head(ui: &mut Ui, head: &str) {
    let t = Tokens::get(ui.ctx());
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::hover());
    ui.painter().text(
        egui::pos2(rect.left() + INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        head,
        theme::sans(tokens::FS_0, FontWeight::SemiBold),
        t.color.text_dim,
    );
}

/// One pressable row of a list, named `label` for a screen reader.
fn list_row(ui: &mut Ui, label: &str) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// A row's words: `lead` in mono, then `note` dim from `column` on, each cut
/// with an ellipsis where its room ends. The lead's column takes at most
/// three fifths of the row, so a note always shows its first words.
fn paint_row(ui: &Ui, rect: egui::Rect, lead: &str, note: &str, column: f32) {
    let t = Tokens::get(ui.ctx());
    let painter = ui.painter().with_clip_rect(rect);
    let left = rect.left() + INSET;
    let column = column.min((rect.width() - 2.0 * INSET) * 0.6);
    let room = if note.is_empty() {
        rect.right() - INSET - left
    } else {
        column
    };
    let line = |text: &str, font: egui::FontId, color: egui::Color32, width: f32| {
        let mut job = egui::text::LayoutJob::single_section(
            text.to_owned(),
            egui::TextFormat::simple(font, color),
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
        painter.layout_job(job)
    };
    let lead = line(lead, mono(), t.color.text, room);
    painter.galley(
        egui::pos2(left, rect.center().y - lead.size().y / 2.0),
        lead,
        t.color.text,
    );
    if !note.is_empty() {
        let at = left + column + 16.0;
        let note = line(
            note,
            theme::sans(tokens::FS_0, FontWeight::Regular),
            t.color.text_dim,
            rect.right() - INSET - at,
        );
        painter.galley(
            egui::pos2(at, rect.center().y - note.size().y / 2.0),
            note,
            t.color.text_dim,
        );
    }
}
