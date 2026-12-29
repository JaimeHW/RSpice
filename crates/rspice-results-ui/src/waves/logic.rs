//! Logic and bus lanes in the waveform stack, drawn from exact event traces.
//!
//! The stack's panes plot interpolated values. Digital nets are not that: a
//! net holds a level from one accepted event instant to the next. These lanes
//! draw that, on the panes' own time axis, from the committed event history
//! rather than from the `D()` columns resampled onto the analog grid.
//!
//! The widget is stateless. Which rows exist, which are selected, each bus's
//! radix and whether it is expanded are the host's to hold (they persist in
//! the visualization document); the widget reports what the reader asked for
//! in [`LaneStackResponse`] and the host applies it.

pub mod convert;
pub mod cursor;
pub mod markers;
pub mod model;
pub mod paint;
pub mod plan;
pub mod real;

pub use cursor::{EdgeStep, EventLane, LaneReadout};
pub use markers::{
    AssertionSpan, HdlMarker, MarkerSeverity, MarkerStripInput, MarkerStripResponse, RunMarkers,
    SourceLine, StopMark, marker_strip_height, markers_height, show_marker_strip,
};
pub use model::{BusLane, BusOrigin, EventLanes, LogicLane, LogicLevel, RealLane};
pub use paint::{LaneLevels, LaneStyle, paint_bus_lane, paint_logic_lane};
pub use plan::{LaneStroke, TimeMapping, plan_lane};
pub use real::real_step_trace;
pub use rspice_results::events::projection::BusRadix;
pub use rspice_results::visualization_document::BusValueName;

use std::borrow::Cow;

use egui::{Color32, Rect, Sense, Ui, pos2, vec2};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};

/// Vertical spacing shared by the viewer's digital strips. Fit never makes a
/// row smaller than the compact hit target. Only digital-only strips grow to fill.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LaneSpacing {
    #[default]
    Fit,
    Compact,
    Comfortable,
    Tall,
}

impl LaneSpacing {
    pub(super) fn scale(self, wanted: f32, cap: f32, digital_only: bool) -> f32 {
        if wanted <= 0.0 || cap <= wanted {
            return 1.0;
        }
        let limit = match self {
            Self::Fit if digital_only => return cap / wanted,
            Self::Fit | Self::Compact => 1.0,
            Self::Comfortable => 1.75,
            Self::Tall => 2.5,
        };
        (cap / wanted).min(limit)
    }
}

/// Height of a logic lane's row, in points.
pub const LOGIC_ROW_HEIGHT: f32 = 18.0;
/// Height of a bus lane's row: a word label needs a little more than a level.
pub const BUS_ROW_HEIGHT: f32 = 20.0;
/// Width of a bus row's expand control in the gutter.
const CHEVRON_WIDTH: f32 = 12.0;
/// Indent of an expanded bus's member rows in the gutter.
const MEMBER_INDENT: f32 = 12.0;
const GUTTER_PAD: f32 = 4.0;

/// The radixes a bus can be read in, in menu order, with their short names.
pub const BUS_RADIXES: [(BusRadix, &str); 6] = [
    (BusRadix::Binary, BusRadix::Binary.short_label()),
    (BusRadix::Octal, BusRadix::Octal.short_label()),
    (BusRadix::Hex, BusRadix::Hex.short_label()),
    (BusRadix::Unsigned, BusRadix::Unsigned.short_label()),
    (BusRadix::Signed, BusRadix::Signed.short_label()),
    (BusRadix::Ascii, BusRadix::Ascii.short_label()),
];

/// One row of the lane stack.
pub enum LaneRow<'a> {
    Logic {
        lane: &'a LogicLane,
        color: Color32,
    },
    Bus {
        lane: &'a BusLane,
        radix: BusRadix,
        /// The names the reader gave the bus's words, ascending by value.
        names: &'a [BusValueName],
        expanded: bool,
        /// The member lanes an expanded bus shows under it, MSB first.
        members: Vec<&'a LogicLane>,
        color: Color32,
    },
}

