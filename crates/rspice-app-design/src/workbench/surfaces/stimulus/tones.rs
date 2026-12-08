//! A multi-tone sine's added tones: a table of amplitude, frequency and phase,
//! one row per tone, under the base sine's fields.
//!
//! The card is `SIN(VO VA FREQ TD THETA PHASE) TONE(VA FREQ PHASE) ...`; the
//! base sine is the first tone and its fields stay in the grid above, so the
//! table holds the tones the card adds. Like the PWL table it is a view of the
//! authored text, edited word by word: a frequency typed as `2Meg` stays
//! `2Meg`. Each cell is a field of its own, `tones.<slot>`, three slots to a
//! tone.

use egui::{Rect, Ui, UiBuilder};

use crate::state::property_types::tone_frequency_refused;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::{TONES_FIELD, read_field, tone_slot};

use super::super::super::design_system::{WorkbenchIcon, icon_button, labeled_icon_button_sized};
use super::program::{NOTE_INSET, left_field, paint_problem, problem_text_height, quantity_unit};
use super::{Severity, Stage, StageAction};

/// Height of one editable row, and of the toolbar above the table.
const ROW_HEIGHT: f32 = 24.0;
/// Height of the column heads.
const HEADER_HEIGHT: f32 = 20.0;
/// How many tones the table shows before it scrolls.
const VISIBLE_ROWS: usize = 6;
/// Air above the table and under it.
const TABLE_GAP: f32 = 6.0;
/// Inset of the table from its column, matching a property row's label.
const INSET: f32 = 10.0;
const INDEX_WIDTH: f32 = 26.0;
const REMOVE_WIDTH: f32 = 24.0;
const CELL_GAP: f32 = 6.0;
/// Air between the table and a problem stated under it.
const PROBLEM_GAP: f32 = 2.0;
/// What a new tone starts as: half the base amplitude is not knowable here,
/// so a small tone at a frequency the reader will change, in phase.
const NEW_TONE: [&str; 3] = ["0.5", "2Meg", "0"];

/// The added tones table.
pub(super) fn tones_editor(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let words = words(stage);
    let rows = row_count(&words);
    ui.add_space(TABLE_GAP);
    let mut trailing = Vec::new();
    super::split_row(
        ui,
        ROW_HEIGHT,
        86.0,
        |ui| {
            ui.add_space(INSET);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        messages.format(MessageId::StimulusTones, &[("count", &rows.to_string())]),
                    )
                    .font(theme::sans(tokens::FS_0, FontWeight::Medium))
                    .color(Tokens::get(ui.ctx()).color.text_dim),
                )
                .truncate(),
            );
        },
        |ui| {
            if stage.read_only {
                return;
            }
            ui.add_space(INSET);
            if labeled_icon_button_sized(
                ui,
                WorkbenchIcon::Add,
                &messages.text(MessageId::StimulusToneAdd),
                false,
                72.0,
                22.0,
            )
            .clicked()
            {
                let mut next = padded(&words, rows);
                next.extend(NEW_TONE.iter().map(|word| (*word).to_owned()));
                trailing.push(commit_tones(&next));
            }
        },
    );
    if rows > 0 {
        table_header(ui, cx, stage);
        egui::ScrollArea::vertical()
            .id_salt("workbench.stimulus.tones")
            .auto_shrink([false, false])
            .max_height(rows.min(VISIBLE_ROWS) as f32 * ROW_HEIGHT)
            // A scroll area is otherwise at least 64 points tall, which is
            // two and a half rows: one or two tones would sit over a gap the
            // band's height does not count.
            .min_scrolled_height(0.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for index in 0..rows {
                    tone_row(ui, cx, stage, &words, index, &mut trailing, actions);
                }
            });
    }
    if let Some((severity, text)) = problem(stage) {
        let width = ui.available_width();
        let height = problem_text_height(ui, &text, width - INSET);
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(width, PROBLEM_GAP + height),
            egui::Sense::hover(),
        );
        paint_problem(
            ui,
            severity,
            &text,
            Rect::from_min_max(
                egui::pos2(rect.left() + INSET - NOTE_INSET, rect.top() + PROBLEM_GAP),
                rect.max,
            ),
        );
    }
    ui.add_space(TABLE_GAP);
    // Add and Remove rewrite the table, so they go after every cell: a cell
    // left by the same press is committed into the table it was typed into,
    // not into whichever tone holds its slot once the rows have moved.
    actions.append(&mut trailing);
}

