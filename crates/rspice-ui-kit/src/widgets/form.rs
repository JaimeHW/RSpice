//! Form primitives — inspector rows, key-value rows, checkboxes, and the
//! mono value input.

use egui::{Response, TextEdit, Ui, vec2};

use crate::accessibility::without_system_codes;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// Label column width of inspector form grids.
pub(crate) const LABEL_COL: f32 = 92.0;

/// Announce `name` as a control's accessible name.
///
/// Every label in this design system is painted rather than laid out as a
/// widget, so there is no label node for a control to be `labelled_by`. A
/// screen reader that reaches an input therefore hears whatever the widget
/// publishes for itself, which for [`TextEdit`] is nothing at all and for
/// [`egui::Checkbox`] is the word it happens to be showing — "Enabled" as the
/// name of the control rather than as its state.
///
/// Naming the node is the only route that survives that, and it belongs to the
/// constructors that use it so a call site cannot forget it: `mono_input` takes
/// the row's own label and there is no spelling of it that omits one.
pub fn name_control(ui: &Ui, response: &Response, name: &str) {
    debug_assert!(
        !name.trim().is_empty(),
        "a control announces the label its row states; an unnamed one is unreachable"
    );
    let name = name.to_owned();
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_label(name));
}

/// A monospace value input filling `width`, styled as an inset well.
///
/// `label` is what the row states beside or above the well, and becomes the
/// control's accessible name — see [`name_control`].
pub fn mono_input(ui: &mut Ui, label: &str, value: &mut String, width: f32) -> Response {
    mono_well(ui, label, value, "", width)
}

/// [`mono_input_with_unit`] whose empty value shows `hint`, the value that
/// applies while the field is empty, in the faint tone an inspector row
/// gives the default it shows in an empty field. A typed value reads in the
/// body tone, as an inspector row's does, so the two are never taken for
/// each other: egui would paint it in a resting button's tone, a step from
/// the hint.
pub fn mono_input_with_hint(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    width: f32,
    unit: Option<&str>,
) -> Response {
    let palette = Tokens::get(ui.ctx()).color;
    let visuals = ui.visuals_mut();
    let restored = (
        visuals.weak_text_color.replace(palette.text_faint),
        visuals.override_text_color.replace(palette.text),
    );
    let response = match unit.filter(|unit| !unit.trim().is_empty()) {
        Some(unit) => unit_well(ui, label, value, hint, width, unit, false),
        None => mono_well(ui, label, value, hint, width),
    };
    let visuals = ui.visuals_mut();
    (visuals.weak_text_color, visuals.override_text_color) = restored;
    response
}

/// A mono well `width` wide at the control height, `hint` standing in for
/// an empty value where there is one.
fn mono_well(ui: &mut Ui, label: &str, value: &mut String, hint: &str, width: f32) -> Response {
    let t = Tokens::get(ui.ctx());
    let response = ui.add_sized(
        vec2(width, t.metrics.ctl_h),
        crate::panels::hinted_edit(value, hint)
            .font(theme::field_mono())
            .vertical_align(egui::Align::Center)
            .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 4)),
    );
    name_control(ui, &response, label);
    response
}

/// What an empty [`mono_input_standing_in`] shows in place of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyStandIn<'a> {
    /// The value that applies while the field is empty, such as the standard
    /// defaults a device with no model runs: a step below an authored value.
    Default(&'a str),
    /// What the field asks for, where nothing applies until it is filled:
    /// the faintest tone, so it never reads as a value.
    Prompt(&'a str),
}

/// [`mono_input`] whose empty field shows `stand_in`, in the tone the
/// inspector's property rows give the same words.
pub fn mono_input_standing_in(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    width: f32,
    stand_in: EmptyStandIn<'_>,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (hint, tone) = match stand_in {
        EmptyStandIn::Default(text) => (text, t.color.text_dim),
        EmptyStandIn::Prompt(text) => (text, t.color.text_faint),
    };
    // egui paints a hint in the weak text colour and overwrites any colour
    // given to the hint itself, so the tone is stated on the style for the
    // length of the put.
    let restored = ui.visuals_mut().weak_text_color.replace(tone);
    let response = ui.add_sized(
        vec2(width, t.metrics.ctl_h),
        crate::panels::hinted_edit(value, hint)
            .font(theme::field_mono())
            .vertical_align(egui::Align::Center)
            .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 4)),
    );
    ui.visuals_mut().weak_text_color = restored;
    name_control(ui, &response, label);
    response
}