impl<'a> LaneRow<'a> {
    /// The lane the cursor reads and steps along on this row.
    pub fn event_lane(&self) -> EventLane<'a> {
        match self {
            Self::Logic { lane, .. } => EventLane::Logic(lane),
            Self::Bus {
                lane, radix, names, ..
            } => EventLane::Bus(lane, *radix, names),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Logic { lane, .. } => lane.name(),
            Self::Bus { lane, .. } => lane.name(),
        }
    }

    /// Height of this row with its member rows.
    pub fn height(&self) -> f32 {
        match self {
            Self::Logic { .. } => LOGIC_ROW_HEIGHT,
            Self::Bus {
                expanded, members, ..
            } => {
                let shown = if *expanded { members.len() } else { 0 };
                (shown as f32).mul_add(LOGIC_ROW_HEIGHT, BUS_ROW_HEIGHT)
            }
        }
    }
}

/// Total height of a lane stack.
pub fn stack_height(rows: &[LaneRow<'_>]) -> f32 {
    rows.iter().map(LaneRow::height).sum()
}

/// Everything one frame of the lane stack draws from.
pub struct LaneStackInput<'a> {
    pub rows: &'a [LaneRow<'a>],
    /// The shared time axis' visible range.
    pub x_range: (f64, f64),
    /// The panes' left gutter; lane names and readouts sit in it.
    pub left_margin: f32,
    /// The gutter's name column, at its left; the value column is the rest.
    pub name_width: f32,
    /// The panes' right margin, so lane and pane X agree to the pixel.
    pub right_margin: f32,
    /// Row indices the reader selected. The first is the lane the cursor
    /// steps along.
    pub selected: &'a [usize],
    /// The strip's time cursor A, shared with its panes. Each row's gutter
    /// reads its value here.
    pub cursor: Option<f64>,
    /// The strip's cursor B. The cursor placed last is the one an edge step
    /// moves: B once it is placed, A before.
    pub cursor_b: Option<f64>,
    /// Significant digits a real value is read out to.
    pub significant_digits: usize,
    /// Assertion violations, each shaded on its operand's lane.
    pub violations: &'a [AssertionSpan],
    /// Whether the host can open a lane's HDL declaration and drivers. When
    /// it cannot, those probes are not offered at all.
    pub source_probes: bool,
    /// The rows that are a `digital()` expression's lane. Such a row is
    /// named nowhere else, so its menu removes the expression; it is no net,
    /// so the menu offers no probe of one.
    pub expression_rows: &'a [usize],
    /// A lane's net as the reader is shown it: the drawing's spelling of the
    /// name the result keys it by. The key itself is what every request
    /// carries.
    pub display_name: super::DisplayName<'a>,
}

/// What the reader asked of the lane stack this frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaneStackResponse {
    /// Select a row; `true` adds it to the selection instead.
    pub select: Option<(usize, bool)>,
    /// Primary click on the time axis, including empty space between edges.
    /// The host applies its active tool and the same A/B rule as a value pane.
    pub clicked_time: Option<f64>,
    /// Move the stepping cursor (B once placed, A before) to this exact
    /// event instant: the selected lane's previous or next edge (Left and
    /// Right while the lanes have focus).
    pub cursor_to: Option<f64>,
    /// Expand or collapse a bus row.
    pub toggle_expanded: Option<usize>,
    /// Read a bus row in another radix.
    pub set_radix: Option<(usize, BusRadix)>,
    /// Replace the names of a bus row's words, ascending by value; empty
    /// names none.
    pub set_value_names: Option<(usize, Vec<BusValueName>)>,
    /// Group these logic rows, MSB first, into a user bus.
    pub group: Option<Vec<usize>>,
    /// Ungroup a user bus row.
    pub ungroup: Option<usize>,
    /// Move a row one place down (`true`) or up (`false`).
    pub move_row: Option<(usize, bool)>,
    /// A cross-probe for the host to route.
    pub probe: Option<LaneProbe>,
    /// Draw this row's value as a staircase trace, `analog()`.
    pub analog: Option<usize>,
    /// Remove the expression this row is the lane of.
    pub remove_expression: Option<usize>,
    /// The name column's new width, while the reader drags its edge.
    pub resize_name: Option<f32>,
    /// Change the vertical spacing across the viewer.
    pub spacing: Option<LaneSpacing>,
}

/// The time mapping of a lane stack occupying `rect`.
pub fn lane_mapping(rect: Rect, input: &LaneStackInput<'_>) -> TimeMapping {
    TimeMapping {
        t0: input.x_range.0,
        t1: input.x_range.1,
        left: rect.left() + input.left_margin,
        right: rect.right() - input.right_margin,
    }
}

