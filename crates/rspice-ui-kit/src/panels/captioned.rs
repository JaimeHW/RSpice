//! Property rows that say more about a value than the value itself: its unit
//! beside it, and what the parameter is when its label is hovered.
//!
//! The unit is painted in the sans face at the field's trailing edge, inside
//! its frame, so every field in a list keeps the same right edge whether or
//! not it has a unit, and so `Ω` — which the bundled mono face does not carry
//! — paints. The editable text stops short of it.

use egui::{Color32, Galley, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};
use std::sync::Arc;

use super::{elide_text, field_slot, row_label, row_slot};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};
use crate::widgets::{PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, paint_problem_mark};

/// What a property row says about its value beyond the value.
#[derive(Debug, Clone, Copy, Default)]
pub struct PropertyRowCaption<'a> {
    /// The unit the value is in, painted after it.
    pub unit: Option<&'a str>,
    /// What the property is, shown when the label is hovered and given to
    /// assistive technology as the field's description.
    pub description: Option<&'a str>,
}

/// Inset between a field's frame and its text, and between its unit and its
/// trailing edge.
const FIELD_INSET: f32 = 8.0;
/// Gap between a value and its unit.
const UNIT_GAP: f32 = 4.0;

/// Where a laid-out line's baseline sits below the top of the galley.
fn first_baseline(galley: &Galley) -> f32 {
    galley.rows.first().map_or(0.0, |placed| {
        placed.pos.y
            + placed
                .row
                .glyphs
                .first()
                .map_or(placed.row.size.y, |glyph| glyph.pos.y)
    })
}

/// The unit, set at the size of the value beside it so the two share a line
/// when both are centred on the row.
fn unit_galley(ui: &Ui, unit: Option<&str>, size: f32, color: Color32) -> Option<Arc<Galley>> {
    unit.filter(|unit| !unit.is_empty()).map(|unit| {
        ui.painter().layout_no_wrap(
            unit.to_owned(),
            theme::sans(size, FontWeight::Regular),
            color,
        )
    })
}

/// The label column of a row, with the description on hover.
fn caption_label(ui: &mut Ui, label_rect: Rect, label: &str, description: Option<&str>) {
    row_label(ui, label_rect, label);
    if let Some(description) = description.filter(|description| !description.is_empty()) {
        let _ = ui
            .interact(
                label_rect,
                ui.id().with(("property-row-caption", label)),
                Sense::hover(),
            )
            .on_hover_text(format!("{label} — {description}"));
    }
}

