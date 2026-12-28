//! One name field for nets, parts, sources and probes.
//!
//! The well takes a name typed in full. While it has the keyboard, what is
//! typed filters every name of the field's kind the design holds, matched
//! anywhere in the name, nets inside an instance in the address the engine
//! knows them by (`x1.out`); the arrows walk the list, Enter or a click takes
//! the row, and Escape closes it. The list holds every match, however many
//! the design has. A name the design does not hold is outlined as an error
//! and says what is missing, never kept quietly.
//!
//! The button beside the well picks the name on the schematic: the drawing
//! takes its next click, names what is under it, and hands the name back
//! here. [`pick_on_schematic`] is the one way any page asks for that.

use egui::{
    Align, Id, Layout, Response, Sense, Stroke, TextEdit, Ui, WidgetInfo, WidgetType, vec2,
};

use crate::state::ViewType;
use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::OpenInDesign;
use crate::workbench::state::{WorkbenchSession, Workspace};
use rspice_app_workbench::workbench::state::schematic_pick::{PickAnswer, PickKind, PickRequest};
use rspice_simulation_contract::design_names::listed_names;
use rspice_ui_kit::widgets::control_height;

/// From the well to the pick button.
const PICK_GAP: f32 = 6.0;
/// Room under the list for the window's edge.
const LIST_MARGIN: f32 = 8.0;
/// The fewest rows the list shows when it has them, wherever the field stands.
const LIST_MIN_ROWS: f32 = 4.0;

/// Arm a pick on the schematic for `request` and show the drawing: its next
/// click names what is under it for `request.owner`'s field, and Escape
/// gives the pick up. The bar over the drawing says what to click, so the
/// status line says nothing of its own. The names come back through
/// [`take_picked_names`]. With a symbol or a source in front of Design,
/// the schematic the plan simulates comes in front instead, as Virtuoso's
/// Select on Schematic raises the design's schematic.
pub(crate) fn pick_on_schematic(model: &Model, wb: &mut WorkbenchSession, request: PickRequest) {
    wb.schematic_pick.arm(request);
    let drawing =
        |view: Option<ViewType>| matches!(view, Some(ViewType::Schematic | ViewType::Testbench));
    let root = model.plan_root_reference();
    if !drawing(model.cell_view_type(&model.workspace.content.active_view))
        && drawing(model.cell_view_type(&root))
    {
        wb.outbox.push(OpenInDesign(root));
    }
    wb.activate(Workspace::Design);
}

/// The names picked on the schematic for `owner` that it has not taken yet,
/// in the order they were picked.
pub(crate) fn take_picked_names(wb: &mut WorkbenchSession, owner: &str) -> Vec<PickAnswer> {
    wb.schematic_pick.take_answers(owner)
}

/// A pick a field asked for this frame: the page that drew it arms it.
/// `field` is the field's key, which its answer comes back under.
#[derive(Debug, Clone)]
pub(crate) struct PickAsk {
    pub field: u64,
    pub kind: PickKind,
    pub label: String,
    /// The field gathers a set of names: the pick keeps taking clicks.
    pub repeat: bool,
}

fn ask_slot() -> Id {
    Id::new("rspice.name-field.pick-ask")
}

fn armed_slot() -> Id {
    Id::new("rspice.name-field.pick-armed")
}

fn answer_slot() -> Id {
    Id::new("rspice.name-field.pick-answers")
}

/// Before a form draws: which of its fields has a pick armed, and the names
/// picked for its fields, each under its field's key.
pub(crate) fn begin_form(ui: &Ui, armed: Option<u64>, answers: Vec<(u64, String)>) {
    ui.data_mut(|data| {
        data.remove::<PickAsk>(ask_slot());
        match armed {
            Some(field) => {
                data.insert_temp(armed_slot(), field);
            }
            None => data.remove::<u64>(armed_slot()),
        }
        data.insert_temp(answer_slot(), answers);
    });
}

