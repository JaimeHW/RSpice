//! The ports of New Verilog-A device…: a table of a row each, in the
//! module's port order, closed by a row that adds one.
//!
//! The table runs across the whole body on the Design navigator's row
//! pitch, its head on a section band, with a rule between each two rows
//! from edge to edge and none under the last. A row reads as plain words:
//! the port's name, typed where it stands, and its direction. While the
//! pointer is on a row or the keyboard is in it, the direction is a flat
//! select and a cross at the row's end takes the row away; nothing else is
//! drawn on a row. A name the module could not declare stands in the danger
//! tone, with why after it in a few faint words. Alt+Up and Alt+Down move
//! the row the keyboard is in, and a list of names pasted into a name makes
//! a row each. Once the dialog is as tall as it may grow, only the rows
//! scroll, between the head and the row that adds one.

use std::collections::HashMap;

use egui::{Align, Align2, Id, Key, Modifiers, Rangef, Rect, Sense, Stroke, Ui, pos2, vec2};

use super::PortDraft;
use crate::state::PortDirection;
use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::CELL_PAD;
use crate::ui::widgets::{
    DIALOG_BODY_INSET, Dialog, IconButton, flat_select_with_response, name_control, select_width,
};
use crate::workbench::{MessageCatalog, MessageId};

/// A row's height: the Design navigator's pitch.
const ROW_H: f32 = 24.0;
/// The side of a row's remove cross.
const CROSS_SIDE: f32 = 20.0;
/// Where a select's words start inside it, as the kit sets them.
const SELECT_VALUE_INSET: f32 = 8.0;
/// Air between a refused name and why it is refused.
const REASON_GAP: f32 = 8.0;

/// The directions a port can point, in the module's words and order.
const DIRECTIONS: [(PortDirection, &str); 3] = [
    (PortDirection::In, "input"),
    (PortDirection::Out, "output"),
    (PortDirection::InOut, "inout"),
];

/// The id of row `index`'s name.
pub(super) fn name_id(index: usize) -> Id {
    Id::new(("workbench.new-veriloga-device.port-name", index))
}

/// Which row each part that can hold the keyboard stood in last frame: the
/// keys a row takes are read before it is drawn, and its select and cross
/// are only drawn while it is in use.
fn parts_id() -> Id {
    Id::new("workbench.new-veriloga-device.port-parts")
}

/// Where the rows' track was scrolled to last frame.
fn rows_offset_id() -> Id {
    Id::new("workbench.new-veriloga-device.port-rows-offset")
}

/// The rows in use last frame, kept in use while a select's list is open
/// over the rows below them.
fn in_use_id() -> Id {
    Id::new("workbench.new-veriloga-device.ports-in-use")
}

