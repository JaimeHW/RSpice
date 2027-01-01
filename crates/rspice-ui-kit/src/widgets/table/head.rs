//! A table's head: the band rows that name a run of columns once, then the
//! row of column heads.
//!
//! Each head and span scrolls with its columns and the frozen ones stay put,
//! so a head always sits over its column. A span is one label centred over
//! the part of its run in view, between hairlines at the run's edges; the
//! frozen columns' band cells are blank. A sortable head answers a click and
//! carries a small mark for the way its column runs.

use egui::{Rect, Sense, Ui, pos2};

use crate::panels::elide_text;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

use super::geometry::Columns;
use super::{
    Align, CELL_PAD, CellEditor, DataTable, EditOutcome, HeadEditor, Sort, SortDirection, TextRun,
    View, Words, paint_runs, paint_words, paint_wrapped,
};

/// The width of a sort mark, and the room it takes beside a head's words,
/// which a page sizing a column to its head adds to them.
const SORT_MARK_W: f32 = 7.0;
pub const SORT_MARK_ROOM: f32 = SORT_MARK_W + 4.0;
/// The room a check column's head box takes before the head's words: the box
/// and the air after it.
pub const CHECK_HEAD_ROOM: f32 = crate::widgets::CHECK_BOX_SIDE + 6.0;
/// The width of the strip over a column's right edge that a press drags.
const EDGE_GRIP: f32 = 6.0;

/// Where a table's head goes this frame.
pub(super) struct HeadPlace<'g, 'e> {
    /// The band rows and the head row, allocated before the body.
    pub(super) block: Rect,
    pub(super) response: &'g egui::Response,
    /// Height of the head row.
    pub(super) height: f32,
    /// Height of each band row over it.
    pub(super) band_height: f32,
    pub(super) view: View,
    pub(super) geometry: &'g Columns,
    pub(super) sort: Option<Sort>,
    /// The table has state, so a head click can sort it.
    pub(super) sortable: bool,
    /// The column head open for entry.
    pub(super) editor: Option<&'g mut HeadEditor<'e>>,
}

/// What the reader did to a table's head this frame.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct HeadAnswer {
    /// The column, in the page's order, whose menu was asked for, and where.
    pub(super) menu: Option<(usize, egui::Pos2)>,
    /// How the open head was closed.
    pub(super) edited: Option<EditOutcome>,
    /// The column whose head was clicked to sort by.
    pub(super) sort: Option<usize>,
    /// The column whose right edge was dragged, and the width it is dragged
    /// to.
    pub(super) resize: Option<(usize, f32)>,
    /// The column whose head box was pressed, and whether every row should
    /// now be ticked.
    pub(super) check_all: Option<(usize, bool)>,
}

