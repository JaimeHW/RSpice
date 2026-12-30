//! A compact list row: one line naming one thing in a list a page or a
//! navigator reads down, such as a test, a page or a catalogue item.
//!
//! The row the reader has open takes the subtle amber a selected table row
//! takes, across the list's full width, and its name stands in full ink and
//! semibold, every other name dim; no outline or chip marks it. A row the
//! reader selected besides it takes the same amber, and any other row takes
//! only the pointer's hover. What leads the name, a check box for whether
//! the thing takes part or a glyph for its kind, stands on the inset; what
//! the row reports, a count or a short state, stands at the right end in
//! faint mono, behind a problem's mark when it is one. It gives way to the
//! name: a row too narrow for both draws the name whole, and still speaks
//! the report with it. A row being renamed
//! holds a field in place of its name. A thing best known by its picture,
//! such as a stimulus by its waveform, leads with a thumbnail instead. The
//! name of a thing with unsaved changes ends in the dot a document's tab has.
//!
//! A row may say more of its thing on a second, muted line under the name,
//! such as what a test runs; the lead and the report stay on the name's
//! line, and the second line runs from the name to the row's right end.
//! Each line is cut short with an ellipsis where it has to be, and hovering
//! the row shows both whole. Since its hover says the name whole, a row of
//! two lines keeps its report and cuts the name short instead: what it
//! reports there, such as a run going, is what the reader scans the list
//! for. A row with nothing more to say keeps its one line.

use egui::{Rect, Response, Sense, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2};

use super::dock_strip::{UNSAVED_DOT, UNSAVED_GAP, UNSAVED_ROOM};
use super::table::EditOutcome;
use super::{
    CHECK_BOX_SIDE, CheckState, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem,
    paint_busy_mark_in, paint_check_box, paint_problem_mark,
};
use crate::panels::{WorkbenchIcon, elide_text, panel_bleed, panel_inset};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// The side of the lead's slot: a navigator glyph's.
const LEAD_SIDE: f32 = 15.0;
/// From the lead's slot to the name, and from the name to what follows it.
const LEAD_GAP: f32 = 8.0;
/// What a second line adds to a row's height: one line of the small face.
const DETAIL_LINE: f32 = 14.0;
/// The air between the name and the second line under it.
const DETAIL_GAP: f32 = 1.0;

/// The height a [`ListRow`] takes under the live metrics: one line, or two
/// with a second line under the name. A list that shares its height out
/// with what stands under it measures its rows by it.
#[must_use]
pub fn list_row_height(t: &Tokens, detail: bool) -> f32 {
    let one_line = if t.metrics.is_touch() {
        t.metrics.touch_target()
    } else {
        t.metrics.row_h
    };
    one_line + if detail { DETAIL_LINE } else { 0.0 }
}

/// What stands before a row's name.
#[derive(Clone, Copy)]
pub enum ListLead<'a> {
    /// A check box, ticked while true: whether the thing takes part. It is a
    /// target of its own.
    Check(bool),
    /// A glyph for the thing's kind.
    Glyph(WorkbenchIcon),
    /// A small picture of the thing itself, `size` points, which `paint`
    /// draws into the slot the row gives it: a waveform for a stimulus.
    Thumbnail {
        size: Vec2,
        paint: &'a dyn Fn(&egui::Painter, Rect),
    },
}

impl std::fmt::Debug for ListLead<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Check(on) => f.debug_tuple("Check").field(on).finish(),
            Self::Glyph(glyph) => f.debug_tuple("Glyph").field(glyph).finish(),
            Self::Thumbnail { size, .. } => {
                f.debug_struct("Thumbnail").field("size", size).finish()
            }
        }
    }
}

/// What a [`ListRow`] reported this frame.
pub struct ListRowResponse {
    /// The row's own response: a click opens what it names.
    pub response: Response,
    /// The state the reader asked the lead's check box for, when they
    /// pressed it.
    pub checked: Option<bool>,
    /// How the rename field was closed this frame, if it was: Enter or the
    /// field letting go of the keyboard keeps what was typed, Escape does
    /// not.
    pub renamed: Option<EditOutcome>,
    /// The rename field, while the row's name is being typed: the page
    /// reports it as the owner of its Escape, which no shortcut then takes.
    pub rename_field: Option<Response>,
}

