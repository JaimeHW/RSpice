//! The box on the plot that reads the A and B cursors.
//!
//! Its head is the trace it reads, in the trace's colour, with a button that
//! closes the box; its lines are what the trace reads at A and at B, then
//! how far apart they stand and how much the trace changes between them. It
//! stands on the pane the reader works in, one box for a document, in the
//! quarter of the plot with the least drawn, clear of the cursor just
//! placed, until the reader drags it by its head to a place of their own.
//! Closing it leaves the cursors, and the plot's menu shows it again.
//!
//! What it reads is kept until a cursor, the trace or how a value is printed
//! changes, so a frame that changes none of them reads no sample.

use egui::{Align2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use rspice_results::result_presentation::WavePanePresentationKey;
use rspice_ui_kit::icons::Icon;
use rspice_ui_kit::panels::elide_text;
use rspice_ui_kit::plot::{CursorId, PlotResponse, XScale};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets::IconButton;
use rspice_vocabulary::product::ResultDocumentId;
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

use super::cursor_values::{x_delta, x_reciprocal};
use super::pane::ResolvedExpr;
use super::readout::{READOUT_ABSENT, ReadingLayout, branch_tag, trace_table_rows};
use super::stack::{StackHost, StripSurface};
use super::{
    ReadoutPolicy, StripModel, StripTrace, UnitPane, anchor_key, cursor_interpolation, trace_key,
};
use crate::session::ResultViewerState;

/// The least room the box keeps to the plot's edges.
const EDGE: f32 = 8.0;
/// Its inner margins.
const PAD: Vec2 = Vec2::new(8.0, 5.0);
/// The pitch of its lines, the hover readout's own.
const LINE_HEIGHT: f32 = 16.0;
/// Its head's height, and the side of the button that closes it.
const HEAD_HEIGHT: f32 = 20.0;
const CLOSE_SIDE: f32 = 18.0;
/// The gap between its columns.
const COLUMN_GAP: f32 = 12.0;
/// The widest a trace's name makes it; a longer one is cut, and read whole
/// by resting the pointer on it.
const NAME_MOST: f32 = 200.0;
/// How near its side a cursor's line may stand.
const CLEAR_OF_CURSOR: f32 = 4.0;

/// Where one document keeps the box, and whether the reader closed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CursorBoxPlace {
    /// The document; none for the view the browser shows.
    pub document: Option<ResultDocumentId>,
    /// Where the reader dragged it to, as shares of the room the plot leaves
    /// it across and down; `None` while it finds a quarter of its own.
    pub at: Option<[f32; 2]>,
    pub closed: bool,
}

/// The box's state: what each document keeps of it, and what it last read
/// and drew.
#[derive(Debug, Clone, Default)]
pub struct CursorBox {
    places: Vec<CursorBoxPlace>,
    reading: Option<Reading>,
    /// The quarter it chose, and the pane it chose it on.
    corner: Option<(WavePanePresentationKey, Corner)>,
    /// How far from its corner the reader took hold of it.
    grabbed: Option<Vec2>,
    /// Whether it was drawn since the bar last asked.
    drawn: bool,
}

impl CursorBox {
    fn place(&self, document: Option<ResultDocumentId>) -> CursorBoxPlace {
        self.places
            .iter()
            .find(|place| place.document == document)
            .copied()
            .unwrap_or(CursorBoxPlace {
                document,
                ..CursorBoxPlace::default()
            })
    }

    fn keep(&mut self, place: CursorBoxPlace) {
        self.places.retain(|held| held.document != place.document);
        if place.at.is_some() || place.closed {
            self.places.push(place);
        }
    }

    /// Whether `document` shows the box while a cursor stands.
    #[must_use]
    pub fn is_open(&self, document: Option<ResultDocumentId>) -> bool {
        !self.place(document).closed
    }

    /// Show `document`'s box, or put it away.
    pub fn set_open(&mut self, document: Option<ResultDocumentId>, open: bool) {
        let place = self.place(document);
        self.keep(CursorBoxPlace {
            closed: !open,
            ..place
        });
    }

    /// Whether the box was drawn since this was last asked: the bar states
    /// the cursors itself only while the box does not.
    pub fn take_drawn(&mut self) -> bool {
        std::mem::take(&mut self.drawn)
    }

