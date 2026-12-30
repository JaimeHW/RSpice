//! The compact command form: the surface a schematic command wears when it
//! has to ask something before it arms a canvas tool.
//!
//! A placement command asks three or four questions, and the honest shape for
//! three or four questions is a 420 pt card with three or four rows in it.
//! What this module removes, relative to the 760 pt transaction surface these
//! forms used to borrow, is everything that was not one of those questions: a
//! constant kicker, a hand-drawn preview of an object the canvas already draws
//! for real under the pointer, cards restating the same three sentences on
//! every form, and a two-step discard for a draft that owns nothing.
//!
//! Two invariants are worth stating, because both are things a reader only
//! notices when they are missing:
//!
//! - The status is stated under the last row, over the buttons, and the
//!   form keeps the room it took, so nothing moves under the pointer as a
//!   draft becomes valid. A form whose
//!   refusals are each about one field states them in that field's line
//!   instead, which is always there.
//! - Every control is named to AccessKit by the label its row states. The
//!   labels here are painted, not laid out as widgets, so nothing else would
//!   name them.

use egui::{Align, Color32, Context, Id, Key, Layout, Modifiers, Rect, Response, Ui, pos2, vec2};

use crate::panels::{WorkbenchIcon, icon_button};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

use super::dialog::{
    DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize,
};
use super::form;
use super::searchable_select::{SelectGroup, searchable_select};
use super::segmented::{SegmentedWidth, segmented};
use super::select::{SelectOutput, select, select_with_disabled_response, select_with_response};

/// Air between a row's label column and its control.
const LABEL_GAP: f32 = 8.0;
/// Air between two rows.
const ROW_GAP: f32 = 8.0;
/// Air between a control and the derived line that reads off it.
const DERIVED_GAP: f32 = 4.0;
/// One derived line, at `FS_0`.
const DERIVED_LINE_H: f32 = 14.0;
/// Below this content width a label no longer fits beside its control, and the
/// rows stack instead of shrinking the control into unusability.
const STACKED_MAX_WIDTH: f32 = 300.0;
/// Air between a stacked row's label and its control.
const STACKED_LABEL_GAP: f32 = 4.0;
/// Where a value starts inside its control: the inset a select and a text
/// field give the value they show. A read-only value starts there too, so
/// every value in a form starts at one x.
const VALUE_INSET: f32 = 8.0;
/// One further line of a multi-line field, past the first.
const MULTILINE_LINE_H: f32 = 17.0;
/// A whole-number field: wide enough for four digits and its drag affordance,
/// narrow enough to leave the bounds beside it on one line.
const NUMBER_FIELD_W: f32 = 64.0;
/// A typed number with its unit: a dozen characters of mantissa, exponent and
/// sign, and room for a short unit inside the field's end.
const QUANTITY_FIELD_W: f32 = 120.0;
/// Air between a quantity's digits and the unit set inside its field.
const UNIT_GAP: f32 = 4.0;
/// One line of a set of checks or choices, and one entry of a list, under a
/// fine pointer. These are words beside a mark, not inputs, so they take less
/// than a field; under a finger every line is a full control tall.
const MARK_LINE_H: f32 = 22.0;
/// A check box's side, and a choice circle's diameter.
const MARK_SIDE: f32 = 14.0;
/// Air between a mark and its words.
const MARK_GAP: f32 = 6.0;
/// Air between two columns of a set of checks or choices.
const MARK_COLUMN_GAP: f32 = 16.0;
/// Air between the two axes of a point row.
const POINT_GAP: f32 = 8.0;
/// Entries a list shows before it scrolls inside its own row.
const LIST_VISIBLE_ENTRIES: usize = 5;
/// Air between a list's last entry and the field that adds the next.
const LIST_ADD_GAP: f32 = 4.0;
/// Air between a list's add field and its add button: the kit's control
/// gap, as between any two controls on a row.
const LIST_BUTTON_GAP: f32 = tokens::SP_3;
/// Air between two columns of a table.
const TABLE_COLUMN_GAP: f32 = 16.0;

/// The words a list row shows besides its label. See [`FormRows::list`].
#[derive(Debug, Clone, Copy)]
pub struct ListWords<'a> {
    /// The add field's hint: the shape of one entry.
    pub hint: &'a str,
    /// The remove buttons' verb; each is named this and the entry it removes.
    pub remove: &'a str,
    /// A button at the end of the field that picks an entry, such as a
    /// folder, by its icon and its name.
    pub pick: Option<(WorkbenchIcon, &'a str)>,
}

/// What the reader did to a list row this frame. See [`FormRows::list`].
#[derive(Debug, Clone)]
pub struct ListEdit {
    /// The field that takes the next entry. Its line, written by
    /// [`FormRows::field_line`], names it.
    pub field: Response,
    /// Enter or Apply requested a commit. The caller validates the draft.
    pub add: bool,
    /// The entry whose remove button was pressed.
    pub remove: Option<usize>,
    /// Remove the entry at the first index and insert it at the second.
    pub moved: Option<(usize, usize)>,
    /// The field's pick button was pressed.
    pub pick: bool,
}