/// [`super::property_row_input_with_hint`] with the value's unit inside the
/// field's trailing edge and the parameter's description on its label.
pub fn property_row_input_captioned(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    invalid: bool,
    caption: PropertyRowCaption<'_>,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, None, Sense::hover());
    caption_label(ui, slot.label, label, caption.description);
    let value_rect = slot.field();
    let value_size = egui::TextStyle::Monospace.resolve(ui.style()).size;
    let unit = unit_galley(ui, caption.unit, value_size, t.color.text_faint);
    let unit_room = unit
        .as_ref()
        .map_or(0.0, |galley| galley.size().x + UNIT_GAP);
    let trailing = (FIELD_INSET + unit_room).min(f32::from(i8::MAX));
    let margin = super::hinted_field_margin(ui, value_rect, 0, super::hint_shows(value, hint));
    // Where a typed value's text sits, hint or not, so the unit holds still.
    let field_inset_y = super::field_margin(ui, value_rect, 0).top;
    let mut edit = super::hinted_edit(value, hint)
        .font(egui::TextStyle::Monospace)
        .margin(egui::Margin {
            left: FIELD_INSET as i8,
            right: trailing as i8,
            ..margin
        })
        .desired_width(value_rect.width())
        .text_color(t.color.text);
    if invalid {
        edit = edit.text_color(t.color.err);
    }
    let response = super::show_property_field(ui, value_rect, edit);
    slot.close(ui);
    if let Some(galley) = unit {
        // On the value's baseline. The field sets its text at its top inset,
        // not at its centre, and the two faces sit differently in their rows.
        let value_font = egui::TextStyle::Monospace.resolve(ui.style());
        let probe = ui
            .painter()
            .layout_no_wrap("0".to_owned(), value_font, t.color.text);
        let baseline = response.rect.top() + f32::from(field_inset_y) + first_baseline(&probe);
        ui.painter().with_clip_rect(value_rect).galley(
            Pos2::new(
                response.rect.right() - FIELD_INSET - galley.size().x,
                baseline - first_baseline(&galley),
            ),
            galley,
            t.color.text_faint,
        );
    }
    let description = caption
        .description
        .filter(|description| !description.is_empty());
    // A name read without the field's trailing unit would not say what the
    // number is in.
    let accessible_name = caption
        .unit
        .filter(|unit| !unit.is_empty())
        .map_or_else(|| label.to_owned(), |unit| format!("{label}, {unit}"));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(accessible_name);
        match (invalid, description) {
            (true, None) => {
                node.set_description("Editable engineering value with a validation error")
            }
            (_, Some(description)) => node.set_description(description),
            (false, None) => node.set_description("Editable engineering value"),
        }
        if invalid {
            node.set_invalid(egui::accesskit::Invalid::True);
        } else {
            node.clear_invalid();
        }
    });
    if invalid {
        ui.painter().rect_stroke(
            value_rect,
            t.radius,
            Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
    }
    response
}

/// A read-only property row whose value carries its unit and whose label
/// carries the parameter's description, painted on the editable rows' grid
/// with the schematic inspector's body-sized value.
pub fn property_row_captioned(
    ui: &mut Ui,
    label: &str,
    value: &str,
    caption: PropertyRowCaption<'_>,
) -> Response {
    let tone = Tokens::get(ui.ctx()).color.text;
    captioned_row(ui, label, value, caption, tone)
}

/// [`property_row_captioned`] for a value nobody set: `default`, the value
/// that applies, faint, as an editable row shows it in its empty field.
pub fn property_row_captioned_default(
    ui: &mut Ui,
    label: &str,
    default: &str,
    caption: PropertyRowCaption<'_>,
) -> Response {
    let tone = Tokens::get(ui.ctx()).color.text_faint;
    captioned_row(ui, label, default, caption, tone)
}

/// A read-only captioned row with its value in `tone`, on the text edge of
/// the fields beside it. An empty value states no unit.
fn captioned_row(
    ui: &mut Ui,
    label: &str,
    value: &str,
    caption: PropertyRowCaption<'_>,
    tone: egui::Color32,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, response) = row_slot(ui, None, Sense::hover());
    caption_label(ui, slot.label, label, caption.description);
    let value_rect = slot
        .value
        .with_min_x(slot.value.left() + tokens::FIELD_TEXT_INSET);
    let value_column = value_rect.width();
    let caption = PropertyRowCaption {
        unit: caption.unit.filter(|_| !value.is_empty()),
        ..caption
    };
    let unit = unit_galley(ui, caption.unit, tokens::FS_1, t.color.text_faint);
    let unit_room = unit
        .as_ref()
        .map_or(0.0, |galley| galley.size().x + UNIT_GAP);
    // The body-sized mono value of the schematic inspector's read-only rows.
    let font = theme::mono(tokens::FS_1, FontWeight::Regular);
    let shown = elide_text(ui, value, &font, (value_column - unit_room).max(1.0));
    let value_galley = ui.painter().layout_no_wrap(shown, font, tone);
    let value_width = value_galley.size().x;
    let value_top = value_rect.center().y - value_galley.size().y * 0.5;
    let baseline = value_top + first_baseline(&value_galley);
    ui.painter().with_clip_rect(value_rect).galley(
        Pos2::new(value_rect.left(), value_top),
        value_galley,
        tone,
    );
    if let Some(galley) = unit {
        ui.painter().with_clip_rect(value_rect).galley(
            Pos2::new(
                value_rect.left() + value_width + UNIT_GAP,
                baseline - first_baseline(&galley),
            ),
            galley,
            t.color.text_faint,
        );
    }
    let stated = caption
        .unit
        .filter(|unit| !unit.is_empty())
        .map_or_else(|| value.to_owned(), |unit| format!("{value} {unit}"));
    super::announce_row(ui, &response, label, &stated);
    if let Some(description) = caption.description {
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_description(description));
    }
    response
}