    /// What each document keeps, for the window that shows them to save.
    #[must_use]
    pub fn places(&self) -> &[CursorBoxPlace] {
        &self.places
    }

    /// Take up what a window saved.
    pub fn set_places(&mut self, places: Vec<CursorBoxPlace>) {
        if self.places != places {
            self.places = places;
            self.corner = None;
            self.grabbed = None;
        }
    }
}

/// A quarter of the plot, named by the corner the box stands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Corner {
    right: bool,
    bottom: bool,
}

impl Corner {
    /// The quarters in the order equal ones are taken in.
    const ALL: [Self; 4] = [
        Self {
            right: true,
            bottom: false,
        },
        Self {
            right: false,
            bottom: false,
        },
        Self {
            right: true,
            bottom: true,
        },
        Self {
            right: false,
            bottom: true,
        },
    ];

    /// The box's place in it, as [`CursorBoxPlace::at`] states one.
    fn shares(self) -> [f32; 2] {
        [
            f32::from(u8::from(self.right)),
            f32::from(u8::from(self.bottom)),
        ]
    }
}

/// What the box read, and of what: a frame that asks the same is answered
/// from here.
#[derive(Debug, Clone, PartialEq)]
struct ReadingOf {
    /// The strip's build and its trace, or the evaluation of an expression.
    revision: u64,
    trace: u64,
    log_x: bool,
    /// A and B, by their bits.
    cursors: [Option<u64>; 2],
    readout: ReadoutPolicy,
    quantity: QuantityPresentationPolicy,
}

#[derive(Debug, Clone)]
struct Reading {
    of: ReadingOf,
    name: String,
    lines: Vec<Line>,
}

/// One line of the box: its word, then what it reads across and up.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    word: String,
    /// The cursor the word names, whose colour it takes.
    cursor: Option<CursorId>,
    x: String,
    y: String,
}

impl Line {
    fn new(word: impl Into<String>, x: impl Into<String>, y: impl Into<String>) -> Self {
        Self {
            word: word.into(),
            cursor: None,
            x: x.into(),
            y: y.into(),
        }
    }
}

/// The curve the box reads.
enum Subject<'a> {
    Trace(&'a StripTrace),
    /// An expression of the pane, when the pane draws no signal.
    Expression(Box<StripTrace>, u64),
}

impl Subject<'_> {
    fn trace(&self) -> &StripTrace {
        match self {
            Self::Trace(trace) => trace,
            Self::Expression(trace, _) => trace,
        }
    }
}

/// Everything a pane tells the box that is not its own state.
pub(crate) struct BoxFrame<'a> {
    pub model: &'a StripModel,
    pub pane: &'a UnitPane<'a>,
    /// Every expression the pane draws.
    pub expressions: &'a [ResolvedExpr],
    /// The strips of the sheet, which say whether another pane has the box.
    pub strips: &'a [StripModel],
    pub plot: &'a PlotResponse,
    pub readout: ReadoutPolicy,
    pub quantity: QuantityPresentationPolicy,
}

/// The document being drawn, by which the box is kept.
pub fn document_drawn(session: &ResultViewerState) -> Option<ResultDocumentId> {
    session
        .persistent_pane_context
        .map(|context| context.document_id)
}

/// Whether `model` reads the A and B cursors: they stand on it, or it shares
/// their X while the cursors are linked.
fn reads_cursors(session: &ResultViewerState, strips: &[StripModel], model: &StripModel) -> bool {
    if session.cursor_strip == Some(model.analysis_index) {
        return true;
    }
    session.linked_cursors
        && session
            .cursor_strip
            .and_then(|owner| strips.iter().find(|strip| strip.analysis_index == owner))
            .is_some_and(|owner| owner.cursor_domain() == model.cursor_domain())
}

/// Whether the box stands on `pane` of `model`: the pane the reader works
/// in, where it reads the cursors; else the first of the strip they stand
/// on. A document of several panes shows it on its active one.
fn stands_on(session: &ResultViewerState, frame: &BoxFrame<'_>) -> bool {
    if !session.cursor_readout_active() || !reads_cursors(session, frame.strips, frame.model) {
        return false;
    }
    if let Some(context) = session.persistent_pane_context
        && session
            .persistent_document_pane(context.document_id)
            .is_some_and(|active| active != context.pane_id)
    {
        return false;
    }
    let active = super::stack::active_pane(frame.strips, session, StripSurface::Sheet)
        .filter(|_| session.active_xy_strip().is_none())
        .filter(|(model, ..)| reads_cursors(session, frame.strips, model));
    match active {
        Some((model, _, pane)) => {
            model.analysis_key == frame.model.analysis_key && pane.unit == frame.pane.unit
        }
        None => {
            session.cursor_strip == Some(frame.model.analysis_index)
                && frame
                    .model
                    .unit_panes()
                    .first()
                    .is_some_and(|first| first.unit == frame.pane.unit)
        }
    }
}