/// A single-line text field `width` wide at the control height of `ui`, with
/// its text centred in it.
///
/// egui sizes a bare [`TextEdit`] from its font's row and a two-point margin,
/// so a search or filter field stood 21 points tall beside 28-point selects
/// and buttons, and beside 44-point ones under a finger. The control height is
/// the one the theme raises to the touch target on a touch screen, so a field
/// laid out here is as tall as the controls beside it on either; and a row
/// that sets its own, as a form row does, gets its field at that height, as
/// it gets its buttons and segmented groups, rather than one that fills the
/// row and stands on its rules. The caller keeps its own font, hint and
/// margin.
pub fn text_field(ui: &mut Ui, edit: TextEdit<'_>, width: f32) -> Response {
    let height = super::control_height(ui);
    ui.add_sized(
        vec2(width, height),
        edit.vertical_align(egui::Align::Center),
    )
}

/// Inset between a well's trailing edge and the unit inside it.
const UNIT_INSET: f32 = 8.0;
/// Least air between a value's text and its unit.
const UNIT_GAP: f32 = 4.0;

/// [`mono_input`] with the value's unit inside the well's trailing edge, as
/// the inspector's property rows set theirs: in the sans face, which carries
/// `Ω` where the bundled mono face does not, and in the faint tone. The text
/// stops short of the unit, so a well keeps the width of the wells beside it
/// whether or not it has one, and the unit never sits on the label's line.
pub fn mono_input_with_unit(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    width: f32,
    unit: Option<&str>,
) -> Response {
    let Some(unit) = unit.filter(|unit| !unit.trim().is_empty()) else {
        return mono_input(ui, label, value, width);
    };
    unit_well(ui, label, value, "", width, unit, false)
}

/// [`mono_input_with_unit`] at the height of a compact button, its value
/// centred in the well: the field a table's row holds, standing clear of
/// the row's rules as a compact select does beside it.
pub fn compact_mono_input_with_unit(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    width: f32,
    unit: &str,
) -> Response {
    unit_well(ui, label, value, "", width, unit, true)
}

/// The line under a compact field that refused what was typed, in a popover
/// or a table-like section rather than a form's rows: the problem's mark,
/// then `reason`, from `left`, where the row's own words start, to the room's
/// right edge less `right_inset`, in the problem's colour at the small size. A
/// reason longer than that wraps under itself, so all of it is read. The
/// field itself is ringed in the same colour by its owner.
pub fn compact_field_refusal(ui: &mut Ui, left: f32, right_inset: f32, reason: &str) {
    let room = ui.available_rect_before_wrap();
    let words = egui::Rangef::new(left, room.right() - right_inset);
    refusal_line(ui, words, room.width(), reason);
}

/// The row of a menu's grid under the one whose field refused what was
/// typed: the problem's mark, then `reason`, across every column drawn so
/// far, wrapping under itself.
pub fn grid_field_refusal(ui: &mut Ui, reason: &str) {
    // The words lie over the grid's columns and widen none of them.
    let words = ui.min_rect().x_range();
    refusal_line(ui, words, 0.0, reason);
    ui.end_row();
}

/// The problem's mark and `reason` over `words`, in a line `width` wide.
fn refusal_line(ui: &mut Ui, words: egui::Rangef, width: f32, reason: &str) {
    let line = RefusalLine::new(ui, words.span(), reason);
    let (rect, response) = ui.allocate_exact_size(vec2(width, line.height()), egui::Sense::hover());
    line.paint(ui, egui::pos2(words.min, rect.top()), &response);
}

/// The line under a refused field, laid out before its place is known: a
/// table makes room for it in the row that holds the field.
pub(super) struct RefusalLine {
    reason: String,
    galley: std::sync::Arc<egui::Galley>,
    /// The height of its first line, which the mark stands on.
    first_line: f32,
}

