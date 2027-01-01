//! One line of a table's body: a row of cells, or a group's head.
//!
//! A row is laid out across the whole width of its columns, so it scrolls with
//! them, and painted only where it shows: the frozen cells at their own place,
//! the scrolled cells in view right of the freeze edge. The open cell is a
//! field in its cell's place. A cell's indent, twist and icon stand before
//! its words, and the open cell's field starts after them.

use egui::{Key, Modifiers, Pos2, Rect, Sense, Ui, pos2, vec2};

use crate::icons::Icon;
use crate::panels::elide_text;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};
use crate::widgets::tree::{TREE_INDENT, TWIST_ROOM, paint_twist};

use super::geometry::Columns;
use super::{
    Align, CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, Ink, Kind, PanelFit,
    Progress, RowDrag, TABLE_EDGE_INSET, TextRun, Tone, Twist, View, Words, paint_runs,
    paint_words, scroll_room,
};

/// Side of the fold mark in front of a group's label.
pub(super) const FOLD_MARK_SIDE: f32 = 12.0;
/// How far a page's drawing in a cell stands in from the row's top and
/// bottom edges.
const PAINTING_INSET: f32 = 4.0;
/// A meter's thickness, and its gap above the row's bottom edge.
const METER_H: f32 = 2.0;
const METER_LIFT: f32 = 4.0;

/// A meter under a cell's words: a thin faint track across `span`, the room
/// the words have between the cell's pads, and `used` of it drawn over the
/// track from its left in `tone`'s ink, brighter than the track. The room is
/// the column's, not the words', so every row's track in a column starts and
/// ends at the same x, and in a column fitted to its words it is as wide as
/// the widest.
fn paint_meter(ui: &Ui, (cell, clip): (Rect, Rect), span: egui::Rangef, (used, tone): (f32, Tone)) {
    let t = Tokens::get(ui.ctx());
    let painter = ui.painter().with_clip_rect(clip);
    let bottom = cell.bottom() - METER_LIFT;
    let track = Rect::from_x_y_ranges(span, bottom - METER_H..=bottom);
    painter.rect_filled(track, 1.0, t.color.border);
    let ink = match tone {
        Tone::Neutral => t.color.text_faint,
        Tone::Caution => t.color.warn,
        Tone::Error => t.color.err,
    };
    let used = Rect::from_x_y_ranges(
        track.left()..=track.left() + track.width() * used,
        track.y_range(),
    );
    painter.rect_filled(used, 1.0, ink);
}

/// A progress bar's least length, its thickness, and its gap before its
/// figures.
const PROGRESS_LEAST: f32 = 56.0;
const PROGRESS_H: f32 = 6.0;
const PROGRESS_GAP: f32 = 8.0;
/// How long a sweep takes to cross a bar whose work does not say how far it
/// is, in seconds, and how much of the bar it covers.
const SWEEP_PERIOD: f64 = 2.0;
const SWEEP_SHARE: f32 = 0.3;