/// What the one-line slot under a field says. See [`FormRows::field_line`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldLine<'a> {
    /// Nothing yet. The slot keeps its height and stays blank.
    Blank,
    /// What the field's value declares, in words: a derived line in the body
    /// face.
    Derived(&'a str),
    /// What the field's value works out to, when the line is itself a value:
    /// a derived line in the mono face, as values are set.
    Value(&'a str),
    /// Why the field's value is refused, in the error colour.
    Error(&'a str),
}

/// The rows of one command form, laid out on a fixed label column.
///
/// Row kinds are added as a form needs them. There is no generic "widget row":
/// a row is a labelled control of a known kind, so the geometry below is the
/// only geometry any of these forms can have.
pub struct FormRows<'u> {
    ui: &'u mut Ui,
    label_col: f32,
    stacked: bool,
    started: bool,
    /// Air the row above held back under its ink, which the gap to the next
    /// row gives back: see [`Self::check_columns`].
    owed: f32,
    /// How far into the control column the row above starts its words: a
    /// plain value's stand where a field's text does, and a line derived from
    /// it under them.
    words_at: f32,
}

impl<'u> FormRows<'u> {
    fn new(ui: &'u mut Ui, label_col: f32) -> Self {
        let stacked = ui.available_width() < STACKED_MAX_WIDTH;
        ui.spacing_mut().item_spacing.y = 0.0;
        // egui sets a field's hint in `weak_text_color`, which it derives by
        // fading the body tone, and overwrites any colour stated on the hint
        // itself. Derived, a hint landed darker than the labels in light mode
        // and brighter than them in dark: it read as a value already typed.
        // Stated for the form's body, it is the palette's faint tone.
        ui.visuals_mut().weak_text_color = Some(Tokens::get(ui.ctx()).color.text_faint);
        Self {
            ui,
            label_col,
            stacked,
            started: false,
            owed: 0.0,
            words_at: 0.0,
        }
    }

    /// Rows laid straight into `ui` on the form's own label column, for a
    /// dialog that sets a form's rows among parts of its own, such as one
    /// step of a review: they read as the rows of every [`CommandForm`].
    pub fn in_ui(ui: &'u mut Ui) -> Self {
        Self::new(ui, form::LABEL_COL)
    }

    /// Keep the last preview in place during a refresh, while preventing
    /// choices based on stale results. Only controls in this group are dimmed.
    pub fn group_enabled(&mut self, enabled: bool, draw: impl FnOnce(&mut FormRows<'_>)) {
        if enabled {
            draw(self);
            return;
        }
        self.ui.add_enabled_ui(false, |ui| {
            let mut group = FormRows {
                ui,
                label_col: self.label_col,
                stacked: self.stacked,
                started: self.started,
                owed: self.owed,
                words_at: self.words_at,
            };
            draw(&mut group);
            self.started = group.started;
            self.owed = group.owed;
            self.words_at = group.words_at;
        });
    }

    /// The air over what comes next: `gap`, and whatever the row above held
    /// back.
    fn gap(&mut self, gap: f32) {
        let owed = std::mem::take(&mut self.owed);
        self.ui.add_space(gap + owed);
    }

    /// The air over a row, which the first row leaves to the body's inset.
    fn begin_field(&mut self, gap: f32) {
        if self.started {
            self.gap(gap);
        }
        self.started = true;
        self.words_at = 0.0;
    }

    /// The x offset a derived line and a stacked control start at.
    fn control_indent(&self) -> f32 {
        if self.stacked {
            0.0
        } else {
            self.label_col + LABEL_GAP
        }
    }

    /// Open one row: the gap above it, then its label, then its control.
    fn row<R>(&mut self, label: &str, control: impl FnOnce(&mut Ui, f32) -> R) -> R {
        self.row_trimmed(label, 0.0, control)
    }

    /// [`Self::row`], laid out `trim` shorter at its top. The label is still
    /// centred where the whole row would centre it, so a control that does
    /// the same keeps its words level with the label.
    fn row_trimmed<R>(
        &mut self,
        label: &str,
        trim: f32,
        control: impl FnOnce(&mut Ui, f32) -> R,
    ) -> R {
        self.row_inset(label, trim, 0.0, control)
    }

    /// [`Self::row_trimmed`], laid out `bottom` shorter at its foot too.
    fn row_inset<R>(
        &mut self,
        label: &str,
        trim: f32,
        bottom: f32,
        control: impl FnOnce(&mut Ui, f32) -> R,
    ) -> R {
        self.begin_field(ROW_GAP);
        let t = Tokens::get(self.ui.ctx());
        let row_h = t.metrics.ctl_h;
        let full_width = self.ui.available_width();
        if self.stacked {
            self.paint_label(label);
            self.ui.add_space(STACKED_LABEL_GAP);
            return self
                .ui
                .allocate_ui_with_layout(
                    vec2(full_width, row_h),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| control(ui, full_width),
                )
                .inner;
        }
        let label_col = self.label_col;
        let laid_h = row_h - trim - bottom;
        self.ui
            .allocate_ui_with_layout(
                vec2(full_width, laid_h),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = LABEL_GAP;
                    let (label_rect, _) =
                        ui.allocate_exact_size(vec2(label_col, laid_h), egui::Sense::hover());
                    let whole = Rect::from_min_size(
                        pos2(label_rect.left(), label_rect.top() - trim),
                        vec2(label_col, row_h),
                    );
                    paint_row_label(ui, label, whole);
                    let width = ui.available_width();
                    control(ui, width)
                },
            )
            .inner
    }

    /// A caption over a hairline, opening a named group of the rows after it.
    pub fn section(&mut self, title: &str) {
        self.begin_field(ROW_GAP * 2.0);
        let t = Tokens::get(self.ui.ctx());
        let width = self.ui.available_width();
        let (rect, response) = self
            .ui
            .allocate_exact_size(vec2(width, DERIVED_LINE_H + 2.0), egui::Sense::hover());
        self.ui.painter().text(
            pos2(rect.left(), rect.top()),
            egui::Align2::LEFT_TOP,
            title,
            theme::sans(tokens::FS_0, FontWeight::Medium),
            t.color.text_dim,
        );
        self.ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, self.ui.is_enabled(), title)
        });
    }

    /// A stacked row's label, above its control.
    fn paint_label(&mut self, label: &str) {
        let width = self.ui.available_width();
        let (rect, _) = self
            .ui
            .allocate_exact_size(vec2(width, DERIVED_LINE_H), egui::Sense::hover());
        paint_row_label(self.ui, label, rect);
    }

    /// One single-line mono text field.
    ///
    /// A field that takes focus from the keyboard rather than a click shows its
    /// content selected, so a prefilled name is replaced by typing over it and
    /// a click still lands the caret where it was aimed.
    pub fn text(&mut self, label: &str, id: Id, value: &mut String, hint: &str) -> Response {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let response = ui.add_sized(
                vec2(width, t.metrics.ctl_h),
                egui::TextEdit::singleline(value)
                    .id(id)
                    .font(theme::field_mono())
                    .text_color(t.color.text)
                    .hint_text(hint)
                    .vertical_align(Align::Center)
                    .margin(egui::Margin::symmetric(8, 4)),
            );
            form::name_control(ui, &response, label);
            select_all_until_focused(ui, &response, value);
            response
        })
    }

    /// [`Self::text`] in the body face, for a name or a description a reader
    /// writes in words beside a select, which shows its value in that face:
    /// one face down the form, the field as tall as the select and ending
    /// where it ends.
    pub fn text_sans(&mut self, label: &str, id: Id, value: &mut String, hint: &str) -> Response {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let response = form::text_field(
                ui,
                egui::TextEdit::singleline(value)
                    .id(id)
                    .font(theme::field_sans())
                    .text_color(t.color.text)
                    .hint_text(hint)
                    .margin(egui::Margin::symmetric(8, 4)),
                width,
            );
            form::name_control(ui, &response, label);
            select_all_until_focused(ui, &response, value);
            response
        })
    }

    /// One typed number in a field sized for a number rather than the whole
    /// control column, its `unit` set inside the field's end, and `note`
    /// after the field: what an empty field stands for, where the hint inside
    /// a field that short cannot hold it. An empty `unit` or `note` sets none.
    pub fn quantity(
        &mut self,
        label: &str,
        id: Id,
        value: &mut String,
        hint: &str,
        unit: &str,
        note: &str,
    ) -> Response {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let font = theme::field_mono();
            let unit_w = if unit.is_empty() {
                0.0
            } else {
                ui.fonts_mut(|fonts| {
                    fonts
                        .layout_no_wrap(unit.to_owned(), font.clone(), t.color.text_dim)
                        .size()
                        .x
                }) + UNIT_GAP
            };
            let response = ui.add_sized(
                vec2(QUANTITY_FIELD_W.min(width), t.metrics.ctl_h),
                egui::TextEdit::singleline(value)
                    .id(id)
                    .font(font.clone())
                    .text_color(t.color.text)
                    .hint_text(hint)
                    .vertical_align(Align::Center)
                    .margin(egui::Margin {
                        left: 8,
                        right: (8.0 + unit_w).ceil().min(f32::from(i8::MAX)) as i8,
                        top: 4,
                        bottom: 4,
                    }),
            );
            if !unit.is_empty() {
                ui.painter().text(
                    pos2(response.rect.right() - 8.0, response.rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    unit,
                    font,
                    t.color.text_dim,
                );
            }
            form::name_control(ui, &response, label);
            select_all_until_focused(ui, &response, value);
            if !note.is_empty() {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(note)
                            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                            .color(t.color.text_faint),
                    )
                    .truncate(),
                );
            }
            response
        })
    }

    /// One bounded whole number, with what the engine will accept stated
    /// after it.
    ///
    /// The words are the bounds, not a restatement of the control: a port
    /// that may be left out says so there, where the reader is choosing.
    pub fn number(
        &mut self,
        label: &str,
        value: &mut usize,
        range: std::ops::RangeInclusive<usize>,
        allowed: &str,
    ) -> Response {
        self.row(label, |ui, _| {
            let t = Tokens::get(ui.ctx());
            // A drag value has no colour of its own to state; its value is
            // set in the text tone as every typed value is.
            let response = ui
                .scope(|ui| {
                    ui.visuals_mut().override_text_color = Some(t.color.text);
                    ui.add_sized(
                        vec2(NUMBER_FIELD_W, t.metrics.ctl_h),
                        egui::DragValue::new(value).range(range).speed(1.0),
                    )
                })
                .inner;
            form::name_control(ui, &response, label);
            ui.label(
                egui::RichText::new(allowed)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_dim),
            );
            response
        })
    }

    /// One multi-line prose field, `lines` controls tall, in the body face.
    ///
    /// For the one value in this family that is prose rather than a name: a
    /// design note's text, where a line break is content the model keeps. A
    /// form holding one of these hands Enter to the body with
    /// [`CommandForm::primary_on_enter`].
    pub fn text_multiline(
        &mut self,
        label: &str,
        id: Id,
        value: &mut String,
        hint: &str,
        lines: usize,
    ) -> Response {
        let t = Tokens::get(self.ui.ctx());
        let first_line_h = t.metrics.ctl_h;
        let height = first_line_h + MULTILINE_LINE_H * lines.saturating_sub(1) as f32;
        self.block(label, first_line_h, |ui, width| {
            let response = ui.add_sized(
                vec2(width, height),
                egui::TextEdit::multiline(value)
                    .id(id)
                    .font(theme::field_sans())
                    .text_color(t.color.text)
                    .hint_text(hint)
                    .margin(egui::Margin::symmetric(8, 4)),
            );
            form::name_control(ui, &response, label);
            response
        })
    }

    /// A drawing `height` tall across the control column, framed as a field
    /// is: what an import will make, shown before it is made. `draw` paints
    /// into the rectangle inside the frame; `spoken` is what a screen reader
    /// hears of it.
    pub fn drawing(
        &mut self,
        label: &str,
        height: f32,
        spoken: &str,
        draw: impl FnOnce(&egui::Painter, egui::Rect),
    ) {
        let t = Tokens::get(self.ui.ctx());
        self.block(label, t.metrics.ctl_h, |ui, width| {
            let (rect, response) =
                ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect(
                rect,
                t.radius,
                t.color.canvas_bg,
                egui::Stroke::new(1.0, t.color.border),
                egui::StrokeKind::Inside,
            );
            draw(&painter, rect.shrink(8.0));
            let spoken = format!("{label}: {spoken}");
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
            });
        });
    }

    /// One point: its X and Y side by side in the control column, for a form
    /// that enters exact geometry. Returns the two fields in that order.
    pub fn point(
        &mut self,
        label: &str,
        id: Id,
        x: &mut String,
        y: &mut String,
    ) -> (Response, Response) {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let field = ((width - POINT_GAP) * 0.5).max(1.0);
            ui.spacing_mut().item_spacing.x = POINT_GAP;
            let axis = |ui: &mut Ui, axis: &str, value: &mut String| {
                let response = ui.add_sized(
                    vec2(field, t.metrics.ctl_h),
                    egui::TextEdit::singleline(value)
                        .id(id.with(axis))
                        .font(theme::field_mono())
                        .text_color(t.color.text)
                        .hint_text(axis)
                        .vertical_align(Align::Center)
                        .margin(egui::Margin::symmetric(8, 4)),
                );
                form::name_control(ui, &response, &format!("{label} {axis}"));
                response
            };
            let x = axis(ui, "X", x);
            let y = axis(ui, "Y", y);
            (x, y)
        })
    }

    /// A name and one choice about it side by side in the control column,
    /// each half of it: a port's name and its direction, say. Returns the
    /// field, and the option picked this frame.
    pub fn text_with_select(
        &mut self,
        label: &str,
        id: Id,
        value: &mut String,
        choice_label: &str,
        selected: &str,
        options: &[String],
    ) -> (Response, Option<usize>) {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let half = ((width - POINT_GAP) * 0.5).max(1.0);
            ui.spacing_mut().item_spacing.x = POINT_GAP;
            let field = ui.add_sized(
                vec2(half, t.metrics.ctl_h),
                egui::TextEdit::singleline(value)
                    .id(id)
                    .font(theme::field_mono())
                    .text_color(t.color.text)
                    .vertical_align(Align::Center)
                    .margin(egui::Margin::symmetric(8, 4)),
            );
            form::name_control(ui, &field, label);
            select_all_until_focused(ui, &field, value);
            let salt = format!("{:?}", id.with("choice"));
            let choice = select_with_response(
                ui,
                &salt,
                &format!("{label} {choice_label}"),
                selected,
                options,
                half,
            );
            (field, choice.picked)
        })
    }

    /// One contiguous group of exclusive options across the whole control
    /// column in equal segments: as wide as the fields above it, with its
    /// options standing in the columns a [`Self::check_columns`] row of as
    /// many checks uses. Returns `true` when the selection changed this frame.
    pub fn segmented_columns(
        &mut self,
        label: &str,
        id_salt: &'static str,
        options: &[&str],
        selected: &mut usize,
    ) -> bool {
        self.row(label, |ui, _| {
            segmented(ui, id_salt, options, selected, SegmentedWidth::Equal)
        })
    }

    /// [`Self::segmented_columns`] cut into `columns` equal segments however
    /// few options it holds, the options taking the first of them. Related
    /// rows whose sets differ by an option or two keep each shared option in
    /// one column, so the eye reads straight down them: an edge type and a
    /// second edge type that may also be "same".
    pub fn segmented_in_columns(
        &mut self,
        label: &str,
        id_salt: impl egui::AsIdSalt,
        options: &[&str],
        selected: &mut usize,
        columns: usize,
    ) -> bool {
        self.row(label, |ui, width| {
            let columns = columns.max(options.len()).max(1);
            let span = width * options.len() as f32 / columns as f32;
            let height = Tokens::get(ui.ctx()).metrics.ctl_h;
            ui.allocate_ui_with_layout(
                vec2(span, height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.push_id(id_salt, |ui| {
                        segmented(ui, "segments", options, selected, SegmentedWidth::Equal)
                    })
                    .inner
                },
            )
            .inner
        })
    }

    /// One dropdown. Returns the picked index when the reader picked one.
    pub fn select(
        &mut self,
        label: &str,
        id_salt: &str,
        selected: &str,
        options: &[String],
    ) -> Option<usize> {
        self.row(label, |ui, width| {
            select(ui, id_salt, label, selected, options, width)
        })
    }

    /// [`Self::select`] with the one action it offers at the row's end, such
    /// as taking its value from somewhere else on screen. Returns the picked
    /// index, and whether the action was pressed.
    pub fn select_with_action(
        &mut self,
        label: &str,
        id_salt: &str,
        selected: &str,
        options: &[String],
        action: &str,
    ) -> (Option<usize>, bool) {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            ui.allocate_ui_with_layout(
                vec2(width, t.metrics.ctl_h),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = LABEL_GAP;
                    let pressed = super::Button::new(action).show(ui).clicked();
                    let field = ui.available_width().max(1.0);
                    let picked = select(ui, id_salt, label, selected, options, field);
                    (picked, pressed)
                },
            )
            .inner
        })
    }

    /// [`Self::select`] with the control itself, for a form whose only row is
    /// the dropdown and which therefore has to be able to give it the caret.
    pub fn select_with_response(
        &mut self,
        label: &str,
        id_salt: &str,
        selected: &str,
        options: &[String],
    ) -> SelectOutput {
        self.row(label, |ui, width| {
            select_with_response(ui, id_salt, label, selected, options, width)
        })
    }

    /// [`Self::select_with_response`] with choices the reader can see but not
    /// pick, each listed with the reason it is unavailable.
    pub fn select_with_disabled(
        &mut self,
        label: &str,
        id_salt: &str,
        selected: &str,
        options: &[String],
        disabled: &[(usize, &'static str)],
    ) -> SelectOutput {
        self.row(label, |ui, width| {
            select_with_disabled_response(ui, id_salt, label, selected, options, disabled, width)
        })
    }

    /// One dropdown over a long, grouped list, with a search field at the top
    /// of the list. Returns `(group, option)` when the reader picked one.
    pub fn searchable_select(
        &mut self,
        label: &str,
        id_salt: &str,
        selected: &str,
        groups: &[SelectGroup<'_>],
        query: &mut String,
    ) -> Option<(usize, usize)> {
        self.row(label, |ui, width| {
            searchable_select(ui, id_salt, label, selected, groups, query, width)
        })
    }

    /// One read-only fact, on the same grid as the controls: its label in the
    /// label column, its value where a control's value would start, at the
    /// size a field holds its value. What a form acts on is stated in a row,
    /// never in an unlabelled line above it.
    pub fn value(&mut self, label: &str, value: &str) {
        self.value_row(label, value, theme::field_sans());
        self.words_at = VALUE_INSET;
    }

    /// [`Self::value`] for a path or an identifier, which is set in mono. A
    /// value too long for the row is shortened from the middle, so both ends
    /// of a path survive.
    pub fn value_mono(&mut self, label: &str, value: &str) {
        self.value_row(label, value, theme::field_mono());
        self.words_at = VALUE_INSET;
    }

    fn value_row(&mut self, label: &str, value: &str, font: egui::FontId) {
        let trim = if self.started || self.stacked {
            0.0
        } else {
            fact_trim(self.ui, &font)
        };
        self.row_trimmed(label, trim, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let (rect, response) =
                ui.allocate_exact_size(vec2(width, t.metrics.ctl_h - trim), egui::Sense::hover());
            let shown = middle_elided(ui, value, &font, t.color.text, width - VALUE_INSET);
            let elided = shown != value;
            ui.painter().text(
                egui::pos2(rect.left() + VALUE_INSET, rect.center().y - trim * 0.5),
                egui::Align2::LEFT_CENTER,
                shown,
                font,
                t.color.text,
            );
            // `widget_info` gives the node its bounds; a node built without
            // them is dropped by every consumer of the tree, so the fact was
            // painted and never read.
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), label)
            });
            let (label, value) = (label.to_owned(), value.to_owned());
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_role(egui::accesskit::Role::Label);
                node.set_label(label.clone());
                node.set_value(value.clone());
            });
            if elided {
                response.on_hover_text(value);
            }
        });
    }

    /// A computed line under the control it reads off, indented to the control
    /// column. It states what the draft above it declares, and nothing that is
    /// true of every draft.
    ///
    /// It wraps rather than eliding: what it says is the *content* of the
    /// draft, and half of it is not worth having. It is words, so it is set
    /// in the body face; [`Self::derived_mono`] sets names as a deck writes
    /// them.
    pub fn derived(&mut self, text: &str) {
        self.derived_in(text, theme::sans(tokens::FS_0, FontWeight::Regular));
    }

    /// [`Self::derived`] for a line that is names or code as a deck writes
    /// them, such as the conductors a slice resolves to: set in mono.
    pub fn derived_mono(&mut self, text: &str) {
        self.derived_in(text, theme::mono(tokens::FS_0, FontWeight::Regular));
    }

    /// [`Self::derived`] held to one line: a text longer than the control
    /// column is cut at its end, with the whole of it on hover. For prose the
    /// reader reads once, such as what a picked function does, which would
    /// otherwise spend several lines of every form on it.
    pub fn derived_line(&mut self, text: &str) {
        let t = Tokens::get(self.ui.ctx());
        let indent = self.control_indent();
        self.gap(DERIVED_GAP);
        let full_width = self.ui.available_width();
        let width = (full_width - indent).max(1.0);
        let mut job = egui::text::LayoutJob::single_section(
            text.to_owned(),
            egui::TextFormat {
                font_id: theme::sans(tokens::FS_0, FontWeight::Regular),
                color: t.color.text_faint,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: width,
            max_rows: 1,
            break_anywhere: false,
            overflow_character: Some('…'),
        };
        let galley = self.ui.fonts_mut(|fonts| fonts.layout_job(job));
        let elided = galley.elided;
        let (rect, response) = self
            .ui
            .allocate_exact_size(vec2(full_width, DERIVED_LINE_H), egui::Sense::hover());
        self.ui.painter().galley(
            pos2(
                rect.left() + indent,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            t.color.text_faint,
        );
        let value = text.to_owned();
        self.ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Label);
            node.set_value(value.clone());
            node.set_bounds(egui::accesskit::Rect {
                x0: rect.min.x.into(),
                y0: rect.min.y.into(),
                x1: rect.max.x.into(),
                y1: rect.max.y.into(),
            });
        });
        if elided {
            response.on_hover_text(text);
        }
    }

    fn derived_in(&mut self, text: &str, font_id: egui::FontId) {
        let t = Tokens::get(self.ui.ctx());
        let indent = self.control_indent() + self.words_at;
        self.gap(DERIVED_GAP);
        let full_width = self.ui.available_width();
        let width = (full_width - indent).max(1.0);
        let mut job = egui::text::LayoutJob::single_section(
            text.to_owned(),
            egui::TextFormat {
                font_id,
                color: t.color.text_faint,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: width,
            ..Default::default()
        };
        let galley = self.ui.fonts_mut(|fonts| fonts.layout_job(job));
        let height = galley.size().y.max(DERIVED_LINE_H);
        let (rect, response) = self
            .ui
            .allocate_exact_size(vec2(full_width, height), egui::Sense::hover());
        let text_rect =
            egui::Rect::from_min_size(egui::pos2(rect.left() + indent, rect.top()), galley.size());
        self.ui
            .painter()
            .galley(text_rect.min, galley, t.color.text_faint);
        // Painted text alone is silent: the line is read as the label it
        // shows, where it shows it.
        let label = text.to_owned();
        self.ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Label);
            node.set_label(label);
            node.set_bounds(egui::accesskit::Rect {
                x0: text_rect.min.x.into(),
                y0: text_rect.min.y.into(),
                x1: text_rect.max.x.into(),
                y1: text_rect.max.y.into(),
            });
        });
    }

    /// The one-line slot under the field `field` names: blank, what the
    /// field's value declares, or why it is refused, in the error colour.
    ///
    /// The slot is present whatever it says, so nothing below it moves while
    /// the field is typed in, and a refusal stands under the field it is about
    /// instead of in the form's status line, which is left for a failure that
    /// belongs to no field. What the value declares starts where the value
    /// does; a refusal is a sentence, and has the whole row, its label's
    /// width included. A line too long for its room is
    /// shortened from the middle, with the whole of it on hover. A refusal
    /// also marks the field invalid and becomes its description, so a screen
    /// reader that never leaves the field still hears it.
    pub fn field_line(&mut self, field: Option<Id>, line: FieldLine<'_>) {
        self.gap(DERIVED_GAP);
        let t = Tokens::get(self.ui.ctx());
        let indent = match line {
            FieldLine::Error(_) => 0.0,
            FieldLine::Blank | FieldLine::Derived(_) | FieldLine::Value(_) => self.control_indent(),
        };
        let full_width = self.ui.available_width();
        let width = (full_width - indent).max(1.0);
        let (rect, response) = self
            .ui
            .allocate_exact_size(vec2(full_width, DERIVED_LINE_H), egui::Sense::hover());
        let (text, font, color) = match line {
            FieldLine::Blank => return,
            FieldLine::Derived(text) => (
                text,
                theme::sans(tokens::FS_0, FontWeight::Regular),
                t.color.text_faint,
            ),
            FieldLine::Value(text) => (
                text,
                theme::mono(tokens::FS_0, FontWeight::Regular),
                t.color.text_faint,
            ),
            FieldLine::Error(text) => {
                mark_invalid(self.ui.ctx(), field, text);
                (
                    text,
                    theme::sans(tokens::FS_0, FontWeight::Regular),
                    t.color.err,
                )
            }
        };
        let shown = middle_elided(self.ui, text, &font, color, width);
        let elided = shown != text;
        self.ui.painter().text(
            egui::pos2(rect.left() + indent, rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            font,
            color,
        );
        let value = text.to_owned();
        // A hover-only allocation gets no bounds of its own, and a line a
        // reader cannot locate is a line they cannot tell belongs to its field.
        self.ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Label);
            node.set_value(value.clone());
            node.set_bounds(egui::accesskit::Rect {
                x0: rect.min.x.into(),
                y0: rect.min.y.into(),
                x1: rect.max.x.into(),
                y1: rect.max.y.into(),
            });
        });
        if elided {
            response.on_hover_text(text);
        }
    }

    /// Open a row whose control is more than one line tall. The label sits
    /// beside the control's first line, `first_line_h` tall, so it reads
    /// level with the first thing it names; the control takes the column
    /// below it, top down.
    fn block<R>(
        &mut self,
        label: &str,
        first_line_h: f32,
        control: impl FnOnce(&mut Ui, f32) -> R,
    ) -> R {
        self.begin_field(ROW_GAP);
        let full_width = self.ui.available_width();
        let column = |ui: &mut Ui, width: f32| {
            ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 0.0;
                control(ui, width)
            })
            .inner
        };
        if self.stacked {
            self.paint_label(label);
            self.ui.add_space(STACKED_LABEL_GAP);
            return column(self.ui, full_width);
        }
        let label_col = self.label_col;
        self.ui
            .allocate_ui_with_layout(
                vec2(full_width, first_line_h),
                Layout::left_to_right(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = LABEL_GAP;
                    let (label_rect, _) =
                        ui.allocate_exact_size(vec2(label_col, first_line_h), egui::Sense::hover());
                    paint_row_label(ui, label, label_rect);
                    let width = ui.available_width();
                    column(ui, width)
                },
            )
            .inner
    }

    /// A row of the caller's own, such as a list with its search field, laid
    /// on the form's grid: `draw` gets the control column's width and lays
    /// its parts one under another. The label is level with a control on the
    /// first line.
    pub fn content<R>(&mut self, label: &str, draw: impl FnOnce(&mut Ui, f32) -> R) -> R {
        let first_line_h = Tokens::get(self.ui.ctx()).metrics.ctl_h;
        self.block(label, first_line_h, draw)
    }

    /// A filter for a long list, with two actions on its matching entries.
    /// The caller decides which entries match and applies the requested state.
    pub fn filter_actions(
        &mut self,
        label: &str,
        id: Id,
        filter: &mut String,
        hint: &str,
        all: &str,
        none: &str,
    ) -> Option<bool> {
        self.row(label, |ui, width| {
            let all = super::Button::new(all).compact();
            let none = super::Button::new(none).compact();
            let field_width =
                (width - all.measured_width(ui) - none.measured_width(ui) - 2.0 * LIST_BUTTON_GAP)
                    .max(1.0);
            ui.spacing_mut().item_spacing.x = LIST_BUTTON_GAP;
            let response = form::text_field(
                ui,
                egui::TextEdit::singleline(filter)
                    .id(id)
                    .font(theme::field_sans())
                    .hint_text(hint)
                    .margin(egui::Margin::symmetric(8, 4)),
                field_width,
            );
            form::name_control(ui, &response, hint);
            // Enter in search leaves the filter in place without submitting the form.
            if response.lost_focus()
                && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter))
            {
                response.request_focus();
            }
            let select = all.show(ui).clicked();
            let clear = none.show(ui).clicked();
            (select || clear).then_some(select)
        })
    }

    /// A set of independent on/off choices, each its own check box. Items
    /// flow into as many columns as the control column holds at the width of
    /// the widest, each an equal share of it, in reading order, so a short set
    /// is one line and a long one is a grid rather than a ragged run, and the
    /// sets of one form share their columns. Returns `true` when any changed.
    pub fn checks(&mut self, label: &str, items: &mut [(&str, &mut bool)]) -> bool {
        self.checks_with_hints(label, items, &[])
    }

    /// Checks with short descriptions available on hover and to screen readers.
    pub fn checks_with_hints(
        &mut self,
        label: &str,
        items: &mut [(&str, &mut bool)],
        hints: &[&str],
    ) -> bool {
        let line_h = mark_line_height(self.ui);
        let trim = mark_block_trim(self.ui, line_h);
        let id = self.ui.id().with(("command-form.checks", label));
        self.block(label, line_h - 2.0 * trim, |ui, width| {
            let words = items.iter().map(|(words, _)| *words).collect::<Vec<_>>();
            let (columns, pitch) = mark_columns(ui, &words, width);
            let lines = items.len().div_ceil(columns);
            let mut changed = false;
            for (line_index, line) in items.chunks_mut(columns).enumerate() {
                let mark_line = allocate_mark_line(ui, width, line_h, trim, line_index, lines);
                for (column, (words, value)) in line.iter_mut().enumerate() {
                    let left = mark_line.line.left() + column as f32 * pitch;
                    let index = line_index * columns + column;
                    let mut response = mark_control(
                        ui,
                        id.with(index),
                        left,
                        mark_line,
                        words,
                        **value,
                        MarkKind::Check,
                    );
                    if let Some(hint) = hints.get(index) {
                        ui.ctx().accesskit_node_builder(response.id, |node| {
                            node.set_description((*hint).to_owned());
                        });
                        response = response.on_hover_text(*hint);
                    }
                    if response.clicked() {
                        **value = !**value;
                        changed = true;
                    }
                }
            }
            changed
        })
    }

    /// One check whose effect is said on hover, for a choice whose words
    /// name it and whose reach (what it copies, say) depends on the draft.
    /// Returns `true` when it changed.
    pub fn check_with_hint(
        &mut self,
        label: &str,
        words: &str,
        value: &mut bool,
        hint: &str,
    ) -> bool {
        let line_h = mark_line_height(self.ui);
        let trim = mark_block_trim(self.ui, line_h);
        let id = self.ui.id().with(("command-form.check", label, words));
        self.block(label, line_h - 2.0 * trim, |ui, width| {
            let mark_line = allocate_mark_line(ui, width, line_h, trim, 0, 1);
            let left = mark_line.line.left();
            let response = mark_control(ui, id, left, mark_line, words, *value, MarkKind::Check)
                .on_hover_text(hint);
            if response.clicked() {
                *value = !*value;
            }
            response.clicked()
        })
    }

    /// A set of on/off choices on one line of the form's grid, each check in
    /// an equal share of the control column. Rows of as many checks line up
    /// column by column, and with a [`Self::segmented_columns`] row of as
    /// many options. Where the shares cannot hold the set's widest words, the
    /// set flows as [`Self::checks`] lays it out. Returns `true` when any
    /// changed.
    ///
    /// The row is as tall as a field's, so every row of the form keeps one
    /// pitch. Its words, not its line, meet the body's edges: as the first
    /// row it gives up the air over its ink, as a field's frame starts at the
    /// row's top, and it holds back the air under its ink, which the gap to
    /// the next row gives back. The whole line stays each check's target.
    pub fn check_columns(&mut self, label: &str, items: &mut [(&str, &mut bool)]) -> bool {
        let control_w = self.ui.available_width() - self.label_col - LABEL_GAP;
        let share = control_w / items.len().max(1) as f32;
        let last = items.len().saturating_sub(1);
        let each_fits = items.iter().enumerate().all(|(index, (words, _))| {
            let air = if index == last { 0.0 } else { MARK_COLUMN_GAP };
            MARK_SIDE + MARK_GAP + mark_galley(self.ui, words).size().x + air <= share
        });
        // A set the flow of [`Self::checks`] would lay on one line, in the
        // same equal shares, is laid on one line here too.
        let words = items.iter().map(|(words, _)| *words).collect::<Vec<_>>();
        let flows_on_one_line = mark_columns(self.ui, &words, control_w).0 == items.len();
        let fits = !self.stacked && (each_fits || flows_on_one_line);
        if !fits {
            return self.checks(label, items);
        }
        let row_h = Tokens::get(self.ui.ctx()).metrics.ctl_h;
        // What the row inks: its marks, and its words' glyphs centred with
        // them, not the words' whole line.
        let ink = mark_galley(self.ui, "Ag")
            .mesh_bounds
            .height()
            .max(MARK_SIDE);
        let edge = ((row_h - ink) * 0.5).floor().max(0.0);
        let top = if self.started { 0.0 } else { edge };
        let id = self.ui.id().with(("command-form.check-columns", label));
        let changed = self.row_inset(label, top, edge, |ui, width| {
            let (span, _) =
                ui.allocate_exact_size(vec2(width, row_h - top - edge), egui::Sense::hover());
            // The held-back air is never another row's, so the line is the
            // span each mark answers to.
            let line = Rect::from_min_size(pos2(span.left(), span.top() - top), vec2(width, row_h));
            let mark_line = MarkLine { line, span: line };
            let share = width / items.len() as f32;
            let mut changed = false;
            for (column, (words, value)) in items.iter_mut().enumerate() {
                let left = line.left() + column as f32 * share;
                let item = id.with(column);
                if mark_control(ui, item, left, mark_line, words, **value, MarkKind::Check)
                    .clicked()
                {
                    **value = !**value;
                    changed = true;
                }
            }
            changed
        });
        self.owed = edge;
        changed
    }

    /// One exclusive choice among a few, each its own radio button, laid out
    /// as [`Self::checks`] lays out its set. Returns `true` when the selection
    /// changed this frame.
    pub fn choice(&mut self, label: &str, options: &[&str], selected: &mut usize) -> bool {
        self.choice_in(label, options, &[], selected, None)
    }

    /// [`Self::choice`] with each option on a line of its own, for a form
    /// that asks several such choices of different lengths and would else set
    /// one across and the next down.
    pub fn stacked_choice(&mut self, label: &str, options: &[&str], selected: &mut usize) -> bool {
        self.choice_in(label, options, &[], selected, Some(1))
    }

    /// [`Self::stacked_choice`] with a value at the end of each option's line
    /// that the options are compared by, such as a size. An empty value sets
    /// none.
    pub fn stacked_choice_with_values(
        &mut self,
        label: &str,
        options: &[&str],
        values: &[&str],
        selected: &mut usize,
    ) -> bool {
        self.choice_in(label, options, values, selected, Some(1))
    }

    /// [`Self::stacked_choice`] with a sentence under each option that says
    /// what choosing it does, so they are weighed before one is chosen. A
    /// press on the sentence chooses its option too.
    pub fn explained_choice(
        &mut self,
        label: &str,
        options: &[(&str, &str)],
        selected: &mut usize,
    ) -> bool {
        let line_h = mark_line_height(self.ui);
        let trim = mark_block_trim(self.ui, line_h);
        let id = self.ui.id().with(("command-form.explained", label));
        self.block(label, line_h - 2.0 * trim, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let words_left = MARK_SIDE + MARK_GAP;
            let mut changed = false;
            for (index, (words, meaning)) in options.iter().enumerate() {
                if index > 0 {
                    ui.add_space(ROW_GAP);
                }
                let line = allocate_mark_line(ui, width, line_h, trim, 0, 1);
                let on = *selected == index;
                let left = line.line.left();
                let mark = mark_control(ui, id.with(index), left, line, words, on, MarkKind::Radio);
                ui.ctx().accesskit_node_builder(mark.id, |node| {
                    node.set_description((*meaning).to_owned());
                });
                ui.add_space(DERIVED_GAP);
                let galley = ui.painter().layout(
                    (*meaning).to_owned(),
                    theme::sans(tokens::FS_0, FontWeight::Regular),
                    t.color.text_faint,
                    (width - words_left).max(1.0),
                );
                let (rect, sentence) =
                    ui.allocate_exact_size(vec2(width, galley.size().y), egui::Sense::CLICK);
                ui.painter().galley(
                    pos2(rect.left() + words_left, rect.top()),
                    galley,
                    t.color.text_faint,
                );
                if !on && (mark.clicked() || sentence.clicked()) {
                    *selected = index;
                    changed = true;
                }
            }
            changed
        })
    }

    fn choice_in(
        &mut self,
        label: &str,
        options: &[&str],
        values: &[&str],
        selected: &mut usize,
        columns: Option<usize>,
    ) -> bool {
        let line_h = mark_line_height(self.ui);
        let trim = mark_block_trim(self.ui, line_h);
        let id = self.ui.id().with(("command-form.choice", label));
        self.block(label, line_h - 2.0 * trim, |ui, width| {
            let (fitting, pitch) = mark_columns(ui, options, width);
            let columns = columns.unwrap_or(fitting);
            let lines = options.len().div_ceil(columns);
            let mut changed = false;
            for (line_index, line) in options.chunks(columns).enumerate() {
                let mark_line = allocate_mark_line(ui, width, line_h, trim, line_index, lines);
                for (column, words) in line.iter().enumerate() {
                    let index = line_index * columns + column;
                    let left = mark_line.line.left() + column as f32 * pitch;
                    let on = *selected == index;
                    let option = mark_control(
                        ui,
                        id.with(index),
                        left,
                        mark_line,
                        words,
                        on,
                        MarkKind::Radio,
                    );
                    if let Some(value) = values.get(index).filter(|value| !value.is_empty()) {
                        let line = mark_line.line;
                        ui.painter().text(
                            pos2(line.right(), line.center().y),
                            egui::Align2::RIGHT_CENTER,
                            value,
                            theme::sans(tokens::FS_1, FontWeight::Regular),
                            Tokens::get(ui.ctx()).color.text_faint,
                        );
                        ui.ctx().accesskit_node_builder(option.id, |node| {
                            node.set_description((*value).to_owned());
                        });
                    }
                    if option.clicked() && !on {
                        *selected = index;
                        changed = true;
                    }
                }
            }
            changed
        })
    }

    /// How wide rows of [`Self::choice`] among `options` need to be to set
    /// `columns` of them to a line, each column as wide as the widest
    /// option: what a dialog narrows such rows to, so the choices of a row
    /// sit together as one decision rather than spread across the dialog.
    #[must_use]
    pub fn choice_width(ui: &Ui, columns: usize, options: &[&str]) -> f32 {
        let column_w = options
            .iter()
            .map(|words| MARK_SIDE + MARK_GAP + mark_galley(ui, words).size().x)
            .fold(0.0_f32, f32::max);
        let columns = columns.max(1) as f32;
        // A pixel over, so rounding never drops the last column to a line
        // of its own.
        form::LABEL_COL + LABEL_GAP + columns * column_w + (columns - 1.0) * MARK_COLUMN_GAP + 1.0
    }

    /// A list of short values the reader adds to and removes from: each entry
    /// on its own line with a remove button at the line's end, then the field
    /// that takes the next entry, which Enter adds, with a pick button at its
    /// end when the row offers one. Past
    /// [`LIST_VISIBLE_ENTRIES`] the entries scroll inside the row, so a long
    /// list never pushes the footer away.
    ///
    /// The row reports what was asked; judging and applying it is the
    /// caller's, which states any refusal in the line under the field with
    /// [`Self::field_line`]. Enter in the field asks to add and is spent
    /// there, so it never also commits the form; Enter in an empty field is
    /// left to the form.
    pub fn list(
        &mut self,
        label: &str,
        id: Id,
        entries: &[String],
        draft: &mut String,
        words: ListWords<'_>,
    ) -> ListEdit {
        let ListWords {
            hint,
            remove: remove_label,
            pick: pick_button,
        } = words;
        let t = Tokens::get(self.ui.ctx());
        let line_h = mark_line_height(self.ui);
        let ctl_h = t.metrics.ctl_h;
        let first_line_h = if entries.is_empty() { ctl_h } else { line_h };
        self.block(label, first_line_h, |ui, width| {
            let mut remove = None;
            let mut entry_lines = |ui: &mut Ui| {
                for (index, entry) in entries.iter().enumerate() {
                    if list_entry(ui, id.with(("entry", index)), entry, remove_label, width) {
                        remove = Some(index);
                    }
                }
            };
            if entries.len() > LIST_VISIBLE_ENTRIES {
                egui::ScrollArea::vertical()
                    .id_salt(id.with("entries"))
                    .max_height(LIST_VISIBLE_ENTRIES as f32 * line_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        entry_lines(ui);
                    });
            } else {
                entry_lines(ui);
            }
            if !entries.is_empty() {
                ui.add_space(LIST_ADD_GAP);
            }
            let (field, add, pick) = ui
                .allocate_ui_with_layout(
                    vec2(width, ctl_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = LIST_BUTTON_GAP;
                        let button_room = if pick_button.is_some() {
                            ctl_h + LIST_BUTTON_GAP
                        } else {
                            0.0
                        };
                        let field = ui.add_sized(
                            vec2((width - button_room).max(1.0), ctl_h),
                            egui::TextEdit::singleline(draft)
                                .id(id)
                                .font(theme::field_mono())
                                .text_color(t.color.text)
                                .hint_text(hint)
                                .vertical_align(Align::Center)
                                .margin(egui::Margin::symmetric(8, 4)),
                        );
                        form::name_control(ui, &field, label);
                        let typed = !draft.trim().is_empty();
                        let entered = typed
                            && field.lost_focus()
                            && ui.input(|input| input.key_pressed(Key::Enter));
                        if entered {
                            // Spent here, so the form's own Enter does not
                            // also commit a draft the reader is still filling.
                            ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));
                            field.request_focus();
                        }
                        let pick = pick_button.is_some_and(|(icon, name)| {
                            icon_button(ui, icon, name, false, vec2(ctl_h, ctl_h)).clicked()
                        });
                        (field, entered, pick)
                    },
                )
                .inner;
            ListEdit {
                field,
                add,
                remove,
                moved: None,
                pick,
            }
        })
    }

    /// A list the reader fills, in one field's well: its entries over the
    /// line that takes the next one, so an empty list is one more field of
    /// the form. A second
    /// column edits the value independently, including empty values. Keeping
    /// one serialized draft lets a pasted name=value use the same validation.
    #[expect(
        clippy::too_many_arguments,
        reason = "list fields, order controls and localized action names"
    )]
    pub fn editable_table(
        &mut self,
        title: &str,
        id: Id,
        entries: &[String],
        draft: &mut String,
        editing: &mut Option<usize>,
        words: ListWords<'_>,
        moves: Option<[&str; 3]>,
        actions: [&str; 2],
        value_hint: Option<&str>,
    ) -> ListEdit {
        let line_h = mark_line_height(self.ui);
        let add_h = Tokens::get(self.ui.ctx()).metrics.ctl_h;
        let first_line_h = if entries.is_empty() { add_h } else { line_h };
        self.block(title, first_line_h, |ui, width| {
            let lines = entries.len().min(LIST_VISIBLE_ENTRIES) as f32;
            let (well, _) =
                ui.allocate_exact_size(vec2(width, lines * line_h + add_h), egui::Sense::hover());
            let t = Tokens::get(ui.ctx());
            let still = ui.visuals().widgets.inactive.bg_stroke;
            ui.painter()
                .rect_filled(well, t.radius, ui.visuals().text_edit_bg_color());
            let inside = Rect::from_min_max(
                pos2(well.left() + VALUE_INSET, well.top()),
                pos2(well.right() - 1.0, well.bottom()),
            );
            let table = EditTable {
                id,
                title,
                words,
                moves,
                actions,
                value_hint,
                width: inside.width(),
                height: line_h,
                split: ((inside.width() - line_h) * 0.5).round(),
                span: well.shrink(1.0).x_range(),
            };
            let (edit, focused) = ui
                .scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(inside)
                        .layout(Layout::top_down(Align::Min)),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        table.show(ui, add_h, entries, draft, editing)
                    },
                )
                .inner;
            let stroke = if focused {
                egui::Stroke::new(1.0, t.color.accent)
            } else {
                still
            };
            ui.painter()
                .rect_stroke(well, t.radius, stroke, egui::StrokeKind::Inside);
            edit
        })
    }

    /// A read-only fact with the one action it offers at the row's end: a
    /// count of findings beside the place they can be visited, a defect
    /// beside its repair. Returns whether the action was pressed.
    pub fn value_action(&mut self, label: &str, value: &str, action: &str) -> bool {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            ui.allocate_ui_with_layout(
                vec2(width, t.metrics.ctl_h),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = LABEL_GAP;
                    let clicked = super::Button::new(action).show(ui).clicked();
                    let (rect, response) = ui.allocate_exact_size(
                        vec2(ui.available_width().max(1.0), t.metrics.ctl_h),
                        egui::Sense::hover(),
                    );
                    let font = theme::field_sans();
                    let shown =
                        middle_elided(ui, value, &font, t.color.text, rect.width() - VALUE_INSET);
                    ui.painter().text(
                        pos2(rect.left() + VALUE_INSET, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        shown,
                        font,
                        t.color.text,
                    );
                    let spoken = format!("{label}: {value}");
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
                    });
                    clicked
                },
            )
            .inner
        })
    }

    /// Where something is on this computer, in a field that can be read and
    /// copied but not typed in, with the action that changes it at the row's
    /// end. A path too long for the field is shortened from the middle.
    /// Returns whether the action was pressed.
    pub fn path_action(&mut self, label: &str, path: &str, action: Option<&str>) -> bool {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let action = action.map(super::Button::new);
            let taken =
                (action.as_ref()).map_or(0.0, |action| action.measured_width(ui) + tokens::SP_4);
            let field_w = (width - taken).max(1.0);
            let font = theme::field_mono();
            let room = field_w - 2.0 * VALUE_INSET;
            let shown = middle_elided(ui, path, &font, t.color.text, room);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_4;
                let field = form::text_field(
                    ui,
                    egui::TextEdit::singleline(&mut shown.as_str())
                        .font(font)
                        .text_color(t.color.text)
                        .margin(egui::Margin::symmetric(VALUE_INSET as i8, 4)),
                    field_w,
                );
                form::name_control(ui, &field, label);
                if shown != path {
                    field.on_hover_text(path);
                }
                action.is_some_and(|action| action.show(ui).clicked())
            })
            .inner
        })
    }

    /// [`Self::value_action`] for a value that is a sentence, such as a count
    /// of findings or what is wrong with an instance: it wraps in the room the
    /// action leaves, never cut, and the row grows to hold it, its first line
    /// level with the label.
    pub fn sentence_action(&mut self, label: &str, sentence: &str, action: &str) -> bool {
        let line_h = Tokens::get(self.ui.ctx()).metrics.ctl_h;
        self.block(label, line_h, |ui, width| {
            ui.allocate_ui_with_layout(
                vec2(width, line_h),
                Layout::right_to_left(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = LABEL_GAP;
                    let clicked = super::Button::new(action).show(ui).clicked();
                    let t = Tokens::get(ui.ctx());
                    let font = theme::field_sans();
                    let room = ui.available_width().max(1.0);
                    let galley = ui.painter().layout(
                        sentence.to_owned(),
                        font.clone(),
                        t.color.text,
                        (room - VALUE_INSET).max(1.0),
                    );
                    let first_line = ui.fonts_mut(|fonts| fonts.row_height(&font));
                    let air = (line_h - first_line).max(0.0);
                    let (rect, response) = ui.allocate_exact_size(
                        vec2(room, (galley.size().y + air).max(line_h)),
                        egui::Sense::hover(),
                    );
                    ui.painter().galley(
                        pos2(rect.left() + VALUE_INSET, rect.top() + air * 0.5),
                        galley,
                        t.color.text,
                    );
                    let spoken = format!("{label}: {sentence}");
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
                    });
                    clicked
                },
            )
            .inner
        })
    }

    /// A read-only table across the whole form, its first column on the
    /// labels' edge: what a command will make or keep, one line per item, read
    /// before the primary is pressed. Columns are as wide as their widest
    /// entry and start at one x each, left-aligned; a table wider than the
    /// form shortens its longest entries from the middle. `rows` holds one
    /// entry per column.
    ///
    /// Its lines are read, not pressed, so its words meet the body's edges as
    /// a field's frame does: as the first row it gives up the air over its
    /// headings, and it holds back the air under its last line's words, which
    /// the gap to a next row gives back.
    pub fn table(&mut self, columns: &[TableColumn<'_>], rows: &[Vec<String>]) {
        let first = !self.started;
        self.begin_field(ROW_GAP);
        let t = Tokens::get(self.ui.ctx());
        let width = self.ui.available_width();
        let line_h = mark_line_height(self.ui);
        let header_font = theme::sans(tokens::FS_0, FontWeight::SemiBold);
        let cell_font = |column: &TableColumn<'_>| {
            if column.mono {
                theme::mono(tokens::FS_0, FontWeight::Regular)
            } else {
                theme::sans(tokens::FS_0, FontWeight::Regular)
            }
        };
        let measure = |ui: &Ui, text: &str, font: &egui::FontId| {
            ui.fonts_mut(|fonts| {
                fonts
                    .layout_no_wrap(text.to_owned(), font.clone(), t.color.text)
                    .size()
                    .x
            })
        };
        let mut widths = columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                rows.iter()
                    .filter_map(|row| row.get(index))
                    .map(|cell| measure(self.ui, cell, &cell_font(column)))
                    .fold(measure(self.ui, column.header, &header_font), f32::max)
            })
            .collect::<Vec<_>>();
        let gaps = TABLE_COLUMN_GAP * columns.len().saturating_sub(1) as f32;
        let natural = widths.iter().sum::<f32>() + gaps;
        if natural > width {
            // Only the longest columns give up width: a column narrower than
            // an even share of what is left keeps its own, and the rest share
            // the remainder evenly.
            let mut order = (0..widths.len()).collect::<Vec<_>>();
            order.sort_by(|a, b| widths[*a].total_cmp(&widths[*b]));
            let mut left = (width - gaps).max(1.0);
            for (placed, column) in order.iter().enumerate() {
                let share = left / (widths.len() - placed) as f32;
                widths[*column] = widths[*column].min(share);
                left -= widths[*column];
            }
        }
        // The air a line holds over or under its words' ink, set centred.
        let air = |ui: &Ui, cells: &[&str], fonts: &dyn Fn(usize) -> egui::FontId, under: bool| {
            cells
                .iter()
                .enumerate()
                .filter(|(_, cell)| !cell.trim().is_empty())
                .map(|(index, cell)| {
                    let galley = ui.painter().layout_no_wrap(
                        (*cell).to_owned(),
                        fonts(index),
                        Color32::PLACEHOLDER,
                    );
                    let half = (line_h - galley.size().y) * 0.5;
                    if under {
                        half + galley.size().y - galley.mesh_bounds.bottom()
                    } else {
                        half + galley.mesh_bounds.top()
                    }
                })
                .fold(f32::INFINITY, f32::min)
        };
        let edge = |air: f32| {
            if air.is_finite() {
                air.floor().max(0.0)
            } else {
                0.0
            }
        };
        let headers = columns
            .iter()
            .map(|column| column.header)
            .collect::<Vec<_>>();
        let top = if first {
            edge(air(self.ui, &headers, &|_| header_font.clone(), false))
        } else {
            0.0
        };
        // The headings' rule is ink at their line's foot, so a table of no
        // rows keeps that line whole.
        let bottom = rows.last().map_or(0.0, |row| {
            let cells = row.iter().map(String::as_str).collect::<Vec<_>>();
            edge(air(
                self.ui,
                &cells,
                &|index| cell_font(&columns[index]),
                true,
            ))
        });
        let paint_line = |ui: &mut Ui, cells: &[&str], header: bool, top: f32, bottom: f32| {
            let (span, response) =
                ui.allocate_exact_size(vec2(width, line_h - top - bottom), egui::Sense::hover());
            let rect =
                Rect::from_min_size(pos2(span.left(), span.top() - top), vec2(width, line_h));
            let mut x = rect.left();
            let mut elided = false;
            for (index, (column, text)) in columns.iter().zip(cells).enumerate() {
                let font = if header {
                    header_font.clone()
                } else {
                    cell_font(column)
                };
                let color = if header {
                    t.color.text_dim
                } else {
                    t.color.text
                };
                let shown = middle_elided(ui, text, &font, color, widths[index]);
                elided |= shown != *text;
                ui.painter().text(
                    pos2(x, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    shown,
                    font,
                    color,
                );
                x += widths[index] + TABLE_COLUMN_GAP;
            }
            if header {
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() - 0.5,
                    egui::Stroke::new(1.0, t.color.border),
                );
            }
            let spoken = if header {
                cells.join(", ")
            } else {
                columns
                    .iter()
                    .zip(cells)
                    .map(|(column, cell)| format!("{}: {cell}", column.header))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
            });
            if elided {
                response.on_hover_text(spoken);
            }
        };
        paint_line(self.ui, &headers, true, top, 0.0);
        for (index, row) in rows.iter().enumerate() {
            let cells = row.iter().map(String::as_str).collect::<Vec<_>>();
            let under = if index + 1 == rows.len() { bottom } else { 0.0 };
            paint_line(self.ui, &cells, false, 0.0, under);
        }
        self.owed = bottom;
    }
}