/// After a form drew: the pick one of its fields asked for, if one did.
pub(crate) fn end_form(ui: &Ui) -> Option<PickAsk> {
    ui.data_mut(|data| {
        data.remove::<u64>(armed_slot());
        data.remove::<Vec<(u64, String)>>(answer_slot());
        let ask = data.get_temp::<PickAsk>(ask_slot());
        data.remove::<PickAsk>(ask_slot());
        ask
    })
}

/// What one name field offers and states.
pub(crate) struct NameFieldSpec<'a> {
    /// Every name of the field's kind the design holds.
    pub offered: &'a [String],
    /// The field holds several names separated by commas; the list filters
    /// and replaces the last of them.
    pub list: bool,
    /// What the design does not hold of what the field names.
    pub stale: Option<&'a str>,
    /// What a pick on the schematic names, when the field offers one.
    pub pick: Option<PickKind>,
    /// The list is a set of names: a pick keeps taking clicks until Escape,
    /// each name joining the set.
    pub repeat: bool,
    /// What the list says when the design offers nothing to list.
    pub empty: &'a str,
    /// What each offered name's row says at its right, muted, such as a
    /// parameter's value: one per name, or none.
    pub notes: &'a [String],
    /// What the empty well says, faint: what the engine takes where the
    /// field names nothing.
    pub placeholder: Option<&'a str>,
}

/// What the list says when nothing it holds matches what is typed.
pub(crate) const NOTHING_MATCHES: &str = "Nothing matches";

/// A list of names open under a field, kept between frames. Each name field
/// keeps one, and a grid's name cell keeps one for the cell open in it, so
/// both filter, walk and take a name the same way.
#[derive(Debug, Clone, Default)]
pub(crate) struct NameList {
    open: bool,
    highlight: Option<usize>,
    /// The list's scroll, and where the arrows asked it to go.
    offset: f32,
    scroll_to: Option<f32>,
    /// How tall the list's rows showed last frame, which the window may
    /// hold under the height they asked for.
    viewport: f32,
    /// Where each row the list drew last frame stood, and the name it shows.
    drawn: Vec<(egui::Rect, String)>,
}

impl NameList {
    /// Whether the list is open.
    pub(crate) const fn is_open(&self) -> bool {
        self.open
    }

    /// Open the list over `shown`, with the name `typed` spells in full lit.
    pub(crate) fn open_on(&mut self, shown: &[&String], typed: &str) {
        self.open = true;
        self.highlight = shown
            .iter()
            .position(|name| name.eq_ignore_ascii_case(typed.trim()));
        self.scroll_to = self.highlight.map(|at| at as f32);
    }

    /// Close the list.
    pub(crate) fn close(&mut self) {
        self.open = false;
        self.highlight = None;
        self.drawn.clear();
    }

