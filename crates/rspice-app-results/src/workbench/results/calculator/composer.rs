//! The calculator's parts, which each home lays out its own way: the
//! expression line with its result beside it, the verbs, the function
//! catalogue and its search, a catalogued measurement's argument form, the
//! value per member of a family, and the history with the kept expressions.

use egui::Ui;
use rspice_ui_kit::arranged::Noted as _;

use crate::analysis::calculator::catalogue::{
    FUNCTIONS, FunctionGroup, FunctionSpec, MEASUREMENTS, MeasureGroup, MeasureSpec, split_call,
};
use crate::state::SimulationState;
use crate::ui::plot::{CursorPair, fmt_si_significant};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::session::calculator::{CalculatorPanel, FunctionForm, PlotInto};
use crate::workbench::documents::result_document::document_edit::measurement::output_check;
use rspice_results_ui::document_dialogs::measurement::{
    MeasurementDraft, MeasurementPreview, argument_rows,
};
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, TABLE_EDGE_INSET, fitted_width,
};
use rspice_ui_kit::widgets::{Button, FormRows, search_field};

/// A list row's height and its words' inset from the pane's edges.
const ROW: f32 = 24.0;
const INSET: f32 = 10.0;
/// The narrowest the expression field gets beside its result: a call and
/// its arguments in view while they are typed.
const MIN_FIELD: f32 = 280.0;

/// What a press asks of the home the calculator stands in: the parts that
/// reach beyond the panel.
#[derive(Default)]
pub(super) struct Asks {
    pub(super) plot: bool,
    /// Add the expression to the outputs of the open test.
    pub(super) add_to_outputs: bool,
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

/// The unit a member's value is read in: a timing or step-response
/// measurement reads along x, the rest in the signal's own unit, which the
/// table leaves to the expression.
fn result_unit(expression: &str, simulation: &SimulationState) -> &'static str {
    let along_x = split_call(expression).is_some_and(|(spec, _)| {
        matches!(
            spec.group,
            MeasureGroup::Timing | MeasureGroup::StepResponse
        )
    });
    let over_time = simulation
        .active_analysis()
        .is_some_and(|analysis| analysis.waveform_coordinate_unit() == Some("s"));
    if along_x && over_time { "s" } else { "" }
}

impl CalculatorPanel {
    /// The expression field's id, one for every home, so the caret and the
    /// text stay where they were when the calculator moves.
    pub(super) fn expression_id() -> egui::Id {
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
        let result = self.result_words(simulation);
        let (text, color, font) = match (&self.outcome, &result) {
            (Some(Err(error)), _) => (
                error.clone(),
                c.err,
                theme::sans(tokens::FS_1, FontWeight::Regular),
            ),
            (_, Some(words)) => (
                words.clone(),
                c.text,
                theme::mono(tokens::FS_1, FontWeight::Regular),
            ),
            _ => (
                String::new(),
                c.text,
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
                .desired_width(width - result_width - 8.0)
                .show(ui);
            let response = output.response.response;
            if response.changed() {
                self.history_at = None;
                self.error_at = None;
            }
            self.handle_history_keys(ui, &response);
            if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                self.evaluate(simulation, cursors);
            }
            // A syntax error is marked under the character it stands at.
            if let Some(at) = self.error_at {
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

    /// The result in words: one value, or a family's spread.
    fn result_words(&self, simulation: &SimulationState) -> Option<String> {
        let digits = self.digits();
        if let Some(members) = &self.members {
            let unit = result_unit(&self.expression, simulation);
            let values: Vec<f64> = members
                .rows
                .iter()
                .filter_map(|(_, value)| value.as_ref().ok().copied())
                .collect();
            let low = values.iter().copied().fold(f64::INFINITY, f64::min);
            let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            return Some(format!(
                "{} {} \u{b7} {} to {}",
                members.rows.len(),
                members.noun,
                fmt_si_significant(low, unit, digits),
                fmt_si_significant(high, unit, digits)
            ));
        }
        match &self.outcome {
            Some(Ok(result)) => Some(result.readout.clone()),
            _ => None,
        }
    }

    /// The run the expression is read against, in plain words.
    pub(super) fn against(&self, simulation: &SimulationState) -> String {
        let Some(run) = simulation.active_run() else {
            return "Run a simulation to evaluate against its signals".to_owned();
        };
        let analysis = simulation
            .active_analysis()
            .map_or_else(String::new, |analysis| {
                format!(" \u{b7} {}", analysis.label)
            });
        let family = self.members.as_ref().map_or_else(String::new, |members| {
            format!(", once per {}", members.noun.trim_end_matches('s'))
        });
        format!("Evaluates against run {}{analysis}{family}", run.id)
    }

    /// The verbs, laid right to left from the right end of the row. `test`
    /// is the open test an expression is added to as an output, if any;
    /// `plot_refusal` why nothing can be plotted now, if so.
    pub(super) fn verbs(
        &mut self,
        ui: &mut Ui,
        simulation: &SimulationState,
        cursors: CursorPair,
        test: Option<&str>,
        plot_refusal: Option<String>,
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
                    for into in PlotInto::ALL {
                        if ui.radio(self.plot_into == into, into.label()).clicked() {
                            self.plot_into = into;
                            asks.plot = true;
                            ui.close();
                        }
                    }
                });
            if Button::new("Evaluate")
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
                Some(_) => output_check(self.expression.trim()).err(),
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
            let kept = self
                .kept
                .iter()
                .any(|(_, expression)| expression == self.expression.trim());
            if Button::new("Keep")
                .compact()
                .enabled(!empty && !kept)
                .show(ui)
                .on_hover_text("Keeps the expression under a name")
                .clicked()
            {
                let name = format!("E{}", self.kept.len() + 1);
                self.kept.push((name, self.expression.trim().to_owned()));
            }
            if Button::new("Clear")
                .compact()
                .enabled(!empty || self.outcome.is_some())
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
                    let value = match &self.outcome {
                        Some(Ok(result)) => result.exact_text(),
                        _ => None,
                    };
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
        self.form = Some(FunctionForm { spec, arguments });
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
        let preview = preview(simulation);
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
            self.expression = call;
            self.error_at = None;
            self.form = None;
        } else if close {
            self.form = None;
        }
        true
    }

