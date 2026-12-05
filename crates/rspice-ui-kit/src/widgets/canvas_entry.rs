//! The in-canvas entry: what a command wears when the only thing it still
//! needs is a name, and the reader has already said where.
//!
//! A net label, an off-sheet connector and a bus tap are placed at a click.
//! The click carries the anchor, the sheet and the object under the pointer,
//! so a modal that opens in the middle of the screen to ask for coordinates is
//! asking for what it was already given, and takes the drawing out from under
//! the reader while it does. This is the other shape: a small card at the
//! click, one or two fields in it, Enter to place and Escape to leave. A
//! table's cell whose value is more than a line of words opens the same
//! card under itself.
//!
//! It is deliberately the same vocabulary as [`super::command_form`] — the
//! same row grammar, the same reserved status slot, the same failure mark in
//! front of neutral words — so the two read as one family and a command can
//! move between them without the reader learning a second set of rules.

use egui::{Align, Context, Id, Key, Layout, Modifiers, Order, Response, Ui, vec2};

use crate::text::ReadingOrderEdit;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

use super::form;
use super::segmented::SegmentedWidth;
use super::select::select;
use super::status_mark::{PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, paint_problem_mark};

/// The card's width. Wide enough for a bus slice and its resolved bits, narrow
/// enough to sit beside the pointer without covering the drawing it names.
const CARD_WIDTH: f32 = 248.0;
/// Air inside the card.
const CARD_PADDING: i8 = 8;
/// The label column. Every control in the card starts at one x.
const LABEL_COL: f32 = 52.0;
/// Air between a row's label and its control.
const LABEL_GAP: f32 = 6.0;
/// Air between two rows.
const ROW_GAP: f32 = 6.0;
/// One derived or status line, at `FS_0`.
const LINE_H: f32 = 14.0;
/// How many lines the status slot reserves. A refusal in a card this narrow
/// reaches a second line often enough that reserving one would make the card
/// resize while the reader types.
const STATUS_LINES: usize = 2;
/// Air between the last row and the status slot.
const STATUS_GAP: f32 = 6.0;
/// How far the card sits from the click, so the pointer never covers the
/// first field.
const ANCHOR_OFFSET: f32 = 12.0;
/// Air kept between the card and the edge of the screen.
const SCREEN_MARGIN: f32 = 8.0;
/// Air between a table's cell and the card it opens, as between a field
/// and its list.
const CELL_GAP: f32 = 2.0;

/// What the reader did to an open entry this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasEntryChoice {
    /// Still typing.
    None,
    /// Enter, on a draft the caller said it would accept.
    Commit,
    /// Escape, or a click outside the card.
    Cancelled,
}

/// The rows of one entry, on the card's label column.
pub struct CanvasEntryRows<'u> {
    ui: &'u mut Ui,
    started: bool,
}

impl<'u> CanvasEntryRows<'u> {
    fn new(ui: &'u mut Ui) -> Self {
        ui.spacing_mut().item_spacing.y = 0.0;
        Self { ui, started: false }
    }

    fn row<R>(&mut self, label: &str, control: impl FnOnce(&mut Ui, f32) -> R) -> R {
        if self.started {
            self.ui.add_space(ROW_GAP);
        }
        self.started = true;
        let t = Tokens::get(self.ui.ctx());
        let row_h = t.metrics.ctl_h;
        let width = self.ui.available_width();
        self.ui
            .allocate_ui_with_layout(
                vec2(width, row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = LABEL_GAP;
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(LABEL_COL, row_h), egui::Sense::hover());
                    ui.painter().text(
                        egui::pos2(rect.left(), rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        label,
                        theme::sans(tokens::FS_0, FontWeight::Regular),
                        t.color.text_dim,
                    );
                    let width = ui.available_width();
                    control(ui, width)
                },
            )
            .inner
    }