/// A property row for a value the reader is told to deal with: the value with
/// `note` after it, and one text action at the trailing edge. Returns whether
/// the action was pressed.
///
/// The value and the note are neutral; a `problem` paints its mark in front of
/// the value and is the only colour on the row.
pub fn property_row_flagged(
    ui: &mut Ui,
    label: &str,
    value: &str,
    note: &str,
    problem: Option<Problem>,
    action: &str,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, None, Sense::hover());
    caption_label(ui, slot.label, label, None);
    let value_column = slot.value.width();

    let action_font = theme::sans(tokens::FS_0, FontWeight::Medium);
    let action_galley = ui
        .painter()
        .layout_no_wrap(action.to_owned(), action_font, t.color.text);
    // The action is framed like the row's field would be: the field's height,
    // ending on the inset.
    let field = slot.field();
    let action_rect = Rect::from_min_max(
        Pos2::new(
            field.right() - action_galley.size().x - 2.0 * FIELD_INSET,
            field.top(),
        ),
        field.max,
    );
    let value_rect = Rect::from_min_max(
        Pos2::new(slot.value.left(), slot.rect.top()),
        Pos2::new(action_rect.left() - UNIT_GAP, slot.rect.bottom()),
    );
    let value_font = theme::mono(tokens::FS_1, FontWeight::Regular);
    let note_font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let note_galley = ui
        .painter()
        .layout_no_wrap(note.to_owned(), note_font, t.color.text_dim);
    let note_room = note_galley.size().x + UNIT_GAP;
    let mark_room = if problem.is_some() {
        PROBLEM_MARK_ADVANCE
    } else {
        0.0
    };
    let shown = elide_text(
        ui,
        value,
        &value_font,
        (value_column.min(value_rect.width()) - note_room - mark_room).max(1.0),
    );
    let value_galley = ui.painter().layout_no_wrap(shown, value_font, t.color.text);
    let value_width = value_galley.size().x;
    let value_top = value_rect.center().y - value_galley.size().y * 0.5;
    let baseline = value_top + first_baseline(&value_galley);
    let painter = ui.painter().with_clip_rect(value_rect);
    if let Some(problem) = problem {
        paint_problem_mark(
            &painter,
            Rect::from_center_size(
                Pos2::new(
                    value_rect.left() + PROBLEM_MARK_SIDE * 0.5,
                    value_rect.center().y,
                ),
                Vec2::splat(PROBLEM_MARK_SIDE),
            ),
            problem,
        );
    }
    let value_left = value_rect.left() + mark_room;
    painter.galley(Pos2::new(value_left, value_top), value_galley, t.color.text);
    painter.galley(
        Pos2::new(
            value_left + value_width + UNIT_GAP,
            baseline - first_baseline(&note_galley),
        ),
        note_galley,
        t.color.text_dim,
    );

    let response = ui.interact(
        action_rect,
        ui.id().with(("property-row-flagged", label)),
        Sense::click(),
    );
    let action_name = format!("{action} {label}");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, action_name.clone())
    });
    ui.painter().rect(
        action_rect,
        t.radius,
        if response.hovered() {
            t.color.bg_hover
        } else {
            t.color.bg_elevated
        },
        Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );
    let size = action_galley.size();
    ui.painter().galley(
        Pos2::new(
            action_rect.center().x - size.x * 0.5,
            action_rect.center().y - size.y * 0.5,
        ),
        action_galley,
        t.color.text,
    );
    theme::paint_focus_ring(ui, &response, action_rect);
    response.on_hover_text(action_name).clicked()
}