    /// Take the list's keys for a field that holds the keyboard, over
    /// `count` names shown: Down opens the list and walks down it, Up walks
    /// back, and Escape closes an open list when `escape` gives the list
    /// that key. The place of the name Enter took, which closes the list.
    pub(crate) fn keys(&mut self, ui: &Ui, count: usize, escape: bool) -> Option<usize> {
        let open = self.open;
        let (down, up, close, enter) = ui.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                open && input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                open && escape && input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                open && input.key_pressed(egui::Key::Enter),
            )
        });
        let last = count.checked_sub(1);
        if down {
            self.open = true;
            self.highlight = match (self.highlight, last) {
                (_, None) => None,
                (None, Some(_)) => Some(0),
                (Some(at), Some(last)) => Some((at + 1).min(last)),
            };
            self.scroll_to = self.highlight.map(|at| at as f32);
        }
        if up {
            self.highlight = self.highlight.map(|at| at.saturating_sub(1));
            self.scroll_to = self.highlight.map(|at| at as f32);
        }
        if close {
            self.close();
        }
        let taken = self.highlight.filter(|at| enter && *at < count);
        if taken.is_some() {
            self.close();
        }
        taken
    }

    /// The name a press landed on in the list as it was last drawn. A press
    /// takes the keyboard from the field before its release picks the row,
    /// so a field that settles what it holds as it lets go reads the name
    /// here first.
    pub(crate) fn pressed(&self, ui: &Ui) -> Option<String> {
        let at = ui.input(|input| {
            input
                .pointer
                .primary_pressed()
                .then(|| input.pointer.interact_pos())
                .flatten()
        })?;
        self.drawn
            .iter()
            .find(|(row, _)| row.contains(at))
            .map(|(_, name)| name.clone())
    }

    /// Draw the open list under `anchor`, as wide as it: every one of
    /// `shown`, drawn row by row as it scrolls, each with its note from
    /// `notes` when it has one, or `empty` when there is none. The name a
    /// click took.
    pub(crate) fn show(
        &mut self,
        ui: &Ui,
        anchor: egui::Rect,
        id: Id,
        shown: &[&String],
        notes: &[&str],
        empty: &str,
    ) -> Option<String> {
        let t = Tokens::get(ui.ctx());
        let row_h = t.metrics.row_h;
        let room = (ui.ctx().content_rect().bottom()
            - anchor.bottom()
            - tokens::FORM_ROW_GAP
            - LIST_MARGIN)
            .max(row_h * LIST_MIN_ROWS);
        // The list's outer edges are the well's: its frame's margin and
        // stroke come out of the rows' width.
        let frame = egui::Frame::popup(ui.style());
        let edge = f32::from(frame.inner_margin.left) + frame.stroke.width;
        let width =
            (anchor.width() - frame.inner_margin.sum().x - 2.0 * frame.stroke.width).max(0.0);
        // The rows' text stands where the well's does.
        let inset = (tokens::FIELD_TEXT_INSET - edge).max(0.0);
        let mut picked = None;
        let mut drawn = Vec::new();
        egui::Popup::new(id, ui.ctx().clone(), anchor, ui.layer_id())
            .open(true)
            .close_behavior(egui::PopupCloseBehavior::IgnoreClicks)
            .align(egui::RectAlign::BOTTOM_START)
            // A form row's gap from the well it opens from: nothing touches.
            .gap(tokens::FORM_ROW_GAP)
            .width(width)
            .layout(Layout::top_down_justified(Align::LEFT))
            .show(|ui| {
                ui.set_min_width(width);
                ui.spacing_mut().item_spacing.y = 0.0;
                if shown.is_empty() {
                    empty_row(ui, empty, row_h, inset);
                    return;
                }
                let height = (shown.len() as f32 * row_h).min(room);
                let mut area = crate::ui::widgets::menu_scroll_area(height, height)
                    .id_salt(id.with("rows"))
                    .auto_shrink([false, true]);
                if let Some(row) = self.scroll_to.take() {
                    // Keep the lit row in view, moving the list as little as
                    // it can.
                    let view = if self.viewport > 0.0 {
                        self.viewport.min(height)
                    } else {
                        height
                    };
                    let top = row * row_h;
                    let offset = if top < self.offset {
                        top
                    } else if top + row_h > self.offset + view {
                        top + row_h - view
                    } else {
                        self.offset
                    };
                    area = area.vertical_scroll_offset(offset);
                }
                let highlight = self.highlight;
                let output = area.show_rows(ui, row_h, shown.len(), |ui, range| {
                    for at in range {
                        let note = notes.get(at).copied().unwrap_or_default();
                        let (rect, clicked) =
                            name_row(ui, shown[at], note, highlight == Some(at), row_h, inset);
                        if clicked {
                            picked = Some(shown[at].clone());
                        }
                        drawn.push((rect.intersect(ui.clip_rect()), shown[at].clone()));
                    }
                });
                self.offset = output.state.offset.y;
                self.viewport = output.inner_rect.height();
            });
        self.drawn = drawn;
        picked
    }
}