/// A name being typed into a row in place of its label.
#[derive(Debug)]
pub struct ListRename<'t> {
    /// What the field holds.
    pub text: &'t mut String,
    /// Take the keyboard and select the whole name: the frame the rename
    /// starts.
    pub focus: bool,
}

/// One compact row of a list.
#[derive(Debug)]
pub struct ListRow<'a> {
    label: &'a str,
    lead: Option<ListLead<'a>>,
    /// What the check box's hover says it is for.
    check_hint: Option<&'a str>,
    /// The muted second line under the name.
    detail: Option<&'a str>,
    meta: Option<&'a str>,
    problem: Option<Problem>,
    /// What the row names has unsaved changes.
    unsaved: bool,
    /// Work under way on the thing, marked where a problem's mark stands.
    busy: bool,
    open: bool,
    selected: bool,
    rename: Option<ListRename<'a>>,
    /// Why the name in the rename field was refused, while it holds it.
    rename_refusal: Option<&'a str>,
}

impl<'a> ListRow<'a> {
    /// A row naming `label`.
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            lead: None,
            check_hint: None,
            detail: None,
            meta: None,
            problem: None,
            unsaved: false,
            busy: false,
            open: false,
            selected: false,
            rename: None,
            rename_refusal: None,
        }
    }

    /// A check box before the name, ticked while `on`.
    #[must_use]
    pub const fn check(mut self, on: bool) -> Self {
        self.lead = Some(ListLead::Check(on));
        self
    }

    /// What hovering the lead's check box says ticking it does.
    #[must_use]
    pub const fn check_hint(mut self, hint: &'a str) -> Self {
        self.check_hint = Some(hint);
        self
    }

    /// A muted second line under the name, saying more of the thing.
    #[must_use]
    pub const fn detail(mut self, detail: &'a str) -> Self {
        self.detail = Some(detail);
        self
    }

    /// `glyph` before the name: what kind of thing the row names.
    #[must_use]
    pub const fn glyph(mut self, glyph: WorkbenchIcon) -> Self {
        self.lead = Some(ListLead::Glyph(glyph));
        self
    }

    /// A picture of the thing before the name, `size` points, drawn by
    /// `paint` into the slot the row centres it in.
    #[must_use]
    pub const fn thumbnail(mut self, size: Vec2, paint: &'a dyn Fn(&egui::Painter, Rect)) -> Self {
        self.lead = Some(ListLead::Thumbnail { size, paint });
        self
    }

    /// What the row reports at its right end: a count, a short state.
    #[must_use]
    pub const fn meta(mut self, meta: &'a str) -> Self {
        self.meta = Some(meta);
        self
    }

    /// A problem's mark before the report, or alone at the right end; the
    /// report says what the problem is.
    #[must_use]
    pub const fn problem(mut self, problem: Option<Problem>) -> Self {
        self.problem = problem;
        self
    }

    /// While `unsaved`, a dot after the name: what the row names has changes
    /// not saved, or was never saved.
    #[must_use]
    pub const fn unsaved(mut self, unsaved: bool) -> Self {
        self.unsaved = unsaved;
        self
    }

    /// Work is under way on the thing, such as its run: a turning mark in
    /// the run-in-progress colour stands before the report, in place of a
    /// problem's mark.
    #[must_use]
    pub const fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    /// The row names what the page has open.
    #[must_use]
    pub const fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// The row is among those the reader selected, which a command on the
    /// list acts on together.
    #[must_use]
    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// A field holding the name being typed, in place of the label.
    #[must_use]
    pub fn renaming(mut self, rename: Option<ListRename<'a>>) -> Self {
        self.rename = rename;
        self
    }

    /// While the row is being renamed, why the name its field holds was
    /// refused, when it was: the field is ringed in the problem's colour,
    /// and the reason stands on a line under the row, from the name's left.
    #[must_use]
    pub const fn rename_refusal(mut self, refusal: Option<&'a str>) -> Self {
        self.rename_refusal = refusal;
        self
    }

    /// Lay the row across the available width.
    pub fn show(self, ui: &mut Ui) -> ListRowResponse {
        let t = Tokens::get(ui.ctx());
        let inset = panel_inset(ui);
        let one_line = list_row_height(&t, false);
        let height = list_row_height(&t, self.detail.is_some());
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(1.0), height), Sense::click());
        let spoken = {
            let mut words = self.label.to_owned();
            if self.unsaved {
                words.push_str(", unsaved changes");
            }
            if let Some(meta) = self.meta {
                words = format!("{words}, {meta}");
            }
            match self.problem {
                Some(problem) => problem.announce(&words),
                None => words,
            }
        };
        response.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::SelectableLabel,
                ui.is_enabled(),
                self.open || self.selected,
                &spoken,
            )
        });
        // The second line is read after the row's name and report.
        if let Some(detail) = self.detail {
            ui.ctx()
                .accesskit_node_builder(response.id, |node| node.set_description(detail));
        }
        let mut checked = None;
        let mut renamed = None;
        let mut rename_response = None;
        let mut name_left = rect.left() + inset;
        if ui.is_rect_visible(rect) || self.rename.is_some() {
            if self.open || self.selected {
                ui.painter()
                    .rect_filled(panel_bleed(ui, rect), 0.0, t.color.accent_dim);
            } else if response.contains_pointer() {
                ui.painter()
                    .rect_filled(panel_bleed(ui, rect), 0.0, t.color.bg_hover);
            }
            let ink = if self.open {
                t.color.text
            } else {
                t.color.text_dim
            };
            let weight = if self.open {
                FontWeight::SemiBold
            } else {
                FontWeight::Regular
            };
            let font = theme::sans(tokens::FS_1, weight);
            let detail_font = theme::sans(tokens::FS_0, FontWeight::Regular);
            // The name's line: the row itself, or with a second line the
            // band the name takes at the top of the two, centred together.
            let name_h = ui.fonts_mut(|fonts| fonts.row_height(&font));
            let line = match self.detail {
                None => rect,
                Some(_) => {
                    let detail_h = ui.fonts_mut(|fonts| fonts.row_height(&detail_font));
                    let top = rect.center().y - (name_h + DETAIL_GAP + detail_h) * 0.5;
                    let middle = top + name_h * 0.5;
                    let half = (one_line - DETAIL_LINE) * 0.5;
                    Rect::from_x_y_ranges(rect.x_range(), (middle - half)..=(middle + half))
                }
            };
            let mut left = rect.left() + inset;
            if let Some(lead) = self.lead {
                let side = match lead {
                    ListLead::Thumbnail { size, .. } => size,
                    ListLead::Check(_) | ListLead::Glyph(_) => Vec2::splat(LEAD_SIDE),
                };
                let slot = Rect::from_min_size(pos2(left, line.center().y - side.y * 0.5), side);
                match lead {
                    ListLead::Check(on) => {
                        checked = lead_check(
                            ui,
                            response.id,
                            (rect, slot),
                            on,
                            (self.label, self.check_hint),
                        );
                    }
                    ListLead::Glyph(glyph) => glyph.paint(ui.painter(), slot, ink),
                    ListLead::Thumbnail { paint, .. } => paint(ui.painter(), slot),
                }
                left = slot.right() + LEAD_GAP;
            }
            let right_end = rect.right() - inset;
            let mut right = right_end;
            // A report of work under way reads a step stronger than one of
            // work done.
            let meta_ink = if self.busy {
                t.color.text_dim
            } else {
                t.color.text_faint
            };
            let marked = self.busy || self.problem.is_some();
            let dot = if self.unsaved { UNSAVED_ROOM } else { 0.0 };
            let meta = self.meta.map(|meta| {
                ui.painter().layout_no_wrap(
                    meta.to_owned(),
                    theme::mono(tokens::FS_0, FontWeight::Regular),
                    meta_ink,
                )
            });
            // A one-line row's report gives way to its name; a two-line
            // row's name gives way to its report.
            let meta = meta.filter(|galley| {
                let named = if self.rename.is_some() || self.detail.is_some() {
                    0.0
                } else {
                    ui.painter()
                        .layout_no_wrap(self.label.to_owned(), font.clone(), ink)
                        .size()
                        .x
                        + dot
                };
                let mark = if marked { PROBLEM_MARK_ADVANCE } else { 0.0 };
                left + named + LEAD_GAP + mark + galley.size().x <= right
            });
            if let Some(galley) = meta.clone() {
                right -= galley.size().x;
                ui.painter().galley(
                    pos2(right, line.center().y - galley.size().y * 0.5),
                    galley,
                    meta_ink,
                );
            }
            if marked {
                let gap = if meta.is_some() {
                    PROBLEM_MARK_ADVANCE - PROBLEM_MARK_SIDE
                } else {
                    0.0
                };
                right -= gap + PROBLEM_MARK_SIDE;
                let mark = Rect::from_min_size(
                    pos2(right, line.center().y - PROBLEM_MARK_SIDE * 0.5),
                    Vec2::splat(PROBLEM_MARK_SIDE),
                );
                if self.busy {
                    paint_busy_mark_in(ui.painter(), mark, t.color.accent);
                } else if let Some(problem) = self.problem {
                    paint_problem_mark(ui.painter(), mark, problem);
                }
            }
            if meta.is_some() || marked {
                right -= LEAD_GAP;
            }
            name_left = left;
            if let Some(rename) = self.rename {
                let field = Rect::from_x_y_ranges(
                    (left - f32::from(RENAME_MARGIN))..=right.max(left),
                    line.y_range(),
                )
                .shrink2(vec2(0.0, 1.0));
                let (field, closed) = rename_field(ui, response.id, field, rename, font);
                renamed = closed;
                rename_response = Some(field);
            } else {
                let shown = elide_text(ui, self.label, &font, (right - left - dot).max(0.0));
                let named = ui.painter().text(
                    pos2(left, line.center().y),
                    egui::Align2::LEFT_CENTER,
                    shown,
                    font,
                    ink,
                );
                if self.unsaved {
                    ui.painter().circle_filled(
                        pos2(
                            named.right() + UNSAVED_GAP + UNSAVED_DOT * 0.5,
                            line.center().y,
                        ),
                        UNSAVED_DOT * 0.5,
                        t.color.text_dim,
                    );
                }
            }
            // The second line runs from the name to the row's right end,
            // under the report as well as the name.
            if let Some(detail) = self.detail {
                let shown = elide_text(ui, detail, &detail_font, (right_end - left).max(0.0));
                let galley = ui
                    .painter()
                    .layout_no_wrap(shown, detail_font, t.color.text_faint);
                let top = line.center().y + name_h * 0.5 + DETAIL_GAP;
                ui.painter()
                    .galley(pos2(left, top), galley, t.color.text_faint);
            }
        }
        // A row of two lines says both whole under the pointer, however
        // either is cut short.
        let response = match self.detail {
            Some(detail) => response.on_hover_text(format!("{}\n{detail}", self.label)),
            None => response,
        };
        // The ring shows where Tab moved the keyboard, not where a press
        // gave it.
        if theme::focus_is_visible(ui.ctx(), &response) {
            theme::paint_focus_ring(ui, &response, rect);
        }
        if let (Some(field), Some(reason)) = (&rename_response, self.rename_refusal) {
            refused_name(ui, field.rect, name_left, inset, reason);
        }
        ListRowResponse {
            response,
            checked,
            renamed,
            rename_field: rename_response,
        }
    }
}