/// The row under screen Y `y`, and which member of an expanded bus, if the
/// pointer is on one of its member rows.
fn row_at(rows: &[LaneRow<'_>], top: f32, y: f32) -> Option<(usize, Option<usize>)> {
    let mut row_top = top;
    for (index, row) in rows.iter().enumerate() {
        let height = row.height();
        if y >= row_top && y < row_top + height {
            let main = match row {
                LaneRow::Logic { .. } => LOGIC_ROW_HEIGHT,
                LaneRow::Bus { .. } => BUS_ROW_HEIGHT,
            };
            let member =
                (y >= row_top + main).then(|| ((y - row_top - main) / LOGIC_ROW_HEIGHT) as usize);
            return Some((index, member));
        }
        row_top += height;
    }
    None
}

/// A cross-probe the reader asked for from a lane. The host routes it: to
/// the HDL source, to the driving processes, or to the schematic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneProbe {
    /// Open the HDL declaration of the lane's net.
    GoToDeclaration { signal: String },
    /// List the processes that drive the lane's net, each with its
    /// `file:line`. Per-event attribution is not recorded, so at a transition
    /// this is the same static driver set.
    GoToDrivers { signal: String },
    /// Select and highlight the lane's net on the schematic.
    SelectNet { signal: String },
}

/// The digital quantity a lane draws, `D(net)`, as the result names it: a
/// bus by its name without its range, a member row by its member net.
pub fn lane_signal(row: &LaneRow<'_>, member: Option<usize>) -> Option<String> {
    let net = match (row, member) {
        (LaneRow::Logic { lane, .. }, _) => lane.name(),
        (LaneRow::Bus { members, .. }, Some(member)) => members.get(member)?.name(),
        (LaneRow::Bus { lane, .. }, None) => {
            rspice_results::engine_evidence::split_bus_notation(lane.name()).0
        }
    };
    Some(format!("D({net})"))
}

/// The expand control of a bus row: a small triangle painted as a vector,
/// pointing right when collapsed and down when expanded.
fn paint_chevron(ui: &Ui, centre: egui::Pos2, expanded: bool, color: Color32) {
    let r = 3.0;
    let points = if expanded {
        vec![
            pos2(centre.x - r, centre.y - r * 0.6),
            pos2(centre.x + r, centre.y - r * 0.6),
            pos2(centre.x, centre.y + r * 0.8),
        ]
    } else {
        vec![
            pos2(centre.x - r * 0.6, centre.y - r),
            pos2(centre.x + r * 0.8, centre.y),
            pos2(centre.x - r * 0.6, centre.y + r),
        ]
    };
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        color,
        egui::Stroke::NONE,
    ));
}

/// Where a lane row's gutter columns sit: the name column from the row's
/// left edge, the value column after it, up to the time axis.
#[derive(Clone, Copy)]
struct GutterColumns {
    name_right: f32,
    value_left: f32,
    value_right: f32,
}

impl GutterColumns {
    fn of(rect: Rect, input: &LaneStackInput<'_>) -> Self {
        let name_right = rect.left() + input.name_width.min(input.left_margin);
        Self {
            name_right,
            value_left: name_right,
            value_right: rect.left() + input.left_margin,
        }
    }
}

/// Paint one row's gutter: its name in the name column from `name_left`,
/// elided in the middle only when it does not fit, and its value at the
/// cursor right-aligned in the value column. Returns the name's cell when
/// the name was elided, so a hover can state it whole.
fn paint_gutter(
    ui: &Ui,
    row: Rect,
    name_left: f32,
    columns: GutterColumns,
    name: &str,
    readout: Option<&str>,
    tokens: &Tokens,
) -> Option<Rect> {
    let font = theme::mono(
        if row.height() >= 26.0 {
            tokens::FS_1
        } else {
            tokens::FS_MICRO
        },
        FontWeight::Regular,
    );
    let painter = ui.painter();
    if let Some(readout) = readout {
        let width = (columns.value_right - columns.value_left - 2.0 * GUTTER_PAD).max(0.0);
        let value = rspice_ui_kit::panels::elide_middle(ui, readout, &font, width);
        let galley = painter.layout_no_wrap(value, font.clone(), tokens.color.canvas_text);
        let origin = pos2(
            columns.value_right - GUTTER_PAD - galley.size().x,
            row.center().y - galley.size().y * 0.5,
        );
        painter.galley(origin, galley, tokens.color.canvas_text);
    }
    let width = (columns.name_right - GUTTER_PAD - name_left).max(0.0);
    let shown = rspice_ui_kit::panels::elide_middle(ui, name, &font, width);
    let elided = shown != name;
    let galley = painter.layout_no_wrap(shown, font, tokens.color.canvas_text_dim);
    let top = row.center().y - galley.size().y * 0.5;
    painter.galley(pos2(name_left, top), galley, tokens.color.canvas_text_dim);
    elided.then(|| Rect::from_x_y_ranges(name_left..=columns.name_right, row.y_range()))
}