/// Where the name being written stands in `value`: the whole of it, or the
/// last of a list, read as the analysis reads the list. After a comma or a
/// semicolon the next name has not been started.
fn last_name(value: &str, list: bool) -> std::ops::Range<usize> {
    if !list {
        return 0..value.len();
    }
    let started = |name: &std::ops::Range<usize>| !value[name.end..].contains([',', ';', '\n']);
    listed_names(value)
        .pop()
        .filter(started)
        .unwrap_or(value.len()..value.len())
}

/// The name the field holds is one of `names`: the whole value, or the last
/// of a list.
fn last_token(value: &str, list: bool) -> &str {
    value[last_name(value, list)].trim()
}

/// `value` with `name` taking its last name's place. What is written around
/// the name stays: `V(out, r)` becomes `V(out, ref)`.
fn with_token(value: &str, name: &str, list: bool) -> String {
    if !list {
        return name.to_owned();
    }
    let place = last_name(value, list);
    let (before, after) = (&value[..place.start], &value[place.end..]);
    let space = if place.is_empty() && before.ends_with([',', ';']) {
        " "
    } else {
        ""
    };
    format!("{before}{space}{name}{after}")
}

/// `value` with the names picked on the schematic for it. A set takes each
/// name it does not hold yet after the names it has; otherwise each pick
/// takes the last name's place.
fn with_picked(value: &str, picked: &[String], set: bool, list: bool) -> String {
    picked.iter().fold(value.to_owned(), |value, name| {
        let held = listed_names(&value)
            .into_iter()
            .any(|held| value[held].eq_ignore_ascii_case(name));
        if !set || last_token(&value, list).is_empty() {
            with_token(&value, name, list)
        } else if held {
            value
        } else {
            format!("{}, {name}", value.trim_end())
        }
    })
}

/// The note of each of `shown`, names out of `spec.offered`: none when the
/// field has no notes.
fn notes_of<'a>(spec: &NameFieldSpec<'a>, shown: &[&String]) -> Vec<&'a str> {
    if spec.notes.is_empty() {
        return Vec::new();
    }
    shown
        .iter()
        .map(|name| {
            spec.offered
                .iter()
                .position(|offered| std::ptr::eq(offered, *name))
                .and_then(|at| spec.notes.get(at))
                .map_or("", String::as_str)
        })
        .collect()
}

/// The offered names whose text holds `query` anywhere, ignoring case.
pub(crate) fn matching<'a>(offered: &'a [String], query: &str) -> Vec<&'a String> {
    let query = query.to_lowercase();
    offered
        .iter()
        .filter(|name| query.is_empty() || name.to_lowercase().contains(&query))
        .collect()
}

/// The part of `name` the reader reads first: the leaf after the instance
/// address and inside a probe's parentheses.
fn leaf_range(name: &str) -> std::ops::Range<usize> {
    let close = name.rfind(')').unwrap_or(name.len());
    let inner = &name[..close];
    let start = inner
        .rfind(['.', '(', ','])
        .map_or(0, |at| at + 1)
        .min(close);
    start..close
}

/// Draw the field, `width` wide with its pick button, under the form's
/// commit rule. `label` is what its row states and what a refusal names.
pub(crate) fn name_field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    spec: &NameFieldSpec<'_>,
    width: f32,
) -> Response {
    let height = control_height(ui);
    let pick_room = if spec.pick.is_some() {
        height + PICK_GAP
    } else {
        0.0
    };
    let well_width = (width - pick_room).max(1.0);
    ui.allocate_ui_with_layout(
        vec2(width, height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = PICK_GAP;
            let well_id = ui.make_persistent_id(("rspice.name-field", label));
            let well = well(ui, label, value, spec, well_id, well_width);
            if let Some(kind) = spec.pick {
                pick_button(ui, label, kind, well_id.value(), height, spec.repeat);
            }
            well
        },
    )
    .inner
}