/// The curve the box reads: the selected trace where the pane draws it, else
/// the one A was placed on, else the pane's first.
fn subject<'a>(session: &ResultViewerState, frame: &BoxFrame<'a>) -> Option<Subject<'a>> {
    let model = frame.model;
    let drawn = || {
        frame
            .pane
            .traces
            .iter()
            .chain(frame.pane.secondary.iter().flat_map(|axis| &axis.traces))
            .filter_map(|index| model.traces.get(*index))
            .filter(|trace| trace.visible)
    };
    let own = || drawn().filter(|trace| !trace.overlay);
    let anchored = |trace: &&StripTrace| {
        session
            .cursor_a_anchor
            .as_ref()
            .is_some_and(|anchor| anchor_key(model, trace) == *anchor)
    };
    if let Some(selected) = session
        .selected_trace
        .as_ref()
        .filter(|selected| selected.analysis_key() == model.analysis_key)
    {
        let named = || own().filter(|trace| trace.source_waveform_name == selected.source_name());
        // A family draws one signal many times: the member A stands on is
        // the one read.
        if let Some(trace) = named().find(anchored).or_else(|| named().next()) {
            return Some(Subject::Trace(trace));
        }
    }
    if let Some(trace) = own().find(anchored).or_else(|| own().next()) {
        return Some(Subject::Trace(trace));
    }
    frame
        .expressions
        .first()
        .map(|expression| {
            let unit = model
                .expression_panes
                .iter()
                .find(|pane| pane.slot == expression.slot)
                .filter(|pane| pane.unknown.is_none())
                .map(|pane| pane.unit.clone());
            Subject::Expression(
                Box::new(StripTrace::of_expression(
                    expression.clone(),
                    expression.label.clone(),
                    Some(unit.unwrap_or_default()),
                    0,
                )),
                expression.cache_key.value(),
            )
        })
        .or_else(|| drawn().next().map(Subject::Trace))
}

/// What a span along X is called: `Δt`, `Δf`, or the swept quantity's own
/// name where it is short enough to stand in the box.
fn span_word(model: &StripModel) -> String {
    let word = match model.x_unit.as_str() {
        "s" => "t",
        "Hz" => "f",
        _ => {
            let label = model.x_label();
            if label.is_empty() || label.chars().count() > 8 || label.contains(char::is_whitespace)
            {
                "x"
            } else {
                label
            }
        }
    };
    format!("\u{394}{word}")
}