/// One column of a [`FormRows::table`]: its heading, and whether its entries
/// are identifiers, set in mono, or words.
#[derive(Debug, Clone, Copy)]
pub struct TableColumn<'a> {
    pub header: &'a str,
    pub mono: bool,
}

/// Which mark a [`mark_control`] paints.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkKind {
    Check,
    Radio,
}

/// How tall one line of marks or list entries is: a fine pointer's short line,
/// or a full control under a finger.
fn mark_line_height(ui: &Ui) -> f32 {
    let t = Tokens::get(ui.ctx());
    if t.metrics.is_touch() {
        t.metrics.ctl_h
    } else {
        MARK_LINE_H.min(t.metrics.ctl_h)
    }
}

/// The air a set of marks gives up at its outer edges. A mark line is taller
/// than what it holds, so its words have room above and below; between two
/// lines that room is the line spacing, but over the first line and under
/// the last it would add to the gap every row keeps, and a set of checks
/// that ends a form would leave more air under it than the form has over its
/// first row. Under a finger the whole line is the target, and keeps it.
fn mark_block_trim(ui: &Ui, line_h: f32) -> f32 {
    if Tokens::get(ui.ctx()).metrics.is_touch() {
        return 0.0;
    }
    let ink = mark_galley(ui, "Ag").size().y.max(MARK_SIDE);
    ((line_h - ink) * 0.5).floor().max(0.0)
}