    /// What the card is about, across its top, with one compact button at its
    /// right end when `action` names one ("Remove"). Returns whether that
    /// button was pressed.
    pub fn heading(&mut self, title: &str, action: Option<&str>) -> bool {
        if self.started {
            self.ui.add_space(ROW_GAP);
        }
        self.started = true;
        let t = Tokens::get(self.ui.ctx());
        let row_h = t.metrics.ctl_h;
        let width = self.ui.available_width();
        self.ui
            .allocate_ui_with_layout(
                vec2(width, row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = LABEL_GAP;
                    let button = action.map(|label| super::Button::new(label).compact());
                    let reserved = button
                        .as_ref()
                        .map_or(0.0, |button| button.measured_width(ui) + LABEL_GAP);
                    let (rect, response) = ui.allocate_exact_size(
                        vec2((width - reserved).max(1.0), row_h),
                        egui::Sense::hover(),
                    );
                    let font = theme::sans(tokens::FS_1, FontWeight::Medium);
                    let galley = ui.fonts_mut(|fonts| {
                        fonts.layout_job(egui::text::LayoutJob {
                            wrap: egui::text::TextWrapping::truncate_at_width(rect.width()),
                            ..egui::text::LayoutJob::simple_singleline(
                                title.to_owned(),
                                font,
                                t.color.text,
                            )
                        })
                    });
                    let top = rect.center().y - galley.size().y * 0.5;
                    ui.painter()
                        .galley(egui::pos2(rect.left(), top), galley, t.color.text);
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, title)
                    });
                    ui.ctx().accesskit_node_builder(response.id, |node| {
                        node.set_role(egui::accesskit::Role::Heading);
                        node.set_label(title);
                    });
                    button.is_some_and(|button| button.show(ui).clicked())
                },
            )
            .inner
    }

    /// One single-line mono field.
    pub fn text(&mut self, label: &str, id: Id, value: &mut String, hint: &str) -> Response {
        self.row(label, |ui, width| {
            let t = Tokens::get(ui.ctx());
            let reading = ReadingOrderEdit::new(ui, value, theme::field_mono(), None, false);
            let mut lay_out = reading.as_ref().map(ReadingOrderEdit::layouter);
            let mut edit = egui::TextEdit::singleline(value)
                .id(id)
                .font(theme::field_mono())
                .hint_text(hint)
                .vertical_align(Align::Center)
                .margin(egui::Margin::symmetric(6, 4));
            if let Some(lay_out) = lay_out.as_mut() {
                edit = edit.layouter(lay_out);
            }
            let size = vec2(width, t.metrics.ctl_h);
            let response = match &reading {
                // `Ui::add_sized`, keeping the editor's output.
                Some(reading) => {
                    reading
                        .show(ui, |ui| {
                            let layout = Layout::centered_and_justified(ui.layout().main_dir());
                            ui.allocate_ui_with_layout(size, layout, |ui| edit.show(ui))
                                .inner
                        })
                        .response
                        .response
                }
                None => ui.add_sized(size, edit),
            };
            form::name_control(ui, &response, label);
            response
        })
    }

    /// One single-line mono field with `unit` inside its trailing edge, as
    /// the inspector sets a value's.
    pub fn quantity(&mut self, label: &str, value: &mut String, unit: &str) -> Response {
        self.row(label, |ui, width| {
            form::mono_input_with_unit(ui, label, value, width, Some(unit))
        })
    }

    /// One of `options`, as a segmented group across the card. Returns
    /// whether the reader chose another.
    pub fn segmented(
        &mut self,
        id_salt: &'static str,
        options: &[&str],
        selected: &mut usize,
    ) -> bool {
        self.block(|ui| super::segmented(ui, id_salt, options, selected, SegmentedWidth::Equal))
    }

    /// One of `options`, as a segmented group on a labelled row. Returns
    /// whether the reader chose another.
    pub fn choice(
        &mut self,
        label: &str,
        id_salt: &'static str,
        options: &[&str],
        selected: &mut usize,
    ) -> bool {
        self.row(label, |ui, _| {
            super::segmented(ui, id_salt, options, selected, SegmentedWidth::Equal)
        })
    }

    /// The card's whole width, for a kit widget that is not a labelled row:
    /// a list of values, or the rows of a table.
    pub fn block<R>(&mut self, body: impl FnOnce(&mut Ui) -> R) -> R {
        if self.started {
            self.ui.add_space(ROW_GAP);
        }
        self.started = true;
        body(self.ui)
    }

    /// [`Self::block`] in the control column alone, under the labelled rows'
    /// controls: for rows that read as a column of the fields above them.
    pub fn under_controls<R>(&mut self, body: impl FnOnce(&mut Ui) -> R) -> R {
        self.block(|ui| {
            let mut column = ui.available_rect_before_wrap();
            column.min.x += LABEL_COL + LABEL_GAP;
            ui.scope_builder(egui::UiBuilder::new().max_rect(column), body)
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

    /// A computed line under the control it reads off, indented to the control
    /// column: what the draft declares, never what is true of every draft.
    pub fn derived(&mut self, text: &str) {
        self.derived_from(text, LABEL_COL + LABEL_GAP);
    }

    /// [`Self::derived`] under a [`Self::block`], from the card's left edge,
    /// where the block's rows and rules start.
    pub fn derived_flush(&mut self, text: &str) {
        self.derived_from(text, 0.0);
    }

    /// [`Self::derived_flush`] of `text` where it fits one line, of
    /// `shorter` where it does not.
    pub fn derived_flush_fitting(&mut self, text: &str, shorter: &str) {
        let font = derived_font();
        let fits = self.ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER)
                .size()
                .x
        }) <= self.ui.available_width();
        self.derived_from(if fits { text } else { shorter }, 0.0);
    }

    fn derived_from(&mut self, text: &str, indent: f32) {
        let t = Tokens::get(self.ui.ctx());
        self.ui.add_space(4.0);
        let full_width = self.ui.available_width();
        let width = (full_width - indent).max(1.0);
        let font = derived_font();
        let mut job = egui::text::LayoutJob::single_section(
            text.to_owned(),
            egui::TextFormat {
                font_id: font,
                color: t.color.text_faint,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: width,
            max_rows: 2,
            overflow_character: Some('\u{2026}'),
            ..Default::default()
        };
        let galley = self.ui.fonts_mut(|fonts| fonts.layout_job(job));
        let height = galley.size().y.max(LINE_H);
        let (rect, response) = self
            .ui
            .allocate_exact_size(vec2(full_width, height), egui::Sense::hover());
        self.ui.painter().galley(
            egui::pos2(rect.left() + indent, rect.top()),
            galley,
            t.color.text_faint,
        );
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
        let value = text.to_owned();
        self.ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Label);
            node.set_value(value.clone());
        });
    }
}