/// Show the table over `ports`, each row's name refused for `reasons[row]`
/// when it is `Some`. `caret` names the row whose name takes the keyboard
/// this frame; the table clears it once the name has it, and sets it when
/// a row is added, moved or taken away. Returns whether a port changed.
pub(super) fn show(
    ui: &mut Ui,
    ports: &mut Vec<PortDraft>,
    caret: &mut Option<usize>,
    reasons: &[Option<String>],
    messages: &MessageCatalog,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let parts: HashMap<Id, usize> = ui
        .data(|data| data.get_temp(parts_id()))
        .unwrap_or_default();
    let mut changed = keys(ui, ports, caret, &parts);
    let directions = DIRECTIONS.map(|(_, word)| word.to_owned());
    let columns = Columns::of(ui, &directions);
    head(ui, &columns, messages);

    let focused = ui.memory(|memory| memory.focused());
    let in_use_before: Vec<usize> = ui
        .data(|data| data.get_temp(in_use_id()))
        .unwrap_or_default();
    let listing = egui::Popup::is_any_open(ui.ctx());
    let taking = caret.take();
    let mut laid = HashMap::new();
    let mut in_use = Vec::new();
    let mut removed = None;
    // Once the dialog is as tall as its size lets it grow, the rows scroll
    // between the head and the add row, and everything else stays put. The
    // rows' track holds whole rows, so it ends on a row's rule.
    let room = Dialog::body_ceiling(ui).map_or(f32::INFINITY, |ceiling| {
        ((ceiling - ui.cursor().top() - ROW_H) / ROW_H)
            .floor()
            .max(1.0)
            * ROW_H
    });
    // The track's height is set here, not left to the scroll area: that
    // would take all the height the body has left, push the add row past
    // it, and grow the dialog by a row a frame.
    let track = (ports.len() as f32 * ROW_H).min(room);
    // The row that takes the keyboard is scrolled into the track before it
    // is laid out, at once, so its name can hold the keyboard this frame: a
    // name laid out beyond the track's edge cannot.
    let mut offset = ui
        .data(|data| data.get_temp::<f32>(rows_offset_id()))
        .unwrap_or(0.0);
    let mut rows = egui::ScrollArea::vertical()
        .id_salt("workbench.new-veriloga-device.port-rows")
        .max_height(track)
        .min_scrolled_height(ROW_H)
        .auto_shrink([false, true]);
    if let Some(index) = taking {
        let top = index as f32 * ROW_H;
        offset = offset.max(top + ROW_H - track).min(top).max(0.0);
        rows = rows.vertical_scroll_offset(offset);
    }
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), track),
        egui::Layout::top_down(Align::Min),
        |ui| {
            let shown = rows.show(ui, |ui| {
                for (index, port) in ports.iter_mut().enumerate() {
                    let (row, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                    rule(ui, row);
                    let number = (index + 1).to_string();
                    let reason = reasons.get(index).cloned().flatten();

                    let name = name_cell(
                        ui,
                        Rect::from_x_y_ranges(columns.name, row.top()..=row.bottom() - 1.0),
                        index,
                        &mut port.name,
                        reason.as_deref(),
                        &messages
                            .format(MessageId::VerilogADevicePortField, &[("number", &number)]),
                        taking == Some(index),
                    );
                    changed |= name.changed();
                    laid.insert(name.id, index);

                    let keyboard_in_row = focused.is_some_and(|id| parts.get(&id) == Some(&index));
                    let used = ui.rect_contains_pointer(row)
                        || name.has_focus()
                        || keyboard_in_row
                        || (listing && in_use_before.contains(&index));
                    let word = DIRECTIONS
                        .iter()
                        .find(|(direction, _)| *direction == port.direction)
                        .map_or("inout", |(_, word)| word);
                    let direction_label = messages.format(
                        MessageId::VerilogADevicePortDirection,
                        &[("number", &number)],
                    );
                    if !used {
                        // The direction as words, where the select stands while the row
                        // is in use, and as a node that says the same.
                        let cell = Rect::from_x_y_ranges(
                            columns.direction,
                            row.top()..=row.bottom() - 1.0,
                        );
                        let shown = ui.interact(
                            cell,
                            Id::new(("workbench.new-veriloga-device.port-direction-word", index)),
                            Sense::hover(),
                        );
                        shown.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Label,
                                true,
                                &direction_label,
                            )
                        });
                        ui.ctx()
                            .accesskit_node_builder(shown.id, |node| node.set_value(word));
                        ui.painter().text(
                            pos2(columns.direction.min + SELECT_VALUE_INSET, middle(row)),
                            Align2::LEFT_CENTER,
                            word,
                            theme::field_sans(),
                            t.color.text,
                        );
                        continue;
                    }
                    in_use.push(index);

                    let mut slot = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt(("workbench.new-veriloga-device.port-direction", index))
                            .max_rect(Rect::from_x_y_ranges(
                                columns.direction,
                                row.top()..=row.bottom() - 1.0,
                            ))
                            .layout(egui::Layout::left_to_right(Align::Center)),
                    );
                    let direction = flat_select_with_response(
                        &mut slot,
                        &format!("workbench.new-veriloga-device.port-direction.{index}"),
                        &direction_label,
                        word,
                        &directions,
                        columns.direction.span(),
                    );
                    laid.insert(direction.response.id, index);
                    if let Some(picked) = direction.picked {
                        port.direction = DIRECTIONS[picked].0;
                        changed = true;
                    }

                    let label = match port.name.trim() {
                        "" => messages.format(
                            MessageId::VerilogADeviceRemoveUnnamedPort,
                            &[("number", &number)],
                        ),
                        named => {
                            messages.format(MessageId::VerilogADeviceRemovePort, &[("port", named)])
                        }
                    };
                    let mut slot = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt(("workbench.new-veriloga-device.port-remove", index))
                            .max_rect(Rect::from_center_size(
                                pos2(columns.cross.center(), middle(row)),
                                vec2(CROSS_SIDE, CROSS_SIDE),
                            )),
                    );
                    let cross = IconButton::new(Icon::Close)
                        .side(CROSS_SIDE)
                        .tooltip(&label)
                        .show(&mut slot);
                    laid.insert(cross.id, index);
                    if cross.clicked() {
                        removed = Some(index);
                    }
                }
            });
            ui.data_mut(|data| data.insert_temp(rows_offset_id(), shown.state.offset.y));
        },
    );

    if add_row(ui, &columns, messages) {
        ports.push(following(ports));
        *caret = Some(ports.len() - 1);
        changed = true;
        consume_enter(ui);
    }
    if let Some(index) = removed {
        ports.remove(index);
        *caret = (!ports.is_empty()).then(|| index.min(ports.len() - 1));
        changed = true;
        consume_enter(ui);
    }
    ui.data_mut(|data| {
        data.insert_temp(parts_id(), laid);
        data.insert_temp(in_use_id(), in_use);
    });
    changed
}