/// One laid-out line of a set of marks.
#[derive(Clone, Copy)]
struct MarkLine {
    /// The whole line, centred where it would be untrimmed: what its mark and
    /// words are placed in.
    line: Rect,
    /// What the layout gave the line. The mark answers to this and no more,
    /// so a trimmed outer line never reaches into the gap to the next row.
    span: Rect,
}

/// The air a read-only fact gives up when it is a form's first row. A field's
/// frame is its ink and meets its row's top, so the body's padding is the
/// air over the form; a fact's ink is its words, centred in a row as tall as
/// a field, and over the first row the air above them added to that padding.
/// Given up, the words' ink starts at the row's top, where a field's frame
/// would. Between rows a fact keeps its whole row, so the grid's rhythm is
/// the same either way.
fn fact_trim(ui: &Ui, font: &egui::FontId) -> f32 {
    let row_h = Tokens::get(ui.ctx()).metrics.ctl_h;
    let galley =
        ui.painter()
            .layout_no_wrap("Ag".to_owned(), font.clone(), egui::Color32::PLACEHOLDER);
    let ink_top = (row_h - galley.size().y) * 0.5 + galley.mesh_bounds.top();
    ink_top.floor().max(0.0)
}

/// Lay out line `index` of a set of `lines` marks: `line_h` tall where it
/// meets another line, less `trim` at the set's outer edges.
fn allocate_mark_line(
    ui: &mut Ui,
    width: f32,
    line_h: f32,
    trim: f32,
    index: usize,
    lines: usize,
) -> MarkLine {
    let top = if index == 0 { trim } else { 0.0 };
    let bottom = if index + 1 == lines { trim } else { 0.0 };
    let (span, _) =
        ui.allocate_exact_size(vec2(width, line_h - top - bottom), egui::Sense::hover());
    MarkLine {
        line: Rect::from_min_size(pos2(span.left(), span.top() - top), vec2(width, line_h)),
        span,
    }
}