/// The face of a derived line.
fn derived_font() -> egui::FontId {
    theme::mono(tokens::FS_0, FontWeight::Regular)
}

/// One in-canvas entry, anchored at the click that opened it.
///
/// Built, shown and discarded in a frame: the draft it edits lives in the
/// caller's state.
pub struct CanvasEntry<'a> {
    id_salt: &'a str,
    label: &'a str,
    anchor: egui::Pos2,
    status: Result<Option<&'a str>, &'a str>,
    commit_enabled: bool,
    /// Cancel's and commit's labels, when the card has buttons at its foot.
    buttons: Option<(&'a str, &'a str)>,
    /// The object the card stands beside and keeps clear of, and the stage
    /// it stays on, when it opens on an object rather than at a click.
    beside: Option<(egui::Rect, egui::Rect)>,
    /// The cell the card hangs from, and the stage it stays on, when it
    /// opens on a table's cell.
    under: Option<(egui::Rect, egui::Rect)>,
}

impl<'a> CanvasEntry<'a> {
    /// `label` names the whole card to assistive technology — "Net label",
    /// "Bus tap" — and is never painted: the fields say what they are.
    pub fn new(id_salt: &'a str, label: &'a str, anchor: egui::Pos2) -> Self {
        Self {
            id_salt,
            label,
            anchor,
            status: Ok(None),
            commit_enabled: true,
            buttons: None,
            beside: None,
            under: None,
        }
    }