/// The name column's width that shows every row of `specs` whole: each name
/// at the indent its row draws it at, after a bus's chevron, with the pad
/// after it. A bus's members count whether it is open or not, so opening one
/// does not move the time axis.
pub fn name_column_fit(ui: &Ui, specs: &[super::lanes::LaneSpec]) -> f32 {
    use super::lanes::LaneSpec;
    // Reserve the larger row font so switching height cannot truncate a name.
    let font = theme::mono(tokens::FS_1, FontWeight::Regular);
    let width = |name: &str| {
        ui.painter()
            .layout_no_wrap(name.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
    };
    specs
        .iter()
        .flat_map(|spec| match spec {
            LaneSpec::Logic { net, .. } => vec![width(net)],
            LaneSpec::Bus { label, members, .. } => {
                let chevron = if members.is_empty() {
                    0.0
                } else {
                    CHEVRON_WIDTH
                };
                std::iter::once(chevron + width(label))
                    .chain(
                        members
                            .iter()
                            .map(|member| MEMBER_INDENT + width(&member.net)),
                    )
                    .collect()
            }
        })
        .fold(0.0, f32::max)
        + 2.0 * GUTTER_PAD
}

/// The grip on the name column's edge: a strip a few points wide the
/// reader drags to size the column. Returns the column's new width.
pub fn name_column_grip(ui: &Ui, rect: Rect, name_width: f32, id: egui::Id) -> Option<f32> {
    let edge = rect.left() + name_width;
    let grip = Rect::from_x_y_ranges(edge - 3.0..=edge + 3.0, rect.y_range());
    let response = ui.interact(grip, id, Sense::drag());
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
        let tokens = Tokens::get(ui.ctx());
        ui.painter().vline(
            edge,
            rect.y_range(),
            egui::Stroke::new(1.0, tokens.color.canvas_text_faint),
        );
    }
    response
        .dragged()
        .then(|| response.interact_pointer_pos())
        .flatten()
        .map(|pointer| pointer.x - rect.left())
}

/// Draw the lane stack into the next `stack_height(rows)` points of `ui`.
pub fn show_lanes(ui: &mut Ui, input: &LaneStackInput<'_>) -> LaneStackResponse {
    show_spaced_lanes(ui, input, LaneSpacing::Compact, 1.0)
}