/// The room a progress cell's figures take beside its bar, in `font`: as
/// wide as they are, and beside a share as wide as the widest, "100%", so
/// the bar keeps its length; none without figures.
fn progress_room(ui: &Ui, cell: &Cell, progress: Progress, font: &egui::FontId) -> f32 {
    if cell.runs.is_empty() {
        return 0.0;
    }
    let width = |text: String| {
        ui.painter()
            .layout_no_wrap(text, font.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    let figures = width(cell.runs.iter().map(TextRun::text).collect());
    match progress {
        Progress::Done(_) => figures.max(width(widest_share(&cell.runs))),
        Progress::Unknown => figures,
    }
    .ceil()
}

/// The widest a share's figures run to at the places they are given in:
/// `100%` for whole percent, `100.0 %` for `92.5 %`, so every bar in a
/// column keeps one length whatever share each states.
fn widest_share(runs: &[TextRun]) -> String {
    let mut widest = String::new();
    let mut value = true;
    for run in runs {
        match run {
            TextRun::Value(figures) if value => {
                value = false;
                widest.push_str("100");
                if let Some((_, places)) = figures.split_once('.') {
                    widest.push('.');
                    widest.extend(places.chars().map(|_| '0'));
                }
            }
            run => widest.push_str(run.text()),
        }
    }
    if value {
        widest.push_str("100%");
    }
    widest
}

/// A progress cell's bar across `span`, less `room` for its figures at the
/// right end: a faint track, and over it from its left the share done, or a
/// sweep crossing it while the work does not say, in `ink`: the secondary
/// ink, a fainter one for a dimmed cell, or a toned cell's tone. The sweep
/// stands still under reduced motion. Returns the room for the figures.
fn paint_progress(
    ui: &Ui,
    (cell, clip): (Rect, Rect),
    span: egui::Rangef,
    (progress, room): (Progress, f32),
    ink: egui::Color32,
) -> egui::Rangef {
    let t = Tokens::get(ui.ctx());
    let painter = ui.painter().with_clip_rect(clip);
    let end = if room > 0.0 {
        (span.max - room - PROGRESS_GAP).max(span.min)
    } else {
        span.max
    };
    let top = (cell.center().y - PROGRESS_H * 0.5).round();
    let bar = Rect::from_x_y_ranges(span.min..=end, top..=top + PROGRESS_H);
    let radius = PROGRESS_H * 0.5;
    painter.rect_filled(bar, radius, t.color.border);
    let shown = match progress {
        Progress::Done(done) => bar.with_max_x(bar.left() + bar.width() * done),
        Progress::Unknown => {
            let ctx = ui.ctx();
            let length = bar.width() * SWEEP_SHARE;
            let travel = if ctx.global_style().animation_time > 0.0 {
                if painter.clip_rect().intersects(bar) {
                    ctx.request_repaint();
                }
                (ctx.input(|input| input.time) / SWEEP_PERIOD).fract() as f32
            } else {
                length / (bar.width() + length)
            };
            let left = bar.left() - length + (bar.width() + length) * travel;
            Rect::from_x_y_ranges(
                left.max(bar.left())..=(left + length).min(bar.right()),
                bar.y_range(),
            )
        }
    };
    if shown.width() > 0.0 {
        paint_fill(&painter, bar, shown, ink);
    }
    egui::Rangef::new(span.max - room, span.max)
}

/// The part `shown` of a progress `bar`, in `ink`, rounded as the bar is.
/// A part shorter than the bar is thick, a small share or a sweep entering or
/// leaving, would draw as a square sliver over the bar's round end; it is
/// drawn instead as that round end, a dot as wide as the bar is thick, cut
/// off where the part ends.
fn paint_fill(painter: &egui::Painter, bar: Rect, shown: Rect, ink: egui::Color32) {
    let thick = bar.height();
    let radius = thick * 0.5;
    if shown.width() >= thick {
        painter.rect_filled(shown, radius, ink);
        return;
    }
    // The cut keeps the dot's outer edge whole, its soft rim included.
    let (dot, cut) = if shown.left() <= bar.left() {
        (
            shown.with_max_x(shown.left() + thick),
            egui::Rangef::new(shown.left() - 1.0, shown.right()),
        )
    } else {
        (
            shown.with_min_x(shown.right() - thick),
            egui::Rangef::new(shown.left(), shown.right() + 1.0),
        )
    };
    let clip = painter
        .clip_rect()
        .intersect(Rect::from_x_y_ranges(cut, bar.expand(1.0).y_range()));
    painter.with_clip_rect(clip).rect_filled(dot, radius, ink);
}

/// Radius of the selection mark a coarse pointer finds before each row.
const LEAD_MARK_RADIUS: f32 = 8.0;
/// Side of a cell's icon, and the gap between it and the words.
const LEAD_ICON_SIDE: f32 = 14.0;
const LEAD_ICON_GAP: f32 = 6.0;

/// What a refused text's field holds beyond its words: the field's own
/// margins and room for the caret after the last letter.
const REFUSED_FIELD_SLACK: f32 = 22.0;

/// The narrowest a refused text's field becomes, so a short or empty text
/// still has a field to type in.
const REFUSED_FIELD_MIN: f32 = 56.0;
/// The unsaved dot after a cell's words: the document tab's, its gap from
/// the words, and the room the two take.
const UNSAVED_RADIUS: f32 = 3.0;
const UNSAVED_GAP: f32 = 5.0;
const UNSAVED_ROOM: f32 = UNSAVED_GAP + 2.0 * UNSAVED_RADIUS;
/// A cell's own small button, and the room it takes with the gap before it.
const ACTION_SIZE: egui::Vec2 = vec2(18.0, 22.0);
const ACTION_ROOM: f32 = ACTION_SIZE.x + 4.0;
/// The least gap between a cell's words and the state at its right end.
const STATE_GAP: f32 = 12.0;
/// The air a hung row's line keeps from the leads it joins.
const HANG_AIR: f32 = 3.0;

/// The line a hung row is joined to the row above by: down from under the
/// lead of the row above, at `from`, to this row's middle, and on to its foot
/// while more rows hang below, then in to this row's lead at `to`. The row
/// above is as tall as this one, so its lead's middle is a row up.
fn paint_hang(ui: &Ui, (rect, clip): (Rect, Rect), (from, to): (f32, f32), more: bool) {
    let t = Tokens::get(ui.ctx());
    let stroke = egui::Stroke::new(1.0, t.color.border_strong);
    let x = (from + LEAD_ICON_SIDE * 0.5).round() + 0.5;
    let middle = rect.center().y.round() + 0.5;
    let top = rect.center().y - rect.height() + LEAD_ICON_SIDE * 0.5 + HANG_AIR;
    let bottom = if more { rect.bottom() } else { middle };
    // The line reaches up into the row above, still inside the body.
    let reach = clip
        .with_min_y(clip.min.y - rect.height())
        .intersect(ui.clip_rect());
    let painter = ui.painter().with_clip_rect(reach);
    painter.vline(x, top..=bottom, stroke);
    painter.hline(x..=to - HANG_AIR, middle, stroke);
}

/// The face `cell`'s words are set in at `size`: mono or sans, semibold
/// where the cell is strong.
fn cell_font(cell: &Cell, size: f32) -> egui::FontId {
    let weight = if cell.strong {
        FontWeight::SemiBold
    } else {
        FontWeight::Regular
    };
    if cell.mono {
        theme::mono(size, weight)
    } else {
        theme::sans(size, weight)
    }
}

/// The width `cell` shows whole in between two columns, as its row lays it
/// out: its icon, its words behind any problem mark, its suffix, its state
/// with the gap before it, then its unsaved dot and trailing mark, inside a
/// cell's padding. A state is given at most half the cell, so a cell whose
/// state outweighs its words is as wide as twice its state.
pub(super) fn whole_width(ui: &Ui, cell: &Cell, size: f32) -> f32 {
    let font = cell_font(cell, size);
    let width = |text: String| {
        ui.painter()
            .layout_no_wrap(text, font.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    let mark = |problem: bool| {
        if problem {
            crate::widgets::PROBLEM_MARK_ADVANCE
        } else {
            0.0
        }
    };
    if cell.button {
        let button = crate::widgets::Button::new(&cell.text).compact();
        return button.measured_width(ui).ceil() + 2.0 * CELL_PAD;
    }
    if let Some(progress) = cell.progress {
        let room = progress_room(ui, cell, progress, &font);
        let figures = if room > 0.0 { PROGRESS_GAP + room } else { 0.0 };
        return (PROGRESS_LEAST + figures).ceil() + 2.0 * CELL_PAD;
    }
    // Runs are measured as they are painted, one after another: a pair of
    // characters set apart may take more room than the same pair together.
    let said = if cell.runs.is_empty() {
        width(cell.text.clone())
    } else {
        let ink = egui::Color32::PLACEHOLDER;
        ui.painter()
            .layout_job(super::runs_layout(&cell.runs, &font, (ink, ink)))
            .size()
            .x
    };
    let mut words =
        said + mark(matches!(
            cell.ink,
            Ink::Problem(_) | Ink::Outcome(_) | Ink::Busy
        )) + super::prefix_slot_room(ui, &cell.text, &font, cell.prefix_slot);
    if cell.icon.is_some() {
        words += LEAD_ICON_SIDE + LEAD_ICON_GAP;
    }
    if cell.glyph.is_some() {
        words += LEAD_ICON_SIDE + LEAD_ICON_GAP;
    }
    if cell.mark.is_some() {
        words += LEAD_ICON_SIDE + LEAD_ICON_GAP;
    }
    if cell.check.is_some() {
        words += LEAD_ICON_SIDE + LEAD_ICON_GAP;
    }
    if let Some(suffix) = &cell.suffix {
        words += width(format!(" \u{b7} {suffix}"));
    }
    if let Some((state, problem)) = &cell.state {
        let state = width(state.clone()) + mark(problem.is_some());
        words = (words + STATE_GAP + state).max(2.0 * state);
    }
    if cell.unsaved {
        words += UNSAVED_ROOM;
    }
    if cell.trailing.is_some() {
        words += LEAD_ICON_SIDE + LEAD_ICON_GAP;
    }
    if cell.action.is_some() {
        words += ACTION_ROOM;
    }
    words.ceil() + 2.0 * CELL_PAD
}

/// Where one row goes and how it is marked.
pub(super) struct RowPlace<'g> {
    /// The row's index in the page's own order.
    pub(super) index: usize,
    pub(super) view: View,
    pub(super) geometry: &'g Columns,
    pub(super) height: f32,
    pub(super) selected: bool,
    /// The column of the table's cell cursor on this row, while the
    /// keyboard moved the table's focus: its cell is boxed when it edits.
    pub(super) cursor_column: Option<usize>,
    /// The table has state: it, not each row, holds the keyboard.
    pub(super) stateful: bool,
    /// Where the body ends in view, in screen points.
    pub(super) bottom: f32,
}

/// What one row reported back.
#[derive(Debug, Clone, Copy)]
pub(super) struct RowResponse {
    pub(super) rect: Rect,
    pub(super) clicked: bool,
    /// The editable column the reader opened.
    pub(super) edit: Option<usize>,
    pub(super) edited: Option<EditOutcome>,
    /// Tab (1) or Shift+Tab (-1) closed the open cell with no editable cell
    /// after it (before it) in the row.
    pub(super) tabbed_past: Option<isize>,
    pub(super) double_clicked: bool,
    /// Where the reader asked for the row's context menu.
    pub(super) context: Option<egui::Pos2>,
    /// The column under the pointer when the row was pressed.
    pub(super) column: Option<usize>,
    /// The reader tapped the row's selection mark.
    pub(super) marked: bool,
    /// The reader clicked the row's twist: whether the row should now be
    /// open.
    pub(super) twist: Option<bool>,
    /// The reader clicked a check box in the row: its column, in the shown
    /// order, and whether it should now be ticked.
    pub(super) check: Option<(usize, bool)>,
    /// The reader pressed a button cell in the row: its column, in the
    /// shown order.
    pub(super) pressed: Option<usize>,
    /// A press held still on the row past the longest click, under a coarse
    /// pointer: when it began and where.
    pub(super) held: Option<(f64, Pos2)>,
    /// A row dragged out of a table was let go over this one.
    pub(super) dropped: Option<RowDrag>,
}

/// The chip that follows the pointer while a row is dragged: the row's first
/// words on a raised fill, over everything else on the screen.
fn drag_chip(ui: &Ui, cells: &[Cell]) {
    let Some(pointer) = ui.ctx().pointer_interact_pos() else {
        return;
    };
    let t = Tokens::get(ui.ctx());
    let words = cells.first().map_or("", |cell| cell.text.as_str());
    let painter = ui.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::new("table.drag-chip"),
    ));
    let galley = painter.layout_no_wrap(
        words.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text,
    );
    let chip = Rect::from_min_size(
        pointer + vec2(12.0, 8.0),
        galley.size() + vec2(2.0 * CELL_PAD, 8.0),
    );
    painter.rect(
        chip,
        3.0,
        t.color.bg_elevated,
        egui::Stroke::new(1.0, t.color.border_strong),
        egui::StrokeKind::Inside,
    );
    painter.galley(chip.min + vec2(CELL_PAD, 4.0), galley, t.color.text);
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
}

/// Where a row's note stands: the noted cell, where its words were painted,
/// and whether its column is the table's last. For an open cell whose text
/// was refused, `words` is its field, which the ring follows exactly.
#[derive(Clone, Copy)]
struct Noted {
    cell: Rect,
    words: Rect,
    last: bool,
    field: bool,
}

impl DataTable<'_> {
    /// A row's note about one of its cells, on the row's own line: the
    /// cell's words ringed in the error's colour, as a refused field is,
    /// then past them the error's mark and the sentence in the interface's
    /// own font, centred on the line as the words are. The sentence runs to
    /// the cell's right edge where a column follows it, and from the last
    /// column on to the table's right edge, past the column's own width;
    /// where it does not fit it is cut, and its hover says it whole.
    fn paint_note(&self, ui: &mut Ui, index: usize, rect: Rect, noted: Noted, sentence: &str) {
        let t = Tokens::get(ui.ctx());
        let side = crate::widgets::PROBLEM_MARK_SIDE;
        let advance = crate::widgets::PROBLEM_MARK_ADVANCE;
        let Noted {
            cell,
            words,
            last,
            field,
        } = noted;
        let ring = if field {
            words
        } else {
            Rect::from_min_max(
                pos2(words.left() - CELL_PAD * 0.5, cell.top() + 3.0),
                pos2(words.right() + CELL_PAD * 0.5, cell.bottom() - 3.0),
            )
        };
        ui.painter().rect_stroke(
            ring,
            t.radius,
            egui::Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
        let left = ring.right() + CELL_PAD;
        let end = if last { rect.right() } else { cell.right() } - CELL_PAD;
        let line = Rect::from_x_y_ranges(left..=end.max(left), cell.y_range());
        let mut job = egui::text::LayoutJob::simple(
            sentence.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            t.color.text_dim,
            (line.width() - advance).max(1.0),
        );
        job.wrap.max_rows = 1;
        job.wrap.overflow_character = Some('\u{2026}');
        let galley = ui.painter().layout_job(job);
        let response = ui.interact(
            line.intersect(ui.clip_rect()),
            ui.id().with((self.id, "note", index)),
            Sense::hover(),
        );
        let announced = crate::widgets::Problem::Failure.announce(sentence);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
        });
        if galley.elided || line.width() < advance {
            response.on_hover_text(sentence);
        }
        if line.width() < side {
            return;
        }
        // The row's whole width, so the last column's note runs on past the
        // column into the room after it.
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let middle = cell.center().y;
        crate::widgets::paint_problem_mark(
            &painter,
            Rect::from_center_size(pos2(left + side * 0.5, middle), vec2(side, side)),
            crate::widgets::Problem::Failure,
        );
        let top = (middle - galley.size().y * 0.5).round();
        painter.galley(pos2(left + advance, top), galley, t.color.text_dim);
    }

    /// Paint one row and report what the reader did to it.
    pub(super) fn row(
        &self,
        ui: &mut Ui,
        place: RowPlace<'_>,
        cells: &[Cell],
        mut editor: Option<&mut CellEditor<'_>>,
    ) -> RowResponse {
        let t = Tokens::get(ui.ctx());
        let RowPlace {
            index,
            view,
            geometry,
            height,
            selected,
            cursor_column,
            stateful,
            bottom,
        } = place;
        // A coarse pointer: a finger drives the shell, or the platform
        // reports one under any other.
        let coarse = t.touch || ui.input(|input| input.any_touches());
        let mut sense = match (self.clickable, stateful) {
            (false, _) => Sense::hover(),
            // One keyboard stop for the whole table: a row is not one.
            (true, true) => Sense::CLICK,
            (true, false) => Sense::click(),
        };
        // A finger's press and hold is the row's menu, never a drag.
        if self.drags && self.clickable && !coarse {
            sense |= Sense::DRAG;
        }
        let (rect, response) =
            ui.allocate_exact_size(vec2(geometry.content_width(), height), sense);
        response.widget_info(|| {
            // A grid's cell is read under its head; a list has none.
            let spoken = self
                .columns
                .iter()
                .zip(cells)
                .filter(|(_, cell)| !cell.text.is_empty() && !cell.button)
                .map(|(column, cell)| {
                    let mut words = match cell.ink {
                        Ink::Problem(problem) => problem.announce(&cell.text),
                        Ink::Outcome(outcome) => outcome.announce(&cell.text),
                        _ => cell.text.clone(),
                    };
                    if let Some(suffix) = &cell.suffix {
                        words.push_str(", ");
                        words.push_str(suffix);
                    }
                    if cell.unsaved {
                        words.push_str(", unsaved changes");
                    }
                    if let Some((state, problem)) = &cell.state {
                        words.push_str(", ");
                        match problem {
                            Some(problem) => words.push_str(&problem.announce(state)),
                            None => words.push_str(state),
                        }
                    }
                    // A state, such as a lock, is read after the words. A
                    // chevron only marks a select, which its words and value
                    // already announce: it is drawn, never read.
                    if let Some(icon) = cell.trailing.filter(|icon| !icon.is_chevron()) {
                        words.push_str(", ");
                        words.push_str(icon.accessible_label());
                    }
                    if cell.says_hint
                        && let Some(hint) = &cell.hint
                    {
                        words.push_str(", ");
                        words.push_str(&hint.replace('\n', " "));
                    }
                    if self.kind == Kind::Grid {
                        format!("{}: {words}", column.head)
                    } else {
                        words
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            if self.clickable {
                egui::WidgetInfo::selected(
                    egui::WidgetType::Button,
                    ui.is_enabled(),
                    selected,
                    spoken,
                )
            } else {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), spoken)
            }
        });
        // A grid's row, a list's option or a tree's item, selectable and
        // saying whether it is selected; a tree's with its level and, when it
        // has children, whether they show.
        let (level, open) = cells.first().map_or((0, None), Cell::branch);
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(match self.kind {
                Kind::Grid => egui::accesskit::Role::Row,
                Kind::List => egui::accesskit::Role::ListBoxOption,
                Kind::Tree => egui::accesskit::Role::TreeItem,
            });
            if self.clickable {
                node.set_selected(selected);
            }
            if self.kind == Kind::Tree {
                node.set_level(usize::from(level) + 1);
                if let Some(open) = open {
                    node.set_expanded(open);
                }
            }
        });
        #[cfg(any(test, feature = "test-support"))]
        {
            crate::probe::probe(ui, "table.row", rect);
            crate::probe::probe(ui, &format!("table.line.{index}"), rect);
            if selected {
                crate::probe::probe(ui, "table.selected", rect);
            }
        }
        let pressed_column = response
            .interact_pointer_pos()
            .and_then(|pointer| geometry.column_at(pointer.x - view.left, view.offset));
        let mut answered = RowResponse {
            rect,
            clicked: self.clickable && response.clicked(),
            edit: None,
            edited: None,
            tabbed_past: None,
            double_clicked: self.clickable && response.double_clicked(),
            context: if self.clickable && response.secondary_clicked() {
                response.interact_pointer_pos()
            } else {
                None
            },
            column: pressed_column,
            marked: false,
            twist: None,
            check: None,
            pressed: None,
            held: None,
            dropped: None,
        };
        if self.drags && response.dragged() {
            response.dnd_set_drag_payload(RowDrag {
                table: egui::Id::new(self.id),
                row: index,
            });
            drag_chip(ui, cells);
        }
        let held_over = self.drops && response.dnd_hover_payload::<RowDrag>().is_some();
        if self.drops
            && let Some(drag) = response.dnd_release_payload::<RowDrag>()
        {
            answered.dropped = Some(*drag);
        }
        // A row with the open cell is gone through whatever part of it shows,
        // so its field keeps the keyboard.
        if editor.is_none() && !ui.is_rect_visible(rect) {
            return answered;
        }
        if self.clickable && editor.is_none() && coarse {
            answered.held = held_press(ui, rect);
        }
        if selected {
            ui.painter().rect_filled(rect, 0.0, t.color.accent_dim);
        } else if self.clickable && response.hovered() {
            ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
        }
        if held_over {
            ui.painter().rect_stroke(
                rect.shrink(1.0),
                0.0,
                egui::Stroke::new(1.5, t.color.accent),
                egui::StrokeKind::Inside,
            );
        }
        let y = rect.y_range();
        // The row's note, if it has one: the column it is about, by the
        // page's order, and the sentence; and where that cell's words stand.
        // An open cell whose text was refused carries the row's note in
        // place of any other: about its own column, and running over the
        // row's later cells, which wait until the field closes.
        let refused = editor
            .as_deref()
            .zip(self.editor_refusal)
            .map(|(open, refusal)| (self.page_column(open.column), refusal));
        let note = refused.or_else(|| {
            self.notes
                .iter()
                .find(|(row, _, _)| *row == index)
                .map(|(_, column, sentence)| (*column, sentence.as_str()))
        });
        let refused_column = refused.and(editor.as_deref().map(|open| open.column));
        let mut noted: Option<Noted> = None;
        // The marks that join the row to the rows beside it, drawn after its
        // rule: each with its room and the cell's clip.
        let mut across = Vec::new();
        // The open cell stays drawn, clipped away, while it is scrolled out
        // of view, so its field keeps the keyboard.
        let open_column = editor
            .as_deref()
            .map(|editor| editor.column)
            .filter(|column| {
                !geometry
                    .in_view(view.offset, view.width)
                    .any(|shown| shown == *column)
            });
        // Where the open cell's field stands: a right-click there is the
        // field's, not the row's.
        let mut open_field = None;
        for column_index in geometry.in_view(view.offset, view.width).chain(open_column) {
            let (Some(column), Some(cell)) =
                (self.columns.get(column_index), cells.get(column_index))
            else {
                continue;
            };
            if refused_column.is_some_and(|open| column_index > open) {
                continue;
            }
            let (cell_rect, region) = view.cell(geometry, column_index, y);
            let mut clip = region.intersect(ui.clip_rect());
            if let Some(wash) = cell.wash {
                ui.painter()
                    .with_clip_rect(clip)
                    .rect_filled(cell_rect.shrink(1.0), 0.0, wash);
            }
            #[cfg(any(test, feature = "test-support"))]
            crate::probe::probe(
                ui,
                &format!("table.cell.{}", self.page_column(column_index)),
                cell_rect,
            );
            let mut span = self.text_span(column_index, cell_rect);
            // Where the words may show: their cell, or for words that run
            // over the cells after it, the whole strip they run along.
            let mut reach = cell_rect;
            let align = if cell.over > 0 {
                let last = (column_index + cell.over).min(self.columns.len() - 1);
                let (last_rect, last_region) = view.cell(geometry, last, y);
                span.max = self.text_span(last, last_rect).max;
                // Over the last column they run on over the room the columns
                // leave after it, clear of the scroll bar that floats there.
                if last + 1 == self.columns.len() {
                    let bar = if self.panel == PanelFit::EveryRow {
                        0.0
                    } else {
                        scroll_room(ui)
                    };
                    let edge =
                        last_rect.right() + geometry.trailing_room() - TABLE_EDGE_INSET - bar;
                    span.max = span.max.max(edge);
                }
                clip = region.union(last_region).intersect(ui.clip_rect());
                reach = cell_rect.with_max_x(clip.right());
                Align::Left
            } else {
                column.align
            };
            if let Some(painting) = &cell.painting {
                let room = Rect::from_x_y_ranges(
                    span,
                    cell_rect.top() + PAINTING_INSET..=cell_rect.bottom() - PAINTING_INSET,
                );
                if painting.1 {
                    across.push((painting, room, clip));
                } else {
                    (painting.0)(&ui.painter().with_clip_rect(clip), room);
                }
            }
            let words_start = span.min;
            let action_room = cell.action.as_ref().map(|_| {
                let right = span.max;
                span.max = (right - ACTION_ROOM).max(span.min);
                Rect::from_center_size(
                    pos2(right - ACTION_SIZE.x * 0.5, cell_rect.center().y),
                    ACTION_SIZE,
                )
            });
            if cell.unsaved {
                span.max = (span.max - UNSAVED_ROOM).max(span.min);
            }
            if let Some(icon) = cell.trailing {
                icon.paint(
                    &ui.painter().with_clip_rect(clip),
                    Rect::from_center_size(
                        pos2(span.max - LEAD_ICON_SIDE * 0.5, cell_rect.center().y),
                        egui::Vec2::splat(LEAD_ICON_SIDE),
                    ),
                    t.color.text_dim,
                );
                span.max = (span.max - LEAD_ICON_SIDE - LEAD_ICON_GAP).max(span.min);
            }
            let size = if self.plain_rows || self.standard {
                tokens::FS_1
            } else {
                tokens::FS_0
            };
            let font = cell_font(cell, size);
            // A state stands at the right end, left of any trailing mark, as
            // wide as its words up to half the cell; the cell's own words
            // have what it leaves.
            let mut state_cut = false;
            if let Some((state, problem)) = &cell.state {
                let mark = if problem.is_some() {
                    crate::widgets::PROBLEM_MARK_ADVANCE
                } else {
                    0.0
                };
                let natural = ui
                    .painter()
                    .layout_no_wrap(state.clone(), font.clone(), t.color.text_dim)
                    .size()
                    .x
                    + mark;
                let width = natural.min(span.span() * 0.5);
                let room = egui::Rangef::new(span.max - width, span.max);
                state_cut = paint_words(
                    ui,
                    cell_rect,
                    clip,
                    room,
                    Words {
                        text: state,
                        font: font.clone(),
                        align: Align::Left,
                        color: t.color.text_dim,
                        problem: problem.map(super::Mark::Problem),
                        slot: 0.0,
                    },
                )
                .is_some_and(|painted| painted.elided);
                span.max = (span.max - width - STATE_GAP).max(span.min);
            }
            let (twist, check) = self.lead_in(
                ui,
                (index, column_index),
                (cell, column.align),
                cell_rect,
                clip,
                &mut span,
            );
            answered.twist = answered.twist.or(twist);
            answered.check = answered.check.or(check.map(|on| (column_index, on)));
            // A button cell holds a kit button on its column's edge, in place
            // of its words; the button names itself.
            if cell.button {
                let mut button = crate::widgets::Button::new(&cell.text).compact();
                if let Some(name) = &cell.name {
                    button = button.accessible_label(name);
                }
                let width = button.measured_width(ui).min(span.span());
                let left = match column.align {
                    Align::Right => span.max - width,
                    _ => span.min,
                };
                let room = Rect::from_x_y_ranges(left..=left + width, cell_rect.y_range());
                let mut holder = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt((self.id, "button", index, column_index))
                        .max_rect(room)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                holder.set_clip_rect(clip);
                #[cfg(any(test, feature = "test-support"))]
                crate::probe::probe(
                    ui,
                    &format!("table.button.{index}.{}", self.page_column(column_index)),
                    room,
                );
                if button.show(&mut holder).clicked() {
                    answered.pressed = Some(column_index);
                }
                continue;
            }
            // The cell after what stands before its words: where a click
            // opens it, and where its field goes.
            let mut after_lead = cell_rect.with_min_x(cell_rect.min.x + span.min - words_start);
            if let Some(action) = action_room {
                after_lead.max.x = action.left();
            }
            if let Some(open) = editor
                .as_deref_mut()
                .filter(|editor| editor.column == column_index)
            {
                // The field is named for the cell it stands in: the row's
                // first words, then the column's head.
                let lead = cells
                    .first()
                    .filter(|_| column_index > 0)
                    .map(|lead| lead.text.trim())
                    .filter(|lead| !lead.is_empty());
                let name = match lead {
                    Some(lead) => format!("{lead} {}", column.head),
                    None => column.head.clone(),
                };
                let edit_font = if self.edits_as_read {
                    font
                } else {
                    theme::mono(tokens::FS_0, FontWeight::Regular)
                };
                // A refused text keeps its field, as wide as the text, and
                // the note takes the room after it.
                let field = match refused {
                    Some(_) => {
                        let text = ui
                            .painter()
                            .layout_no_wrap(open.text.clone(), edit_font.clone(), t.color.text)
                            .size()
                            .x;
                        let width = (text + REFUSED_FIELD_SLACK).clamp(
                            REFUSED_FIELD_MIN.min(after_lead.width()),
                            after_lead.width(),
                        );
                        after_lead.with_max_x(after_lead.min.x + width)
                    }
                    None if self.edits_as_read => cell_rect.with_min_x(span.min - CELL_PAD),
                    None => after_lead,
                };
                let (outcome, onward) =
                    self.edit_cell(ui, (index, &name), (column, edit_font), field, clip, open);
                open_field = Some(field.intersect(clip));
                if refused.is_some() {
                    noted = Some(Noted {
                        cell: cell_rect,
                        words: field.shrink(1.0),
                        last: true,
                        field: true,
                    });
                }
                answered.edited = outcome;
                match onward.map(|onward| (onward, next_editable(cells, column_index, onward))) {
                    Some((_, Some(next))) => answered.edit = Some(next),
                    Some((onward, None)) => answered.tabbed_past = Some(onward),
                    None => {}
                }
                continue;
            }
            let cell_id = ui.id().with((self.id, "cell", index, column_index));
            let cell_response = if cell.editable || cell.hint.is_some() {
                let cell_response = ui.interact(
                    after_lead.intersect(clip),
                    cell_id,
                    if cell.editable {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );
                if cell.editable {
                    // A column with no head holds a control that names
                    // itself, as a row's Actions menu does.
                    cell_response.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            ui.is_enabled(),
                            match &cell.name {
                                Some(name) => name.clone(),
                                None if column.head.is_empty() => cell.text.clone(),
                                None => format!("Edit {}: {}", column.head, cell.text),
                            },
                        )
                    });
                    if cell_response.hovered() {
                        ui.painter().with_clip_rect(clip).rect_filled(
                            cell_rect.shrink(1.0),
                            0.0,
                            t.color.bg_hover,
                        );
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                    }
                    if theme::focus_is_visible(ui.ctx(), &cell_response) {
                        theme::paint_focus_ring(ui, &cell_response, cell_rect.shrink(1.0));
                    }
                    if cell_response.clicked() {
                        answered.edit = Some(column_index);
                    }
                }
                Some(cell_response)
            } else {
                None
            };
            let (color, problem) = match cell.ink {
                Ink::Plain | Ink::Toned(Tone::Neutral) => (t.color.text, None),
                Ink::Secondary => (t.color.text_dim, None),
                Ink::Faint => (t.color.text_faint, None),
                Ink::Accent => (t.color.accent, None),
                Ink::Toned(Tone::Caution) => (t.color.warn, None),
                Ink::Toned(Tone::Error) => (t.color.err, None),
                Ink::Problem(problem) => (t.color.text_dim, Some(super::Mark::Problem(problem))),
                Ink::Outcome(outcome) => (
                    match outcome {
                        crate::widgets::Outcome::Passed => t.color.text,
                        crate::widgets::Outcome::Failed => t.color.text_dim,
                        crate::widgets::Outcome::NotRun => t.color.text_faint,
                    },
                    Some(super::Mark::Outcome(outcome)),
                ),
                Ink::Busy => (t.color.text_dim, Some(super::Mark::Busy)),
            };
            // A name that is itself the problem keeps its place among the
            // names above and below it: its mark stands at the cell's right
            // end, and the words give way to it there. Right-set words keep
            // the mark before them, where it moves nothing.
            let problem = match problem {
                Some(super::Mark::Problem(mark))
                    if cell.mark_at_end && !matches!(align, Align::Right) =>
                {
                    let side = crate::widgets::PROBLEM_MARK_SIDE;
                    if span.span() >= side {
                        crate::widgets::paint_problem_mark(
                            &ui.painter().with_clip_rect(clip),
                            Rect::from_center_size(
                                pos2(span.max - side * 0.5, cell_rect.center().y),
                                vec2(side, side),
                            ),
                            mark,
                        );
                    }
                    span.max = (span.max - crate::widgets::PROBLEM_MARK_ADVANCE).max(span.min);
                    None
                }
                problem => problem,
            };
            // A dimmed row's words are faint throughout: what it names is
            // switched off.
            let (color, muted) = if cell.dimmed {
                (t.color.text_faint, t.color.text_faint)
            } else {
                (color, t.color.text_dim)
            };
            let words = Words {
                text: &cell.text,
                font: font.clone(),
                align,
                color,
                problem,
                slot: super::prefix_slot_room(ui, &cell.text, &font, cell.prefix_slot),
            };
            // A progress cell draws its bar, and its figures beside it in
            // place of its words, which the row reads out.
            let words = match cell.progress {
                Some(progress) => {
                    let room = progress_room(ui, cell, progress, &font);
                    let ink = match cell.ink {
                        _ if cell.dimmed => t.color.border_strong,
                        Ink::Toned(Tone::Error) => t.color.err,
                        Ink::Toned(Tone::Caution) => t.color.warn,
                        _ => t.color.text_dim,
                    };
                    span = paint_progress(ui, (cell_rect, clip), span, (progress, room), ink);
                    Words {
                        text: if cell.runs.is_empty() { "" } else { &cell.text },
                        ..words
                    }
                }
                None if cell.painting.is_some() => Words { text: "", ..words },
                None => words,
            };
            let painted = if cell.runs.is_empty() {
                super::paint_cell_words(ui, reach, clip, span, words, cell.elision)
            } else {
                paint_runs(ui, reach, clip, span, words, &cell.runs, muted)
            };
            if let (Some((about, _)), Some(words)) = (note, painted)
                && about == self.page_column(column_index)
            {
                noted = Some(Noted {
                    cell: cell_rect,
                    words: words.landed,
                    last: column_index + 1 == self.columns.len(),
                    field: false,
                });
            }
            if let Some(meter) = cell.meter.filter(|_| painted.is_some()) {
                paint_meter(ui, (cell_rect, clip), span, meter);
            }
            // A suffix follows whole words in what they leave of the span;
            // behind words cut short it is not shown, and the tip has it.
            let mut last = painted;
            let mut suffix_cut = false;
            if let Some(suffix) = &cell.suffix {
                let after = painted
                    .filter(|words| !words.elided && align == Align::Left)
                    .map(|words| words.landed.right());
                let room = after
                    .map(|left| egui::Rangef::new(left, span.max))
                    .filter(|room| room.span() > 0.0);
                let joined = format!(" \u{b7} {suffix}");
                let shown = room.and_then(|room| {
                    paint_words(
                        ui,
                        cell_rect,
                        clip,
                        room,
                        Words {
                            text: &joined,
                            font: font.clone(),
                            align: Align::Left,
                            color: t.color.text_faint,
                            problem: None,
                            slot: 0.0,
                        },
                    )
                });
                suffix_cut = shown.is_none_or(|shown| shown.elided);
                last = shown.or(last);
            }
            if cell.unsaved
                && let Some(words) = last
            {
                let centre = pos2(
                    words.landed.right() + UNSAVED_GAP + UNSAVED_RADIUS,
                    cell_rect.center().y,
                );
                #[cfg(any(test, feature = "test-support"))]
                crate::probe::probe(
                    ui,
                    "table.unsaved",
                    Rect::from_center_size(centre, egui::Vec2::splat(2.0 * UNSAVED_RADIUS)),
                );
                ui.painter().with_clip_rect(clip).circle_filled(
                    centre,
                    UNSAVED_RADIUS,
                    t.color.text_dim,
                );
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(text) = painted
                && align == Align::Right
            {
                crate::probe::probe(
                    ui,
                    &format!("table.right.{}.{}", self.id, self.page_column(column_index)),
                    text.landed,
                );
            }
            // Words cut short show in full where the reader points, and under
            // a finger held on them, beside any hint the cell gives.
            let elided = painted.is_some_and(|painted| painted.elided) || suffix_cut || state_cut;
            let whole = || {
                let mut whole = cell.text.clone();
                if let Some(suffix) = &cell.suffix {
                    whole.push_str(" \u{b7} ");
                    whole.push_str(suffix);
                }
                if let Some((state, _)) = cell.state.as_ref().filter(|_| state_cut) {
                    whole.push('\n');
                    whole.push_str(state);
                }
                whole
            };
            let tip = match (elided, &cell.hint) {
                (true, Some(hint)) => Some(format!("{}\n{hint}", whole())),
                (true, None) => Some(whole()),
                (false, hint) => hint.clone(),
            };
            if let Some(tip) = tip {
                let shown = cell_rect.intersect(clip);
                let cell_response =
                    cell_response.unwrap_or_else(|| ui.interact(shown, cell_id, Sense::hover()));
                if elided
                    && answered
                        .held
                        .is_some_and(|(_, origin)| shown.contains(origin))
                {
                    cell_response.show_tooltip_text(tip);
                } else {
                    let _ = cell_response.on_hover_text(tip);
                }
            }
            // The row's wash is the selection. Where the keyboard moved the
            // table's focus, the cursor's cell is boxed in the focus ring when
            // it edits, so the box says what Enter opens; a cell that only
            // reads is marked by its row alone.
            if cursor_column == Some(column_index) && cell.editable {
                #[cfg(any(test, feature = "test-support"))]
                crate::probe::probe(ui, "table.cell_box", cell_rect);
                theme::paint_focus_frame(ui, &ui.painter().with_clip_rect(clip), cell_rect);
            }
            if let (Some((icon, name)), Some(room)) = (&cell.action, action_room)
                && (cell.text.is_empty() || selected || ui.rect_contains_pointer(rect))
            {
                let mut holder = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt((self.id, "action", index, column_index))
                        .max_rect(room)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                holder.set_clip_rect(clip);
                let button = crate::widgets::IconButton::new(*icon)
                    .size(ACTION_SIZE.x, ACTION_SIZE.y)
                    .tooltip(name);
                #[cfg(any(test, feature = "test-support"))]
                crate::probe::probe(
                    ui,
                    &format!("table.action.{index}.{}", self.page_column(column_index)),
                    room,
                );
                if button.show(&mut holder).clicked() {
                    answered.pressed = Some(column_index);
                }
            }
        }
        if self.lead_gutter > 0.0 {
            let (first, region) = view.cell(geometry, 0, y);
            let mark = Rect::from_x_y_ranges(first.left()..=first.left() + self.lead_gutter, y);
            let name = cells.first().map_or("", |cell| cell.text.as_str());
            answered.marked = self.lead_mark(
                ui,
                index,
                mark,
                region.intersect(ui.clip_rect()),
                selected,
                name,
            );
        }
        // A cell open for entry, or with no words, has its field or nothing
        // to follow: its note waits until it shows its words again, unless
        // the note is why the field's own text was refused.
        if let (Some((_, sentence)), Some(noted)) = (note, noted) {
            self.paint_note(ui, index, rect, noted, sentence);
        }
        // A right-click on what takes a press of its own, an editable cell, a
        // check box, a twist or the selection mark, still asks for the row's
        // menu: the press is the cell's, and the menu is the row's.
        if self.clickable && answered.context.is_none() {
            let at = ui.input(|input| {
                input
                    .pointer
                    .secondary_clicked()
                    .then(|| input.pointer.interact_pos())
                    .flatten()
            });
            if let Some(at) = at
                && ui.rect_contains_pointer(rect)
                && !open_field.is_some_and(|field: Rect| field.contains(at))
            {
                answered.context = Some(at);
                answered.column = geometry.column_at(at.x - view.left, view.offset);
            }
        }
        // A row ending on the body's edge leaves its rule to what the table
        // ends on, when that draws one; plain rows draw none.
        let left_to_what_follows = self.ends_on_rule && rect.bottom() >= bottom - 0.5;
        if !(self.plain_rows || left_to_what_follows) {
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
        }
        // Over the rule, so a mark that joins rows reads as one line.
        for (painting, room, whole) in across {
            (painting.0)(&ui.painter().with_clip_rect(whole), room);
        }
        if !stateful && theme::focus_is_visible(ui.ctx(), &response) {
            theme::paint_focus_ring(ui, &response, rect);
        }
        answered
    }

    /// Paint what stands before a cell's words, a tree's indent, its twist,
    /// a check box and an icon, and move `span` past them. Returns, when the
    /// reader clicked the twist, whether the row should now be open, and,
    /// when they clicked the check box, whether it should now be ticked.
    ///
    /// Every cell's box is a target of its own, so a row with a box in
    /// several columns reports which one was pressed. A box with no words
    /// beside it is the whole cell's target, and stands on its column's
    /// edge: the left of a column of words, the right of one of numbers.
    fn lead_in(
        &self,
        ui: &Ui,
        (index, column): (usize, usize),
        (cell, align): (&Cell, Align),
        rect: Rect,
        clip: Rect,
        span: &mut egui::Rangef,
    ) -> (Option<bool>, Option<bool>) {
        let t = Tokens::get(ui.ctx());
        if let Some(more) = cell.hang {
            let level = |indent: u8| span.min + f32::from(indent) * TREE_INDENT;
            paint_hang(
                ui,
                (rect, clip),
                (level(cell.indent.saturating_sub(1)), level(cell.indent)),
                more,
            );
        }
        span.min += f32::from(cell.indent) * TREE_INDENT;
        let mut toggled = None;
        if cell.twist != Twist::None {
            // A finger's twist is a target it can find.
            let room = if t.metrics.is_touch() {
                t.metrics.touch_target()
            } else {
                TWIST_ROOM
            };
            if let Twist::Branch(open) = cell.twist {
                let target = Rect::from_x_y_ranges(span.min..=span.min + room, rect.y_range())
                    .intersect(clip);
                let twist = ui.interact(
                    target,
                    ui.id().with((self.id, "twist", index)),
                    Sense::CLICK,
                );
                twist.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        ui.is_enabled(),
                        format!("{} {}", if open { "Close" } else { "Open" }, cell.text),
                    )
                });
                #[cfg(any(test, feature = "test-support"))]
                crate::probe::probe(ui, &format!("table.twist.{index}"), target);
                let ink = if twist.hovered() {
                    t.color.text
                } else {
                    t.color.text_faint
                };
                paint_twist(
                    &ui.painter().with_clip_rect(clip),
                    pos2(span.min + (room - 4.0) * 0.5, rect.center().y),
                    open,
                    ink,
                );
                if twist.clicked() {
                    toggled = Some(!open);
                }
            }
            span.min += room;
        }
        let mut checked = None;
        if let Some(on) = cell.check {
            let alone = cell.text.is_empty()
                && cell.icon.is_none()
                && cell.glyph.is_none()
                && cell.mark.is_none();
            let left = if alone && align == Align::Right {
                (span.max - LEAD_ICON_SIDE).max(span.min)
            } else {
                span.min
            };
            // The box stands where a leading icon would, and the box and the
            // air to the words are its target; a box alone takes its cell.
            let target = if alone {
                rect
            } else {
                Rect::from_x_y_ranges(
                    span.min..=span.min + LEAD_ICON_SIDE + LEAD_ICON_GAP,
                    rect.y_range(),
                )
            }
            .intersect(clip);
            let check = ui.interact(
                target,
                ui.id().with((self.id, "check", index, column)),
                Sense::CLICK,
            );
            let name = if alone {
                self.columns
                    .get(column)
                    .map_or_else(String::new, |column| column.head.clone())
            } else {
                cell.text.clone()
            };
            // A refused box reads as unavailable, as it is drawn.
            let usable = ui.is_enabled() && cell.check_refusal.is_none();
            check.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::Checkbox, usable, on, &name)
            });
            #[cfg(any(test, feature = "test-support"))]
            crate::probe::probe(
                ui,
                &format!("table.check.{index}.{}", self.page_column(column)),
                target,
            );
            crate::widgets::paint_check_box(
                &ui.painter().with_clip_rect(clip),
                Rect::from_center_size(
                    pos2(left + LEAD_ICON_SIDE * 0.5, rect.center().y),
                    egui::Vec2::splat(LEAD_ICON_SIDE),
                ),
                crate::widgets::CheckState::from(on),
                cell.check_refusal.is_none(),
                check.hovered() && cell.check_refusal.is_none(),
            );
            let check = match &cell.check_refusal {
                Some(reason) => check.on_hover_text(reason),
                None => check,
            };
            if theme::focus_is_visible(ui.ctx(), &check) {
                theme::paint_focus_ring(ui, &check, target);
            }
            if check.clicked() {
                checked = Some(!on);
            }
            // A box alone at the right end leaves its cell's mark the room
            // to its left, a gap clear of it; any other box leads the words.
            if alone && align == Align::Right {
                span.max = (left - LEAD_ICON_GAP).max(span.min);
            } else {
                span.min += LEAD_ICON_SIDE + LEAD_ICON_GAP;
            }
        }
        // A dimmed row's lead is as faint as its words.
        let lead_ink = if cell.dimmed {
            t.color.text_faint
        } else {
            t.color.text_dim
        };
        let lead_rect = |left: f32| {
            Rect::from_center_size(
                pos2(left + LEAD_ICON_SIDE * 0.5, rect.center().y),
                egui::Vec2::splat(LEAD_ICON_SIDE),
            )
        };
        if let Some(icon) = cell.icon {
            icon.paint(
                &ui.painter().with_clip_rect(clip),
                lead_rect(span.min),
                lead_ink,
            );
            span.min += LEAD_ICON_SIDE + LEAD_ICON_GAP;
        }
        if let Some(glyph) = cell.glyph {
            glyph.paint(
                &ui.painter().with_clip_rect(clip),
                lead_rect(span.min),
                lead_ink,
            );
            span.min += LEAD_ICON_SIDE + LEAD_ICON_GAP;
        }
        if let Some(mark) = &cell.mark {
            (mark.0)(
                &ui.painter().with_clip_rect(clip),
                lead_rect(span.min),
                lead_ink,
            );
            span.min += LEAD_ICON_SIDE + LEAD_ICON_GAP;
        }
        span.min = span.min.min(span.max);
        (toggled, checked)
    }

    /// Paint a row's selection mark, the way a coarse pointer selects
    /// several rows: a ring, filled and checked while the row is selected,
    /// over a target a finger can tap. Returns whether the reader tapped it.
    fn lead_mark(
        &self,
        ui: &Ui,
        index: usize,
        rect: Rect,
        clip: Rect,
        selected: bool,
        name: &str,
    ) -> bool {
        let target = rect.intersect(clip);
        if !target.is_positive() {
            return false;
        }
        let t = Tokens::get(ui.ctx());
        let mark = ui.interact(target, ui.id().with((self.id, "mark", index)), Sense::CLICK);
        mark.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Checkbox,
                ui.is_enabled(),
                selected,
                format!("Select {name}"),
            )
        });
        #[cfg(any(test, feature = "test-support"))]
        crate::probe::probe(ui, &format!("table.mark.{index}"), rect);
        let painter = ui.painter().with_clip_rect(clip);
        let centre = rect.center();
        if selected {
            painter.circle_filled(centre, LEAD_MARK_RADIUS, t.color.accent);
            Icon::Check.paint(
                &painter,
                Rect::from_center_size(centre, egui::Vec2::splat(LEAD_MARK_RADIUS * 1.5)),
                t.color.accent_ink,
            );
        } else {
            let ink = if mark.hovered() {
                t.color.text
            } else {
                t.color.text_dim
            };
            painter.circle_stroke(centre, LEAD_MARK_RADIUS, egui::Stroke::new(1.5, ink));
        }
        mark.clicked()
    }

    /// Paint the open cell as a field in its place, announced as `name`, and
    /// report how it closed, and, when Tab or Shift+Tab closed it, which way
    /// the reader moved on.
    ///
    /// The field's words sit where the cell's did: in `font`, on the same
    /// edge, with the same padding, so opening a cell moves nothing but the
    /// caret.
    pub(super) fn edit_cell(
        &self,
        ui: &mut Ui,
        (index, name): (usize, &str),
        (column, font): (&Column, egui::FontId),
        cell: Rect,
        clip: Rect,
        editor: &mut CellEditor<'_>,
    ) -> (Option<EditOutcome>, Option<isize>) {
        let id = ui.id().with((self.id, "edit", index, editor.column));
        if editor.focus {
            ui.memory_mut(|memory| memory.request_focus(id));
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(editor.text.chars().count()),
                )));
            state.store(ui.ctx(), id);
        }
        // Tab moves on to the next editable cell of the row, Shift+Tab back.
        let onward = if ui.memory(|memory| memory.has_focus(id)) {
            ui.input_mut(|input| {
                if input.consume_key(Modifiers::NONE, Key::Tab) {
                    Some(1)
                } else if input.consume_key(Modifiers::SHIFT, Key::Tab) {
                    Some(-1)
                } else {
                    None
                }
            })
        } else {
            None
        };
        let field = cell.shrink(1.0);
        #[cfg(any(test, feature = "test-support"))]
        crate::probe::probe(ui, "table.edit", field);
        let mut place = ui.new_child(egui::UiBuilder::new().max_rect(field));
        place.set_clip_rect(clip);
        let hint = egui::RichText::new(self.editing_hint.unwrap_or_default())
            .font(font.clone())
            .color(Tokens::get(ui.ctx()).color.text_faint);
        let mut edit = egui::TextEdit::singleline(editor.text);
        if self.edits_as_read {
            // Selected words keep the cell's ink too. The field's frame takes
            // its colour from the same place, so it is given here.
            let ink = Tokens::get(ui.ctx()).color.text;
            let visuals = place.visuals_mut();
            visuals.selection.stroke.color = ink;
            let idle = visuals.widgets.inactive;
            let frame = egui::Frame::new()
                .fill(visuals.text_edit_bg_color())
                .stroke(idle.bg_stroke)
                .corner_radius(idle.corner_radius)
                .inner_margin(egui::Margin::symmetric(6, 1));
            edit = edit.text_color(ink).frame(frame);
        }
        let response = place.put(
            field,
            edit.id(id)
                .hint_text(hint)
                .font(font)
                .horizontal_align(match column.align {
                    Align::Left => egui::Align::LEFT,
                    Align::Right => egui::Align::RIGHT,
                })
                // The field fills its cell, so on a row taller than a line
                // the text sits on the cell's middle, where the row's own
                // words sit, rather than at the field's top.
                .vertical_align(egui::Align::Center)
                // One point under the cell's padding, which the field's own
                // inset takes up.
                .margin(egui::Margin::symmetric(7, 2))
                .desired_width(field.width()),
        );
        if !name.trim().is_empty() {
            crate::widgets::name_control(ui, &response, name);
        }
        if onward.is_some() {
            ui.memory_mut(|memory| memory.surrender_focus(id));
            return (Some(EditOutcome::Commit), onward);
        }
        // A dialog takes Escape before the field sees it: the open cell
        // closes first, and the dialog on the next press.
        if response.has_focus() && crate::widgets::dialog::cancel_inline_edit(ui) {
            ui.memory_mut(|memory| memory.surrender_focus(id));
            return (Some(EditOutcome::Cancel), None);
        }
        let outcome = response
            .lost_focus()
            .then(|| EditOutcome::of_lost_focus(ui));
        (outcome, None)
    }

    /// Paint one group's head: its fold mark, label or the words the page
    /// draws for it, and the number of its rows shown, held at the viewport's
    /// left edge. Returns whether the reader folded or opened it.
    pub(super) fn group_head(
        &self,
        ui: &mut Ui,
        view: View,
        geometry: &Columns,
        height: f32,
        head: GroupHead<'_>,
        page_words: Option<(usize, &mut super::BandWords<'_>)>,
    ) -> bool {
        let t = Tokens::get(ui.ctx());
        let GroupHead {
            label,
            rows,
            folded,
            foldable,
            fold_room,
            facts: (facts, facts_tone),
        } = head;
        let (rect, response) = ui.allocate_exact_size(
            vec2(geometry.content_width(), height),
            if foldable {
                Sense::CLICK
            } else {
                Sense::hover()
            },
        );
        let spoken = match rows {
            Some(rows) => format!("{label}, {rows} {}", if rows == 1 { "row" } else { "rows" }),
            None => label.to_owned(),
        };
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                if foldable {
                    egui::WidgetType::CollapsingHeader
                } else {
                    egui::WidgetType::Label
                },
                ui.is_enabled(),
                &spoken,
            )
        });
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_expanded(!folded);
        });
        #[cfg(any(test, feature = "test-support"))]
        crate::probe::probe(ui, &format!("table.group.{label}"), rect);
        if ui.is_rect_visible(rect) {
            let shown = Rect::from_x_y_ranges(view.left..=view.left + view.width, rect.y_range());
            let painter = ui.painter().with_clip_rect(shown.intersect(ui.clip_rect()));
            painter.rect_filled(
                shown,
                0.0,
                if foldable && response.hovered() {
                    t.color.bg_hover
                } else {
                    t.color.bg_panel_2
                },
            );
            let mark = Rect::from_center_size(
                pos2(
                    shown.left() + TABLE_EDGE_INSET + FOLD_MARK_SIDE * 0.5,
                    shown.center().y,
                ),
                egui::Vec2::splat(FOLD_MARK_SIDE),
            );
            if foldable {
                let icon = if folded {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                };
                icon.paint(&painter, mark, t.color.text_dim);
            }
            let count_font = theme::mono(tokens::FS_0, FontWeight::Regular);
            let count = rows.map(|rows| {
                painter.layout_no_wrap(rows.to_string(), count_font, t.color.text_faint)
            });
            let words_left = if foldable || fold_room {
                mark.right() + CELL_PAD * 0.5
            } else {
                shown.left() + TABLE_EDGE_INSET
            };
            let count_room = count
                .as_ref()
                .map_or(0.0, |count| count.size().x + CELL_PAD);
            let facts = (!facts.is_empty()).then(|| {
                let font = theme::sans(tokens::FS_0, FontWeight::Regular);
                let value_ink = match facts_tone {
                    Tone::Neutral => t.color.text,
                    Tone::Caution => t.color.warn,
                    Tone::Error => t.color.err,
                };
                let mut job = egui::text::LayoutJob::default();
                for run in facts {
                    let ink = match run {
                        TextRun::Value(_) | TextRun::Found(_) => value_ink,
                        TextRun::Muted(_) | TextRun::Struck(_) => t.color.text_dim,
                    };
                    job.append(run.text(), 0.0, egui::TextFormat::simple(font.clone(), ink));
                }
                painter.layout_job(job)
            });
            let facts_room = facts
                .as_ref()
                .map_or(0.0, |facts| facts.size().x + 2.0 * CELL_PAD);
            let room =
                (shown.right() - self.trailing - count_room - facts_room - words_left).max(0.0);
            let words_right = if let Some((group, words)) = page_words {
                let room = Rect::from_x_y_ranges(words_left..=words_left + room, shown.y_range());
                let mut words_ui = ui.new_child(egui::UiBuilder::new().max_rect(room));
                words_ui.set_clip_rect(room.intersect(ui.clip_rect()));
                words(&mut words_ui, group, room)
            } else {
                let label_font = theme::sans(tokens::FS_0, FontWeight::Medium);
                let words = elide_text(ui, label, &label_font, room);
                let words = painter.layout_no_wrap(words, label_font, t.color.text);
                let words_at = pos2(words_left, shown.center().y - words.size().y * 0.5);
                let right = words_at.x + words.size().x;
                painter.galley(words_at, words, t.color.text);
                right
            };
            if let Some(count) = count {
                let at = pos2(
                    words_right + CELL_PAD,
                    shown.center().y - count.size().y * 0.5,
                );
                painter.galley(at, count, t.color.text_faint);
            }
            if let Some(facts) = facts {
                let far = shown.right() - self.trailing;
                let last = geometry.len().checked_sub(1);
                let right = match last.filter(|_| self.facts_by_columns) {
                    Some(last) => {
                        let columns_end =
                            view.left + geometry.left_at(last, view.offset) + geometry.width(last)
                                - self.trailing;
                        let clear = words_right + count_room + 2.0 * CELL_PAD + facts.size().x;
                        columns_end.max(clear).min(far)
                    }
                    None => far,
                };
                let at = pos2(
                    right - facts.size().x,
                    shown.center().y - facts.size().y * 0.5,
                );
                painter.galley(at, facts, t.color.text_dim);
            }
            painter.hline(
                shown.x_range(),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
        }
        foldable && response.clicked()
    }
}