/// A new row: the direction of the last port, or an input when there is
/// none.
fn following(ports: &[PortDraft]) -> PortDraft {
    let direction = ports
        .last()
        .map_or(PortDirection::In, |last| last.direction);
    PortDraft::new("", direction)
}

/// The keys the table takes from the row the keyboard is in, before that
/// row reads them: Alt+Up and Alt+Down to move the row, and in a name a
/// paste of several names to fill a row each. Returns whether a port
/// changed.
fn keys(
    ui: &Ui,
    ports: &mut Vec<PortDraft>,
    caret: &mut Option<usize>,
    parts: &HashMap<Id, usize>,
) -> bool {
    let Some(focused) = ui.memory(|memory| memory.focused()) else {
        return false;
    };
    let Some(&index) = parts.get(&focused) else {
        return false;
    };
    if index >= ports.len() {
        return false;
    }
    let (up, down) = ui.input_mut(|input| {
        (
            input.consume_key(Modifiers::ALT, Key::ArrowUp),
            input.consume_key(Modifiers::ALT, Key::ArrowDown),
        )
    });
    if up && index > 0 {
        ports.swap(index, index - 1);
        *caret = Some(index - 1);
        return true;
    }
    if down && index + 1 < ports.len() {
        ports.swap(index, index + 1);
        *caret = Some(index + 1);
        return true;
    }
    if focused != name_id(index) {
        return false;
    }
    let pasted = ui.input_mut(|input| {
        let at = input.events.iter().position(
            |event| matches!(event, egui::Event::Paste(text) if pasted_names(text).len() > 1),
        )?;
        match input.events.remove(at) {
            egui::Event::Paste(text) => Some(pasted_names(&text)),
            _ => None,
        }
    });
    let Some(pasted) = pasted else {
        return false;
    };
    // Over a name that is empty or wholly selected the paste starts in its
    // row; otherwise it follows it. Each row it makes points the way the
    // row it starts from does.
    let direction = ports[index].direction;
    let over = ports[index].name.is_empty() || wholly_selected(ui, focused, &ports[index].name);
    let first = if over { index } else { index + 1 };
    if over {
        ports.remove(index);
    }
    let count = pasted.len();
    for (offset, name) in pasted.into_iter().enumerate() {
        ports.insert(first + offset, PortDraft::new(&name, direction));
    }
    *caret = Some(first + count - 1);
    true
}

/// The names a pasted text holds: apart by spaces, commas, semicolons, tabs
/// or lines. A bus stays one name, `d[7:0]`.
pub(super) fn pasted_names(text: &str) -> Vec<String> {
    text.split(|character: char| character.is_whitespace() || matches!(character, ',' | ';'))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Where the table's columns stand across the body: the cross at the
/// right inset, the direction before it as wide as its widest choice, and
/// the name in what is left from the left inset.
struct Columns {
    name: Rangef,
    direction: Rangef,
    cross: Rangef,
}

impl Columns {
    fn of(ui: &Ui, directions: &[String]) -> Self {
        let left = ui.cursor().left();
        let right = left + ui.available_width();
        let cross = Rangef::new(
            right - DIALOG_BODY_INSET - CROSS_SIDE,
            right - DIALOG_BODY_INSET,
        );
        let direction_width = select_width(ui, directions);
        let direction = Rangef::new(cross.min - CELL_PAD - direction_width, cross.min - CELL_PAD);
        let name = Rangef::new(left + DIALOG_BODY_INSET, direction.min - CELL_PAD);
        Self {
            name,
            direction,
            cross,
        }
    }
}

/// The table's head on the section band: each column's name over where its
/// words start, and a rule under it.
fn head(ui: &mut Ui, columns: &Columns, messages: &MessageCatalog) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, crate::ui::panels::section_band_fill(&t));
    rule(ui, rect);
    let font = theme::sans(tokens::FS_0, FontWeight::Medium);
    let y = middle(rect);
    for (x, words) in [
        (columns.name.min, MessageId::VerilogADevicePortHead),
        (
            columns.direction.min + SELECT_VALUE_INSET,
            MessageId::VerilogADeviceDirectionHead,
        ),
    ] {
        ui.painter().text(
            pos2(x, y),
            Align2::LEFT_CENTER,
            messages.text(words),
            font.clone(),
            t.color.text_dim,
        );
    }
    let spoken = messages.text(MessageId::VerilogADevicePortHead);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &spoken));
}