impl RefusalLine {
    /// As much air over the words as under them, the air of a compact row.
    const AIR: f32 = tokens::FORM_ROW_GAP;

    /// The problem's mark and `reason` in `width`, wrapped under itself.
    pub(super) fn new(ui: &Ui, width: f32, reason: &str) -> Self {
        let reason = without_system_codes(reason).into_owned();
        let ink = Tokens::get(ui.ctx()).color.err;
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let wrap = (width - super::PROBLEM_MARK_ADVANCE).max(1.0);
        let galley = ui.painter().layout(reason.clone(), font.clone(), ink, wrap);
        let first_line = ui
            .painter()
            .layout_no_wrap("Ag".to_owned(), font, ink)
            .size()
            .y;
        Self {
            reason,
            galley,
            first_line,
        }
    }

    pub(super) fn height(&self) -> f32 {
        self.galley.size().y + 2.0 * Self::AIR
    }

    /// Paint it from `at`, its room's top left corner, and have `response`,
    /// the room's, say it.
    pub(super) fn paint(self, ui: &Ui, at: egui::Pos2, response: &Response) {
        use super::{PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, paint_problem_mark};
        let top = at.y + Self::AIR;
        let mark = egui::Rect::from_center_size(
            egui::pos2(at.x + PROBLEM_MARK_SIDE * 0.5, top + self.first_line * 0.5),
            vec2(PROBLEM_MARK_SIDE, PROBLEM_MARK_SIDE),
        );
        paint_problem_mark(ui.painter(), mark, Problem::Failure);
        ui.painter().galley(
            egui::pos2(at.x + PROBLEM_MARK_ADVANCE, top),
            self.galley,
            Tokens::get(ui.ctx()).color.err,
        );
        let reason = self.reason;
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &reason));
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Status);
            node.set_label(reason);
            node.set_live(egui::accesskit::Live::Polite);
        });
    }
}

/// A mono well `width` wide with `unit` inside its trailing edge, at the
/// control height, or at a compact button's with its value centred; `hint`
/// stands in for an empty value where there is one.
fn unit_well(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    width: f32,
    unit: &str,
    compact: bool,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let value_font = theme::field_mono();
    let unit_galley = ui.painter().layout_no_wrap(
        unit.to_owned(),
        theme::sans(value_font.size, FontWeight::Regular),
        t.color.text_faint,
    );
    let trailing = (UNIT_INSET + unit_galley.size().x + UNIT_GAP).min(f32::from(i8::MAX));
    let (height, rim) = if compact {
        (super::compact_height(&t.metrics), 0)
    } else {
        (t.metrics.ctl_h, 4)
    };
    let margin = egui::Margin {
        left: tokens::FIELD_TEXT_INSET as i8,
        right: trailing as i8,
        top: rim,
        bottom: rim,
    };
    let edit = crate::panels::hinted_edit(value, hint)
        .font(value_font.clone())
        .margin(margin);
    let edit = if compact {
        edit.vertical_align(egui::Align::Center)
    } else {
        edit
    };
    let response = ui.add_sized(vec2(width, height), edit);
    name_control(ui, &response, label);
    // On the value's baseline: the well sets its text at its top margin, or
    // centres it, and the two faces sit differently in their rows.
    let probe = ui
        .painter()
        .layout_no_wrap("0".to_owned(), value_font, t.color.text);
    let text_top = if compact {
        (response.rect.height() - probe.size().y) * 0.5
    } else {
        f32::from(margin.top)
    };
    let baseline = response.rect.top() + text_top + first_baseline(&probe);
    ui.painter().with_clip_rect(response.rect).galley(
        egui::pos2(
            response.rect.right() - UNIT_INSET - unit_galley.size().x,
            baseline - first_baseline(&unit_galley),
        ),
        unit_galley,
        t.color.text_faint,
    );
    response
}

/// Where a laid-out line's baseline sits below the top of its galley.
fn first_baseline(galley: &egui::Galley) -> f32 {
    galley.rows.first().map_or(0.0, |placed| {
        placed.pos.y
            + placed
                .row
                .glyphs
                .first()
                .map_or(placed.row.size.y, |glyph| glyph.pos.y)
    })
}