    /// Open beside `object`, the screen box of what the card edits with
    /// everything it letters, in place of at the click: to its right, or to
    /// its left where the right has no room on `stage`, its top level with
    /// the object's and pulled up when it would run past the stage's foot.
    /// It covers neither the object nor its words while the reader types.
    pub fn beside(mut self, object: egui::Rect, stage: egui::Rect) -> Self {
        self.beside = Some((object, stage));
        self
    }

    /// Open under `cell`, a table cell's screen box, in place of at the
    /// click: its left edge on the cell's, as a cell's own list opens, or
    /// over the cell where `stage` has no room under it, and on the stage.
    pub fn under(mut self, cell: egui::Rect, stage: egui::Rect) -> Self {
        self.under = Some((cell, stage));
        self
    }

    /// Buttons across the card's foot, under the status slot, each as wide as
    /// the other: `cancel` leaves as Escape does and `commit`, the accent
    /// one, does what Enter does, greyed while Enter is refused. A card whose
    /// Enter does more than name something says what it does in a button.
    pub fn buttons(mut self, cancel: &'a str, commit: &'a str) -> Self {
        self.buttons = Some((cancel, commit));
        self
    }

    /// The validation slot: `Ok(None)` says nothing, `Ok(Some(_))` states a
    /// neutral fact, `Err(_)` states why Enter is refused, behind a failure
    /// mark. The slot is one line tall whatever it says, so the card does not
    /// change size under the pointer as a name is typed.
    pub fn status(mut self, status: Result<Option<&'a str>, &'a str>) -> Self {
        self.status = status;
        self
    }

    /// Whether Enter commits. A refused draft keeps the entry open.
    pub fn commit_enabled(mut self, enabled: bool) -> Self {
        self.commit_enabled = enabled;
        self
    }

    /// Show the entry. `body` returns the control that takes the caret.
    pub fn show(
        self,
        ctx: &Context,
        body: impl FnOnce(&mut CanvasEntryRows<'_>) -> Option<Id>,
    ) -> CanvasEntryChoice {
        let t = Tokens::get(ctx);
        let area_id = Id::new(("rspice.canvas-entry", self.id_salt));
        let footed = self.buttons.is_some();
        let position = match (self.beside, self.under) {
            (Some((object, stage)), _) => placed_beside(ctx, area_id, object, stage, footed),
            (None, Some((cell, stage))) => placed_under(ctx, area_id, cell, stage, footed),
            (None, None) => placed_at(ctx, self.anchor, footed),
        };
        let status = self.status;
        let label = self.label;
        let buttons = self.buttons;
        let commit_enabled = self.commit_enabled;
        let mut pressed = CanvasEntryChoice::None;

        let mut focus_target = None;
        let area = egui::Area::new(area_id)
            .order(Order::Foreground)
            .fixed_pos(position)
            .interactable(true)
            .show(ctx, |ui| {
                ui.set_width(CARD_WIDTH);
                egui::Frame::new()
                    .fill(t.color.bg_panel)
                    .stroke(egui::Stroke::new(1.0, t.color.border_strong))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(CARD_PADDING))
                    .shadow(t.shadow())
                    .show(ui, |ui| {
                        ui.set_width(CARD_WIDTH - f32::from(CARD_PADDING) * 2.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        focus_target = {
                            let mut rows = CanvasEntryRows::new(&mut *ui);
                            body(&mut rows)
                        };
                        paint_status(ui, status);
                        if let Some((cancel, commit)) = buttons {
                            pressed = paint_buttons(ui, cancel, commit, commit_enabled);
                        }
                    });
            });
        ctx.accesskit_node_builder(area_id, |node| {
            node.set_label(label.to_owned());
        });

        // The caret belongs in the first field from the frame the entry opens,
        // so the reader types a name rather than hunting for where to.
        if let Some(field) = focus_target
            && ctx.memory(|memory| memory.focused()).is_none()
        {
            ctx.memory_mut(|memory| memory.request_focus(field));
        }
        if let (Some(field), Err(message)) = (focus_target, status) {
            let message = message.to_owned();
            ctx.accesskit_node_builder(field, |node| {
                node.set_description(message.clone());
                node.set_invalid(egui::accesskit::Invalid::True);
            });
        }

        // Escape leaves at once: this draft owns nothing, so there is nothing
        // to confirm the discard of. While a dropdown is open both keys are
        // its own — Escape closes it, Enter picks from it — and neither has
        // anything to say about the entry behind it.
        if pressed != CanvasEntryChoice::None {
            return pressed;
        }
        let dropdown_open = ctx.any_popup_open();
        if !dropdown_open && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        {
            return CanvasEntryChoice::Cancelled;
        }
        let entered =
            !dropdown_open && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));
        if entered && self.commit_enabled {
            return CanvasEntryChoice::Commit;
        }
        // A press anywhere else is the reader going back to the drawing. A
        // press inside an open dropdown is not: the dropdown is a layer of
        // its own, and dismissing on it would close the entry whenever an
        // option was picked.
        let dismissed = ctx.input(|input| input.pointer.any_pressed())
            && !area.response.contains_pointer()
            && !dropdown_open;
        if dismissed {
            return CanvasEntryChoice::Cancelled;
        }
        CanvasEntryChoice::None
    }
}