/// Draw rows scaled to the height reserved by the strip, including all bus bits.
pub fn show_spaced_lanes(
    ui: &mut Ui,
    input: &LaneStackInput<'_>,
    spacing: LaneSpacing,
    scale: f32,
) -> LaneStackResponse {
    let tokens = Tokens::get(ui.ctx());
    let height = stack_height(input.rows) * scale;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let map = lane_mapping(rect, input);
    let mut output = LaneStackResponse::default();
    if !ui.is_rect_visible(rect) {
        return output;
    }
    let columns = GutterColumns::of(rect, input);
    let mut elided: Vec<(Rect, Cow<'_, str>)> = Vec::new();
    let lane_clip = Rect::from_x_y_ranges(map.left..=map.right, rect.y_range());
    let lane_painter = ui.painter().with_clip_rect(lane_clip);
    let readout = |lane: EventLane<'_>| {
        input
            .cursor
            .and_then(|t| lane.readout_at(t, input.significant_digits))
            .map(|readout| readout.text)
    };

    // Expansion changes the row scale. Reveal the bus once the new geometry
    // is known, without following the header on subsequent wheel scrolls.
    let reveal_id = response.id.with("reveal-bus");
    let reveal = ui.data_mut(|data| data.remove_temp::<usize>(reveal_id));
    let mut top = rect.top();
    for (index, row) in input.rows.iter().enumerate() {
        let row_rect = Rect::from_min_size(
            pos2(rect.left(), top),
            vec2(rect.width(), row.height() * scale),
        );
        if reveal == Some(index) && matches!(row, LaneRow::Bus { expanded: true, .. }) {
            let mut target = row_rect;
            target.set_height(target.height().min(ui.clip_rect().height()));
            ui.scroll_to_rect(target, None);
        }
        // Skip planning traces outside the vertical viewport, including their readouts.
        if !ui.is_rect_visible(row_rect) {
            top = row_rect.bottom();
            continue;
        }
        if input.selected.contains(&index) {
            ui.painter()
                .rect_filled(row_rect, 0.0, tokens.color.accent_dim);
        }
        let signal = lane_signal(row, None);
        // A deck names a net without regard to case, so the check's operand
        // does too.
        for span in input.violations.iter().filter(|span| {
            span.operand.eq_ignore_ascii_case(row.name())
                || signal
                    .as_deref()
                    .is_some_and(|signal| signal.eq_ignore_ascii_case(&span.operand))
        }) {
            markers::paint_violation_span(&lane_painter, row_rect, span, &map, &tokens);
        }
        match row {
            LaneRow::Logic { lane, color } => {
                let lane_rect = Rect::from_x_y_ranges(map.left..=map.right, row_rect.y_range());
                let shown = (input.display_name)(lane.name());
                elided.extend(
                    paint_gutter(
                        ui,
                        row_rect,
                        row_rect.left() + GUTTER_PAD,
                        columns,
                        &shown,
                        readout(EventLane::Logic(lane)).as_deref(),
                        &tokens,
                    )
                    .map(|cell| (cell, shown.clone())),
                );
                paint_logic_lane(
                    &lane_painter,
                    lane_rect,
                    lane,
                    &map,
                    &LaneStyle::new(&tokens, *color),
                );
            }
            LaneRow::Bus {
                lane,
                radix,
                names,
                expanded,
                members,
                color,
            } => {
                let main = Rect::from_min_size(
                    row_rect.min,
                    vec2(row_rect.width(), BUS_ROW_HEIGHT * scale),
                );
                if !members.is_empty() {
                    paint_chevron(
                        ui,
                        pos2(main.left() + GUTTER_PAD + 3.0, main.center().y),
                        *expanded,
                        tokens.color.canvas_text_dim,
                    );
                }
                let shown = (input.display_name)(lane.name());
                elided.extend(
                    paint_gutter(
                        ui,
                        main,
                        // Only a bus with member lanes to show has the control.
                        main.left()
                            + GUTTER_PAD
                            + if members.is_empty() {
                                0.0
                            } else {
                                CHEVRON_WIDTH
                            },
                        columns,
                        &shown,
                        readout(EventLane::Bus(lane, *radix, names)).as_deref(),
                        &tokens,
                    )
                    .map(|cell| (cell, shown.clone())),
                );
                let mut style = LaneStyle::new(&tokens, *color);
                if main.height() >= 26.0 {
                    style.font.size = tokens::FS_1;
                }
                let lane_rect = Rect::from_x_y_ranges(map.left..=map.right, main.y_range());
                paint_bus_lane(
                    &lane_painter,
                    lane_rect,
                    lane,
                    (*radix, names),
                    &map,
                    &style,
                );
                if *expanded {
                    let mut member_top = main.bottom();
                    for member in members {
                        let member_rect = Rect::from_x_y_ranges(
                            rect.x_range(),
                            member_top..=member_top + LOGIC_ROW_HEIGHT * scale,
                        );
                        member_top = member_rect.bottom();
                        if !ui.is_rect_visible(member_rect) {
                            continue;
                        }
                        let shown = (input.display_name)(member.name());
                        elided.extend(
                            paint_gutter(
                                ui,
                                member_rect,
                                member_rect.left() + GUTTER_PAD + MEMBER_INDENT,
                                columns,
                                &shown,
                                readout(EventLane::Logic(member)).as_deref(),
                                &tokens,
                            )
                            .map(|cell| (cell, shown.clone())),
                        );
                        let member_lane =
                            Rect::from_x_y_ranges(map.left..=map.right, member_rect.y_range());
                        paint_logic_lane(&lane_painter, member_lane, member, &map, &style);
                    }
                }
            }
        }
        top = row_rect.bottom();
    }
    // The cursors run through the lanes in the colours the panes draw them.
    for (cursor, color) in [
        (input.cursor, tokens.color.canvas_cursor_a),
        (input.cursor_b, tokens.color.canvas_cursor_b),
    ] {
        if let Some(t) = cursor
            && (input.x_range.0..=input.x_range.1).contains(&t)
        {
            lane_painter.vline(map.x(t), rect.y_range(), egui::Stroke::new(1.0, color));
        }
    }

    if input.cursor.is_some() {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            let mut values = Vec::new();
            for row in input.rows {
                if let LaneRow::Bus { lane, .. } = row
                    && lane.enum_name_chars() != 0
                    && let Some(value) = readout(row.event_lane())
                {
                    values.push(format!("{} {}", (input.display_name)(lane.name()), value));
                }
            }
            if !values.is_empty() {
                node.set_description(values.join(", "));
            }
        });
    }

    output.resize_name = name_column_grip(
        ui,
        rect,
        columns.name_right - rect.left(),
        response.id.with("grip"),
    );
    if let Some(pointer) = response.hover_pos()
        && let Some((_, name)) = elided.iter().find(|(cell, _)| cell.contains(pointer))
    {
        response.clone().on_hover_text_at_pointer(name.as_ref());
    }
    let pointer_row = response
        .interact_pointer_pos()
        .or_else(|| response.hover_pos())
        .and_then(|pointer| {
            row_at(input.rows, 0.0, (pointer.y - rect.top()) / scale).map(|row| (pointer, row))
        });
    if response.clicked()
        && let Some((pointer, (index, member))) = pointer_row
    {
        let on_chevron = pointer.x < rect.left() + GUTTER_PAD + CHEVRON_WIDTH;
        if member.is_none()
            && on_chevron
            && matches!(&input.rows[index], LaneRow::Bus { members, .. } if !members.is_empty())
        {
            if matches!(
                input.rows[index],
                LaneRow::Bus {
                    expanded: false,
                    ..
                }
            ) {
                ui.data_mut(|data| data.insert_temp(reveal_id, index));
            }
            output.toggle_expanded = Some(index);
        } else {
            let extend = ui.input(|i| i.modifiers.command || i.modifiers.shift);
            output.select = Some((index, extend));
            // Selecting a lane highlights its net, as selecting an analog
            // trace does.
            if !extend {
                output.probe = lane_signal(&input.rows[index], member)
                    .map(|signal| LaneProbe::SelectNet { signal });
                if lane_clip.contains(pointer)
                    && map.right > map.left
                    && map.t1 > map.t0
                    && !(input.source_probes && response.double_clicked())
                {
                    let time = map.t(pointer.x);
                    output.clicked_time = time.is_finite().then_some(time);
                }
            }
        }
        // Focus is what routes Left and Right here; a pointer press takes it
        // without showing a ring.
        response.request_focus();
    }
    // A double click on a lane, at a transition or between them, asks who
    // drives it.
    if response.double_clicked()
        && input.source_probes
        && let Some((pointer, (index, member))) = pointer_row
        && pointer.x >= map.left
    {
        output.probe =
            lane_signal(&input.rows[index], member).map(|signal| LaneProbe::GoToDrivers { signal });
    }
    if response.has_focus() {
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let step = ui.input(|i| {
            if i.key_pressed(egui::Key::ArrowLeft) {
                Some(EdgeStep::Previous)
            } else if i.key_pressed(egui::Key::ArrowRight) {
                Some(EdgeStep::Next)
            } else {
                None
            }
        });
        if let Some(step) = step
            && let Some(lane) = input
                .selected
                .first()
                .and_then(|index| input.rows.get(*index))
                .map(LaneRow::event_lane)
        {
            let from = input.cursor_b.or(input.cursor).unwrap_or(match step {
                EdgeStep::Previous => input.x_range.1,
                EdgeStep::Next => input.x_range.0,
            });
            output.cursor_to = lane.step_from(from, step);
        }
    }
    if let (Some(t), Some((_, (index, None)))) = (input.cursor, pointer_row)
        && let Some(fallback) = input
            .rows
            .get(index)
            .and_then(|row| row.event_lane().readout_at(t, input.significant_digits))
            .and_then(|readout| readout.fallback)
    {
        response.clone().on_hover_text(fallback);
    }
    let menu_row = response.id.with("menu-row");
    if response.secondary_clicked()
        && let Some((_, row)) = pointer_row
    {
        ui.ctx().data_mut(|data| data.insert_temp(menu_row, row));
    }
    rspice_ui_kit::widgets::context_menu_popup(&response).show(|ui| {
        let Some((index, member)) = ui
            .ctx()
            .data(|data| data.get_temp::<(usize, Option<usize>)>(menu_row))
        else {
            ui.close();
            return;
        };
        lane_menu(ui, input, index, member, &mut output);
        ui.separator();
        rspice_ui_kit::widgets::menu_button(ui, "Row height", |ui| {
            for (choice, label) in [
                (LaneSpacing::Fit, "Fit digital traces"),
                (LaneSpacing::Compact, "Compact"),
                (LaneSpacing::Comfortable, "Comfortable"),
                (LaneSpacing::Tall, "Tall"),
            ] {
                if ui.selectable_label(spacing == choice, label).clicked() {
                    output.spacing = Some(choice);
                    ui.close();
                }
            }
        });
    });
    output
}