/// The box's lines for `trace` of `model` with the cursors at `a` and `b`.
fn read(
    session: &mut ResultViewerState,
    model: &StripModel,
    trace: &StripTrace,
    (readout, quantity): (ReadoutPolicy, QuantityPresentationPolicy),
) -> Vec<Line> {
    let digits = usize::from(readout.displayed_significant_digits().get());
    let placed: Vec<(CursorId, f64)> = [CursorId::A, CursorId::B]
        .into_iter()
        .filter_map(|id| Some((id, session.cursors.get(id)?)))
        .collect();
    let positions: Vec<Option<f64>> = placed.iter().map(|&(_, x)| Some(x)).collect();
    let pair = placed.len() == 2;
    let layout = ReadingLayout {
        positions: &positions,
        base: 0,
        deltas: if pair { &[1] } else { &[] },
        pair: false,
    };
    let extent = model
        .traces
        .iter()
        .position(|held| std::ptr::eq(held, trace))
        .and_then(|index| {
            super::stack::pane_trace_extremes(&mut session.derived, model, &[index], None, |_| {})
                .range()
        });
    let rows = trace_table_rows(
        model,
        trace,
        &layout,
        (readout, quantity, extent),
        &|name| name.into(),
    );
    // A sweep that turns round reads once on each way.
    let branches = rows.len() > 1;
    let read = |row: usize, column: usize| {
        let cell = rows
            .get(row)
            .and_then(|row| row.cells.get(column))
            .map_or(READOUT_ABSENT, String::as_str);
        if branches {
            format!("{} {cell}", branch_tag(&trace.shape, row))
        } else {
            cell.to_owned()
        }
    };
    let mut lines = Vec::new();
    let mut lay = |word: String, cursor: Option<CursorId>, x: String, column: usize| {
        for row in 0..rows.len().max(1) {
            let first = row == 0;
            lines.push(Line {
                word: if first { word.clone() } else { String::new() },
                cursor: cursor.filter(|_| first),
                x: if first { x.clone() } else { String::new() },
                y: read(row, column),
            });
        }
    };
    for (column, &(id, x)) in placed.iter().enumerate() {
        lay(
            id.letter().to_string(),
            Some(id),
            model.format_x(x, digits, quantity),
            column,
        );
    }
    if let [(_, a), (_, b)] = placed[..] {
        lay("\u{394}y".to_owned(), None, String::new(), 2);
        // How far apart they stand comes before how much the trace changes.
        let changes = lines.split_off(lines.len() - rows.len().max(1));
        let word = span_word(model);
        lines.push(Line::new(&word, "", x_delta(model, a, b, digits, quantity)));
        // A frequency from a span of time is what a period is measured for;
        // the reciprocal of any other span measures nothing.
        if model.x_unit == "s"
            && let Some(reciprocal) = x_reciprocal(model, a, b, digits, quantity)
        {
            lines.push(Line::new(format!("1/{word}"), "", reciprocal));
        }
        lines.extend(changes);
    }
    lines
}

/// The quarter of the plot with the least drawn among those where the box
/// stands clear of the line at `avoid`; the least drawn of all where none
/// does.
fn quietest(frame: &BoxFrame<'_>, room: Rect, size: Vec2, avoid: Option<f32>) -> Corner {
    let drawn = drawn_in_quarters(frame);
    let weigh = |corner: &Corner| {
        let left = room.left() + (room.width() - size.x) * corner.shares()[0];
        let covers = avoid.is_some_and(|x| covers_line(left, size.x, x));
        (
            covers,
            drawn[usize::from(corner.right)][usize::from(corner.bottom)],
        )
    };
    Corner::ALL
        .into_iter()
        .min_by_key(weigh)
        .unwrap_or(Corner::ALL[0])
}

/// Whether a box `width` wide from `left` stands on the line at `x`.
fn covers_line(left: f32, width: f32, x: f32) -> bool {
    (left - CLEAR_OF_CURSOR..=left + width + CLEAR_OF_CURSOR).contains(&x)
}

/// How much of the pane's curves stands in each quarter of its plot, left
/// and right of its middle then above and below: each curve read at places
/// evenly across the window. A pane of a great many curves is judged by the
/// first of them.
fn drawn_in_quarters(frame: &BoxFrame<'_>) -> [[u32; 2]; 2] {
    const PLACES: u32 = 48;
    const CURVES: usize = 24;
    let ((x0, x1), (y0, y1)) = frame.plot.axes;
    let (x_scale, y_scale) = frame.plot.scales;
    let interpolation = cursor_interpolation(frame.readout.cursor_interpolation());
    let mut drawn = [[0_u32; 2]; 2];
    let mut mark = |along: f64, y: f64| {
        let up = y_scale.normalize(y, y0, y1);
        if (0.0..=1.0).contains(&up) {
            drawn[usize::from(along > 0.5)][usize::from(up < 0.5)] += 1;
        }
    };
    let places = (0..PLACES).map(|place| (f64::from(place) + 0.5) / f64::from(PLACES));
    let at = |along: f64| match x_scale {
        XScale::Log10 if x0 > 0.0 && x1 > 0.0 => {
            10f64.powf(x0.log10() + (x1.log10() - x0.log10()) * along)
        }
        _ => x0 + (x1 - x0) * along,
    };
    for trace in frame
        .pane
        .traces
        .iter()
        .filter_map(|index| frame.model.traces.get(*index))
        .filter(|trace| trace.visible)
        .take(CURVES)
    {
        for along in places.clone() {
            mark(
                along,
                frame.model.trace_value(trace, at(along), interpolation),
            );
        }
    }
    drawn
}

