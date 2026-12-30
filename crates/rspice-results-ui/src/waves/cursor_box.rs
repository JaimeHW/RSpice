//! The box on the plot that reads the A and B cursors.
//!
//! It is a table with a line for each signal the plot draws, in the signal's
//! colour: what it reads at A and at B, and how much it changes between
//! them. The lines over them are where the cursors stand and how far apart.
//! It stands on the pane the reader works in, one box for a document, in
//! the quarter of the plot with the least drawn, clear of the cursor just
//! placed, until the reader drags it by its head to a place of their own.
//!
//! While it stands, the details panel leaves out what it reads. Closing it
//! leaves the cursors and brings their values to the panel, and the plot's
//! menu shows the box again. A right click on it offers what the panel's
//! section does: typing where a cursor stands, adding a marker, copying.
//!
//! It takes up half the height of its plot at most. A plot of more signals
//! than that lists as many as fit, the selected one always among them, and
//! says how many it leaves out.
//!
//! What it reads is kept until a cursor, a signal or how a value is printed
//! changes, so a frame that changes none of them reads no sample.

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::{DefaultHasher, Entry};
use std::hash::{Hash as _, Hasher as _};

use egui::{Align2, Color32, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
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
use super::readout::{READOUT_ABSENT, ReadingLayout, trace_table_rows};
use super::stack::{StackHost, StripSurface};
use super::{ReadoutPolicy, StripModel, StripTrace, UnitPane, anchor_key, cursor_interpolation};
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
/// The widest a signal's name makes it; a longer one is cut.
const NAME_MOST: f32 = 160.0;
/// The narrowest a column of readings is: the last one's head clears the
/// button beside it.
const COLUMN_LEAST: f32 = 2.0 * CLOSE_SIDE + 12.0;
/// The share of the plot's height it takes at most.
const HEIGHT_SHARE: f32 = 0.5;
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
    /// The pane it was last drawn on, and the pass it was drawn in.
    stood: Option<(WavePanePresentationKey, u64)>,
    /// The pass the details panel last asked in, and what it was told.
    asked: Option<(u64, bool)>,
    /// What the reader types in its menu for where A and B stand.
    pub(super) typed: [Option<TypedPosition>; 2],
}

/// Where a cursor stands as the reader types it in the box's menu.
#[derive(Debug, Clone, Default)]
pub(super) struct TypedPosition {
    pub text: String,
    /// Why the text was not taken, until it is typed in again.
    pub refused: Option<String>,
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

    /// Whether the box reads the cursors on `pane`, so that the details
    /// panel, asking in `pass`, leaves them out. The panel is laid out before
    /// the plot, so this answers of the pass before. A panel that was not
    /// shown then is told what it last was, and does not change on its second
    /// frame.
    pub(super) fn reads_for_panel(&mut self, pane: &WavePanePresentationKey, pass: u64) -> bool {
        let last = |held: u64| held + 1 >= pass;
        let told = match self.asked {
            Some((asked, told)) if !last(asked) => told,
            _ => (self.stood.as_ref()).is_some_and(|(stood, held)| stood == pane && last(*held)),
        };
        self.asked = Some((pass, told));
        told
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
    /// The strip's build.
    revision: u64,
    /// The pane's curves that show, the expressions as they are evaluated
    /// now, and which of them is selected or carries A.
    curves: u64,
    log_x: bool,
    /// A and B, by their bits.
    cursors: [Option<u64>; 2],
    readout: ReadoutPolicy,
    quantity: QuantityPresentationPolicy,
    /// The most lines the plot has room for.
    most: usize,
}

#[derive(Debug, Clone)]
struct Reading {
    of: ReadingOf,
    /// What each column of readings is of: a cursor, or the difference of
    /// the two.
    heads: Vec<Option<CursorId>>,
    lines: Vec<Line>,
    /// How many of the plot's signals it has no room for.
    left_out: usize,
}

/// One line of the box: what it is of, then a reading under each head.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    name: String,
    /// The signal's colour; none for a line of the cursors themselves.
    colour: Option<Color32>,
    readings: Vec<String>,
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

/// A curve the box lists, and its place in the strip's traces; none for an
/// expression.
type Listed<'a> = (Option<usize>, Cow<'a, StripTrace>);