/// Where the card sits: beside the click, pulled back inside the screen when
/// the click was near an edge.
fn placed_at(ctx: &Context, anchor: egui::Pos2, buttons: bool) -> egui::Pos2 {
    let screen = ctx.viewport_rect();
    let height = tallest(ctx, buttons);
    let x = (anchor.x + ANCHOR_OFFSET).min(screen.right() - CARD_WIDTH - SCREEN_MARGIN);
    let y = (anchor.y + ANCHOR_OFFSET).min(screen.bottom() - height - SCREEN_MARGIN);
    egui::pos2(
        x.max(screen.left() + SCREEN_MARGIN),
        y.max(screen.top() + SCREEN_MARGIN),
    )
}

/// The height of the tallest card this widget builds, for placing a card
/// before it is laid out: a heading, two rows, a derived line, the status
/// slot and the buttons under it.
fn tallest(ctx: &Context, buttons: bool) -> f32 {
    let control = Tokens::get(ctx).metrics.ctl_h;
    let foot = if buttons { STATUS_GAP + control } else { 0.0 };
    4.0 * (control + ROW_GAP)
        + STATUS_GAP
        + LINE_H * STATUS_LINES as f32
        + foot
        + f32::from(CARD_PADDING) * 2.0
}

/// Where a card opened on `object` sits: clear of it on its right, or on
/// its left at the stage's right edge, top level with it, and inside the
/// stage. Its height is the one it was laid out at last frame, once it has
/// been.
fn placed_beside(
    ctx: &Context,
    area_id: Id,
    object: egui::Rect,
    stage: egui::Rect,
    buttons: bool,
) -> egui::Pos2 {
    let stage = stage.intersect(ctx.viewport_rect()).shrink(SCREEN_MARGIN);
    let height = ctx
        .memory(|memory| memory.area_rect(area_id))
        .map_or_else(|| tallest(ctx, buttons), |laid_out| laid_out.height());
    let right = object.right() + ANCHOR_OFFSET;
    let left = object.left() - ANCHOR_OFFSET - CARD_WIDTH;
    let x = if right + CARD_WIDTH <= stage.right() {
        right
    } else if left >= stage.left() {
        left
    } else if stage.right() - object.right() >= object.left() - stage.left() {
        // Room on neither side: the roomier one, on the stage.
        stage.right() - CARD_WIDTH
    } else {
        stage.left()
    };
    let y = object.top().min(stage.bottom() - height).max(stage.top());
    egui::pos2(x.max(stage.left()), y)
}