/// An inspector form row: dimmed label in a fixed column, editable mono
/// value filling the remainder. Returns the edit response.
pub fn input_row(ui: &mut Ui, label: &str, value: &mut String) -> Response {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let row_h = t.metrics.row_h;
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), row_h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (label_rect, _) =
                ui.allocate_exact_size(vec2(LABEL_COL, row_h), egui::Sense::hover());
            ui.painter().text(
                egui::pos2(label_rect.left(), label_rect.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                theme::sans(tokens::FS_1, FontWeight::Regular),
                c.text_dim,
            );
            mono_input(ui, label, value, ui.available_width())
        },
    )
    .inner
}

/// A key-value row: dimmed key left, mono value right, at the size a field
/// beside it holds its value.
pub fn kv_row(ui: &mut Ui, key: &str, value: &str) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    painter.text(
        egui::pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        key,
        theme::sans(tokens::FS_1, FontWeight::Regular),
        c.text_dim,
    );
    painter.text(
        egui::pos2(rect.right(), rect.center().y),
        egui::Align2::RIGHT_CENTER,
        value,
        theme::field_mono(),
        c.text,
    );
}

/// A read-only row of a form: dimmed key in the input rows' label column, mono
/// value where their fields start.
pub fn value_row(ui: &mut Ui, key: &str, value: &str) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let row_h = t.metrics.row_h;
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), row_h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (key_rect, _) =
                ui.allocate_exact_size(vec2(LABEL_COL, row_h), egui::Sense::hover());
            ui.painter().text(
                egui::pos2(key_rect.left(), key_rect.center().y),
                egui::Align2::LEFT_CENTER,
                key,
                theme::sans(tokens::FS_1, FontWeight::Regular),
                c.text_dim,
            );
            let (value_rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), row_h), egui::Sense::hover());
            let font = theme::field_mono();
            let shown = crate::panels::elide_text(ui, value, &font, value_rect.width());
            ui.painter().text(
                egui::pos2(value_rect.left(), value_rect.center().y),
                egui::Align2::LEFT_CENTER,
                shown,
                font,
                c.text,
            );
            crate::panels::announce_row(ui, &response, key, value);
        },
    );
}

/// A labelled on/off row. Returns `true` if the value changed.
///
/// The control is this design system's switch, carried on a tree row so the
/// label column lines up with the input rows beside it. It painted a tick box
/// until the row it delegates to stopped: every boolean in the product reads as
/// the same control now, including the ones a narrow editor column falls back
/// to here for.
pub fn switch_row(ui: &mut Ui, label: &str, value: &mut bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let row = super::tree::TreeRow::new(label)
        .switch(value)
        .height(t.metrics.row_h);
    row.show(ui).switch_changed
}

/// A labeled chip-choice row for small enums (sweep type, distribution).
/// Returns `true` if the selection changed.
pub fn choice_row(ui: &mut Ui, label: &str, options: &[&str], value: &mut usize) -> bool {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let row_h = t.metrics.row_h;
    let mut changed = false;
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), row_h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let (label_rect, _) =
                ui.allocate_exact_size(vec2(LABEL_COL + 4.0, row_h), egui::Sense::hover());
            ui.painter().text(
                egui::pos2(label_rect.left(), label_rect.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                theme::sans(tokens::FS_1, FontWeight::Regular),
                c.text_dim,
            );
            for (idx, option) in options.iter().enumerate() {
                if super::chip(ui, option, *value == idx).clicked() {
                    *value = idx;
                    changed = true;
                }
            }
        },
    );
    changed
}

/// A stacked label above its field, painted as written (sentence case).
///
/// Sans, like a property row's label: a mono label over a mono value reads
/// as one run of code once case no longer sets the label apart.
pub fn field_label<R>(ui: &mut Ui, label: &str, content: impl FnOnce(&mut Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new(label)
            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
            .color(t.color.text_dim),
    );
    ui.add_space(4.0);
    content(ui)
}