/// A word of `width` bits, given as its unsigned value, spelled in `radix`.
pub fn spell_value(value: u64, width: usize, radix: BusRadix) -> String {
    let codes: Vec<Option<u8>> = (0..width)
        .rev()
        .map(|bit| Some(u8::from(bit < 64 && (value >> bit) & 1 == 1)))
        .collect();
    let radix = if radix == BusRadix::Ascii {
        BusRadix::Hex
    } else {
        radix
    };
    rspice_results::events::projection::bus_word(&codes, radix)
        .text()
        .to_owned()
}

/// The unsigned value of a word the reader typed for a bus of `width` bits:
/// `0x`, `0o` or `0b` digits, a binary word as wide as the bus when it reads
/// in binary, a negative number in two's complement when it reads signed,
/// and decimal otherwise. `None` when it is no word of that width.
pub fn parse_word(text: &str, width: usize, radix: BusRadix) -> Option<u64> {
    let text = text.trim().replace('_', "");
    let lower = text.to_ascii_lowercase();
    let value = if let Some(digits) = lower.strip_prefix("0x") {
        u64::from_str_radix(digits, 16).ok()?
    } else if let Some(digits) = lower.strip_prefix("0o") {
        u64::from_str_radix(digits, 8).ok()?
    } else if let Some(digits) = lower.strip_prefix("0b") {
        u64::from_str_radix(digits, 2).ok()?
    } else if radix == BusRadix::Binary
        && text.len() == width
        && text.chars().all(|c| c == '0' || c == '1')
    {
        u64::from_str_radix(&text, 2).ok()?
    } else if let Some(magnitude) = text.strip_prefix('-') {
        let magnitude: u64 = magnitude.parse().ok()?;
        if radix != BusRadix::Signed || width == 0 || width > 64 {
            return None;
        }
        if magnitude > 1_u64 << (width - 1) {
            return None;
        }
        let modulus = if width == 64 { 0 } else { 1_u64 << width };
        modulus.wrapping_sub(magnitude)
    } else {
        text.parse().ok()?
    };
    (width >= 64 || value >> width == 0).then_some(value)
}