/// Where a card opened on a table's `cell` sits: under it, its left edge on
/// the cell's, or over it where the stage has no room under it, and inside
/// the stage. Its height is the one it was laid out at last frame, once it
/// has been.
fn placed_under(
    ctx: &Context,
    area_id: Id,
    cell: egui::Rect,
    stage: egui::Rect,
    buttons: bool,
) -> egui::Pos2 {
    let stage = stage.intersect(ctx.viewport_rect()).shrink(SCREEN_MARGIN);
    let height = ctx
        .memory(|memory| memory.area_rect(area_id))
        .map_or_else(|| tallest(ctx, buttons), |laid_out| laid_out.height());
    let x = cell
        .left()
        .min(stage.right() - CARD_WIDTH)
        .max(stage.left());
    let under = cell.bottom() + CELL_GAP;
    let over = cell.top() - CELL_GAP - height;
    let y = if under + height <= stage.bottom() {
        under
    } else if over >= stage.top() {
        over
    } else {
        (stage.bottom() - height).max(stage.top())
    };
    egui::pos2(x, y)
}

/// Cancel and commit at the card's right, each as wide as the wider label
/// needs, commit last and in the accent.
fn paint_buttons(ui: &mut Ui, cancel: &str, commit: &str, enabled: bool) -> CanvasEntryChoice {
    ui.add_space(STATUS_GAP);
    let width = super::Button::new(cancel)
        .measured_width(ui)
        .max(super::Button::new(commit).accent().measured_width(ui));
    let height = Tokens::get(ui.ctx()).metrics.ctl_h;
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), height),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = LABEL_GAP;
            let committed = super::Button::new(commit)
                .accent()
                .enabled(enabled)
                .min_width(width)
                .max_width(width)
                .show(ui)
                .clicked();
            let cancelled = super::Button::new(cancel)
                .min_width(width)
                .max_width(width)
                .show(ui)
                .clicked();
            if committed {
                CanvasEntryChoice::Commit
            } else if cancelled {
                CanvasEntryChoice::Cancelled
            } else {
                CanvasEntryChoice::None
            }
        },
    )
    .inner
}