fn well(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    spec: &NameFieldSpec<'_>,
    well_id: Id,
    width: f32,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let state_id = well_id.with("list");
    let popup_id = well_id.with("popup");
    let mut list = ui
        .data(|data| data.get_temp::<NameList>(state_id))
        .unwrap_or_default();

    // The names picked on the schematic for this field.
    let picked: Vec<String> = ui.data_mut(|data| {
        let answers = data.get_temp_mut_or_default::<Vec<(u64, String)>>(answer_slot());
        let (mine, others) = std::mem::take(answers)
            .into_iter()
            .partition::<Vec<_>, _>(|(field, _)| *field == well_id.value());
        *answers = others;
        mine.into_iter().map(|(_, name)| name).collect()
    });
    if !picked.is_empty() {
        *value = with_picked(value, &picked, spec.list && spec.repeat, spec.list);
        list.close();
    }

    // The list's keys, taken before the well can read them: the arrows and
    // Escape belong to the list while it is open.
    if ui.memory(|memory| memory.has_focus(well_id)) {
        let shown = matching(spec.offered, last_token(value, spec.list));
        if let Some(at) = list.keys(ui, shown.len(), true) {
            // Enter also lets the well go, which commits the name.
            *value = with_token(value, shown[at], spec.list);
        }
    }

    let value_font = theme::field_mono();
    let list_open = list.is_open();
    let mut response = crate::workbench::surfaces::simulate::drafts::text_field(ui, label, |ui| {
        let mut edit = TextEdit::singleline(value)
            .id(well_id)
            .font(value_font.clone())
            .vertical_align(Align::Center)
            .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 0));
        if let Some(placeholder) = spec.placeholder {
            edit = edit.hint_text(
                egui::RichText::new(placeholder)
                    .font(value_font.clone())
                    .color(c.text_faint),
            );
        }
        let response = ui.add_sized(vec2(width, control_height(ui)), edit);
        crate::ui::widgets::name_control(ui, &response, label);
        if list_open {
            // Escape closes an open list and keeps the keyboard in the well;
            // with the list closed it lets the well go.
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    well_id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        tab: false,
                        escape: true,
                    },
                );
            });
        }
        response
    });
    if let Some(reason) = spec.stale {
        // While the reader types, the list says whether anything matches;
        // the mark waits for the name to be left.
        if !response.has_focus() {
            ui.painter().rect_stroke(
                response.rect,
                t.radius,
                Stroke::new(1.0, c.err),
                egui::StrokeKind::Inside,
            );
        }
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_description(reason.to_owned());
            node.set_invalid(egui::accesskit::Invalid::True);
        });
        response = response.on_hover_text(reason);
    }

    // A click in the well opens the list on what it holds; typing opens it
    // on what is typed. The exact match is lit.
    if (response.changed() || response.clicked()) && response.has_focus() {
        let token = last_token(value, spec.list);
        list.open_on(&matching(spec.offered, token), token);
    }
    // A press in the list takes the keyboard from the well before the
    // release picks the row, so the list stays while the pointer is on it.
    let pointer_on_list = ui
        .ctx()
        .read_response(popup_id)
        .zip(ui.ctx().pointer_hover_pos())
        .is_some_and(|(list, pointer)| list.rect.contains(pointer));
    if !response.has_focus() && !pointer_on_list {
        list.close();
    }

    if list.is_open() {
        let shown = matching(spec.offered, last_token(value, spec.list));
        let empty = if spec.offered.is_empty() {
            spec.empty
        } else {
            NOTHING_MATCHES
        };
        let notes = notes_of(spec, &shown);
        if let Some(name) = list.show(ui, response.rect, popup_id, &shown, &notes, empty) {
            *value = with_token(value, &name, spec.list);
            list.close();
            response.mark_changed();
        }
    }
    ui.data_mut(|data| data.insert_temp(state_id, list));
    response
}

fn empty_row(ui: &mut Ui, text: &str, row_h: f32, inset: f32) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), text));
    ui.painter().text(
        egui::pos2(rect.left() + inset, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_faint,
    );
}