/// The curves the box lists, in the order the pane draws them, and the place
/// of the selected one: each signal once, and then each expression. A family
/// draws one signal many times, and the member read of each is the one A
/// stands on.
fn listed<'a>(
    session: &ResultViewerState,
    frame: &BoxFrame<'a>,
) -> (Vec<Listed<'a>>, Option<usize>) {
    let model = frame.model;
    let anchor = session
        .cursor_a_anchor
        .as_ref()
        .filter(|anchor| anchor.analysis == model.analysis_key);
    let member = anchor.map(|anchor| anchor.trace.family_group);
    let mut places = HashMap::new();
    let mut curves: Vec<Listed<'a>> = Vec::new();
    for (index, trace) in drawn(frame) {
        let signal = (
            trace.source_waveform_name.as_str(),
            trace.kind as u8,
            trace.overlay.then_some(trace.run_id),
        );
        match places.entry(signal) {
            Entry::Vacant(place) => {
                place.insert(curves.len());
                curves.push((Some(index), Cow::Borrowed(trace)));
            }
            Entry::Occupied(place) if Some(trace.presentation_key) == member => {
                curves[*place.get()] = (Some(index), Cow::Borrowed(trace));
            }
            Entry::Occupied(_) => {}
        }
    }
    let selected = session
        .selected_trace
        .as_ref()
        .filter(|selected| selected.analysis_key() == model.analysis_key)
        .and_then(|selected| {
            curves.iter().position(|(_, trace)| {
                !trace.overlay && trace.source_waveform_name == selected.source_name()
            })
        })
        .or_else(|| {
            let anchor = anchor?;
            curves
                .iter()
                .position(|(_, trace)| !trace.overlay && anchor_key(model, trace) == *anchor)
        });
    curves.extend(frame.expressions.iter().map(|expression| {
        let unit = model
            .expression_panes
            .iter()
            .find(|pane| pane.slot == expression.slot)
            .filter(|pane| pane.unknown.is_none())
            .map(|pane| pane.unit.clone());
        let label = expression.label.clone();
        let unit = Some(unit.unwrap_or_default());
        let row = StripTrace::of_expression(expression.clone(), label, unit, 0);
        (None, Cow::Owned(row))
    }));
    (curves, selected)
}

/// The signals the pane draws, on either of its axes, each with its place in
/// the strip.
fn drawn<'a>(frame: &BoxFrame<'a>) -> impl Iterator<Item = (usize, &'a StripTrace)> {
    let model = frame.model;
    frame
        .pane
        .traces
        .iter()
        .chain(frame.pane.secondary.iter().flat_map(|axis| &axis.traces))
        .filter_map(|index| Some((*index, model.traces.get(*index)?)))
        .filter(|(_, trace)| trace.visible)
}

/// What tells one list of curves from the next, without listing them.
fn curves_shown(session: &ResultViewerState, frame: &BoxFrame<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    frame.pane.unit.hash(&mut hasher);
    for (index, _) in drawn(frame) {
        index.hash(&mut hasher);
    }
    for expression in frame.expressions {
        expression.cache_key.value().hash(&mut hasher);
        expression.label.hash(&mut hasher);
    }
    let selected = session.selected_trace.as_ref();
    selected
        .map(|trace| (trace.analysis_key(), trace.source_name()))
        .hash(&mut hasher);
    session.cursor_a_anchor.hash(&mut hasher);
    hasher.finish()
}

/// What the X of the cursors is called: `t`, `f`, or the swept quantity's
/// own name where it is short enough to stand in the box.
fn x_word(model: &StripModel) -> &str {
    match model.x_unit.as_str() {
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
    }
}