/// The status slot: up to [`STATUS_LINES`] lines, and no band at all when it
/// says nothing.
///
/// A refusal in a card this narrow runs to a second line more often than not,
/// so it wraps rather than eliding. Unlike a dialog's, this slot is not
/// reserved: the card has no footer under it, so a refusal appearing grows
/// the card downwards and moves nothing the reader is pointing at — and a
/// card that reserved it would be a card with a permanent empty band.
fn paint_status(ui: &mut Ui, status: Result<Option<&str>, &str>) {
    let t = Tokens::get(ui.ctx());
    let (message, color, problem) = match status {
        Ok(None) => return,
        Ok(Some(message)) => (message, t.color.text_dim, None),
        Err(message) => (message, t.color.text, Some(Problem::Failure)),
    };
    ui.add_space(STATUS_GAP);
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(
        vec2(width, LINE_H * STATUS_LINES as f32),
        egui::Sense::hover(),
    );
    let text_left = if problem.is_some() {
        PROBLEM_MARK_ADVANCE
    } else {
        0.0
    };
    let mut job = egui::text::LayoutJob::single_section(
        message.to_owned(),
        egui::TextFormat {
            font_id: theme::sans(tokens::FS_0, FontWeight::Regular),
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: (width - text_left).max(1.0),
        max_rows: STATUS_LINES,
        overflow_character: Some('\u{2026}'),
        ..Default::default()
    };
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    if let Some(problem) = problem {
        let first_line = galley
            .rows
            .first()
            .map_or(galley.size().y * 0.5, |row| row.rect().center().y);
        paint_problem_mark(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(
                    rect.left() + PROBLEM_MARK_SIDE * 0.5,
                    rect.top() + first_line,
                ),
                egui::Vec2::splat(PROBLEM_MARK_SIDE),
            ),
            problem,
        );
    }
    ui.painter().galley(
        egui::pos2(rect.left() + text_left, rect.top()),
        galley,
        color,
    );
    let message = message.to_owned();
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Label);
        node.set_value(message.clone());
        if let Some(problem) = problem {
            node.set_description(problem.announcement());
        }
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn entry(
        ctx: &Context,
        anchor: egui::Pos2,
        name: &mut String,
        status: Result<Option<&str>, &str>,
        commit_enabled: bool,
        events: Vec<egui::Event>,
    ) -> (CanvasEntryChoice, egui::Rect) {
        let mut rect = egui::Rect::NOTHING;
        let mut choice = CanvasEntryChoice::None;
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 640.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                choice = CanvasEntry::new("test.net-label", "Net label", anchor)
                    .status(status)
                    .commit_enabled(commit_enabled)
                    .show(ctx, |rows| {
                        let id = Id::new("test.net-label.name");
                        let response = rows.text("Name", id, name, "vout");
                        rect = response.rect;
                        Some(id)
                    });
            },
        );
        (choice, rect)
    }

    fn key(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    /// Enter places, Escape leaves, and a refused draft stays open under both
    /// — the caller decides what Enter is allowed to do with it.
    #[test]
    fn enter_commits_an_accepted_draft_and_escape_always_leaves() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let anchor = egui::pos2(300.0, 200.0);
        let mut name = String::from("vout");
        for _ in 0..2 {
            entry(&ctx, anchor, &mut name, Ok(None), true, Vec::new());
        }
        let (choice, _) = entry(
            &ctx,
            anchor,
            &mut name,
            Ok(None),
            true,
            vec![key(Key::Enter)],
        );
        assert_eq!(choice, CanvasEntryChoice::Commit);

        let (choice, _) = entry(
            &ctx,
            anchor,
            &mut name,
            Err("two nodes: a net name holds no space"),
            false,
            vec![key(Key::Enter)],
        );
        assert_eq!(
            choice,
            CanvasEntryChoice::None,
            "a refused draft is not placed by Enter"
        );

        let (choice, _) = entry(
            &ctx,
            anchor,
            &mut name,
            Err("two nodes: a net name holds no space"),
            false,
            vec![key(Key::Escape)],
        );
        assert_eq!(choice, CanvasEntryChoice::Cancelled);
    }

    /// The card sits beside the click, and is pulled back onto the screen
    /// when the click was in the bottom-right corner.
    #[test]
    fn the_card_follows_the_click_and_stays_on_screen() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut name = String::new();
        let (_, inside) = entry(
            &ctx,
            egui::pos2(300.0, 200.0),
            &mut name,
            Ok(None),
            true,
            Vec::new(),
        );
        assert!(
            inside.left() > 300.0 && inside.top() > 200.0,
            "the card is placed past the click: {inside:?}"
        );

        let (_, corner) = entry(
            &ctx,
            egui::pos2(1_020.0, 636.0),
            &mut name,
            Ok(None),
            true,
            Vec::new(),
        );
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1024.0, 640.0));
        assert!(
            screen.contains_rect(corner),
            "the card left the screen: {corner:?}"
        );
    }

    /// The card opened on an object stands beside it, clear of it and level
    /// with its top, and on its left when the object is at the stage's right
    /// edge.
    #[test]
    fn a_card_opened_on_an_object_stands_clear_of_it_and_flips_at_the_edge() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let stage = egui::Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(900.0, 640.0));
        let card = |object: egui::Rect| {
            let mut name = String::new();
            for _ in 0..2 {
                let _ = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1024.0, 640.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        CanvasEntry::new("test.beside", "Sweep", object.right_top())
                            .beside(object, stage)
                            .buttons("Cancel", "Run")
                            .show(ctx, |rows| {
                                let id = Id::new("test.beside.values");
                                rows.text("Values", id, &mut name, "1k, 2k");
                                Some(id)
                            });
                    },
                );
            }
            ctx.memory(|memory| memory.area_rect(Id::new(("rspice.canvas-entry", "test.beside"))))
                .expect("the card was laid out")
        };

        let object = egui::Rect::from_min_size(egui::pos2(300.0, 200.0), egui::vec2(120.0, 60.0));
        let right = card(object);
        assert!(!right.intersects(object), "{right:?} covers {object:?}");
        assert!(right.left() > object.right(), "on the right: {right:?}");
        assert_eq!(right.top(), object.top(), "level with the object's top");

        let at_edge = object.translate(egui::vec2(500.0, 0.0));
        let left = card(at_edge);
        assert!(!left.intersects(at_edge), "{left:?} covers {at_edge:?}");
        assert!(left.right() < at_edge.left(), "on the left: {left:?}");
        assert!(stage.contains_rect(left), "{left:?} left the stage");

        let low = object.translate(egui::vec2(0.0, 360.0));
        let raised = card(low);
        assert!(!raised.intersects(low), "{raised:?} covers {low:?}");
        assert!(
            raised.bottom() <= stage.bottom(),
            "pulled up onto the stage: {raised:?}"
        );
    }

    /// A derived line that would wrap at the card's width gives way to its
    /// shorter form; one that fits stays whole.
    #[test]
    fn a_derived_line_too_long_for_one_line_gives_way_to_its_shorter_form() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let painted = |text: &str, shorter: &str| -> Vec<String> {
            let mut shapes = Vec::new();
            for _ in 0..3 {
                shapes = ctx
                    .run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(1024.0, 640.0),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            CanvasEntry::new("test.derived", "Derived", egui::pos2(100.0, 100.0))
                                .show(ctx, |rows| {
                                    rows.derived_flush_fitting(text, shorter);
                                    None
                                });
                        },
                    )
                    .shapes;
            }
            shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect()
        };
        let named = "11 \u{d7} 4 of R1 = 44 points";
        assert_eq!(painted(named, "11 \u{d7} 4 = 44 points"), [named]);
        let counts = "4 \u{d7} 3 \u{d7} 3 = 36 points";
        assert_eq!(
            painted(
                "4 \u{d7} 3 of Process section \u{d7} 3 of Supply voltage = 36 points",
                counts
            ),
            [counts]
        );
    }

    /// Values listed read only under a card's fields, in their column, stand
    /// where the fields' own words do: each value where a field's text
    /// starts, its unit where the field's unit stands.
    #[test]
    fn values_under_the_controls_line_up_with_the_fields_above() {
        let ctx = Context::default();
        crate::Theme::default().apply(&ctx);
        let mut from = "1k".to_owned();
        let mut shapes = Vec::new();
        for _ in 0..3 {
            shapes = ctx
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1024.0, 640.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        CanvasEntry::new("test.values", "Values", egui::pos2(100.0, 100.0)).show(
                            ctx,
                            |rows| {
                                rows.quantity("From", &mut from, "\u{3a9}");
                                rows.under_controls(|ui| {
                                    crate::widgets::value_rows(
                                        ui,
                                        "test.values.runs",
                                        2,
                                        "\u{3a9}",
                                        5,
                                        |index| ["2k", "3k"][index].to_owned(),
                                    );
                                });
                                None
                            },
                        );
                    },
                )
                .shapes;
        }
        // Where each painted word starts and ends.
        let words = |wanted: &str| -> Vec<(f32, f32)> {
            shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == wanted => {
                        Some((text.pos.x, text.pos.x + text.galley.size().x))
                    }
                    _ => None,
                })
                .collect()
        };
        let field = words("1k");
        assert_eq!(field.len(), 1, "the field's value is painted once");
        for value in ["2k", "3k"] {
            let row = words(value);
            assert_eq!(row.len(), 1, "{value} is painted once");
            assert!(
                (row[0].0 - field[0].0).abs() < 0.5,
                "{value} starts at {} where the field's text starts at {}",
                row[0].0,
                field[0].0
            );
        }
        let units = words("\u{3a9}");
        assert_eq!(units.len(), 3, "the field's unit and each row's");
        for unit in &units {
            assert!(
                (unit.1 - units[0].1).abs() < 0.5,
                "the units end at one x: {units:?}"
            );
        }
    }
}