/// One name in the list, its address muted and its leaf in full ink, and
/// its note, muted, at the row's right. Where it stands, and whether it was
/// clicked.
fn name_row(
    ui: &mut Ui,
    name: &str,
    note: &str,
    lit: bool,
    row_h: f32,
    inset: f32,
) -> (egui::Rect, bool) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::SelectableLabel, ui.is_enabled(), lit, name)
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::ListBoxOption);
        node.set_selected(lit);
        if !note.is_empty() {
            node.set_description(note.to_owned());
        }
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if lit {
            painter.rect_filled(rect, t.radius, c.accent_dim);
        } else if response.hovered() {
            painter.rect_filled(rect, t.radius, c.bg_hover);
        }
        let font = theme::field_mono();
        let leaf = leaf_range(name);
        let mut job = egui::text::LayoutJob::default();
        let mut part = |text: &str, color| {
            if !text.is_empty() {
                job.append(text, 0.0, egui::TextFormat::simple(font.clone(), color));
            }
        };
        part(&name[..leaf.start], c.text_dim);
        part(&name[leaf.clone()], c.text);
        part(&name[leaf.end..], c.text_dim);
        let galley = painter.layout_job(job);
        painter.galley(
            egui::pos2(rect.left() + inset, rect.center().y - galley.size().y * 0.5),
            galley,
            c.text,
        );
        if !note.is_empty() {
            painter.text(
                egui::pos2(rect.right() - inset, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                note,
                font,
                c.text_dim,
            );
        }
    }
    theme::paint_focus_ring(ui, &response, rect);
    let clicked = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked();
    (rect, clicked)
}