/// A group head's words and whether a click folds it.
pub(super) struct GroupHead<'a> {
    pub(super) label: &'a str,
    /// How many of its rows the filter keeps; `None` for a band that states
    /// no count.
    pub(super) rows: Option<usize>,
    pub(super) folded: bool,
    pub(super) foldable: bool,
    /// The label stands after a fold mark's room, whether or not the band
    /// draws the mark: its table's other bands, or the table it continues,
    /// fold.
    pub(super) fold_room: bool,
    /// Facts at the band's right end, and the tone of their values.
    pub(super) facts: (&'a [TextRun], Tone),
}

/// The next editable cell of `cells` from `column`, one way or the other.
/// A press held still on `rect`, where it shows, past the longest a click
/// lasts: when it began and where. Until then a held press asks for the
/// frame that sees it pass, since no other input may come to paint one.
fn held_press(ui: &Ui, rect: Rect) -> Option<(f64, Pos2)> {
    let (longest, still) = ui.ctx().options(|options| {
        (
            options.input_options.max_click_duration,
            options.input_options.max_click_dist,
        )
    });
    let (start, origin, at, now) = ui.input(|input| {
        let pointer = &input.pointer;
        if !pointer.primary_down() {
            return None;
        }
        Some((
            pointer.press_start_time()?,
            pointer.press_origin()?,
            pointer.latest_pos()?,
            input.time,
        ))
    })?;
    let on_top = ui
        .ctx()
        .layer_id_at(origin)
        .is_none_or(|layer| layer == ui.layer_id());
    if !on_top || !rect.intersect(ui.clip_rect()).contains(origin) || origin.distance(at) > still {
        return None;
    }
    let held = now - start;
    if held > longest {
        Some((start, origin))
    } else {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(longest - held));
        None
    }
}

fn next_editable(cells: &[Cell], column: usize, onward: isize) -> Option<usize> {
    if onward > 0 {
        (column + 1..cells.len()).find(|index| cells[*index].editable)
    } else {
        (0..column).rev().find(|index| cells[*index].editable)
    }
}