/// The rename field `field` ringed for a refused name, and under the row
/// the problem's mark and `reason`, from `left`, the name's left, wrapping
/// to the row's right `inset`.
fn refused_name(ui: &mut Ui, field: Rect, left: f32, inset: f32, reason: &str) {
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_stroke(
        field,
        t.radius,
        egui::Stroke::new(1.0, t.color.err),
        egui::StrokeKind::Inside,
    );
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let room = ui.available_rect_before_wrap();
    let wrap = (room.right() - inset - left - PROBLEM_MARK_ADVANCE).max(1.0);
    let galley = ui
        .painter()
        .layout(reason.to_owned(), font.clone(), t.color.err, wrap);
    let one_line = ui
        .painter()
        .layout_no_wrap("Ag".to_owned(), font, t.color.err)
        .size()
        .y;
    let lead = tokens::SP_2;
    let (line, response) = ui.allocate_exact_size(
        vec2(room.width().max(1.0), galley.size().y + 2.0 * lead),
        Sense::hover(),
    );
    let top = line.top() + lead;
    paint_problem_mark(
        ui.painter(),
        Rect::from_center_size(
            pos2(left + PROBLEM_MARK_SIDE * 0.5, top + one_line * 0.5),
            Vec2::splat(PROBLEM_MARK_SIDE),
        ),
        Problem::Failure,
    );
    ui.painter()
        .galley(pos2(left + PROBLEM_MARK_ADVANCE, top), galley, t.color.err);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, reason));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Status);
        node.set_label(reason);
        node.set_live(egui::accesskit::Live::Polite);
    });
}