/// Read the curves the pane draws where the cursors stand, in at most
/// `of.most` lines, and whether every sample they needed had arrived.
fn read(host: &mut impl StackHost, frame: &BoxFrame<'_>, of: ReadingOf) -> (Reading, bool) {
    let model = frame.model;
    let (readout, quantity) = (frame.readout, frame.quantity);
    let digits = usize::from(readout.displayed_significant_digits().get());
    let session = host.session_mut();
    let placed: Vec<(CursorId, f64)> = [CursorId::A, CursorId::B]
        .into_iter()
        .filter_map(|id| Some((id, session.cursors.get(id)?)))
        .collect();
    let mut heads: Vec<Option<CursorId>> = placed.iter().map(|(id, _)| Some(*id)).collect();
    let mut stand: Vec<String> = placed
        .iter()
        .map(|(_, x)| model.format_x(*x, digits, quantity))
        .collect();
    let word = x_word(model);
    let mut reciprocal = None;
    if let [(_, a), (_, b)] = placed[..] {
        heads.push(None);
        stand.push(x_delta(model, a, b, digits, quantity));
        // A frequency from a span of time is what a period is measured for;
        // the reciprocal of any other span measures nothing.
        reciprocal = x_reciprocal(model, a, b, digits, quantity)
            .filter(|_| model.x_unit == "s")
            .map(|value| Line {
                name: format!("1/\u{394}{word}"),
                colour: None,
                readings: vec![String::new(), String::new(), value],
            });
    }
    let mut lines = vec![Line {
        name: word.to_owned(),
        colour: None,
        readings: stand,
    }];
    lines.extend(reciprocal);

    let positions: Vec<Option<f64>> = placed.iter().map(|&(_, x)| Some(x)).collect();
    let layout = ReadingLayout {
        positions: &positions,
        base: 0,
        deltas: if placed.len() == 2 { &[1] } else { &[] },
        pair: false,
    };
    let (curves, selected) = listed(session, frame);
    // The selected signal is read first, so that it has a line however many
    // the plot draws; the lines then stand in the plot's order.
    let order = selected
        .into_iter()
        .chain((0..curves.len()).filter(|index| Some(*index) != selected));
    let mut shown: Vec<(usize, Vec<Line>)> = Vec::new();
    let mut taken = lines.len();
    let mut arrived = true;
    for index in order {
        if taken >= of.most && !shown.is_empty() {
            break;
        }
        let (place, trace) = &curves[index];
        let name = host.shown_name(&trace.name).into_owned();
        let extent = place.and_then(|place| {
            let derived = &mut host.session_mut().derived;
            super::stack::pane_trace_extremes(derived, model, &[place], None, |_| {}).range()
        });
        // A sweep that turns round reads once on each way.
        let rows: Vec<Line> =
            trace_table_rows(model, trace, &layout, (readout, quantity, extent), &|_| {
                Cow::Owned(name.clone())
            })
            .into_iter()
            .map(|row| Line {
                name: row.name,
                colour: Some(row.swatch),
                readings: row.cells,
            })
            .collect();
        if taken + rows.len() > of.most && !shown.is_empty() {
            break;
        }
        let absent = |line: &Line| line.readings.iter().any(|cell| cell == READOUT_ABSENT);
        arrived &=
            !rows.iter().any(absent) || !placed.iter().any(|(_, x)| trace.awaits_samples(*x));
        taken += rows.len();
        shown.push((index, rows));
    }
    let left_out = curves.len() - shown.len();
    shown.sort_by_key(|(index, _)| *index);
    lines.extend(shown.into_iter().flat_map(|(_, rows)| rows));
    let reading = Reading {
        of,
        heads,
        lines,
        left_out,
    };
    (reading, arrived)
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
    if frame.expressions.is_empty() && drawn(frame).next().is_none() {
        return;
    }
    let model = frame.model;
    let room = frame.plot.plot_rect.shrink(EDGE);
    let most = (room.height() * HEIGHT_SHARE - HEAD_HEIGHT - 2.0 * PAD.y) / LINE_HEIGHT;
    let of = ReadingOf {
        revision: model.revision,
        curves: curves_shown(session, frame),
        log_x: model.x_scale == XScale::Log10,
        cursors: [CursorId::A, CursorId::B].map(|id| session.cursors.get(id).map(f64::to_bits)),
        readout: frame.readout,
        quantity: frame.quantity,
        most: most.max(0.0) as usize,
    };
    let held = session
        .cursor_box
        .reading
        .take()
        .filter(|reading| reading.of == of);
    let (reading, arrived) = match held {
        Some(reading) => (reading, true),
        None => read(host, frame, of),
    };
    let session = host.session_mut();

    let t = Tokens::get(ui.ctx());
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let width_of = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), t.color.text)
            .size()
            .x
    };
    let names = reading.lines.iter().map(|line| width_of(&line.name));
    let name_width = names.fold(0.0_f32, f32::max).min(NAME_MOST);
    let columns: Vec<f32> = (0..reading.heads.len())
        .map(|column| {
            let cells = reading
                .lines
                .iter()
                .filter_map(|line| line.readings.get(column));
            cells
                .map(|cell| width_of(cell))
                .fold(COLUMN_LEAST, f32::max)
        })
        .collect();
    let left_out = (reading.left_out > 0).then(|| {
        let one = reading.left_out == 1;
        let signals = if one { "signal" } else { "signals" };
        format!("and {} more {signals}", reading.left_out)
    });
    let lines = reading.lines.len() + usize::from(left_out.is_some());
    let wide = name_width + columns.iter().map(|width| COLUMN_GAP + width).sum::<f32>();
    let size = vec2(
        wide.max(left_out.as_deref().map_or(0.0, width_of)) + 2.0 * PAD.x,
        HEAD_HEIGHT + LINE_HEIGHT * lines as f32 + 2.0 * PAD.y,
    );
    // A plot too small to hold it shows none, and the bar states the cursors.
    if room.width() < size.x || room.height() < size.y {
        session.cursor_box.reading = arrived.then_some(reading);
        return;
    }

    let id = ui.id().with("rspice.results.cursor-box");
    let slack = room.size() - size;
    let place = session.cursor_box.place(document);
    let shares = place.at.unwrap_or_else(|| {
        let key = pane_key(frame);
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
    let body = ui.interact(Rect::from_min_size(min, size), id, Sense::click_and_drag());
    let mut handle = head(min);
    handle.max.x = close(min).left();
    let handle = ui
        .interact(handle, id.with("head"), Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::Grab)
        .on_hover_text(
            "Drag to move this box. Right-click it to type where a cursor stands, add a marker, \
             or copy the values.",
        );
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
    let spoken = spoken(&reading);
    handle.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), spoken.clone())
    });
    // The right edge of each column of readings.
    let mut ends = Vec::with_capacity(columns.len());
    let mut end = rect.left() + PAD.x + name_width;
    for width in &columns {
        end += COLUMN_GAP + width;
        ends.push(end);
    }
    for ((head, end), width) in reading.heads.iter().zip(&ends).zip(&columns) {
        let (word, colour) = match head {
            Some(CursorId::A) => ("A", t.color.canvas_cursor_a),
            Some(CursorId::B) => ("B", t.color.canvas_cursor_b),
            None => ("\u{394}", t.color.text_dim),
        };
        painter.text(
            pos2(end - width * 0.5, close(min).center().y),
            Align2::CENTER_CENTER,
            word,
            font.clone(),
            colour,
        );
    }
    let top = rect.top() + PAD.y + HEAD_HEIGHT;
    let line_at = |index: usize| top + LINE_HEIGHT * (index as f32 + 0.5);
    for (index, line) in reading.lines.iter().enumerate() {
        painter.text(
            pos2(rect.left() + PAD.x, line_at(index)),
            Align2::LEFT_CENTER,
            elide_text(ui, &line.name, &font, name_width),
            font.clone(),
            line.colour.unwrap_or(t.color.text_dim),
        );
        for (cell, end) in line.readings.iter().zip(&ends) {
            painter.text(
                pos2(*end, line_at(index)),
                Align2::RIGHT_CENTER,
                cell,
                font.clone(),
                t.color.text,
            );
        }
    }
    if let Some(left_out) = left_out {
        painter.text(
            pos2(rect.left() + PAD.x, line_at(reading.lines.len())),
            Align2::LEFT_CENTER,
            left_out,
            font.clone(),
            t.color.text_dim,
        );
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
        .tooltip("Close this box. The details panel shows the values instead.")
        .show(&mut corner)
        .clicked()
    {
        session.cursor_box.set_open(document, false);
        ui.ctx().request_repaint();
    }
    session.cursor_box.drawn = true;
    let pass = ui.ctx().cumulative_pass_nr();
    let stood = &mut session.cursor_box.stood;
    match stood {
        Some((pane, held)) if is_pane(pane, frame) => *held = pass,
        _ => *stood = Some((pane_key(frame), pass)),
    }
    // What is absent of samples still being read off the frame is asked for
    // again.
    session.cursor_box.reading = arrived.then_some(reading);

    // Its head and its body are one box to a right click.
    if body.secondary_clicked() || handle.secondary_clicked() {
        session.cursor_box.typed = Default::default();
    }
    if handle.secondary_clicked()
        && let Some(at) = handle.interact_pointer_pos()
    {
        rspice_ui_kit::widgets::raise_context_menu(&body, at);
    }
    crate::context_menu::context_menu_with_fields(&body, |ui| host.cursor_menu(ui));
}

fn pane_key(frame: &BoxFrame<'_>) -> WavePanePresentationKey {
    WavePanePresentationKey {
        analysis: frame.model.analysis_key,
        unit: frame.pane.unit.to_owned(),
    }
}

/// Whether `key` names the pane `frame` tells of.
fn is_pane(key: &WavePanePresentationKey, frame: &BoxFrame<'_>) -> bool {
    key.analysis == frame.model.analysis_key && key.unit == frame.pane.unit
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

/// The box as it is read aloud: each line, with what each reading is of.
fn spoken(reading: &Reading) -> String {
    let mut text = "Cursor values".to_owned();
    for line in &reading.lines {
        text.push_str(", ");
        text.push_str(&line.name);
        for (head, cell) in reading.heads.iter().zip(&line.readings) {
            if cell.is_empty() {
                continue;
            }
            let word = head.map_or_else(|| "difference".to_owned(), |id| id.letter().to_string());
            text.push_str(&format!(" {word} {cell}"));
        }
    }
    text
}