    /// The value on every member of the family, in a table, the family's
    /// spread in one line over it. Returns whether there was one.
    pub(super) fn member_table(&mut self, ui: &mut Ui, simulation: &SimulationState) -> bool {
        let digits = self.digits();
        let Some(members) = &self.members else {
            return false;
        };
        let t = Tokens::get(ui.ctx());
        let unit = result_unit(&self.expression, simulation);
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
        true
    }

    /// The expressions evaluated, the latest first, then the kept ones with
    /// their names, in one table. A press puts one back in the field.
    pub(super) fn history_list(&mut self, ui: &mut Ui, height: f32) {
        let mut lines: Vec<(String, String)> = self
            .history
            .iter()
            .map(|expression| (expression.clone(), String::new()))
            .collect();
        lines.extend(
            self.kept
                .iter()
                .map(|(name, expression)| (expression.clone(), name.clone())),
        );
        let rows: Vec<Vec<Cell>> = lines
            .iter()
            .map(|(expression, name)| {
                vec![
                    Cell::code(expression.clone()),
                    if name.is_empty() {
                        Cell::empty()
                    } else {
                        Cell::text(name.clone())
                    },
                ]
            })
            .collect();
        let kept = fitted_width(ui, "Kept as", rows.iter().map(|row| &row[1])) + TABLE_EDGE_INSET
            - CELL_PAD;
        let columns = [
            Column::name("Expression", 160.0),
            Column::words("Kept as", kept),
        ];
        let response = DataTable::new("rspice.calculator.history", &columns, rows.len())
            .max_height(height)
            .show(ui, |index| rows[index].clone());
        if let Some(index) = response.clicked.or(response.activate)
            && let Some((expression, _)) = lines.get(index)
        {
            self.expression = expression.clone();
            self.error_at = None;
        }
    }

    /// The run's signals, filtered as typed; a press puts the signal's name
    /// in at the caret.
    pub(super) fn signals(&mut self, ui: &mut Ui, simulation: &SimulationState) {
        let mut insert = None;
        self.signals_pane(ui, simulation, &mut insert);
        if let Some((name, _)) = insert {
            self.insert_call(ui.ctx(), "", &name);
        }
    }

    /// Put `name`'s call in at the caret: around the selection when there is
    /// one, else its empty template with the caret inside it.
    fn insert_call(&mut self, ctx: &egui::Context, name: &str, template: &str) {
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
        let selected = self.expression[start..end].to_owned();
        let (text, caret) = if selected.is_empty() || name.is_empty() {
            let inside = template.find('(').map_or(template.len(), |open| open + 1);
            (
                template.to_owned(),
                from + template[..inside].chars().count(),
            )
        } else {
            let text = format!("{name}({selected})");
            let caret = from + text.chars().count();
            (text, caret)
        };
        self.expression.replace_range(start..end, &text);
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(caret),
            )));
        state.store(ctx, id);
        ctx.memory_mut(|memory| memory.request_focus(id));
        self.outcome = None;
        self.error_at = None;
    }
}

/// What the argument form reads the active result against: its signals and
/// their units, and its x-axis unit.
fn preview(simulation: &SimulationState) -> MeasurementPreview {
    let analysis = simulation.active_analysis();
    let signals: Vec<String> = analysis.map_or_else(Vec::new, |analysis| {
        analysis
            .waveforms
            .iter()
            .map(|waveform| waveform.name.clone())
            .collect()
    });
    let signal_units = analysis.map_or_else(Vec::new, |analysis| {
        let default = crate::workbench::documents::result_document::analysis_default_unit(
            analysis.analysis_type,
        );
        analysis
            .waveforms
            .iter()
            .map(|waveform| {
                crate::workbench::documents::result_document::browser_signal_unit(
                    &waveform.name,
                    waveform.unit.as_deref(),
                    default,
                )
                .to_owned()
            })
            .collect()
    });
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