/// The words of one mark, as they are painted.
fn mark_galley(ui: &Ui, words: &str) -> std::sync::Arc<egui::Galley> {
    let t = Tokens::get(ui.ctx());
    ui.fonts_mut(|fonts| {
        fonts.layout_no_wrap(
            words.to_owned(),
            theme::sans(tokens::FS_1, FontWeight::Regular),
            t.color.text,
        )
    })
}

/// How many columns a set of marks takes in `width`, and the pitch between
/// them: as many as fit at the widest item's width, never more than there
/// are items, each an equal share of `width`. A set of two then starts its
/// columns where [`FormRows::check_columns`] starts a row of two, so the
/// sets of one form line up column by column.
fn mark_columns(ui: &Ui, words: &[&str], width: f32) -> (usize, f32) {
    let column_w = words
        .iter()
        .map(|words| MARK_SIDE + MARK_GAP + mark_galley(ui, words).size().x)
        .fold(0.0_f32, f32::max);
    let fit = ((width + MARK_COLUMN_GAP) / (column_w + MARK_COLUMN_GAP)).floor() as usize;
    let columns = fit.clamp(1, words.len().max(1));
    (columns, width / columns as f32)
}

/// One check box or radio button with its words, from `left` on `line`.
///
/// Painted rather than borrowed from egui, whose marks take the full control
/// height and fill with the selection colour: a mark here is the text's own
/// colour on the field well, so a form's only colour stays its primary.
fn mark_control(
    ui: &mut Ui,
    id: Id,
    left: f32,
    MarkLine { line, span }: MarkLine,
    words: &str,
    on: bool,
    kind: MarkKind,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let galley = mark_galley(ui, words);
    let hit = Rect::from_min_max(
        pos2(left, span.top()),
        pos2(
            (left + MARK_SIDE + MARK_GAP + galley.size().x).min(line.right()),
            span.bottom(),
        ),
    );
    let response = ui.interact(hit, id, egui::Sense::click());
    let enabled = ui.is_enabled();
    let kind_info = match kind {
        MarkKind::Check => egui::WidgetType::Checkbox,
        MarkKind::Radio => egui::WidgetType::RadioButton,
    };
    response.widget_info(|| egui::WidgetInfo::selected(kind_info, enabled, on, words));
    if !ui.is_rect_visible(hit) {
        return response;
    }
    let mark = Rect::from_center_size(
        pos2(left + MARK_SIDE * 0.5, line.center().y),
        vec2(MARK_SIDE, MARK_SIDE),
    );
    // A disabled form fades its painter already, so the mark is drawn as an
    // enabled one and only loses its hover.
    let hovered = enabled && response.hovered();
    let painter = ui.painter();
    match kind {
        MarkKind::Check => {
            super::paint_check_box(painter, mark, super::CheckState::from(on), true, hovered);
        }
        MarkKind::Radio => super::paint_radio_mark(painter, mark, on, true, hovered),
    }
    painter.galley(
        pos2(
            mark.right() + MARK_GAP,
            line.center().y - galley.size().y * 0.5,
        ),
        galley,
        t.color.text,
    );
    theme::paint_focus_ring_outset(ui, &response, mark);
    response
}