/// What a module parameter's row says after its field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterNote<'a> {
    /// Faint: the units, or the default a changed value replaces.
    Muted(&'a str),
    /// Why the field's text is no value a run reads: whole, on its own line
    /// under the field, in the error tone, with the field outlined.
    Refused(&'a str),
}

/// What hovering a module parameter's name shows: the name, its type and
/// range, what the module says it is, and its default.
#[derive(Debug, Clone, Copy, Default)]
pub struct ParameterCard<'a> {
    /// `real model parameter, (0:inf)`.
    pub kind: &'a str,
    /// The module's own description of the parameter.
    pub description: Option<&'a str>,
    /// `Default 5.`
    pub default: Option<&'a str>,
}

/// One module parameter as its row lays it out: the name, a short field,
/// the note after it, and a reset arrow at the row's end while the value
/// differs from the module's default.
#[derive(Debug, Clone, Copy)]
pub struct ParameterRow<'a> {
    /// The width of the name column, the same down the parameter rows.
    pub name_width: f32,
    /// What the empty field shows.
    pub hint: &'a str,
    /// Whether the text in the field is held back with a reason.
    pub invalid: bool,
    /// The value differs from the module's default: its text is drawn in the
    /// accent and the reset arrow is offered.
    pub changed: bool,
    /// The unit the value is in, which the field's spoken name carries as
    /// a captioned row's does.
    pub unit: Option<&'a str>,
    /// What a screen reader says of the field: the module's words and what
    /// its declaration states.
    pub spoken: Option<&'a str>,
    pub note: Option<ParameterNote<'a>>,
    pub card: ParameterCard<'a>,
}

/// What a module parameter's row was given: its field, and whether the
/// reset arrow was pressed.
#[derive(Debug)]
pub struct ParameterRowResponse {
    pub field: Response,
    pub reset: bool,
}

/// The width of a module parameter's field.
const PARAMETER_FIELD_WIDTH: f32 = 92.0;
/// The gap between the columns of a module parameter's row.
const PARAMETER_COLUMN_GAP: f32 = 6.0;
/// The square the reset arrow sits in.
const PARAMETER_RESET_SIDE: f32 = 18.0;

/// The name column a list of module parameters needs: its longest name, and
/// no narrower than the field it labels is short.
pub fn parameter_name_width(ui: &Ui, names: impl IntoIterator<Item = impl AsRef<str>>) -> f32 {
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    names
        .into_iter()
        .map(|name| {
            ui.painter()
                .layout_no_wrap(name.as_ref().to_owned(), font.clone(), Color32::WHITE)
                .size()
                .x
        })
        .fold(70.0_f32, f32::max)
        .ceil()
}