/// What [`tones_editor`] will take in a column `width` wide.
pub(super) fn tones_height(ui: &Ui, stage: &Stage, width: f32) -> f32 {
    let rows = row_count(&words(stage));
    let table = if rows == 0 {
        0.0
    } else {
        HEADER_HEIGHT + rows.min(VISIBLE_ROWS) as f32 * ROW_HEIGHT
    };
    let problem = problem(stage).map_or(0.0, |(_, text)| {
        PROBLEM_GAP + problem_text_height(ui, &text, width - INSET)
    });
    TABLE_GAP + ROW_HEIGHT + table + problem + TABLE_GAP
}

/// The words of the authored tones, as the card lists them.
fn words(stage: &Stage) -> Vec<String> {
    read_field(&stage.working, TONES_FIELD)
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// How many tones the words state, a last one short of its phase included.
fn row_count(words: &[String]) -> usize {
    words.len().div_ceil(3)
}

/// The words with the last tone filled out to three, so a row added or
/// removed after it keeps every word in its own tone.
fn padded(words: &[String], rows: usize) -> Vec<String> {
    let mut padded = words.to_vec();
    padded.resize(rows * 3, "0".to_owned());
    padded
}

fn commit_tones(words: &[String]) -> StageAction {
    StageAction::CommitField {
        field: TONES_FIELD.to_owned(),
        value: words.join(" "),
    }
}

/// What the tones, or one cell of them, have to say that is not a plain
/// note: a refusal or a warning, stated under the table.
fn problem(stage: &Stage) -> Option<(Severity, String)> {
    stage
        .findings
        .iter()
        .filter(|finding| {
            finding
                .field
                .as_deref()
                .is_some_and(|field| field == TONES_FIELD || tone_slot(field).is_some())
        })
        .filter(|finding| finding.severity != Severity::Note)
        .max_by_key(|finding| finding.blocking())
        .map(|finding| (finding.severity, finding.message.clone()))
}

/// Where the columns of the table sit inside one row.
struct ToneColumns {
    index: Rect,
    cells: [Rect; 3],
    remove: Rect,
}

impl ToneColumns {
    fn of(row: Rect) -> Self {
        let left = row.left() + INSET;
        let right = row.right() - INSET;
        let cell = ((right - left - INDEX_WIDTH - REMOVE_WIDTH - 4.0 * CELL_GAP) / 3.0).max(40.0);
        let span = |from: f32, width: f32| {
            Rect::from_min_max(
                egui::pos2(from, row.top() + 1.0),
                egui::pos2(from + width, row.bottom() - 1.0),
            )
        };
        let index = span(left, INDEX_WIDTH);
        let amplitude = span(index.right() + CELL_GAP, cell);
        let frequency = span(amplitude.right() + CELL_GAP, cell);
        let phase = span(frequency.right() + CELL_GAP, cell);
        let remove = span(phase.right() + CELL_GAP, REMOVE_WIDTH);
        Self {
            index,
            cells: [amplitude, frequency, phase],
            remove,
        }
    }
}

/// The column heads, each with its unit.
fn table_header(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, stage: &Stage) {
    let palette = Tokens::get(ui.ctx()).color;
    let font = theme::sans(tokens::FS_MICRO, FontWeight::Medium);
    let (row, response) = ui.allocate_exact_size(
        egui::Vec2::new(ui.available_width(), HEADER_HEIGHT),
        egui::Sense::hover(),
    );
    let heads = heads(cx, stage);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), heads.join(", "))
    });
    let columns = ToneColumns::of(row);
    ui.painter().text(
        egui::pos2(columns.index.right(), row.center().y),
        egui::Align2::RIGHT_CENTER,
        "#",
        font.clone(),
        palette.text_faint,
    );
    for (rect, head) in columns.cells.iter().zip(heads) {
        ui.painter().with_clip_rect(*rect).text(
            // Over the text inside the cell, not over the cell's frame.
            egui::pos2(rect.left() + 6.0, row.center().y),
            egui::Align2::LEFT_CENTER,
            head,
            font.clone(),
            palette.text_faint,
        );
    }
    ui.painter().hline(
        (row.left() + INSET)..=(row.right() - INSET),
        row.bottom() - 0.5,
        egui::Stroke::new(1.0, palette.border),
    );
}

/// The three column heads, with their units.
fn heads(cx: &Cx<'_, DesignFeature>, stage: &Stage) -> [String; 3] {
    let messages = cx.wb.messages();
    let unit = quantity_unit(stage.working.kind());
    [
        format!(
            "{} ({unit})",
            messages.text(MessageId::StimulusToneAmplitude)
        ),
        format!("{} (Hz)", messages.text(MessageId::StimulusToneFrequency)),
        format!("{} (deg)", messages.text(MessageId::StimulusTonePhase)),
    ]
}