/// One list entry: its value, shortened from the middle when it is longer
/// than the line, and its remove button at the line's end. Returns whether
/// the remove button was pressed.
fn list_entry(ui: &mut Ui, id: Id, entry: &str, remove_label: &str, width: f32) -> bool {
    let t = Tokens::get(ui.ctx());
    let line_h = mark_line_height(ui);
    ui.push_id(id, |ui| {
        ui.allocate_ui_with_layout(
            vec2(width, line_h),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (rect, response) = ui.allocate_exact_size(
                    vec2((width - line_h).max(1.0), line_h),
                    egui::Sense::hover(),
                );
                let font = theme::field_mono();
                let shown =
                    middle_elided(ui, entry, &font, t.color.text, rect.width() - VALUE_INSET);
                let elided = shown != entry;
                ui.painter().text(
                    pos2(rect.left() + VALUE_INSET, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    shown,
                    font,
                    t.color.text,
                );
                let value = entry.to_owned();
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.set_role(egui::accesskit::Role::Label);
                    node.set_value(value.clone());
                });
                if elided {
                    response.on_hover_text(entry);
                }
                icon_button(
                    ui,
                    WorkbenchIcon::Close,
                    &format!("{remove_label} {entry}"),
                    false,
                    vec2(line_h, line_h),
                )
                .clicked()
            },
        )
        .inner
    })
    .inner
}

/// A one- or two-column list with a common editor for new and existing rows.
#[derive(Clone, Copy)]
struct EditTable<'a> {
    id: Id,
    title: &'a str,
    words: ListWords<'a>,
    moves: Option<[&'a str; 3]>,
    actions: [&'a str; 2],
    value_hint: Option<&'a str>,
    width: f32,
    height: f32,
    /// Where the second column starts, the same on every line.
    split: f32,
    span: egui::Rangef,
}

#[derive(Default)]
struct TableChanges {
    start: Option<(usize, bool)>,
    moved: Option<(usize, usize)>,
    remove: Option<usize>,
    pick: bool,
    focused: bool,
    submitted: Option<Id>,
    apply: bool,
    undo: bool,
}

impl EditTable<'_> {
    /// The entries and the line under them, `add_h` tall, that takes the
    /// next one. Also returns whether a field of the list has the keyboard.
    fn show(
        &self,
        ui: &mut Ui,
        add_h: f32,
        entries: &[String],
        draft: &mut String,
        editing: &mut Option<usize>,
    ) -> (ListEdit, bool) {
        let mut changes = TableChanges::default();
        let mut field = None;
        let current = *editing;
        let width = self.width;
        let scrolling = entries.len() > LIST_VISIBLE_ENTRIES;
        // The bar floats over the rows it scrolls; their buttons stay clear of it.
        let row_width = if scrolling {
            width - tokens::SP_4
        } else {
            width
        };
        let mut body = |ui: &mut Ui| {
            let top = ui.cursor().top();
            for (index, entry) in entries.iter().enumerate() {
                let editing_row = current == Some(index);
                ui.push_id(self.id.with(("row", index)), |ui| {
                    self.row(ui, row_width, true, |ui| {
                        if let Some([_, _, grip]) = self.moves {
                            self.order(
                                ui,
                                index,
                                entry,
                                entries.len(),
                                grip,
                                current.is_none(),
                                top,
                                &mut changes,
                            );
                        }
                        if editing_row {
                            field = Some(self.input(ui, draft, Some(entry), &mut changes));
                        } else {
                            self.entry(
                                ui,
                                entry,
                                index,
                                entries.len(),
                                current.is_none(),
                                current.is_none() && draft.is_empty(),
                                &mut changes,
                            );
                        }
                    });
                });
            }
        };
        if scrolling {
            egui::ScrollArea::vertical()
                .id_salt(self.id.with("entries"))
                .content_margin(egui::Margin::ZERO)
                .max_height(LIST_VISIBLE_ENTRIES as f32 * self.height)
                .auto_shrink([false, true])
                .show(ui, body);
        } else {
            body(ui);
        }
        // Keep the add row outside the scrolling entries and reserve its
        // place while editing, so the centered dialog stays under the pointer.
        let add_line = EditTable {
            height: add_h,
            ..*self
        };
        let mut field = add_line.row(ui, row_width, false, |ui| {
            if self.moves.is_some() && !entries.is_empty() {
                ui.add_space(self.order_width(entries.len()));
            }
            if let Some(field) = field {
                ui.disable();
                let inactive = EditTable {
                    id: self.id.with("inactive-add"),
                    ..add_line
                };
                inactive.input(ui, &mut String::new(), None, &mut TableChanges::default());
                field
            } else {
                add_line.input(ui, draft, None, &mut changes)
            }
        });
        // A keyboard click transfers focus to a text field. Consume the
        // triggering Enter before it can invoke the dialog's default action.
        if changes.start.is_some() || changes.apply || changes.undo {
            ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        }
        let typed = !draft.trim().is_empty();
        if let Some(id) = changes.submitted
            && (typed || current.is_some())
            && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter))
        {
            ui.memory_mut(|memory| memory.request_focus(id));
            changes.apply = true;
            changes.focused = true;
        }
        let commit = changes.apply;
        let cancelled = current.is_some()
            && (changes.undo
                || (commit && !typed)
                || (changes.focused && super::dialog::cancel_inline_edit(ui)));
        if let Some((index, value)) = changes.start {
            *editing = Some(index);
            draft.clone_from(&entries[index]);
            let (name, text) = draft.split_once('=').unwrap_or((draft.as_str(), ""));
            let (id, value_id) = (self.id, self.id.with("value"));
            egui::TextEdit::store_state(ui.ctx(), id, Default::default());
            egui::TextEdit::store_state(ui.ctx(), value_id, Default::default());
            let (focus, select) = if value {
                (value_id, text)
            } else if self.value_hint.is_some() {
                (id, name)
            } else {
                (id, draft.as_str())
            };
            select_text(ui, focus, select);
            ui.memory_mut(|memory| memory.request_focus(focus));
            field.mark_changed();
        } else if cancelled {
            *editing = None;
            draft.clear();
            field.mark_changed();
        }
        let edit = ListEdit {
            field,
            add: commit && typed && !cancelled,
            remove: changes.remove,
            moved: changes.moved,
            pick: changes.pick,
        };
        (edit, changes.focused)
    }

    fn row<R>(&self, ui: &mut Ui, width: f32, ruled: bool, draw: impl FnOnce(&mut Ui) -> R) -> R {
        let row = ui.allocate_ui_with_layout(
            vec2(width, self.height),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                draw(ui)
            },
        );
        if ruled {
            ui.painter().hline(
                self.span,
                row.response.rect.bottom() - 0.5,
                egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.border.gamma_multiply(0.55)),
            );
        }
        row.inner
    }

    fn order_width(&self, count: usize) -> f32 {
        self.height + tokens::SP_4 + 8.0 * (count.ilog10() + 1) as f32
    }

    /// The grip and number share a target. The slot marker is painted on
    /// release's destination edge, so moving an item down never skips one.
    #[expect(
        clippy::too_many_arguments,
        reason = "source row, drag bounds, and the shared action result"
    )]
    fn order(
        &self,
        ui: &mut Ui,
        index: usize,
        entry: &str,
        count: usize,
        grip: &str,
        enabled: bool,
        top: f32,
        changes: &mut TableChanges,
    ) {
        let t = Tokens::get(ui.ctx());
        let draggable = enabled && count > 1 && ui.is_enabled();
        let (rect, response) = ui.allocate_exact_size(
            vec2(self.order_width(count), self.height),
            if draggable {
                egui::Sense::drag()
            } else {
                egui::Sense::hover()
            },
        );
        let y = rect.center().y;
        ui.painter().text(
            pos2(rect.right() - tokens::SP_4, y),
            egui::Align2::RIGHT_CENTER,
            (index + 1).to_string(),
            theme::mono(tokens::FS_1, FontWeight::Regular),
            t.color.text_dim,
        );
        if !draggable {
            return;
        }
        let label = format!("{grip} {entry}");
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, (index + 1).to_string())
        });
        form::name_control(ui, &response, &label);
        let active = response.dragged_by(egui::PointerButton::Primary);
        let stopped = response.drag_stopped_by(egui::PointerButton::Primary);
        let color = if active {
            t.color.accent
        } else if response.hovered() {
            t.color.text
        } else {
            t.color.text_dim
        };
        for x in [rect.left() + 3.0, rect.left() + 7.0] {
            for dy in [-4.0, 0.0, 4.0] {
                ui.painter().circle_filled(pos2(x, y + dy), 1.0, color);
            }
        }
        response
            .on_hover_and_drag_cursor(if active {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            })
            .on_hover_text(label);
        if !(active || stopped) {
            return;
        }
        let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let visible = ui.clip_rect().intersect(Rect::from_min_size(
            pos2(rect.left(), top),
            vec2(self.width, self.height * count as f32),
        ));
        if !visible.expand(self.height * 0.5).contains(pointer) {
            return;
        }
        if active && count > LIST_VISIBLE_ENTRIES {
            let edge = self.height * 0.5;
            let dy = if pointer.y <= visible.top() + edge {
                1.0
            } else if pointer.y >= visible.bottom() - edge {
                -1.0
            } else {
                0.0
            };
            if dy != 0.0 {
                let step = ui.input(|i| i.stable_dt.min(0.05)) * self.height * 8.0;
                ui.scroll_with_delta_animation(
                    vec2(0.0, dy * step),
                    egui::style::ScrollAnimation::none(),
                );
                ui.ctx().request_repaint();
            }
        }
        let target = (((pointer.y - top) / self.height).floor() as usize).min(count - 1);
        if target == index {
            return;
        }
        if stopped {
            changes.moved = Some((index, target));
        } else {
            let edge = target + usize::from(target > index);
            let y = top + edge as f32 * self.height;
            ui.painter()
                .hline(self.span, y, egui::Stroke::new(2.0, t.color.accent));
        }
    }

    fn button(&self, ui: &mut Ui, icon: WorkbenchIcon, verb: &str, entry: &str) -> bool {
        let name = if entry.is_empty() {
            verb.to_owned()
        } else {
            format!("{verb} {entry}")
        };
        icon_button(ui, icon, &name, false, vec2(self.height, self.height)).clicked()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "row position, available actions, and edit result"
    )]
    fn entry(
        &self,
        ui: &mut Ui,
        entry: &str,
        index: usize,
        count: usize,
        controls: bool,
        editable: bool,
        changes: &mut TableChanges,
    ) {
        let moves = self.moves.filter(|_| count > 1 && controls);
        let space = if moves.is_some() { 3.0 } else { 1.0 } * self.height;
        let total = ui.available_width() - space;
        if let Some(label) = self.value_hint {
            let (name, value) = entry.split_once('=').unwrap_or((entry, ""));
            let split = self.split;
            if table_cell(ui, name, entry, split - tokens::SP_4, editable) {
                changes.start = Some((index, false));
            }
            ui.add_space(tokens::SP_4);
            if table_cell(
                ui,
                value,
                &format!("{entry} {label}"),
                total - split,
                editable,
            ) {
                changes.start = Some((index, true));
            }
        } else if table_cell(ui, entry, entry, total, editable) {
            changes.start = Some((index, false));
        }
        if let Some([up, down, _]) = moves {
            for (icon, verb, target) in [
                (WorkbenchIcon::ChevronUp, up, index.checked_sub(1)),
                (
                    WorkbenchIcon::ChevronDown,
                    down,
                    (index + 1 < count).then_some(index + 1),
                ),
            ] {
                if let Some(target) = target {
                    if self.button(ui, icon, verb, entry) {
                        changes.moved = Some((index, target));
                    }
                } else {
                    ui.add_space(self.height);
                }
            }
        }
        if controls && self.button(ui, WorkbenchIcon::Close, self.words.remove, entry) {
            changes.remove = Some(index);
        }
    }

    fn input(
        &self,
        ui: &mut Ui,
        draft: &mut String,
        original: Option<&str>,
        changes: &mut TableChanges,
    ) -> Response {
        let n = 1 + usize::from(original.is_some()) + usize::from(self.words.pick.is_some());
        let width = ui.available_width() - self.height * n as f32;
        let field = if let Some(value_hint) = self.value_hint {
            let split = self.split;
            let (key, value) = draft.split_once('=').unwrap_or((draft.as_str(), ""));
            let (mut key, mut value) = (key.to_owned(), value.to_owned());
            let mut key_field = table_field(
                ui,
                self.id,
                &mut key,
                self.title,
                self.words.hint,
                split - tokens::SP_4,
                changes,
            );
            ui.add_space(tokens::SP_4);
            // A complete assignment pasted into the name cell populates both columns.
            let pasted = key_field.changed() && key.contains('=');
            if pasted {
                let (name, text) = key.split_once('=').unwrap();
                value = text.to_owned();
                key.truncate(name.len());
            }
            let value_id = self.id.with("value");
            let value_field = table_field(
                ui,
                value_id,
                &mut value,
                &format!("{} {value_hint}", self.title),
                value_hint,
                width - split,
                changes,
            );
            if pasted && value.is_empty() {
                value_field.request_focus();
            }
            if key_field.changed() || value_field.changed() {
                *draft = if value.is_empty() {
                    key
                } else {
                    format!("{key}={value}")
                };
                key_field.mark_changed();
            }
            key_field
        } else {
            table_field(
                ui,
                self.id,
                draft,
                self.title,
                original.unwrap_or(self.words.hint),
                width,
                changes,
            )
        };
        if let Some((icon, label)) = self.words.pick {
            changes.pick = self.button(ui, icon, label, "");
        }
        let [apply, cancel] = self.actions;
        if let Some(entry) = original {
            changes.apply = self.button(ui, WorkbenchIcon::Check, apply, entry);
            changes.undo = self.button(ui, WorkbenchIcon::Undo, cancel, entry);
        } else if self.button(ui, WorkbenchIcon::Add, apply, self.title) {
            changes.apply = true;
        }
        if changes.apply {
            field.request_focus();
        }
        field
    }
}