/// How far the rename field's words stand in from its edge: the field
/// starts this far before the name, so the typed name stands where the
/// label stood.
const RENAME_MARGIN: i8 = 4;

/// The field a row's name is typed into, over `field`, in the label's own
/// font, and how it was closed this frame, if it was.
fn rename_field(
    ui: &mut Ui,
    row_id: egui::Id,
    field: Rect,
    rename: ListRename<'_>,
    font: egui::FontId,
) -> (Response, Option<EditOutcome>) {
    let id = row_id.with("rename");
    if rename.focus {
        ui.memory_mut(|memory| memory.request_focus(id));
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(rename.text.chars().count()),
            )));
        state.store(ui.ctx(), id);
    }
    let mut place = ui.new_child(egui::UiBuilder::new().max_rect(field));
    let response = place.put(
        field,
        egui::TextEdit::singleline(rename.text)
            .id(id)
            .font(font)
            .vertical_align(egui::Align::Center)
            .margin(egui::Margin::symmetric(RENAME_MARGIN, 0))
            .desired_width(field.width()),
    );
    // A rename started by a press elsewhere in this frame, an entry of a
    // menu, loses the keyboard in the field's own interaction, which gives
    // it up to that press; it takes it back, so the name is up to type.
    if rename.focus && !response.has_focus() {
        ui.memory_mut(|memory| memory.request_focus(id));
    }
    let closed = response
        .lost_focus()
        .then(|| EditOutcome::of_lost_focus(ui));
    (response, closed)
}

/// The lead's check box in `slot`: its target the box and the row's inset
/// before it, a press or Space asking for the other state.
fn lead_check(
    ui: &Ui,
    row_id: egui::Id,
    (row, slot): (Rect, Rect),
    on: bool,
    (label, hint): (&str, Option<&str>),
) -> Option<bool> {
    let target = Rect::from_x_y_ranges(row.left()..=slot.right() + LEAD_GAP * 0.5, row.y_range());
    let check = ui.interact(target, row_id.with("check"), Sense::click());
    let check = match hint {
        Some(hint) => check.on_hover_text(hint),
        None => check,
    };
    check.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), on, label));
    paint_check_box(
        ui.painter(),
        Rect::from_center_size(slot.center(), Vec2::splat(CHECK_BOX_SIDE)),
        CheckState::from(on),
        ui.is_enabled(),
        check.hovered(),
    );
    theme::paint_focus_ring(ui, &check, target);
    check.clicked().then_some(!on)
}