/// The value-name editor of a bus row: the names it has, each with a remove
/// control, and a value and a name to add, the value starting as the word at
/// the cursor.
fn value_names_menu(
    ui: &mut Ui,
    lane: &BusLane,
    radix: BusRadix,
    names: &[BusValueName],
    cursor: Option<f64>,
    index: usize,
    output: &mut LaneStackResponse,
) {
    let width = lane.members().len();
    if width > 64 {
        ui.label("Wider than 64 bits: no word to name");
        return;
    }
    let mut remove = None;
    egui::Grid::new(ui.id().with("value-names"))
        .num_columns(3)
        .spacing([8.0, 2.0])
        .show(ui, |ui| {
            for (row, name) in names.iter().enumerate() {
                ui.monospace(spell_value(name.value, width, radix));
                ui.label(&name.name);
                if ui.small_button("Remove").clicked() {
                    remove = Some(row);
                }
                ui.end_row();
            }
        });
    if let Some(row) = remove {
        let mut kept = names.to_vec();
        kept.remove(row);
        output.set_value_names = Some((index, kept));
        ui.close();
        return;
    }
    if !names.is_empty() {
        ui.separator();
    }
    let id = ui.id().with(("value-name-draft", lane.name()));
    let (mut value, mut name) = ui
        .data(|data| data.get_temp::<(String, String)>(id))
        .unwrap_or_else(|| {
            let at_cursor = cursor
                .and_then(|t| lane.value_at(t))
                .map(|value| spell_value(value, width, radix))
                .unwrap_or_default();
            (at_cursor, String::new())
        });
    let parsed = parse_word(&value, width, radix);
    let mut add = false;
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut value)
                .desired_width(72.0)
                .hint_text("Value"),
        );
        let named = ui.add(
            egui::TextEdit::singleline(&mut name)
                .desired_width(96.0)
                .hint_text("Name"),
        );
        let ready = parsed.is_some() && !name.trim().is_empty();
        add = ui.add_enabled(ready, egui::Button::new("Add")).clicked()
            || (ready
                && named.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter)));
    });
    if parsed.is_none() && !value.trim().is_empty() {
        ui.label(format!("Not a {width}-bit word"));
    }
    if add && let Some(value) = parsed {
        let mut updated: Vec<BusValueName> = names
            .iter()
            .filter(|held| held.value != value)
            .cloned()
            .collect();
        updated.push(BusValueName {
            value,
            name: name.trim().to_owned(),
        });
        updated.sort_by_key(|held| held.value);
        output.set_value_names = Some((index, updated));
        ui.data_mut(|data| data.remove::<(String, String)>(id));
        ui.close();
    } else {
        ui.data_mut(|data| data.insert_temp(id, (value, name)));
    }
}