fn table_field(
    ui: &mut Ui,
    id: Id,
    draft: &mut String,
    label: &str,
    hint: &str,
    width: f32,
    changes: &mut TableChanges,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let field = ui.add_sized(
        vec2(width.max(1.0), ui.available_height()),
        egui::TextEdit::singleline(draft)
            .id(id)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .font(theme::field_mono())
            .text_color(t.color.text)
            .hint_text(hint)
            .vertical_align(Align::Center),
    );
    form::name_control(ui, &field, label);
    if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
        changes.submitted = Some(id);
    }
    changes.focused |= field.has_focus();
    field
}

fn table_cell(ui: &mut Ui, entry: &str, label: &str, width: f32, editable: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let sense = if editable {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(width.max(1.0), mark_line_height(ui)), sense);
    let font = theme::field_mono();
    let shown = middle_elided(ui, entry, &font, t.color.text, rect.width());
    let elided = shown != entry;
    let clicked = editable && response.clicked();
    let role = if editable {
        egui::WidgetType::Button
    } else {
        egui::WidgetType::Label
    };
    response.widget_info(|| egui::WidgetInfo::labeled(role, ui.is_enabled(), label));
    if editable && response.hovered() && ui.is_enabled() {
        ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
    }
    theme::paint_focus_ring_outset(ui, &response, rect);
    ui.painter().text(
        rect.left_center(),
        egui::Align2::LEFT_CENTER,
        shown,
        font,
        t.color.text,
    );
    if elided {
        response.on_hover_text(entry);
    }
    clicked
}

/// One row label: painted, dimmed, vertically centred on its control.
fn paint_row_label(ui: &Ui, label: &str, rect: egui::Rect) {
    let t = Tokens::get(ui.ctx());
    ui.painter().text(
        egui::pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::sans(tokens::FS_1, FontWeight::Regular),
        t.color.text_dim,
    );
}

/// Prime the selection before the dialog gives its first field focus after
/// drawing. On Tab, egui can collapse that selection while the field still
/// lacks focus, then grant focus during layout. Restore it on keyboard entry
/// unless the field already accepted an edit. Keep a pointer's own caret.
fn select_all_until_focused(ui: &Ui, response: &Response, value: &str) {
    let keyboard_entry =
        response.gained_focus() && response.interact_pointer_pos().is_none() && !response.changed();
    if !value.is_empty() && (!response.has_focus() || keyboard_entry) {
        select_text(ui, response.id, value);
    }
}

fn select_text(ui: &Ui, id: Id, value: &str) {
    let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(value.chars().count()),
        )));
    egui::TextEdit::store_state(ui.ctx(), id, state);
}

/// `text` shortened from the middle until it fits `width` on one line.
///
/// The ends of a path or a name are what identify it; the middle is what a
/// reader skips. Truncating the tail, as a plain `truncate` does, leaves every
/// view of the same cell reading identically.
pub(crate) fn middle_elided(
    ui: &Ui,
    text: &str,
    font: &egui::FontId,
    color: Color32,
    width: f32,
) -> String {
    let measure = |candidate: &str| {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(candidate.to_owned(), font.clone(), color)
                .size()
                .x
        })
    };
    if measure(text) <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    // Keep a complete final path component where it fits: the cell-view kind
    // is more useful than an arbitrary half of the trailing text.
    let final_component = text
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(text)
        .chars()
        .count();
    let elide = |keep: usize| -> String {
        let balanced_tail = keep / 2;
        let tail = if final_component < chars.len() && final_component < keep {
            balanced_tail.max(final_component)
        } else {
            balanced_tail
        };
        let head = keep - tail;
        let mut candidate: String = chars[..head].iter().collect();
        candidate.push('\u{2026}');
        candidate.extend(chars[chars.len() - tail..].iter());
        candidate
    };
    // Binary search the longest prefix+suffix that still fits, so a long view
    // path costs a handful of measurements rather than one per character.
    let (mut low, mut high) = (0usize, chars.len().saturating_sub(1));
    while low < high {
        let middle = (low + high).div_ceil(2);
        if measure(&elide(middle)) <= width {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    elide(low)
}

/// One compact command form.
///
/// Built, shown and discarded in a frame: the draft it edits lives in the
/// caller's dialog state, not here.
pub struct CommandForm<'a> {
    title: &'a str,
    primary: &'a str,
    secondary: Option<&'a str>,
    secondary_enabled: bool,
    describe: Option<&'a str>,
    primary_enabled: bool,
    fields_enabled: bool,
    label_col: f32,
    status: Result<Option<&'a str>, &'a str>,
    consequence: Option<&'a str>,
    primary_on_enter: bool,
    cancel: &'a str,
    cancel_enabled: bool,
    size: DialogSize,
    first_field: Option<Id>,
    destructive: bool,
    labels_above: bool,
}

impl<'a> CommandForm<'a> {
    pub fn new(title: &'a str, primary: &'a str) -> Self {
        Self {
            title,
            primary,
            secondary: None,
            secondary_enabled: true,
            describe: None,
            primary_enabled: true,
            fields_enabled: true,
            label_col: form::LABEL_COL,
            status: Ok(None),
            consequence: None,
            primary_on_enter: true,
            cancel: "Cancel",
            cancel_enabled: true,
            size: DialogSize::CommandForm,
            first_field: None,
            destructive: false,
            labels_above: false,
        }
    }

    /// The field that has the keyboard as the form opens, focused before it
    /// reads the opening frame's input, so what the reader types straight
    /// after the press that opened the form lands in it. The body returns
    /// the same id. Without it the body's nominee takes the keyboard once the
    /// body has drawn, and that frame's typing is lost.
    pub fn first_field(mut self, id: Id) -> Self {
        self.first_field = Some(id);
        self
    }

    /// The 480-point card, for a form whose last row is a table of what the
    /// command will make or keep, which the 420-point card would elide.
    pub fn wide(mut self) -> Self {
        self.size = DialogSize::Confirmation;
        self
    }

    /// The 520-point card, for a form whose option rows set three choices
    /// side by side in shared columns ([`FormRows::check_columns`],
    /// [`FormRows::segmented_columns`]), which the 420-point card would wrap.
    pub fn option_columns(mut self) -> Self {
        self.size = DialogSize::CommandFormColumns;
        self
    }

    /// The 760-point card, for a form over a table of each change the
    /// command makes ([`Self::show_over`]), whose lines the narrower cards
    /// would cut to a few words.
    pub fn transaction(mut self) -> Self {
        self.size = DialogSize::Transaction;
        self
    }

    /// The 600-point reading column, for the properties of a whole object,
    /// whose values are paths and prose the narrower cards would elide.
    pub fn reading_column(mut self) -> Self {
        self.size = DialogSize::AccountManager;
        self
    }

    /// Cancel's word in the language the rest of the form is written in.
    pub fn cancel_label(mut self, label: &'a str) -> Self {
        self.cancel = label;
        self
    }

    /// Hold Cancel off while the command is finishing what it started — a
    /// save in flight — so leaving cannot abandon it half-done. Esc still
    /// reports [`DialogChoice::Cancelled`]; the caller ignores it meanwhile.
    pub fn cancel_enabled(mut self, enabled: bool) -> Self {
        self.cancel_enabled = enabled;
        self
    }

    /// What the primary will cost that a reader would want to know first —
    /// values it discards. Stated under the rows behind the warning mark,
    /// unless the status refuses, which says more.
    pub fn consequence(mut self, consequence: Option<&'a str>) -> Self {
        self.consequence = consequence;
        self
    }

    /// Hand Enter to the body, for a form holding a
    /// [`FormRows::text_multiline`] row where Enter is a line break.
    pub fn primary_on_enter(mut self, on: bool) -> Self {
        self.primary_on_enter = on;
        self
    }

    /// A plain action beside the primary, for a form whose primary does one
    /// more thing than committing the draft — Save beside Save & compile.
    pub fn secondary(mut self, label: &'a str) -> Self {
        self.secondary = Some(label);
        self
    }

    pub fn secondary_enabled(mut self, enabled: bool) -> Self {
        self.secondary_enabled = enabled;
        self
    }

    /// Set each row's label just above its control, as a part's Properties
    /// form does, for the Properties form of any other object: a form of a
    /// row or two, whose short labels a label column would stand off their
    /// fields.
    pub fn labels_above(mut self) -> Self {
        self.labels_above = true;
        self
    }

    /// Widen the label column for a form whose longest label does not fit
    /// the shared one. Every row of the form still starts its control at one
    /// x; only that x moves.
    pub fn label_column(mut self, width: f32) -> Self {
        self.label_col = width.max(form::LABEL_COL);
        self
    }

    /// Widen the label column to the widest of `labels`, as the rows paint
    /// them, for a form of facts whose names run longer than the shared
    /// column.
    pub fn fit_labels(self, ctx: &Context, labels: &[&str]) -> Self {
        let font = theme::sans(tokens::FS_1, FontWeight::Regular);
        let widest = ctx.fonts_mut(|fonts| {
            labels
                .iter()
                .map(|label| {
                    fonts
                        .layout_no_wrap((*label).to_owned(), font.clone(), Color32::PLACEHOLDER)
                        .size()
                        .x
                })
                .fold(0.0, f32::max)
        });
        self.label_column(widest.ceil())
    }