/// One tone: its number, its three cells and the press that removes it.
fn tone_row(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    words: &[String],
    index: usize,
    trailing: &mut Vec<StageAction>,
    actions: &mut Vec<StageAction>,
) {
    let palette = Tokens::get(ui.ctx()).color;
    let messages = cx.wb.messages();
    let (row, response) = ui.allocate_exact_size(
        egui::Vec2::new(ui.available_width(), ROW_HEIGHT),
        egui::Sense::hover(),
    );
    let word = |column: usize, unit: &str| {
        let word = words.get(index * 3 + column).map_or("", String::as_str);
        format!("{word} {unit}").trim().to_owned()
    };
    let spoken = messages.format(
        MessageId::StimulusToneRow,
        &[
            ("index", &(index + 1).to_string()),
            ("amplitude", &word(0, quantity_unit(stage.working.kind()))),
            ("frequency", &word(1, "Hz")),
            ("phase", &word(2, "deg")),
        ],
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
    });
    let columns = ToneColumns::of(row);
    ui.painter().text(
        egui::pos2(columns.index.right(), row.center().y),
        egui::Align2::RIGHT_CENTER,
        (index + 1).to_string(),
        theme::mono(tokens::FS_0, FontWeight::Regular),
        palette.text_faint,
    );
    let heads = heads(cx, stage);
    for (column, cell) in columns.cells.into_iter().enumerate() {
        let label = messages.format(
            MessageId::StimulusToneCellOf,
            &[
                ("column", &heads[column]),
                ("index", &(index + 1).to_string()),
            ],
        );
        let slot = index * 3 + column;
        cell_edit(
            ui,
            cx,
            stage,
            (words.get(slot), slot),
            (cell, &label),
            actions,
        );
    }
    if stage.read_only {
        return;
    }
    let remove = ui
        .scope_builder(UiBuilder::new().max_rect(columns.remove), |ui| {
            icon_button(
                ui,
                WorkbenchIcon::Trash,
                &messages.format(
                    MessageId::StimulusToneRemove,
                    &[("index", &(index + 1).to_string())],
                ),
                false,
                columns.remove.size(),
            )
        })
        .inner;
    if remove.clicked() {
        let mut next = padded(words, row_count(words));
        next.drain(index * 3..index * 3 + 3);
        trailing.push(commit_tones(&next));
    }
}

/// One cell, editing the word at `slot`: a field of its own, `tones.<slot>`,
/// so what is typed into it is committed to its one word. A project open
/// read-only draws the word as the fact it is.
fn cell_edit(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    (word, slot): (Option<&String>, usize),
    (cell, label): (Rect, &str),
    actions: &mut Vec<StageAction>,
) {
    let field = format!("{TONES_FIELD}.{slot}");
    let word = word.map_or("", String::as_str);
    if stage.read_only {
        ui.painter().with_clip_rect(cell).text(
            egui::pos2(cell.left() + 6.0, cell.center().y),
            egui::Align2::LEFT_CENTER,
            word,
            theme::mono(tokens::FS_0, FontWeight::Regular),
            Tokens::get(ui.ctx()).color.text,
        );
        return;
    }
    let editing = stage.editing_field.as_deref() == Some(field.as_str());
    let mut text = if editing {
        cx.state
            .stimulus_editor
            .field_text(stage.held.id(), &field)
            .unwrap_or_default()
            .to_owned()
    } else {
        word.to_owned()
    };
    // A cell's own text the field refuses, or the frequency the card refuses:
    // missing from its tone, or not greater than 0. The tones' contract states
    // the second under the table; the outline says which cell it means.
    let refused = stage
        .field_findings(&field)
        .any(|finding| finding.blocking())
        || (slot % 3 == 1 && (word.is_empty() || tone_frequency_refused(word)));
    let response = ui.put(
        cell,
        egui::TextEdit::singleline(&mut text)
            .font(theme::mono(tokens::FS_0, FontWeight::Regular))
            .desired_width(cell.width())
            .margin(egui::Margin::symmetric(6, 3))
            .id_salt(("workbench.stimulus.tones.cell", slot)),
    );
    if refused {
        ui.painter().rect_stroke(
            cell,
            2.0,
            egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.err),
            egui::StrokeKind::Inside,
        );
    }
    crate::workbench::app_state::report_escape_owner(&response);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
    });
    if response.lost_focus() {
        actions.push(left_field(ui, &field, text));
    } else if response.changed() || response.gained_focus() {
        actions.push(StageAction::TypeField { field, value: text });
    }
}