/// A rule across the whole of `row`, at its foot.
fn rule(ui: &Ui, row: Rect) {
    let t = Tokens::get(ui.ctx());
    ui.painter().hline(
        row.x_range(),
        row.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
}

/// Row `index`'s name, typed where it stands in `cell` with no box round
/// it: in the danger tone while `reason` refuses it, with the reason after
/// it in faint words.
fn name_cell(
    ui: &mut Ui,
    cell: Rect,
    index: usize,
    value: &mut String,
    reason: Option<&str>,
    label: &str,
    take: bool,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let font = theme::field_mono();
    let edit = egui::TextEdit::singleline(value)
        .id(name_id(index))
        .frame(egui::Frame::new())
        .margin(egui::Margin::ZERO)
        .font(font.clone())
        .text_color(if reason.is_some() {
            t.color.err
        } else {
            t.color.text
        })
        .vertical_align(Align::Center)
        .desired_width(f32::INFINITY)
        .min_size(cell.size());
    // In a child of its own: `Ui::put` would move the row cursor to the
    // name's foot, and the next row with it.
    let mut slot = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("workbench.new-veriloga-device.port-name-slot", index))
            .max_rect(cell)
            .layout(egui::Layout::centered_and_justified(
                egui::Direction::TopDown,
            )),
    );
    let response = slot.add(edit);
    name_control(ui, &response, label);
    if take {
        response.request_focus();
        response.scroll_to_me(None);
        let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
        let end = egui::text::CCursor::new(value.chars().count());
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), response.id);
    }
    if let Some(reason) = reason {
        let typed = ui
            .fonts_mut(|fonts| fonts.layout_no_wrap(value.clone(), font, t.color.err))
            .size()
            .x;
        ui.painter().with_clip_rect(cell).text(
            pos2(cell.left() + typed + REASON_GAP, middle(cell)),
            Align2::LEFT_CENTER,
            reason,
            theme::sans(tokens::FS_1, FontWeight::Regular),
            t.color.text_faint,
        );
        let reason = reason.to_owned();
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_description(reason.clone());
            node.set_invalid(egui::accesskit::Invalid::True);
        });
    }
    response
}

/// The last row, "+ Add port" in faint words. Returns whether it was
/// pressed.
fn add_row(ui: &mut Ui, columns: &Columns, messages: &MessageCatalog) -> bool {
    let t = Tokens::get(ui.ctx());
    // Its own id, not the next one in the body: the rows above it draw a
    // select and a cross only while in use, and a press that began on one
    // frame's id would end on another's.
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let response = ui.interact(
        row,
        Id::new("workbench.new-veriloga-device.add-port"),
        Sense::click(),
    );
    let words = messages.text(MessageId::VerilogADeviceAddPort);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &words));
    let hover =
        ui.ctx()
            .animate_bool_with_time(response.id, response.hovered(), ui.style().animation_time);
    let ink = theme::mix(t.color.text_faint, t.color.text_dim, hover);
    let shown = ui.painter().text(
        pos2(columns.name.min, middle(row)),
        Align2::LEFT_CENTER,
        format!("+ {words}"),
        theme::field_sans(),
        ink,
    );
    theme::paint_focus_ring_outset(ui, &response, shown);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

/// The middle of a row above the rule at its foot.
fn middle(row: Rect) -> f32 {
    row.top() + (row.height() - 1.0) * 0.5
}

/// Whether the whole of `text` is selected in the field `id`.
fn wholly_selected(ui: &Ui, id: Id, text: &str) -> bool {
    egui::TextEdit::load_state(ui.ctx(), id)
        .and_then(|state| state.cursor.char_range())
        .is_some_and(|range| {
            let [start, end] = range.sorted_cursors();
            let whole = egui::text::CharIndex(text.chars().count());
            start.index == egui::text::CharIndex(0) && end.index == whole
        })
}

/// Take this frame's Enter and Space, which pressed a row's control, from
/// the dialog the table stands in.
fn consume_enter(ui: &Ui) {
    ui.input_mut(|input| {
        input.consume_key(Modifiers::NONE, Key::Enter);
        input.consume_key(Modifiers::NONE, Key::Space);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pasted list is a name each, a bus whole; one name is the name's to
    /// take as typed.
    #[test]
    fn a_paste_of_names_is_a_name_each() {
        assert_eq!(
            pasted_names("inp inn,out;\nd[7:0]\tclk"),
            ["inp", "inn", "out", "d[7:0]", "clk"]
        );
        assert_eq!(pasted_names(" vdd "), ["vdd"]);
    }

    /// A new row points the way the last port does, or in when there is
    /// none.
    #[test]
    fn a_new_row_takes_the_last_ports_direction() {
        let ports = [
            PortDraft::new("a", PortDirection::In),
            PortDraft::new("y", PortDirection::Out),
        ];
        assert_eq!(following(&ports).direction, PortDirection::Out);
        assert_eq!(following(&[]), PortDraft::new("", PortDirection::In));
    }
}