/// The square button that picks the field's name on the schematic, lit
/// while its pick is armed.
fn pick_button(ui: &mut Ui, label: &str, kind: PickKind, field: u64, side: f32, repeat: bool) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let armed = ui.data(|data| data.get_temp::<u64>(armed_slot())) == Some(field);
    let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    let spoken = format!("Pick {label} on the schematic");
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::Button, ui.is_enabled(), armed, &spoken));
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(
            response.id,
            response.hovered(),
            ui.style().animation_time,
        );
        let (fill, stroke) = if armed || response.is_pointer_button_down_on() {
            (c.bg_active, c.border_strong)
        } else {
            (
                theme::mix(c.bg_panel_2, c.bg_hover, hover),
                theme::mix(c.border, c.border_strong, hover),
            )
        };
        ui.painter().rect(
            rect,
            t.radius,
            fill,
            Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        Icon::Select.paint(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), vec2(13.0, 13.0)),
            if armed { c.text } else { c.text_dim },
        );
    }
    theme::paint_focus_ring(ui, &response, rect);
    if response.on_hover_text("Pick on the schematic").clicked() {
        let ask = PickAsk {
            field,
            kind,
            label: label.to_owned(),
            repeat,
        };
        ui.data_mut(|data| data.insert_temp(ask_slot(), ask));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    #[test]
    fn typing_filters_by_any_part_of_the_name() {
        let offered = ["out".to_owned(), "x1.out".to_owned(), "x1.n2".to_owned()];
        let shown: Vec<_> = matching(&offered, "X1.").into_iter().cloned().collect();
        assert_eq!(shown, ["x1.out", "x1.n2"]);
        let shown: Vec<_> = matching(&offered, "ut").into_iter().cloned().collect();
        assert_eq!(shown, ["out", "x1.out"]);
    }

    #[test]
    fn picks_join_a_set_and_replace_a_single_name() {
        let picked = ["V2".to_owned(), "V3".to_owned(), "v2".to_owned()];
        assert_eq!(with_picked("V1", &picked, true, true), "V1, V2, V3");
        assert_eq!(with_picked("", &picked[..1], true, true), "V2");
        assert_eq!(with_picked("V1, ", &picked[..1], true, true), "V1, V2");
        assert_eq!(
            with_picked("out, r", &picked[..1], false, true),
            "out, V2",
            "a pair's pick takes its last name's place"
        );
        assert_eq!(with_picked("out", &picked, false, false), "v2");
    }

    #[test]
    fn a_list_field_filters_and_replaces_its_last_name() {
        assert_eq!(last_token("VIN, VL", true), "VL");
        assert_eq!(with_token("VIN, VL", "VLO", true), "VIN, VLO");
        assert_eq!(with_token("VIN VL", "VLO", true), "VIN VLO");
        assert_eq!(with_token("VIN,", "VLO", true), "VIN, VLO");
        assert_eq!(last_token("V(out, r)", true), "r");
        assert_eq!(with_token("V(out, r)", "ref", true), "V(out, ref)");
        assert_eq!(with_token("V(ou", "out", true), "V(out");
        assert_eq!(with_token("V1,V2", "V3", false), "V3");
    }

    #[test]
    fn the_leaf_is_what_follows_the_address_and_sits_inside_the_probe() {
        assert_eq!(&"x1.out"[leaf_range("x1.out")], "out");
        assert_eq!(&"V(x1.out)"[leaf_range("V(x1.out)")], "out");
        assert_eq!(&"I(R1)"[leaf_range("I(R1)")], "R1");
        assert_eq!(&"out"[leaf_range("out")], "out");
    }

    /// One thing the reader does to the field.
    enum Step<'a> {
        Focus,
        Type(&'a str),
        Key(egui::Key),
        Press(&'a str),
    }

    /// What one frame of the field published, and the pick it asked for.
    struct Frame {
        nodes: Vec<egui::accesskit::Node>,
        asked: Option<PickAsk>,
    }

    /// Draw the "Output" field over `offered`, doing each of `steps` in turn,
    /// then, when `answer` names one, with that name picked for it on the
    /// schematic. What the last frame published.
    fn drawn(
        offered: &[String],
        stale: Option<&str>,
        value: &mut String,
        steps: &[Step<'_>],
        answer: Option<&str>,
    ) -> Frame {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let spec = NameFieldSpec {
            placeholder: None,
            offered,
            list: false,
            stale,
            pick: Some(PickKind::Net),
            repeat: false,
            empty: "The design has no nets",
            notes: &[],
        };
        let well = std::cell::Cell::new(0_u64);
        let pass = |value: &mut String, events: Vec<egui::Event>, answers: Vec<(u64, String)>| {
            let mut asked = None;
            let output = ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 900.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        begin_form(ui, None, answers.clone());
                        let response = name_field(ui, "Output", value, &spec, 300.0);
                        well.set(response.id.value());
                        asked = end_form(ui);
                    });
                },
            );
            let nodes = output
                .platform_output
                .accesskit_update
                .expect("the field publishes an AccessKit tree")
                .nodes;
            (nodes, asked)
        };
        let action = |target, action| {
            egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            })
        };
        let (mut nodes, mut asked) = pass(value, Vec::new(), Vec::new());
        for step in steps {
            let find = |label: &str| {
                nodes
                    .iter()
                    .find(|(_, node)| node.label() == Some(label))
                    .map(|(id, _)| *id)
                    .unwrap_or_else(|| panic!("nothing announces {label:?}"))
            };
            let events = match step {
                Step::Focus => vec![action(find("Output"), egui::accesskit::Action::Focus)],
                Step::Type(text) => vec![egui::Event::Text((*text).to_owned())],
                Step::Key(key) => vec![egui::Event::Key {
                    key: *key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                Step::Press(label) => vec![action(find(label), egui::accesskit::Action::Click)],
            };
            (_, asked) = pass(value, events, Vec::new());
            if asked.is_some() {
                break;
            }
            (nodes, _) = pass(value, Vec::new(), Vec::new());
        }
        if let Some(name) = answer {
            pass(value, Vec::new(), vec![(well.get(), name.to_owned())]);
            (nodes, _) = pass(value, Vec::new(), Vec::new());
        }
        Frame {
            nodes: nodes.into_iter().map(|(_, node)| node).collect(),
            asked,
        }
    }

    /// The names the open list shows, and the one lit.
    fn listed(frame: &Frame) -> (Vec<String>, Option<String>) {
        let options = frame
            .nodes
            .iter()
            .filter(|node| node.role() == egui::accesskit::Role::ListBoxOption);
        let names = options
            .clone()
            .filter_map(|node| node.label().map(str::to_owned))
            .collect();
        let lit = options
            .filter(|node| node.is_selected() == Some(true))
            .find_map(|node| node.label().map(str::to_owned));
        (names, lit)
    }

    fn nets(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn typing_an_instance_address_lists_the_nets_inside_it() {
        let offered = nets(&["0", "out", "x1.out", "x1.n2", "x2.out"]);
        let mut value = String::new();
        let frame = drawn(
            &offered,
            None,
            &mut value,
            &[Step::Focus, Step::Type("x1.")],
            None,
        );
        let mut names = listed(&frame).0;
        names.sort();
        assert_eq!(names, ["x1.n2", "x1.out"]);
        assert_eq!(value, "x1.");
    }

    #[test]
    fn every_name_is_listed_however_many_the_design_has() {
        let offered: Vec<String> = (0..100).map(|at| format!("n{at}")).collect();
        let mut value = String::new();
        let mut steps = vec![Step::Focus];
        steps.extend((0..100).map(|_| Step::Key(egui::Key::ArrowDown)));
        let frame = drawn(&offered, None, &mut value, &steps, None);
        assert_eq!(listed(&frame).1.as_deref(), Some("n99"));
        steps.push(Step::Key(egui::Key::Enter));
        let mut value = String::new();
        drawn(&offered, None, &mut value, &steps, None);
        assert_eq!(value, "n99", "the hundredth name is taken like the first");
    }

    #[test]
    fn escape_closes_the_list_and_keeps_what_was_typed() {
        let offered = nets(&["out", "x1.out"]);
        let mut value = String::new();
        let open = drawn(
            &offered,
            None,
            &mut value,
            &[Step::Focus, Step::Type("x1")],
            None,
        );
        assert_eq!(listed(&open).0, ["x1.out"]);
        let mut value = String::new();
        let closed = drawn(
            &offered,
            None,
            &mut value,
            &[Step::Focus, Step::Type("x1"), Step::Key(egui::Key::Escape)],
            None,
        );
        assert!(listed(&closed).0.is_empty(), "Escape closes the list");
        assert_eq!(value, "x1");
    }

    #[test]
    fn the_pick_button_asks_for_its_field_and_the_picked_name_lands_there() {
        let offered = nets(&["out", "x1.out"]);
        let mut value = "out".to_owned();
        let frame = drawn(
            &offered,
            None,
            &mut value,
            &[Step::Press("Pick Output on the schematic")],
            None,
        );
        let asked = frame.asked.expect("the button asks for a pick");
        assert_eq!(asked.kind, PickKind::Net);
        assert_eq!(asked.label, "Output");
        let mut value = "out".to_owned();
        drawn(&offered, None, &mut value, &[], Some("x1.out"));
        assert_eq!(value, "x1.out");
    }

    #[test]
    fn a_stale_name_is_marked_and_says_what_is_missing() {
        let offered = nets(&["out"]);
        let mut value = "vref".to_owned();
        let frame = drawn(&offered, Some("No net vref in amp"), &mut value, &[], None);
        let field = frame
            .nodes
            .iter()
            .find(|node| {
                node.role() == egui::accesskit::Role::TextInput && node.label() == Some("Output")
            })
            .expect("the well is announced");
        assert!(field.invalid().is_some());
        assert_eq!(field.description(), Some("No net vref in amp"));
        assert_eq!(value, "vref", "a stale name is kept as typed");
    }
}