/// The row menu: the lane's cross-probes, a bus's radix and grouping,
/// grouping a logic selection, and an expression's lane's Remove.
fn lane_menu(
    ui: &mut Ui,
    input: &LaneStackInput<'_>,
    index: usize,
    member: Option<usize>,
    output: &mut LaneStackResponse,
) {
    let Some(row) = input.rows.get(index) else {
        ui.close();
        return;
    };
    let expression = input.expression_rows.contains(&index);
    if let Some(signal) = lane_signal(row, member).filter(|_| !expression) {
        let source = [
            (
                "Go to declaration",
                LaneProbe::GoToDeclaration {
                    signal: signal.clone(),
                },
            ),
            (
                "Go to drivers",
                LaneProbe::GoToDrivers {
                    signal: signal.clone(),
                },
            ),
        ];
        let probes = source
            .into_iter()
            .filter(|_| input.source_probes)
            .chain([("Select net", LaneProbe::SelectNet { signal })]);
        for (label, probe) in probes {
            if ui.button(label).clicked() {
                output.probe = Some(probe);
                ui.close();
            }
        }
        if member.is_none() {
            ui.separator();
        }
    }
    if member.is_some() {
        return;
    }
    if ui
        .button("Analog")
        .on_hover_text("Draw the lane's value as a staircase trace, analog()")
        .clicked()
    {
        output.analog = Some(index);
        ui.close();
    }
    ui.separator();
    if let LaneRow::Bus {
        lane, radix, names, ..
    } = row
    {
        for (candidate, label) in BUS_RADIXES {
            if ui.radio(*radix == candidate, label).clicked() {
                output.set_radix = Some((index, candidate));
                ui.close();
            }
        }
        ui.separator();
        rspice_ui_kit::widgets::menu_button(ui, "Value names", |ui| {
            value_names_menu(ui, lane, *radix, names, input.cursor, index, output);
        });
        if lane.origin() == BusOrigin::User {
            ui.separator();
            if ui.button("Ungroup").clicked() {
                output.ungroup = Some(index);
                ui.close();
            }
        }
    }
    let logic: Vec<usize> = input
        .selected
        .iter()
        .copied()
        .filter(|selected| matches!(input.rows.get(*selected), Some(LaneRow::Logic { .. })))
        .collect();
    let groups = logic.len() >= 2 && logic.contains(&index);
    if groups {
        let mut ordered = logic;
        ordered.sort_unstable();
        if ui.button("Group as bus").clicked() {
            output.group = Some(ordered);
            ui.close();
        }
    }
    // The probes end in a separator; a bus's radixes or a grouping take one
    // of their own before the moves.
    if groups || matches!(row, LaneRow::Bus { .. }) {
        ui.separator();
    }
    let last = input.rows.len().saturating_sub(1);
    for (label, down, enabled) in [
        ("Move up", false, index > 0),
        ("Move down", true, index < last),
    ] {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            output.move_row = Some((index, down));
            ui.close();
        }
    }
    if expression {
        ui.separator();
        if ui.button("Remove trace").clicked() {
            output.remove_expression = Some(index);
            ui.close();
        }
    }
}

#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests;