/// Draw the box on the pane `frame` tells of, when it is the one that shows
/// it, and take what the reader does with it. It stands on the pane's own
/// layer, over its plot, so it takes the clicks on itself and no other.
pub(crate) fn show(ui: &mut Ui, host: &mut impl StackHost, frame: &BoxFrame<'_>) {
    let session = host.session_mut();
    let document = document_drawn(session);
    if !session.cursor_box.is_open(document) || !stands_on(session, frame) {
        return;
    }
    let Some(subject) = subject(session, frame) else {
        return;
    };
    let model = frame.model;
    let trace = subject.trace();
    let of = ReadingOf {
        revision: model.revision,
        trace: match &subject {
            Subject::Trace(trace) => trace_key(model, trace).value(),
            Subject::Expression(_, evaluation) => *evaluation,
        },
        log_x: model.x_scale == XScale::Log10,
        cursors: [CursorId::A, CursorId::B].map(|id| session.cursors.get(id).map(f64::to_bits)),
        readout: frame.readout,
        quantity: frame.quantity,
    };
    let held = session
        .cursor_box
        .reading
        .take()
        .filter(|reading| reading.of == of);
    let reading = held.unwrap_or_else(|| Reading {
        name: host.shown_name(&trace.name).into_owned(),
        lines: read(
            host.session_mut(),
            model,
            trace,
            (frame.readout, frame.quantity),
        ),
        of,
    });
    let session = host.session_mut();

    let t = Tokens::get(ui.ctx());
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let width_of = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), t.color.text)
            .size()
            .x
    };
    let name_width = width_of(&reading.name).min(NAME_MOST);
    let widest = |of: &dyn Fn(&Line) -> &str| {
        reading
            .lines
            .iter()
            .map(|line| width_of(of(line)))
            .fold(0.0_f32, f32::max)
    };
    let (word_w, x_w) = (widest(&|line| &line.word), widest(&|line| &line.x));
    let y_w = widest(&|line| &line.y);
    let size = vec2(
        (word_w + COLUMN_GAP + x_w + COLUMN_GAP + y_w).max(name_width + CLOSE_SIDE + 4.0)
            + 2.0 * PAD.x,
        HEAD_HEIGHT + LINE_HEIGHT * reading.lines.len() as f32 + 2.0 * PAD.y,
    );
    // A plot too small to hold it shows none, and the bar states the cursors.
    let room = frame.plot.plot_rect.shrink(EDGE);
    if room.width() < size.x || room.height() < size.y {
        session.cursor_box.reading = Some(reading);
        return;
    }

    let id = ui.id().with("rspice.results.cursor-box");
    let slack = room.size() - size;
    let place = session.cursor_box.place(document);
    let shares = place.at.unwrap_or_else(|| {
        let key = WavePanePresentationKey {
            analysis: model.analysis_key,
            unit: frame.pane.unit.to_owned(),
        };
        let line = placed_line(session, frame);
        let chosen = session
            .cursor_box
            .corner
            .take()
            .filter(|(pane, corner)| {
                *pane == key
                    && !line.is_some_and(|x| {
                        covers_line(room.left() + slack.x * corner.shares()[0], size.x, x)
                    })
            })
            .map_or_else(|| quietest(frame, room, size, line), |(_, corner)| corner);
        session.cursor_box.corner = Some((key, chosen));
        chosen.shares()
    });
    let min = room.min + vec2(slack.x * shares[0], slack.y * shares[1]);

    // The reader takes it by its head; it stays inside the plot however far
    // the pointer goes, and under the pointer where it took hold.
    let head = |min: egui::Pos2| Rect::from_min_size(min, vec2(size.x, HEAD_HEIGHT + PAD.y));
    let close = |min: egui::Pos2| {
        Rect::from_center_size(
            pos2(
                min.x + size.x - PAD.x * 0.5 - CLOSE_SIDE * 0.5,
                min.y + PAD.y * 0.5 + HEAD_HEIGHT * 0.5,
            ),
            Vec2::splat(CLOSE_SIDE),
        )
    };
    let _ = ui.interact(Rect::from_min_size(min, size), id, Sense::click_and_drag());
    let mut handle = head(min);
    handle.max.x = close(min).left();
    let handle = ui
        .interact(handle, id.with("head"), Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::Grab);
    let mut min = min;
    if let Some(pointer) = handle.interact_pointer_pos().filter(|_| handle.dragged()) {
        let hold = *session
            .cursor_box
            .grabbed
            .get_or_insert(pointer - handle.drag_delta() - min);
        let share = |to: f32, from: f32, room: f32| {
            if room > 0.0 {
                ((to - from) / room).clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let to = pointer - hold;
        let at = [
            share(to.x, room.left(), slack.x),
            share(to.y, room.top(), slack.y),
        ];
        session.cursor_box.keep(CursorBoxPlace {
            at: Some(at),
            ..place
        });
        min = room.min + vec2(slack.x * at[0], slack.y * at[1]);
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else {
        session.cursor_box.grabbed = None;
    }

    let rect = Rect::from_min_size(min, size);
    let painter = ui
        .painter()
        .with_clip_rect(ui.clip_rect().intersect(frame.plot.plot_rect));
    painter.rect(
        rect,
        t.radius,
        t.color.bg_elevated,
        Stroke::new(1.0, t.color.border_strong),
        egui::StrokeKind::Inside,
    );
    let name = elide_text(ui, &reading.name, &font, size.x - 2.0 * PAD.x - CLOSE_SIDE);
    let whole = name == reading.name;
    painter.text(
        pos2(rect.left() + PAD.x, close(min).center().y),
        Align2::LEFT_CENTER,
        name,
        font.clone(),
        trace.color,
    );
    let spoken = spoken(&reading);
    handle.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), spoken.clone())
    });
    if !whole {
        let _ = handle.on_hover_text(&reading.name);
    }
    let top = rect.top() + PAD.y + HEAD_HEIGHT;
    for (index, line) in reading.lines.iter().enumerate() {
        let y = top + LINE_HEIGHT * (index as f32 + 0.5);
        let word = match line.cursor {
            Some(CursorId::A) => t.color.canvas_cursor_a,
            Some(CursorId::B) => t.color.canvas_cursor_b,
            None => t.color.text_dim,
        };
        for (text, x, align, colour) in [
            (&line.word, rect.left() + PAD.x, Align2::LEFT_CENTER, word),
            (
                &line.x,
                rect.right() - PAD.x - y_w - COLUMN_GAP,
                Align2::RIGHT_CENTER,
                t.color.text,
            ),
            (
                &line.y,
                rect.right() - PAD.x,
                Align2::RIGHT_CENTER,
                t.color.text,
            ),
        ] {
            painter.text(pos2(x, y), align, text, font.clone(), colour);
        }
    }
    let mut corner = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("cursor-box-close")
            .max_rect(close(min))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    if IconButton::new(Icon::Close)
        .side(CLOSE_SIDE)
        .plain()
        .tooltip("Close the cursor values. The plot's menu shows them again.")
        .show(&mut corner)
        .clicked()
    {
        session.cursor_box.set_open(document, false);
        ui.ctx().request_repaint();
    }
    session.cursor_box.drawn = true;
    // What is absent of samples still being read off the frame is asked for
    // again; any other trace has none where the cursor stands.
    let absent = reading
        .lines
        .iter()
        .any(|line| line.y.ends_with(READOUT_ABSENT));
    let cursor = session.cursors.a.or(session.cursors.b);
    if !absent || !cursor.is_some_and(|x| trace.awaits_samples(x)) {
        session.cursor_box.reading = Some(reading);
    }
}

/// Where the line of the cursor just placed or moved stands on the screen,
/// when the window shows it.
fn placed_line(session: &ResultViewerState, frame: &BoxFrame<'_>) -> Option<f32> {
    let x = session
        .cursors
        .get(session.stepping_cursor)
        .or_else(|| session.cursors.get(session.stepping_cursor.other()))?;
    let ((x0, x1), _) = frame.plot.axes;
    let along = frame.plot.scales.0.normalize(x, x0, x1);
    (0.0..=1.0).contains(&along).then(|| {
        let plot = frame.plot.plot_rect;
        plot.left() + plot.width() * along as f32
    })
}

/// The box as it is read aloud: its trace, then each line.
fn spoken(reading: &Reading) -> String {
    let mut text = format!("Cursor values of {}", reading.name);
    for line in &reading.lines {
        for part in [&line.word, &line.x, &line.y] {
            if !part.is_empty() {
                text.push(' ');
                text.push_str(part);
            }
        }
        text.push(',');
    }
    text.pop();
    text
}