/// A module parameter's editable row: its name, with its card on hover; a
/// short field holding the value, in the accent while it differs from the
/// module's default; the faint note after it; and the reset arrow. Text no
/// run reads outlines the field in the error tone and says why whole, on a
/// line of its own under the field.
pub fn property_row_input_parameter(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    row: ParameterRow<'_>,
) -> ParameterRowResponse {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, None, Sense::hover());
    let left = slot.label.left();
    let right = slot.value.right();
    let name_rect = Rect::from_min_max(
        Pos2::new(left, slot.rect.top()),
        Pos2::new((left + row.name_width).min(right), slot.rect.bottom()),
    );
    parameter_name(ui, name_rect, label, row.card);
    let field_height = slot.field().height();
    let field_left = name_rect.right() + PARAMETER_COLUMN_GAP;
    let field_rect = Rect::from_center_size(
        Pos2::new(
            field_left + PARAMETER_FIELD_WIDTH * 0.5,
            slot.rect.center().y,
        ),
        Vec2::new(PARAMETER_FIELD_WIDTH, field_height),
    );
    let refused = matches!(row.note, Some(ParameterNote::Refused(_)));
    let margin = super::hinted_field_margin(ui, field_rect, 0, super::hint_shows(value, row.hint));
    // A value held back keeps its ink: the outline and the note say why.
    let ink = if row.changed && !row.invalid && !refused {
        t.color.accent
    } else {
        t.color.text
    };
    let edit = super::hinted_edit(value, row.hint)
        .font(egui::TextStyle::Monospace)
        .margin(egui::Margin {
            left: FIELD_INSET as i8,
            right: FIELD_INSET as i8,
            ..margin
        })
        .desired_width(field_rect.width())
        .text_color(ink);
    let field = super::show_property_field(ui, field_rect, edit);
    if row.invalid || refused {
        ui.painter().rect_stroke(
            field_rect,
            t.radius,
            Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
    }
    let reset_rect = Rect::from_center_size(
        Pos2::new(right - PARAMETER_RESET_SIDE * 0.5, slot.rect.center().y),
        Vec2::splat(PARAMETER_RESET_SIDE),
    );
    // With no reset arrow, the note runs on into its column.
    let note_right = if row.changed {
        reset_rect.left() - PARAMETER_COLUMN_GAP
    } else {
        right
    };
    let note_rect = Rect::from_min_max(
        Pos2::new(field_rect.right() + PARAMETER_COLUMN_GAP, slot.rect.top()),
        Pos2::new(note_right, slot.rect.bottom()),
    );
    if let Some(ParameterNote::Muted(text)) = row.note {
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let shown = elide_text(ui, text, &font, note_rect.width().max(1.0));
        ui.painter().with_clip_rect(note_rect).text(
            Pos2::new(note_rect.left(), note_rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            font,
            t.color.text_faint,
        );
    }
    let mut reset = false;
    if row.changed {
        let response = ui.interact(
            reset_rect,
            ui.id().with(("parameter-reset", label)),
            Sense::click(),
        );
        let name = format!("Reset {label} to its default");
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name.clone())
        });
        if response.hovered() {
            ui.painter()
                .rect_filled(reset_rect, t.radius, t.color.bg_hover);
        }
        super::WorkbenchIcon::Undo.paint(
            ui.painter(),
            reset_rect.shrink(3.0),
            if response.hovered() {
                t.color.text
            } else {
                t.color.text_faint
            },
        );
        theme::paint_focus_ring(ui, &response, reset_rect);
        reset = response.on_hover_text(name).clicked();
    }
    slot.close(ui);
    if let Some(ParameterNote::Refused(reason)) = row.note {
        // Under the field, from its edge to the row's end, wrapped rather
        // than cut: the reason is read whole.
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let galley = ui.painter().layout(
            reason.to_owned(),
            font,
            t.color.err,
            (right - field_left).max(1.0),
        );
        let (line, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), galley.size().y),
            Sense::hover(),
        );
        ui.painter()
            .galley(Pos2::new(field_left, line.top()), galley, t.color.err);
    }
    let description = match row.note {
        Some(ParameterNote::Refused(reason)) => Some(reason),
        _ => row.spoken.or(row.card.description),
    };
    let accessible_name = row
        .unit
        .filter(|unit| !unit.is_empty())
        .map_or_else(|| label.to_owned(), |unit| format!("{label}, {unit}"));
    ui.ctx().accesskit_node_builder(field.id, |node| {
        node.set_label(accessible_name);
        if let Some(description) = description.filter(|text| !text.is_empty()) {
            node.set_description(description);
        }
        if row.invalid || refused {
            node.set_invalid(egui::accesskit::Invalid::True);
        } else {
            node.clear_invalid();
        }
    });
    ParameterRowResponse { field, reset }
}

