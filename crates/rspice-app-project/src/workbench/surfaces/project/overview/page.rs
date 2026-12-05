//! The Overview's page: a band of facts over the latest run's outputs.
//!
//! The band stands under the tab strip in two equal halves: the design's
//! facts in the first, the plan's and its runs' in the second. Both halves
//! set their labels on one label column, so every value starts on one of
//! two edges whatever the project's state, and every fact is one row at the
//! panel's row height. A value's parts are joined by faint dots; a linked
//! value is underlined only under the pointer or the keyboard. One rule
//! closes the band across the page.
//!
//! The outputs table fills the rest of the page, its head row its title and
//! the verdicts counted in its first head where the page has room. Each
//! column of figures is as wide as its widest figure and reads from the
//! right; each column of words is as wide as its widest words; what the
//! columns leave stays after the last one, where the head's band and the
//! row rules run on to the page's edge. Before any run the kit's empty
//! state stands in the table's place and offers the plan's Run; after a run
//! that measured nothing it says where outputs are added and offers Verify.
//!
//! A linked value takes its action on a click or Enter; a row takes its
//! action on Enter or a double-click, and its context menu offers the same
//! action with the same enablement.

use egui::{Align, Layout, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};

use crate::ui::panels::{
    FACT_MARK_ROOM, PANEL_INSET, PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, WorkbenchIcon, elide_text,
    empty_state_with_actions, fact_label_width, paint_problem_mark, property_row_height,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::Button;
use crate::ui::widgets::table::{
    Cell, Column, DataTable, TABLE_EDGE_INSET, TableResponse, TableState, Tone as Ink,
    fitted_standard_width,
};

use super::snapshot::{Action, Outputs, OverviewSnapshot, SpecificationLine, SummaryFact};
use super::{OverviewIntent, Tone};

/// Room above and below the band's rows, so they sit clear of the rules.
const BAND_PAD: f32 = 4.0;
/// The facts the band sets in its second half: the plan, or the deck a
/// deck-driven project runs, and its runs. Every other fact is the
/// design's, in the first half.
const RUN_FACTS: [&str; 4] = ["Plan", "Runs", "Latest run", "Analyses"];
/// The gap between the band's label column and its values, as the kit's
/// fact rows keep it.
const LABEL_GAP: f32 = 8.0;
/// What stands between one fact's parts.
const PART_JOIN: &str = " \u{b7} ";

/// The page, and what the reader asked of it.
pub(super) fn page(
    ui: &mut Ui,
    snapshot: &OverviewSnapshot,
    table: &mut TableState,
) -> Option<OverviewIntent> {
    let page = ui.available_rect_before_wrap();
    let mut asked = Asked::default();
    let band = band(ui, page, &snapshot.facts, &mut asked);
    let body = Rect::from_min_max(pos2(page.left(), band.bottom()), page.max);
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt("workbench.project.overview.outputs")
            .max_rect(body)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(body.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing = Vec2::ZERO;
    if let Some(text) = &snapshot.note {
        note(&mut child, text);
    }
    match &snapshot.outputs {
        Outputs::Judged { spread, rows } => {
            let tally = snapshot.outputs.tally().unwrap_or_default();
            judged(&mut child, *spread, rows, &tally, table, &mut asked);
        }
        Outputs::Measured(rows) => {
            let cells = rows
                .iter()
                .map(|line| [Cell::text(&line.output), Cell::number(&line.value)])
                .collect::<Vec<_>>();
            let fitted = |index: usize, head: &str| {
                fitted_standard_width(&child, head, cells.iter().map(|row| &row[index]))
            };
            let columns = [
                Column::name("Output", fitted(0, "Output")).unsortable(),
                Column::number("Value", fitted(1, "Value")).unsortable(),
            ];
            let height = child.available_height().max(1.0);
            let response = DataTable::new(TABLE, &columns, rows.len())
                .state(table)
                .standard_rows()
                .row_height(property_row_height(&child))
                .max_height(height)
                .show(&mut child, |row| cells[row].to_vec());
            asked.rows(&response, |row| {
                rows.get(row).map(|line| line.action.clone())
            });
        }
        Outputs::NoRun(does, run) => empty(
            &mut child,
            (WorkbenchIcon::Run, "No runs yet"),
            does,
            run,
            &mut asked,
        ),
        Outputs::Unmeasured(verify) => empty(
            &mut child,
            (WorkbenchIcon::Verify, "Nothing measured"),
            "The latest run measured nothing. Outputs are added on Verify's Specifications page.",
            verify,
            &mut asked,
        ),
    }
    ui.allocate_rect(page, Sense::hover());
    let from_menu = row_menu(ui, asked.menu.take());
    asked.intent.or(from_menu)
}

const TABLE: &str = "workbench.project.overview.outputs";

/// The band of `facts` across the top of `page`, in its two halves, closed
/// by its rule; the rect it stands in.
fn band(ui: &mut Ui, page: Rect, facts: &[SummaryFact], asked: &mut Asked) -> Rect {
    let (run, design): (Vec<&SummaryFact>, Vec<&SummaryFact>) = facts
        .iter()
        .partition(|fact| RUN_FACTS.contains(&fact.label));
    let row = property_row_height(ui);
    let rows = design.len().max(run.len()).max(1);
    let band = Rect::from_min_size(
        page.min,
        vec2(page.width(), rows as f32 * row + 2.0 * BAND_PAD),
    );
    // One label column for both halves, with room for a mark, so a marked
    // value starts where a plain one does.
    let label_width = fact_label_width(ui, facts.iter().map(|fact| fact.label)) + FACT_MARK_ROOM;
    let middle = (page.left() + page.width() / 2.0).round();
    for (half, left, right) in [
        (&design, page.left(), middle),
        (&run, middle, page.right()),
    ] {
        for (line, fact) in half.iter().enumerate() {
            let top = band.top() + BAND_PAD + line as f32 * row;
            let rect = Rect::from_min_max(pos2(left, top), pos2(right, top + row));
            if band_fact(ui, rect, label_width, fact)
                && let Some(link) = &fact.link
            {
                asked.take(link);
            }
        }
    }
    let t = Tokens::get(ui.ctx());
    ui.painter().hline(
        page.x_range(),
        band.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    band
}

/// One fact in `rect`: its label on the label column `label_width` wide,
/// its mark hung in front of its value, and its value, its parts joined by
/// faint dots and the whole of it faint when it has nothing to state yet.
/// Whether its linked value was followed, by a click or by Enter on it.
fn band_fact(ui: &mut Ui, rect: Rect, label_width: f32, fact: &SummaryFact) -> bool {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let left = rect.left() + PANEL_INSET;
    let label = elide_text(ui, fact.label, &font, label_width);
    painter.text(
        pos2(left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font.clone(),
        t.color.text_dim,
    );
    let value_left = left + label_width + LABEL_GAP;
    if let Some(problem) = fact.tone.problem() {
        paint_problem_mark(
            &painter,
            Rect::from_center_size(
                pos2(
                    value_left - PROBLEM_MARK_GAP - PROBLEM_MARK_SIDE * 0.5,
                    rect.center().y,
                ),
                Vec2::splat(PROBLEM_MARK_SIDE),
            ),
            problem,
        );
    }
    let ink = if fact.absent {
        t.color.text_faint
    } else {
        t.color.text
    };
    let mut job = egui::text::LayoutJob::default();
    for (index, part) in fact.value.split(PART_JOIN).enumerate() {
        if index > 0 {
            job.append(
                PART_JOIN,
                0.0,
                egui::TextFormat::simple(font.clone(), t.color.text_faint),
            );
        }
        job.append(part, 0.0, egui::TextFormat::simple(font.clone(), ink));
    }
    job.wrap = egui::text::TextWrapping {
        max_width: (rect.right() - PANEL_INSET - value_left).max(0.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
    };
    let galley = painter.layout_job(job);
    let cut = galley.elided;
    let at = pos2(value_left, rect.center().y - galley.size().y * 0.5);
    let words = Rect::from_min_size(at, galley.size());
    painter.galley(at, galley, t.color.text);

    let id = ui.id().with(("workbench.project.overview.fact", fact.label));
    let response = ui.interact(rect, id, Sense::hover());
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(fact.label);
        node.set_value(fact.value.as_str());
        if let Some(problem) = fact.tone.problem() {
            // The mark is the row's only statement of severity, and a
            // screen reader cannot see it.
            node.set_description(problem.announcement());
        }
    });
    if cut {
        response.on_hover_text(format!("{}: {}", fact.label, fact.value));
    }
    let Some(link) = fact.link.as_ref().filter(|link| link.enabled) else {
        return false;
    };
    let link = ui
        .interact(words.intersect(rect), id.with("link"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(link.label);
    link.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Link, ui.is_enabled(), &fact.value)
    });
    if link.hovered() || link.has_focus() {
        painter.hline(
            words.x_range(),
            words.bottom() - 0.5,
            Stroke::new(1.0, t.color.text),
        );
    }
    theme::paint_focus_ring(ui, &link, link.rect);
    link.clicked()
}

/// Verify's verdicts, one row a specification: a swept run's spread, its
/// least and greatest values and where the worst was, headed by `spread`;
/// else a run's one value. `tally` counts the verdicts in the first head
/// where the page has room for it.
fn judged(
    ui: &mut Ui,
    spread: Option<&str>,
    rows: &[SpecificationLine],
    tally: &str,
    table: &mut TableState,
    asked: &mut Asked,
) {
    let number = |text: &Option<String>| text.as_ref().map_or_else(Cell::absent, Cell::number);
    let cells = rows
        .iter()
        .map(|line| {
            let output = Cell::text(&line.output);
            let output = match &line.measurement {
                Some(measurement) => output.hint(format!("Measurement {measurement}")),
                None => output,
            };
            let verdict = line.verdict.map_or_else(Cell::absent, |(word, tone)| {
                let cell = Cell::text(word);
                match tone {
                    Tone::Error => cell.toned(Ink::Error),
                    Tone::Warn => cell.toned(Ink::Caution),
                    Tone::Neutral => cell,
                }
            });
            match spread {
                Some(_) => vec![
                    output,
                    number(&line.limit),
                    number(&line.min),
                    number(&line.max),
                    line.worst_at.as_ref().map_or_else(Cell::absent, Cell::text),
                    number(&line.margin),
                    verdict,
                ],
                None => vec![
                    output,
                    number(&line.value),
                    number(&line.limit),
                    number(&line.margin),
                    verdict,
                ],
            }
        })
        .collect::<Vec<_>>();
    // Each head, and whether its column holds figures.
    let heads = match spread {
        Some(worst) => vec![
            ("Output", false),
            ("Spec", true),
            ("Min", true),
            ("Max", true),
            (worst, false),
            ("Margin", true),
            ("Verdict", false),
        ],
        None => vec![
            ("Output", false),
            ("Value", true),
            ("Spec", true),
            ("Margin", true),
            ("Verdict", false),
        ],
    };
    let fitted = |index: usize, head: &str| {
        fitted_standard_width(ui, head, cells.iter().map(|row| &row[index]))
    };
    let widths = heads
        .iter()
        .enumerate()
        .map(|(index, (head, _))| fitted(index, head))
        .collect::<Vec<_>>();
    let counted = Column::name("Output", 0.0).note(tally);
    let counted_width = fitted(0, &counted.head_words());
    let fits = widths.iter().sum::<f32>() - widths[0] + counted_width
        <= ui.available_width() - 2.0 * PANEL_INSET;
    let columns = heads
        .iter()
        .zip(widths)
        .enumerate()
        .map(|(index, ((head, figures), width))| {
            let column = if index == 0 && fits {
                Column::name(*head, counted_width).note(tally)
            } else if *figures {
                Column::number(*head, width)
            } else {
                Column::name(*head, width)
            };
            column.unsortable()
        })
        .collect::<Vec<_>>();
    let response = DataTable::new(TABLE, &columns, rows.len())
        .state(table)
        .standard_rows()
        .row_height(property_row_height(ui))
        .max_height(ui.available_height().max(1.0))
        .show(ui, |row| cells[row].clone());
    asked.rows(&response, |row| {
        rows.get(row).map(|line| line.action.clone())
    });
}

/// What the reader asked of the page this frame: an action to take now,
/// and a row whose menu to open.
#[derive(Default)]
struct Asked {
    intent: Option<OverviewIntent>,
    menu: Option<(Action, egui::Pos2)>,
}

impl Asked {
    /// Take `action` when it can be taken.
    fn take(&mut self, action: &Action) {
        if action.enabled && self.intent.is_none() {
            self.intent = Some(action.intent.clone());
        }
    }

    /// What a table's rows asked: a row's action by Enter or a
    /// double-click, or its menu.
    fn rows(&mut self, response: &TableResponse, action_of: impl Fn(usize) -> Option<Action>) {
        if let Some(action) = response.activate.and_then(&action_of) {
            self.take(&action);
        }
        if let Some(request) = response.context_menu
            && let Some(action) = action_of(request.cell.row)
        {
            self.menu = Some((action, request.position));
        }
    }
}

/// The kit's empty state in the table's place: `title` under `icon`, what
/// fills the table, and `action`'s button, faint with its reason while it
/// cannot be taken.
fn empty(
    ui: &mut Ui,
    (icon, title): (WorkbenchIcon, &str),
    description: &str,
    action: &Action,
    asked: &mut Asked,
) {
    let mut pressed = false;
    empty_state_with_actions(ui, icon, title, description, |ui| {
        let response = Button::new(action.label).enabled(action.enabled).show(ui);
        let response = match action.disabled_reason.filter(|_| !action.enabled) {
            Some(reason) => response.on_disabled_hover_text(reason),
            None => response,
        };
        pressed |= response.clicked();
    });
    if pressed {
        asked.take(action);
    }
}

/// A neutral note over the table: what the reader has to know before
/// reading the verdicts.
fn note(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width().max(1.0);
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, property_row_height(ui)), Sense::hover());
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let words = elide_text(ui, text, &font, (width - 2.0 * TABLE_EDGE_INSET).max(0.0));
    ui.painter().text(
        pos2(rect.left() + TABLE_EDGE_INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        words,
        font,
        t.color.text_dim,
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
    response.on_hover_text(text);
}

/// The row menu's popup.
fn menu_id(ui: &Ui) -> egui::Id {
    ui.id().with("workbench.project.overview.row menu")
}

/// A row's context menu, opened where the reader asked for it and kept
/// open until its item is taken or the reader clicks elsewhere: the row's
/// one action, shown disabled with its reason while it cannot be taken.
/// The action taken from it.
fn row_menu(ui: &Ui, request: Option<(Action, egui::Pos2)>) -> Option<OverviewIntent> {
    let id = menu_id(ui);
    let at = id.with("at");
    let opened = request.is_some();
    if let Some(request) = request {
        ui.ctx().data_mut(|data| data.insert_temp(at, request));
    }
    let (action, position) = ui
        .ctx()
        .data(|data| data.get_temp::<(Action, egui::Pos2)>(at))?;
    if !opened && !egui::Popup::is_id_open(ui.ctx(), id) {
        return None;
    }
    let mut taken = None;
    crate::ui::widgets::menu_popup_at(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        egui::LayerId::new(egui::Order::Foreground, id),
    )
    .layout(Layout::top_down_justified(Align::Min))
    .open_memory(opened.then_some(egui::SetOpenCommand::Bool(true)))
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        ui.set_min_width(160.0);
        let item = ui.add_enabled(action.enabled, egui::Button::new(action.label));
        let item = match action.disabled_reason.filter(|_| !action.enabled) {
            Some(reason) => item.on_disabled_hover_text(reason),
            None => item,
        };
        if item.clicked() {
            taken = Some(action.intent.clone());
            ui.close();
        }
    });
    taken
}