impl DataTable<'_> {
    /// Paint the band rows and the head row, and report a head clicked to
    /// sort by, an edge dragged to size its column, a head's menu asked for
    /// and how an open head was closed.
    pub(super) fn head(&self, ui: &mut Ui, place: HeadPlace<'_, '_>) -> HeadAnswer {
        let t = Tokens::get(ui.ctx());
        let HeadPlace {
            block,
            response,
            height,
            band_height,
            view,
            geometry,
            sort,
            sortable,
            mut editor,
        } = place;
        let mut menu = None;
        let mut edited = None;
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Label,
                ui.is_enabled(),
                format!(
                    "Table columns: {}",
                    self.columns
                        .iter()
                        .map(|column| column.head.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        });
        for (band, spans) in self.bands.iter().enumerate() {
            let top = block.top() + band as f32 * band_height;
            self.band(ui, band, spans, view, geometry, top..=top + band_height);
        }
        let rect = Rect::from_x_y_ranges(block.x_range(), block.bottom() - height..=block.bottom());
        #[cfg(any(test, feature = "test-support"))]
        crate::probe::probe(ui, "table.head", rect);
        if !ui.is_rect_visible(rect) {
            return HeadAnswer::default();
        }
        // A standard table's head is a section band's grey, the band it may
        // meet across a split; a popover's section's, the panel's tone under
        // the popover's lighter fill.
        let fill = if self.popover {
            t.color.bg_panel
        } else if self.standard {
            crate::panels::section_band_fill(&t)
        } else {
            t.color.bg_panel_2
        };
        ui.painter().rect_filled(rect, 0.0, fill);
        let mut clicked = None;
        let mut check_all = None;
        let mut edges = Vec::new();
        for index in geometry.in_view(view.offset, view.width) {
            let Some(column) = self.columns.get(index) else {
                continue;
            };
            let (cell, region) = view.cell(geometry, index, rect.y_range());
            let clip = region.intersect(ui.clip_rect());
            #[cfg(any(test, feature = "test-support"))]
            {
                let page = self.page_column(index);
                crate::probe::probe(ui, &format!("table.head.{page}"), cell);
                if self.pinned == Some(page) {
                    crate::probe::probe(ui, "table.pinned", cell);
                }
            }
            let sorts = sortable && column.sortable;
            let page = self.page_column(index);
            let open = editor.as_deref_mut().filter(|editor| editor.column == page);
            let direction = sort
                .filter(|sort| sort.column == index)
                .map(|sort| sort.direction);
            if let Some(open) = open {
                // The open head is a field in its place: what it would
                // answer as a head waits until it is closed.
                let mut field = CellEditor {
                    row: usize::MAX,
                    column: page,
                    text: &mut *open.text,
                    focus: std::mem::take(&mut open.focus),
                };
                edited = self
                    .edit_cell(
                        ui,
                        (usize::MAX, column.head()),
                        (column, theme::mono(tokens::FS_0, FontWeight::Regular)),
                        cell,
                        clip,
                        &mut field,
                    )
                    .0;
                if index > 0 && self.head_rules {
                    ui.painter().with_clip_rect(clip).vline(
                        cell.left(),
                        cell.y_range(),
                        egui::Stroke::new(1.0, t.color.border),
                    );
                }
                continue;
            }
            let menus = column.menu;
            let mut pointed = None;
            if sorts || menus || column.tooltip.is_some() {
                let head = ui.interact(
                    cell.intersect(clip),
                    ui.id().with((self.id, "head", index)),
                    if sorts || menus {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );
                if sorts || menus {
                    head.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            ui.is_enabled(),
                            match direction {
                                _ if !sorts => format!("{}, column menu", column.head),
                                Some(SortDirection::Ascending) => {
                                    format!("{}, sorted ascending", column.head)
                                }
                                Some(SortDirection::Descending) => {
                                    format!("{}, sorted descending", column.head)
                                }
                                None => format!("Sort by {}", column.head),
                            },
                        )
                    });
                    if head.hovered() {
                        ui.painter()
                            .with_clip_rect(clip)
                            .rect_filled(cell, 0.0, t.color.bg_hover);
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if theme::focus_is_visible(ui.ctx(), &head) {
                        theme::paint_focus_ring(ui, &head, cell.intersect(clip));
                    }
                    if sorts && head.clicked() {
                        clicked = Some(index);
                    }
                    // A head that does not sort opens its menu on a press,
                    // or Enter, under itself; any head on a secondary press,
                    // where the pointer is.
                    if menus && head.secondary_clicked() {
                        let at = head.interact_pointer_pos().unwrap_or(cell.left_bottom());
                        menu = Some((page, at));
                    } else if menus && !sorts && head.clicked() {
                        menu = Some((page, cell.left_bottom()));
                    }
                }
                pointed = Some(head);
            }
            let mut span = self.text_span(index, cell);
            if let Some(state) = column.check
                && self.head_box(ui, (index, column), state, cell, clip, &mut span)
            {
                check_all = Some((index, state.pressed()));
            }
            if direction.is_some() {
                match column.head_edge() {
                    Align::Left => span.max = (span.max - SORT_MARK_ROOM).max(span.min),
                    Align::Right => span.min = (span.min + SORT_MARK_ROOM).min(span.max),
                }
            }
            let weight = if self.popover {
                FontWeight::Regular
            } else {
                FontWeight::Medium
            };
            if let Some((end, figures)) = &column.end {
                // No scroll bar floats over a head, so the last column's end
                // words stand on the table's edge inset, where the rows'
                // controls end.
                let right = if index + 1 == self.columns.len() {
                    cell.right() - super::TABLE_EDGE_INSET
                } else {
                    span.max
                };
                let font = if *figures {
                    theme::mono(tokens::FS_0, FontWeight::Regular)
                } else {
                    theme::sans(tokens::FS_0, FontWeight::Regular)
                };
                let painted = paint_words(
                    ui,
                    cell,
                    clip,
                    egui::Rangef::new(span.min, right),
                    Words {
                        text: end,
                        font,
                        align: Align::Right,
                        color: t.color.text_dim,
                        problem: None,
                        slot: 0.0,
                    },
                );
                if let Some(painted) = painted {
                    span.max = (painted.landed.left() - CELL_PAD).max(span.min);
                }
            }
            let words = Words {
                text: &column.head,
                font: theme::sans(tokens::FS_0, weight),
                align: column.head_edge(),
                color: t.color.text_dim,
                problem: None,
                slot: 0.0,
            };
            // A head with a line under its words, and every head beside it,
            // keeps its words on the first line.
            let line = if self.columns.iter().any(|column| column.under.is_some()) {
                let height = super::head_line_height(ui);
                let center = cell.center().y;
                if let Some(under) = &column.under {
                    let _ = paint_words(
                        ui,
                        Rect::from_x_y_ranges(cell.x_range(), center..=center + height),
                        clip,
                        span,
                        Words {
                            text: under,
                            font: theme::sans(tokens::FS_0, FontWeight::Regular),
                            align: column.head_edge(),
                            color: t.color.text_dim,
                            problem: None,
                            slot: 0.0,
                        },
                    );
                }
                Some(Rect::from_x_y_ranges(
                    cell.x_range(),
                    center - height..=center,
                ))
            } else {
                None
            };
            let wraps = self.two_line_heads && line.is_none();
            let first = line.unwrap_or(cell);
            // A note follows the words on their line, muted.
            let painted = match &column.note {
                Some(note) => paint_runs(
                    ui,
                    first,
                    clip,
                    span,
                    words,
                    &[
                        TextRun::Value(column.head.clone()),
                        TextRun::Muted(format!("{}{note}", super::HEAD_NOTE_GAP)),
                    ],
                    t.color.text_faint,
                ),
                None if wraps => paint_wrapped(ui, cell, clip, span, words),
                None => paint_words(ui, first, clip, span, words),
            };
            let landed = painted.map(|painted| painted.landed);
            // A head cut short names itself in full where the reader points,
            // over what its column says of itself.
            let cut = painted.is_some_and(|painted| painted.elided);
            let tip = match (cut, &column.tooltip) {
                (true, Some(tooltip)) => Some(format!("{}\n{tooltip}", column.head)),
                (true, None) => Some(column.head.clone()),
                (false, tooltip) => tooltip.clone(),
            };
            if let Some(tip) = tip {
                let head = pointed.unwrap_or_else(|| {
                    ui.interact(
                        cell.intersect(clip),
                        ui.id().with((self.id, "head", index)),
                        Sense::hover(),
                    )
                });
                let _ = head.on_hover_text(tip);
            }
            if let Some(direction) = direction {
                let centre_x = match (column.head_edge(), landed) {
                    (Align::Left, Some(words)) => {
                        words.right() + SORT_MARK_ROOM - SORT_MARK_W * 0.5
                    }
                    (Align::Right, Some(words)) => {
                        words.left() - SORT_MARK_ROOM + SORT_MARK_W * 0.5
                    }
                    (Align::Left, None) => span.min + SORT_MARK_W * 0.5,
                    (Align::Right, None) => span.max - SORT_MARK_W * 0.5,
                };
                paint_sort_mark(
                    &ui.painter().with_clip_rect(clip),
                    pos2(centre_x, first.center().y),
                    direction,
                    t.color.text_dim,
                );
            }
            if index > 0 && self.head_rules {
                ui.painter().with_clip_rect(clip).vline(
                    cell.left(),
                    cell.y_range(),
                    egui::Stroke::new(1.0, t.color.border),
                );
            }
            // Every edge but the table's own can be dragged, where it shows:
            // the last column's too, where room stands after it.
            let inner = index + 1 < self.columns.len() || geometry.trailing_room() > 0.5;
            if sortable && inner && clip.x_range().contains(cell.right()) {
                edges.push((index, cell));
            }
        }
        // The edges after the heads, so a press on an edge drags it while a
        // click there still sorts: an edge senses dragging alone, and takes
        // no keyboard stop.
        let mut resize = None;
        for (index, cell) in edges {
            let grip = Rect::from_x_y_ranges(
                cell.right() - EDGE_GRIP * 0.5..=cell.right() + EDGE_GRIP * 0.5,
                cell.y_range(),
            )
            .intersect(ui.clip_rect());
            #[cfg(any(test, feature = "test-support"))]
            crate::probe::probe(ui, &format!("table.edge.{}", self.page_column(index)), grip);
            let edge = ui.interact(grip, ui.id().with((self.id, "edge", index)), Sense::DRAG);
            if edge.hovered() || edge.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
                ui.painter().vline(
                    cell.right(),
                    cell.y_range(),
                    egui::Stroke::new(1.0, t.color.border_strong),
                );
            }
            let delta = edge.drag_delta().x;
            if edge.dragged() && delta != 0.0 {
                resize = Some((index, geometry.width(index) + delta));
            }
        }
        // The head is ruled above as well as below. The rule above stands on
        // the pixel row over the head, where a bar or a band that closes on
        // a rule draws its own, so the two are one line, not two side by side.
        ui.painter().hline(
            rect.x_range(),
            block.top() - 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );
        HeadAnswer {
            menu,
            edited,
            sort: clicked,
            resize,
            check_all,
        }
    }

    /// Paint a check column's head box where its rows' boxes stand, on the
    /// column's edge, and move `span` past it. Returns whether it was
    /// pressed. It is a target of its own, so the rest of the head still
    /// sorts.
    fn head_box(
        &self,
        ui: &Ui,
        (index, column): (usize, &super::Column),
        state: crate::widgets::CheckState,
        cell: Rect,
        clip: Rect,
        span: &mut egui::Rangef,
    ) -> bool {
        use crate::widgets::CHECK_BOX_SIDE as SIDE;
        let left = match column.align {
            Align::Left => span.min,
            Align::Right => (span.max - SIDE).max(span.min),
        };
        let target =
            Rect::from_x_y_ranges(left - 2.0..=left + SIDE + 2.0, cell.y_range()).intersect(clip);
        let pressed = ui.interact(
            target,
            ui.id().with((self.id, "head-box", index)),
            Sense::click(),
        );
        pressed.widget_info(|| {
            let mut info = egui::WidgetInfo::labeled(
                egui::WidgetType::Checkbox,
                ui.is_enabled(),
                format!("Every row: {}", column.head),
            );
            info.selected = match state {
                crate::widgets::CheckState::On => Some(true),
                crate::widgets::CheckState::Off => Some(false),
                crate::widgets::CheckState::Mixed => None,
            };
            info
        });
        #[cfg(any(test, feature = "test-support"))]
        crate::probe::probe(
            ui,
            &format!("table.head-box.{}", self.page_column(index)),
            target,
        );
        crate::widgets::paint_check_box(
            &ui.painter().with_clip_rect(clip),
            Rect::from_center_size(
                pos2(left + SIDE * 0.5, cell.center().y),
                egui::Vec2::splat(SIDE),
            ),
            state,
            ui.is_enabled(),
            pressed.hovered(),
        );
        if theme::focus_is_visible(ui.ctx(), &pressed) {
            theme::paint_focus_ring(ui, &pressed, target);
        }
        match column.align {
            Align::Left => span.min = (span.min + CHECK_HEAD_ROOM).min(span.max),
            Align::Right => span.max = (span.max - CHECK_HEAD_ROOM).max(span.min),
        }
        pressed.clicked()
    }

    /// Paint one band row: each span's label once, centred over the part of
    /// its run in view, between hairlines at the run's edges.
    fn band(
        &self,
        ui: &mut Ui,
        band: usize,
        spans: &[super::Span],
        view: View,
        geometry: &Columns,
        y: std::ops::RangeInclusive<f32>,
    ) {
        let t = Tokens::get(ui.ctx());
        let row = Rect::from_x_y_ranges(view.left..=view.left + view.width, y);
        #[cfg(any(test, feature = "test-support"))]
        crate::probe::probe(ui, "table.band", row);
        if !ui.is_rect_visible(row) {
            return;
        }
        ui.painter().rect_filled(row, 0.0, t.color.bg_panel_2);
        let (_, scrolled) = view.regions(geometry, row.y_range());
        let clip = scrolled.intersect(ui.clip_rect());
        let painter = ui.painter().with_clip_rect(clip);
        let stroke = egui::Stroke::new(1.0, t.color.border);
        let font = theme::sans(tokens::FS_0, FontWeight::Medium);
        for (index, span) in spans.iter().enumerate() {
            if span.label.trim().is_empty() {
                continue;
            }
            let Some(place) = geometry.span_at(span, view.offset, view.width) else {
                continue;
            };
            let extent = Rect::from_x_y_ranges(
                view.left + place.left..=view.left + place.right,
                row.y_range(),
            );
            #[cfg(any(test, feature = "test-support"))]
            crate::probe::probe(ui, &format!("table.span.{band}"), extent);
            painter.vline(extent.left(), extent.y_range(), stroke);
            painter.vline(extent.right(), extent.y_range(), stroke);
            painter.hline(extent.x_range(), extent.bottom() - 0.5, stroke);
            let shown = view.left + place.shown.start..view.left + place.shown.end;
            let room = (shown.end - shown.start - 2.0 * CELL_PAD).max(0.0);
            let elided = painter
                .layout_no_wrap(span.label.clone(), font.clone(), t.color.text_dim)
                .size()
                .x
                > room;
            let words = elide_text(ui, &span.label, &font, room);
            let galley = painter.layout_no_wrap(words, font.clone(), t.color.text_dim);
            let centre = (shown.start + shown.end) * 0.5;
            let landed = Rect::from_min_size(
                pos2(
                    centre - galley.size().x * 0.5,
                    row.center().y - galley.size().y * 0.5,
                ),
                galley.size(),
            );
            let label = ui.interact(
                extent.intersect(clip),
                ui.id().with((self.id, "span", band, index)),
                Sense::hover(),
            );
            label.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &span.label)
            });
            if elided {
                let _ = label.on_hover_text(&span.label);
            }
            #[cfg(any(test, feature = "test-support"))]
            crate::probe::probe(ui, &format!("table.span.{band}.label"), landed);
            painter.galley(landed.min, galley, t.color.text_dim);
        }
    }
}

/// A small triangle: up for a column running ascending, down for
/// descending.
fn paint_sort_mark(
    painter: &egui::Painter,
    centre: egui::Pos2,
    direction: SortDirection,
    color: egui::Color32,
) {
    let half = SORT_MARK_W * 0.5;
    let rise = 2.0;
    let points = match direction {
        SortDirection::Ascending => vec![
            pos2(centre.x - half, centre.y + rise),
            pos2(centre.x + half, centre.y + rise),
            pos2(centre.x, centre.y - rise),
        ],
        SortDirection::Descending => vec![
            pos2(centre.x - half, centre.y - rise),
            pos2(centre.x + half, centre.y - rise),
            pos2(centre.x, centre.y + rise),
        ],
    };
    painter.add(egui::Shape::convex_polygon(
        points,
        color,
        egui::Stroke::NONE,
    ));
}