/// A module parameter's name, with its card on hover.
fn parameter_name(ui: &mut Ui, rect: Rect, label: &str, card: ParameterCard<'_>) {
    row_label(ui, rect, label);
    let hover = ui.interact(
        rect,
        ui.id().with(("parameter-card", label)),
        Sense::hover(),
    );
    if card.kind.is_empty() && card.description.is_none() && card.default.is_none() {
        return;
    }
    let _ = hover.on_hover_ui(|ui| {
        let t = Tokens::get(ui.ctx());
        ui.set_max_width(260.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(
                egui::RichText::new(label)
                    .font(theme::sans(tokens::FS_0, FontWeight::Medium))
                    .color(t.color.text),
            );
            if !card.kind.is_empty() {
                ui.label(
                    egui::RichText::new(card.kind)
                        .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                        .color(t.color.text_faint),
                );
            }
        });
        if let Some(description) = card.description.filter(|text| !text.is_empty()) {
            ui.label(
                egui::RichText::new(description)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text),
            );
        }
        if let Some(default) = card.default {
            ui.label(
                egui::RichText::new(default)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_faint),
            );
        }
    });
}

/// A read-only property row whose value is followed by a faint note in the
/// interface face: a cell's name and the library it is in, `vcvs_gain ·
/// untitled_project`. The value is shown whole while it fits; the note gives
/// way first.
pub fn property_row_noted(ui: &mut Ui, label: &str, value: &str, note: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, response) = row_slot(ui, None, Sense::hover());
    let value_rect = slot
        .value
        .with_min_x(slot.value.left() + tokens::FIELD_TEXT_INSET);
    row_label(ui, slot.label, label);
    let value_font = super::value_face(value);
    let shown = elide_text(ui, value, &value_font, value_rect.width().max(1.0));
    let painter = ui.painter().with_clip_rect(value_rect);
    let drawn = painter.text(
        Pos2::new(value_rect.left(), value_rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        value_font,
        t.color.text,
    );
    let note_left = drawn.right() + UNIT_GAP;
    if !note.is_empty() && note_left < value_rect.right() {
        let note_font = theme::field_sans();
        let note_shown = elide_text(ui, note, &note_font, value_rect.right() - note_left);
        painter.text(
            Pos2::new(note_left, value_rect.center().y),
            egui::Align2::LEFT_CENTER,
            note_shown,
            note_font,
            t.color.text_faint,
        );
    }
    let whole = format!("{value} {note}");
    super::announce_row(ui, &response, label, &whole);
    response.on_hover_text(format!("{label}: {whole}"))
}

/// A read-only property row for a reading: its name in the mono face, as a
/// deck names it (`I(out)`), and its value with its unit right-aligned at
/// the row's end, so a column of readings lines up on its digits.
pub fn property_row_reading(ui: &mut Ui, label: &str, value: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, response) = row_slot(ui, None, Sense::hover());
    let left = slot.label.left();
    let right = slot.value.right();
    let font = theme::mono(tokens::FS_1, FontWeight::Regular);
    let value_galley = ui
        .painter()
        .layout_no_wrap(value.to_owned(), font.clone(), t.color.text);
    let value_width = value_galley.size().x;
    ui.painter().galley(
        Pos2::new(
            right - value_width,
            slot.rect.center().y - value_galley.size().y * 0.5,
        ),
        value_galley,
        t.color.text,
    );
    let name_rect = Rect::from_min_max(
        Pos2::new(left, slot.rect.top()),
        Pos2::new(
            (right - value_width - UNIT_GAP * 2.0).max(left),
            slot.rect.bottom(),
        ),
    );
    let shown = elide_text(ui, label, &font, name_rect.width().max(1.0));
    ui.painter().with_clip_rect(name_rect).text(
        Pos2::new(left, slot.rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        font,
        t.color.text_dim,
    );
    super::announce_row(ui, &response, label, value);
    response
}