    /// The sentence assistive technology reads for the whole surface.
    pub fn describe(mut self, description: &'a str) -> Self {
        self.describe = Some(description);
        self
    }

    pub fn primary_enabled(mut self, enabled: bool) -> Self {
        self.primary_enabled = enabled;
        self
    }

    /// The primary in the destructive treatment, for a form whose command
    /// replaces or removes what the reader has.
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Disable every row, for a form that can still be read but not filled —
    /// a read-only document, or one that changed under an open form.
    pub fn fields_enabled(mut self, enabled: bool) -> Self {
        self.fields_enabled = enabled;
        self
    }

    /// The form's status, stated under its rows, over the buttons:
    /// `Ok(None)` says nothing, `Ok(Some(_))` states a neutral fact, `Err(_)`
    /// states why the primary is refused, behind a failure mark. The form
    /// keeps the room the status took, so nothing moves as a draft becomes
    /// valid.
    pub fn status(mut self, status: Result<Option<&'a str>, &'a str>) -> Self {
        self.status = status;
        self
    }

    /// Show the form. `body` returns the control that takes initial focus.
    pub fn show(
        self,
        ctx: &Context,
        body: impl FnOnce(&mut FormRows<'_>) -> Option<Id>,
    ) -> DialogChoice {
        self.show_parts(ctx, body, None::<fn(&mut Ui)>)
    }

    /// The form over a part that runs edge to edge: its rows keep the
    /// body's inset, as the title and the buttons do, and `below` draws
    /// under them across the whole body, flush to its sides, as a dialog's
    /// table under its band does.
    pub fn show_over(
        self,
        ctx: &Context,
        body: impl FnOnce(&mut FormRows<'_>) -> Option<Id>,
        below: impl FnOnce(&mut Ui),
    ) -> DialogChoice {
        self.show_parts(ctx, body, Some(below))
    }

    fn show_parts(
        self,
        ctx: &Context,
        body: impl FnOnce(&mut FormRows<'_>) -> Option<Id>,
        below: Option<impl FnOnce(&mut Ui)>,
    ) -> DialogChoice {
        let status = self.status;
        let fields_enabled = self.fields_enabled;
        let label_col = self.label_col;
        let labels_above = self.labels_above;
        // Cancel is the only word any form in this family has for leaving.
        // Enter commits, except in a form that said its body owns the key.
        let mut dialog = Dialog::new(self.title, self.primary)
            .size(self.size)
            .overlay_scrollbar()
            .ghost(self.cancel)
            .ghost_enabled(self.cancel_enabled)
            .primary_enabled(self.primary_enabled)
            .primary_on_enter(self.primary_on_enter)
            .initial_focus(
                self.first_field
                    .map_or(DialogInitialFocus::BodyControl, DialogInitialFocus::Control),
            );
        if let Some(secondary) = self.secondary {
            dialog = dialog
                .secondary(secondary)
                .secondary_enabled(self.secondary_enabled);
        }
        if self.destructive {
            dialog = dialog.destructive();
        }
        if let Some(describe) = self.describe {
            dialog = dialog.description(describe);
        }
        if below.is_some() {
            dialog = dialog.flush_body();
        }
        match (status, self.consequence) {
            (Err(refusal), _) => {
                dialog = dialog.hint(refusal).hint_tone(DialogHintTone::Error);
            }
            (Ok(_), Some(consequence)) => {
                dialog = dialog.hint(consequence).hint_tone(DialogHintTone::Warn);
            }
            (Ok(Some(fact)), None) => dialog = dialog.hint(fact),
            (Ok(None), None) => {}
        }
        let mut focused_field = None;
        let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
            // Every gap in this body is stated, so nothing is the sum of an
            // explicit space and egui's own inter-widget one.
            ui.spacing_mut().item_spacing.y = 0.0;
            let rows = |ui: &mut Ui| {
                if !fields_enabled {
                    ui.disable();
                }
                let mut rows = FormRows::new(ui, label_col);
                rows.stacked |= labels_above;
                body(&mut rows)
            };
            let requested = match below {
                None => rows(ui),
                Some(below) => {
                    // The flush body leaves the rows' inset to the form.
                    let requested = egui::Frame::NONE
                        .inner_margin(egui::Margin::same(DIALOG_BODY_INSET as i8))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            rows(ui)
                        })
                        .inner;
                    below(ui);
                    requested
                }
            };
            focused_field = requested;
            requested
        });
        if let Err(message) = status {
            mark_invalid(ctx, focused_field, message);
        }
        choice
    }
}

/// Mark the form's principal field invalid, and give it the refusal as its
/// description, so the sentence under the rows reaches a screen reader that
/// never leaves the field.
///
/// The principal field is the one the body nominates for initial focus, which
/// in a form of this size is the field every refusal is about.
fn mark_invalid(ctx: &Context, field: Option<Id>, message: &str) {
    let Some(field) = field else {
        return;
    };
    let message = message.to_owned();
    ctx.accesskit_node_builder(field, |node| {
        node.set_description(message.clone());
        node.set_invalid(egui::accesskit::Invalid::True);
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;

    /// One frame of a form holding one list, with `events` delivered to it:
    /// what the form chose and whether the list asked to add.
    fn list_frame(
        ctx: &Context,
        id: Id,
        draft: &mut String,
        events: Vec<egui::Event>,
    ) -> (DialogChoice, bool) {
        let entries = vec!["include".to_owned()];
        let mut outcome = (DialogChoice::None, false);
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 640.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                let mut add = false;
                let choice = CommandForm::new("Lists", "Commit").show(ctx, |rows| {
                    add = rows
                        .list(
                            "Paths",
                            id,
                            &entries,
                            draft,
                            ListWords {
                                hint: "",
                                remove: "Remove",
                                pick: None,
                            },
                        )
                        .add;
                    None
                });
                outcome = (choice, add);
            },
        );
        outcome
    }

    /// Enter in a list's field asks to add what it holds and is spent there,
    /// so a reader filling a list never commits the form by accident; Enter
    /// in an empty field is the form's again.
    #[test]
    fn enter_in_a_list_field_adds_and_never_commits_the_form() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let id = Id::new("command-form.list-enter.field");
        let enter = || egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let mut draft = String::from("models");
        list_frame(&ctx, id, &mut draft, Vec::new());
        ctx.memory_mut(|memory| memory.request_focus(id));
        list_frame(&ctx, id, &mut draft, Vec::new());
        let (choice, add) = list_frame(&ctx, id, &mut draft, vec![enter()]);
        assert!(add, "Enter in a filled field asks to add");
        assert_eq!(choice, DialogChoice::None, "and does not commit the form");

        draft.clear();
        ctx.memory_mut(|memory| memory.request_focus(id));
        list_frame(&ctx, id, &mut draft, Vec::new());
        let (choice, add) = list_frame(&ctx, id, &mut draft, vec![enter()]);
        assert!(!add, "an empty field has nothing to add");
        assert_eq!(choice, DialogChoice::Primary, "so Enter is the form's");
    }

    /// A form opens with its first field's prefilled value selected, so what
    /// the reader types replaces it, and Tab selects the next field's whole
    /// value too. The dialog hands its field the keyboard only after drawing
    /// it, which egui never reports as the field gaining focus.
    #[test]
    fn a_form_opens_with_its_prefilled_value_selected_for_typing_over() {
        fn frame(ctx: &Context, name: &mut String, width: &mut String, events: Vec<egui::Event>) {
            let _ = ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1024.0, 640.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    let _ = CommandForm::new("Rename", "Rename").show(ctx, |rows| {
                        let field = Id::new("command-form.open-select.name");
                        rows.text("Name", field, name, "");
                        rows.quantity(
                            "Width",
                            Id::new("command-form.open-select.width"),
                            width,
                            "",
                            "m",
                            "",
                        );
                        Some(field)
                    });
                },
            );
        }
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut name = String::from("old_name");
        let mut width = String::from("10u");
        for _ in 0..3 {
            frame(&ctx, &mut name, &mut width, Vec::new());
        }
        frame(
            &ctx,
            &mut name,
            &mut width,
            vec![egui::Event::Text("amp".to_owned())],
        );
        assert_eq!(name, "amp", "typing replaced the prefilled name");

        let tab = egui::Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut name, &mut width, vec![tab]);
        frame(&ctx, &mut name, &mut width, Vec::new());
        frame(
            &ctx,
            &mut name,
            &mut width,
            vec![egui::Event::Text("2".to_owned())],
        );
        assert_eq!(width, "2", "Tab selected the next field's whole value");
        assert_eq!(name, "amp", "and left the first field as typed");
    }

    /// Every text painted by one settled pass of `pass`, with its ink.
    fn painted_texts(pass: impl FnMut(&Context)) -> Vec<egui::epaint::TextShape> {
        fn walk(shape: &egui::Shape, into: &mut Vec<egui::epaint::TextShape>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, into)),
                egui::Shape::Text(text) => into.push(text.clone()),
                _ => {}
            }
        }
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 640.0),
            )),
            ..Default::default()
        };
        let mut pass = pass;
        let mut shapes = Vec::new();
        for _ in 0..3 {
            shapes = ctx.run_headless(input(), |ctx| pass(ctx)).shapes;
        }
        let mut texts = Vec::new();
        for clipped in &shapes {
            walk(&clipped.shape, &mut texts);
        }
        texts
    }

    /// A read-only fact reaches assistive technology as the pair it paints,
    /// with the bounds it is painted in: a node without bounds is dropped by
    /// every consumer of the tree.
    #[test]
    fn a_value_row_is_published_with_its_bounds() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 640.0),
            )),
            ..Default::default()
        };
        let mut nodes = Vec::new();
        for _ in 0..2 {
            let output = ctx.run_headless(input(), |ui| {
                let _ = CommandForm::new("Rename", "Rename").show(ui, |rows| {
                    rows.value("Object", "Resistor R1");
                    None
                });
            });
            nodes = output
                .platform_output
                .accesskit_update
                .expect("AccessKit tree update")
                .nodes;
        }
        let node = nodes
            .iter()
            .map(|(_, node)| node)
            .find(|node| node.label() == Some("Object") && node.value() == Some("Resistor R1"))
            .expect("the fact is published as its label and value");
        let bounds = node.bounds().expect("the fact is published with bounds");
        assert!(bounds.x1 > bounds.x0 && bounds.y1 > bounds.y0);
    }

    /// A line derived under a row reaches assistive technology as the label
    /// it paints, with the bounds it is painted in, in each of its faces: a
    /// line under a control was painted and never read.
    #[test]
    fn a_derived_line_is_published_as_its_label_with_its_bounds() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 640.0),
            )),
            ..Default::default()
        };
        let lines = [
            "Only Free applies here: this view cannot change the document pitch.",
            "bus<3> bus<2> bus<1> bus<0>",
        ];
        let mut nodes = Vec::new();
        for _ in 0..2 {
            let output = ctx.run_headless(input(), |ui| {
                let _ = CommandForm::new("Bus tap", "Place").show(ui, |rows| {
                    rows.value("Bus", "bus<3:0>");
                    rows.derived(lines[0]);
                    rows.derived_mono(lines[1]);
                    None
                });
            });
            nodes = output
                .platform_output
                .accesskit_update
                .expect("AccessKit tree update")
                .nodes;
        }
        for line in lines {
            let node = nodes
                .iter()
                .map(|(_, node)| node)
                .find(|node| node.label() == Some(line))
                .unwrap_or_else(|| panic!("{line:?} is published as its label"));
            assert_eq!(node.role(), egui::accesskit::Role::Label);
            let bounds = node.bounds().expect("the line is published with bounds");
            assert!(bounds.x1 > bounds.x0 && bounds.y1 > bounds.y0);
        }
    }

    /// A consequence is stated behind the warning mark in the body's ink, and a
    /// refusal, which says more, takes its place.
    #[test]
    fn a_consequence_is_marked_and_gives_way_to_a_refusal() {
        let consequence = "2 authored parameter values are discarded.";
        let refusal = "The schematic changed. Close and reopen Replace instance.";
        let form = |status: Result<Option<&'static str>, &'static str>| {
            painted_texts(move |ctx| {
                let _ = CommandForm::new("Replace instance", "Replace")
                    .status(status)
                    .consequence(Some(consequence))
                    .show(ctx, |rows| {
                        rows.value("Current", "Resistor R1");
                        None
                    });
            })
        };
        let warned = form(Ok(None));
        let text = warned
            .iter()
            .find(|text| text.galley.job.text == consequence)
            .expect("the consequence is stated");
        assert_eq!(text.fallback_color, Tokens::default().color.text);
        let refused = form(Err(refusal));
        assert!(refused.iter().any(|text| text.galley.job.text == refusal));
        assert!(
            !refused
                .iter()
                .any(|text| text.galley.job.text == consequence)
        );
    }
}
