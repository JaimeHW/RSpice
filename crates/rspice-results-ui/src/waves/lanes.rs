//! The logic and bus lanes a strip shows above its panes: which rows, in what
//! order, read how.
//!
//! The rows follow from the run and the reader. A `D()` column the reader
//! plots is a logic lane. A bus is one lane once every member is plotted, its
//! members under it rather than beside it: a declared bus by the run's
//! declaration, a user bus by the reader's grouping. A plotted `E()` column
//! is a step trace in the pane of its unit. [`EventLaneLayout`] holds what
//! the run cannot say: the order, each bus's radix and expansion, the
//! reader's buses and the selection. The host keeps one per strip, and for a
//! project result document keeps it in the document.

use super::logic::{
    BUS_ROW_HEIGHT, BusLane, BusOrigin, BusRadix, BusValueName, EventLane, EventLanes,
    LOGIC_ROW_HEIGHT, LaneRow, LaneStackResponse, real_step_trace,
};
use super::pane::ResolvedExpr;
use super::readout::{READOUT_ABSENT, ReadoutRow};
use super::{LaneTraceKind, StripModel, UnitPane, stable_hash};
use crate::derived::DerivedSeries;
use rspice_results::result_presentation::ResultIdentity;
use rspice_ui_kit::plot::CursorPair;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// A lane row's identity in a strip's layout.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LaneKey {
    /// A scalar net's logic lane, by its `D()` column.
    Signal(String),
    /// A bus by its label: a declared `name[msb:lsb]`, or the reader's name.
    Bus(String),
}

/// How the reader reads one bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusView {
    pub radix: BusRadix,
    pub expanded: bool,
}

impl Default for BusView {
    /// A bus word reads in hexadecimal until the reader picks another
    /// radix, as the reference viewers start one.
    fn default() -> Self {
        Self {
            radix: BusRadix::Hex,
            expanded: false,
        }
    }
}

/// Logic lanes the reader grouped into one word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserLaneBus {
    pub name: String,
    /// The members' `D()` columns, MSB first.
    pub members: Vec<String>,
}

/// What a strip's lane stack shows beyond what the run states.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EventLaneLayout {
    /// The rows top to bottom, as last drawn. A row the strip no longer shows
    /// is skipped; one it newly shows joins at the bottom.
    pub order: Vec<LaneKey>,
    /// Radix and expansion per bus label, declared and user buses alike.
    pub buses: BTreeMap<String, BusView>,
    /// The reader's groupings, in the order they were made.
    pub user_buses: Vec<UserLaneBus>,
    /// The selected rows; the first is the one the cursor steps along.
    pub selected: Vec<LaneKey>,
    /// The names the reader gave each bus's words, by bus label, ascending
    /// by value. A bus with none is absent.
    pub value_names: BTreeMap<String, Vec<BusValueName>>,
}

impl EventLaneLayout {
    /// How the reader reads the bus `label`.
    pub fn bus_view(&self, label: &str) -> BusView {
        self.buses.get(label).copied().unwrap_or_default()
    }

    /// The names the reader gave the bus `label`'s words.
    pub fn value_names(&self, label: &str) -> &[BusValueName] {
        self.value_names.get(label).map_or(&[], Vec::as_slice)
    }
}

/// One member row of a bus lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneMember {
    /// The member's `D()` column.
    pub signal: String,
    pub net: String,
}

/// One row a strip's lane stack draws, before its history is borrowed.
#[derive(Debug, Clone, PartialEq)]
pub enum LaneSpec {
    Logic {
        /// The `D()` column the reader plotted.
        signal: String,
        net: String,
        color: egui::Color32,
    },
    Bus {
        label: String,
        origin: BusOrigin,
        /// MSB first.
        members: Vec<LaneMember>,
        view: BusView,
        /// The names the reader gave its words, ascending by value.
        names: Vec<BusValueName>,
        enum_name_chars: usize,
        color: egui::Color32,
    },
}

impl LaneSpec {
    pub fn key(&self) -> LaneKey {
        match self {
            Self::Logic { signal, .. } => LaneKey::Signal(signal.clone()),
            Self::Bus { label, .. } => LaneKey::Bus(label.clone()),
        }
    }

    /// The row's name as its gutter and the cursor table print it.
    pub fn label(&self) -> &str {
        match self {
            Self::Logic { net, .. } => net,
            Self::Bus { label, .. } => label,
        }
    }

    pub fn color(&self) -> egui::Color32 {
        match self {
            Self::Logic { color, .. } | Self::Bus { color, .. } => *color,
        }
    }

    /// Height of the row with any member rows it shows.
    pub fn height(&self) -> f32 {
        match self {
            Self::Logic { .. } => LOGIC_ROW_HEIGHT,
            Self::Bus { members, view, .. } => {
                let shown = if view.expanded { members.len() } else { 0 };
                (shown as f32).mul_add(LOGIC_ROW_HEIGHT, BUS_ROW_HEIGHT)
            }
        }
    }
}

/// The most characters any row of `specs` can read out at a cursor, so the
/// gutter's value column fits every value the lanes can show without its
/// width following the cursor. A bus with an unknown or floating bit reads
/// out bit by bit, whatever its radix.
pub fn value_column_chars(specs: &[LaneSpec]) -> usize {
    specs
        .iter()
        .map(|spec| match spec {
            LaneSpec::Logic { .. } => 1,
            LaneSpec::Bus {
                members,
                view,
                names,
                enum_name_chars,
                ..
            } => {
                let width = members.len();
                let named = names
                    .iter()
                    .map(|name| name.name.chars().count())
                    .max()
                    .unwrap_or(0);
                let decimal = |bits: u32| 2_f64.powi(bits as i32).log10().ceil() as usize;
                let word = match view.radix {
                    BusRadix::Binary => width,
                    BusRadix::Octal => 2 + width.div_ceil(3),
                    BusRadix::Hex => 2 + width.div_ceil(4),
                    // Quoted, and a byte that is no printable character is
                    // an escape of four.
                    BusRadix::Ascii => 2 + 4 * width.div_ceil(8),
                    BusRadix::Unsigned => decimal(width as u32),
                    BusRadix::Signed => 1 + decimal(width.saturating_sub(1) as u32),
                };
                let extra = if *enum_name_chars == 0 {
                    0
                } else {
                    enum_name_chars + 3
                };
                word.max(width).saturating_add(extra).max(named)
            }
        })
        .max()
        .unwrap_or(0)
}

/// The rows a strip's lane stack shows, top to bottom.
pub fn lane_specs(model: &StripModel, layout: Option<&EventLaneLayout>) -> Vec<LaneSpec> {
    let Some(lanes) = model.event_lanes.as_deref() else {
        return Vec::new();
    };
    let plotted: Vec<_> = model
        .lane_traces
        .iter()
        .filter(|lane| lane.visible && lane.kind == LaneTraceKind::Logic)
        .collect();
    let users = layout.map_or(&[][..], |layout| layout.user_buses.as_slice());
    let mut by_net = HashMap::new();
    let mut by_signal = HashMap::new();
    if !lanes.buses.is_empty() || !users.is_empty() {
        for (index, lane) in plotted.iter().enumerate() {
            by_net.entry(lane.net.as_str()).or_insert(index);
            if !users.is_empty() {
                by_signal
                    .entry(lane.source_waveform_name.as_str())
                    .or_insert(lane.net.as_str());
            }
        }
    }
    let member = |net: &str| {
        by_net.get(net).map(|&index| {
            let lane = plotted[index];
            LaneMember {
                signal: lane.source_waveform_name.clone(),
                net: lane.net.clone(),
            }
        })
    };
    // A bus is drawn in its MSB's colour.
    let color_of = |members: &[LaneMember]| {
        members
            .first()
            .and_then(|first| by_net.get(first.net.as_str()))
            .map(|&index| plotted[index].color)
    };
    let mut buses: Vec<LaneSpec> = Vec::new();
    let mut labels = HashSet::new();
    let mut push_bus = |buses: &mut Vec<LaneSpec>,
                        label: &str,
                        origin,
                        declared: Option<&BusLane>,
                        members: Vec<LaneMember>| {
        let Some(color) = color_of(&members) else {
            return;
        };
        if !labels.insert(label.to_owned()) {
            return;
        }
        // A bus the reader has not set reads in the radix its declarer
        // stated, if any.
        let unset = BusView {
            radix: declared
                .and_then(BusLane::stated_radix)
                .unwrap_or(BusRadix::Hex),
            ..BusView::default()
        };
        buses.push(LaneSpec::Bus {
            label: label.to_owned(),
            origin,
            color,
            view: layout
                .and_then(|layout| layout.buses.get(label).copied())
                .unwrap_or(unset),
            names: layout.map_or_else(Vec::new, |layout| layout.value_names(label).to_vec()),
            enum_name_chars: declared.map_or(0, BusLane::enum_name_chars),
            members,
        });
    };
    for user in users {
        let members = user
            .members
            .iter()
            .map(|signal| by_signal.get(signal.as_str()).and_then(|net| member(net)))
            .collect::<Option<Vec<_>>>();
        if let Some(members) = members {
            push_bus(&mut buses, &user.name, BusOrigin::User, None, members);
        }
    }
    // A declared bus too large to reassemble shows its members on their own,
    // as the Events sheet does.
    for bus in lanes.buses.iter().filter(|bus| bus.refusal().is_none()) {
        let members = bus
            .members()
            .iter()
            .map(|net| member(net))
            .collect::<Option<Vec<_>>>();
        if let Some(members) = members {
            push_bus(
                &mut buses,
                bus.name(),
                BusOrigin::Declared,
                Some(bus),
                members,
            );
        }
    }
    // The natural order: the columns' own, a bus where its first plotted
    // member falls. Index each member once instead of looking through
    // every bus for every plotted bit.
    let mut grouped = HashSet::new();
    let mut starts = HashMap::<usize, Vec<LaneSpec>>::new();
    for bus in buses {
        if let LaneSpec::Bus { members, .. } = &bus {
            let mut first = usize::MAX;
            for member in members {
                let index = by_net[member.net.as_str()];
                first = first.min(index);
                grouped.insert(plotted[index].net.as_str());
            }
            starts.entry(first).or_default().push(bus);
        }
    }
    let mut natural = Vec::new();
    for (index, lane) in plotted.iter().enumerate() {
        if let Some(rows) = starts.remove(&index) {
            natural.extend(rows);
        }
        if !grouped.contains(lane.net.as_str()) {
            natural.push(LaneSpec::Logic {
                signal: lane.source_waveform_name.clone(),
                net: lane.net.clone(),
                color: lane.color,
            });
        }
    }
    // The rows take the strip's lane hues in their natural order, so moving
    // one recolours none of them.
    if !model.lane_hues.is_empty() {
        for (index, spec) in natural.iter_mut().enumerate() {
            let hue = model.lane_hues[index % model.lane_hues.len()];
            match spec {
                LaneSpec::Logic { color, .. } | LaneSpec::Bus { color, .. } => *color = hue,
            }
        }
    }
    let Some(layout) = layout else {
        return natural;
    };
    // The common case needs neither allocation nor moving rows. Compare borrowed
    // keys so repeated layout and paint passes never clone names to check order.
    fn row_key(row: &LaneSpec) -> (bool, &str) {
        match row {
            LaneSpec::Logic { signal, .. } => (false, signal.as_str()),
            LaneSpec::Bus { label, .. } => (true, label.as_str()),
        }
    }
    fn saved_key(key: &LaneKey) -> (bool, &str) {
        match key {
            LaneKey::Signal(signal) => (false, signal.as_str()),
            LaneKey::Bus(label) => (true, label.as_str()),
        }
    }
    if layout.order.is_empty()
        || natural
            .iter()
            .map(row_key)
            .eq(layout.order.iter().map(saved_key))
    {
        return natural;
    }
    // A stable sort keeps newly plotted lanes in their original order. Removing
    // one row at a time from the front shifted the entire remaining stack.
    let positions: HashMap<_, _> = layout
        .order
        .iter()
        .map(saved_key)
        .zip(0..layout.order.len())
        .rev()
        .collect();
    natural.sort_by_cached_key(|row| positions.get(&row_key(row)).copied().unwrap_or(usize::MAX));
    natural
}

/// Height of a lane stack of `specs`.
pub fn stack_height(specs: &[LaneSpec]) -> f32 {
    specs.iter().map(LaneSpec::height).sum()
}

/// The strip's lanes over `t0 ..= t1`: a stored run's read there, any other run's whole.
pub fn lanes_over(model: &StripModel, (t0, t1): (f64, f64)) -> Option<Arc<EventLanes>> {
    model.event_lanes.as_ref().map(|lanes| lanes.over(t0, t1))
}

/// The strip's lanes where the cursors stand: a stored run's read between them (or at the one
/// that is placed), any other run's whole.
pub fn lanes_at_cursors(model: &StripModel, cursors: CursorPair) -> Option<Arc<EventLanes>> {
    let lanes = model.event_lanes.as_ref()?;
    Some(match (cursors.a, cursors.b) {
        (Some(a), Some(b)) => lanes.over(a.min(b), a.max(b)),
        (Some(t), None) | (None, Some(t)) => lanes.over(t, t),
        (None, None) => Arc::clone(lanes),
    })
}

/// The bits of the window `lanes` were read over, for keys of what is built from them.
fn window_bits(lanes: &EventLanes) -> Option<(u64, u64)> {
    lanes.window().map(|(t0, t1)| (t0.to_bits(), t1.to_bits()))
}

/// Which reader asks for the user buses' words. The lanes drawn over the
/// view and the cursor table's rows read the same row over different windows,
/// and each keeps the word over its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BusReader {
    /// The lane stack drawn on the panes' time axis.
    Lanes,
    /// The cursor table's rows.
    Cursors,
}

/// Each user bus row's word, reassembled from `lanes` once per data version and window; the
/// word `reader` kept over another window is dropped.
pub fn user_bus_lanes(
    derived: &mut DerivedSeries,
    model: &StripModel,
    lanes: &EventLanes,
    specs: &[LaneSpec],
    reader: BusReader,
) -> Vec<Option<Arc<BusLane>>> {
    specs
        .iter()
        .map(|spec| match spec {
            LaneSpec::Bus {
                label,
                origin: BusOrigin::User,
                members,
                ..
            } => {
                let nets: Vec<&str> = members.iter().map(|member| member.net.as_str()).collect();
                let key = stable_hash(&(model.analysis_key, label, &nets, reader));
                // Every member is a plotted logic lane of this run, which is
                // what made the row, so the word always reassembles.
                Some(derived.bus_lane_or(key, window_bits(lanes), || {
                    lanes
                        .user_bus(label, &nets)
                        .unwrap_or_else(|| BusLane::from_logic_lanes(label.clone(), &[]))
                }))
            }
            _ => None,
        })
        .collect()
}

/// The widget rows of `specs`, borrowing the run's lanes and the user buses
/// [`user_bus_lanes`] reassembled. A row whose history is gone is left out.
pub fn lane_rows<'a>(
    lanes: &'a EventLanes,
    specs: &'a [LaneSpec],
    user: &'a [Option<Arc<BusLane>>],
) -> Vec<LaneRow<'a>> {
    specs
        .iter()
        .zip(user)
        .filter_map(|(spec, user)| match spec {
            LaneSpec::Logic { net, color, .. } => lanes.logic(net).map(|lane| LaneRow::Logic {
                lane,
                color: *color,
            }),
            LaneSpec::Bus {
                label,
                origin,
                members,
                view,
                names,
                color,
                ..
            } => {
                let lane = match origin {
                    BusOrigin::Declared => lanes.bus(label)?,
                    BusOrigin::User => user.as_deref()?,
                };
                Some(LaneRow::Bus {
                    lane,
                    radix: view.radix,
                    names,
                    expanded: view.expanded,
                    members: members
                        .iter()
                        .filter_map(|member| lanes.logic(&member.net))
                        .collect(),
                    color: *color,
                })
            }
        })
        .collect()
}

/// The `E()` lanes plotted in `pane`, as step traces on its unit axis
/// through the strip's last instant. A stored run's are read over `view`.
pub fn real_step_traces(
    model: &StripModel,
    pane: &UnitPane,
    view: (f64, f64),
) -> Vec<ResolvedExpr> {
    let Some(lanes) = lanes_over(model, view) else {
        return Vec::new();
    };
    model
        .lane_traces
        .iter()
        .filter(|lane| {
            lane.visible
                && lane.kind == LaneTraceKind::Real
                && model.lane_unit(lane) == pane.quantity_unit()
        })
        .filter_map(|lane| {
            let real = lanes.real(&lane.net)?;
            let end = model
                .x_range
                .map(|range| range.1)
                .or_else(|| lane.x.ends().map(|(_, last)| last))?;
            let key = ResultIdentity::new(model.analysis_key, 0).part((
                &lane.source_waveform_name,
                "step",
                window_bits(&lanes),
            ));
            Some(real_step_trace(real, end, lane.color, key))
        })
        .collect()
}

/// The cursor table's rows for a strip's lanes: what each logic and bus
/// lane reads at A and at B, and each `E()` lane's value, difference and
/// unit. A level or a word has no difference or slope, so those cells say
/// so.
///
/// `lanes` are the strip's where the cursors stand ([`lanes_at_cursors`]), and `user` the user
/// buses reassembled from them.
pub fn lane_readout_rows(
    model: &StripModel,
    lanes: &EventLanes,
    specs: &[LaneSpec],
    user: &[Option<Arc<BusLane>>],
    cursors: CursorPair,
    significant_digits: usize,
    display_name: super::DisplayName<'_>,
) -> Vec<ReadoutRow> {
    let read = |lane: EventLane<'_>, at: Option<f64>| {
        at.and_then(|t| lane.readout_at(t, significant_digits))
            .map_or_else(|| READOUT_ABSENT.to_owned(), |readout| readout.text)
    };
    let rows = lane_rows(lanes, specs, user);
    let mut out: Vec<ReadoutRow> = specs
        .iter()
        .zip(&rows)
        .map(|(spec, row)| {
            let lane = row.event_lane();
            ReadoutRow {
                name: display_name(spec.label()).into_owned(),
                swatch: spec.color(),
                swatch_style: None,
                a: read(lane, cursors.a),
                b: read(lane, cursors.b),
                delta: READOUT_ABSENT.to_owned(),
                slope: READOUT_ABSENT.to_owned(),
            }
        })
        .collect();
    for lane in model
        .lane_traces
        .iter()
        .filter(|lane| lane.visible && lane.kind == LaneTraceKind::Real)
    {
        let Some(real) = lanes.real(&lane.net) else {
            continue;
        };
        let unit = model.lane_unit(lane);
        let value = |at: Option<f64>| at.and_then(|t| real.value_at(t));
        let format = |value: Option<f64>| {
            value.map_or_else(
                || READOUT_ABSENT.to_owned(),
                |value| rspice_ui_kit::plot::fmt_column_reading(value, unit, significant_digits),
            )
        };
        let (a, b) = (value(cursors.a), value(cursors.b));
        out.push(ReadoutRow {
            name: display_name(&lane.source_waveform_name).into_owned(),
            swatch: lane.color,
            swatch_style: None,
            a: format(a),
            b: format(b),
            delta: format(a.zip(b).map(|(a, b)| b - a)),
            slope: READOUT_ABSENT.to_owned(),
        });
    }
    out
}

/// What applying a lane stack's response asks of the host beyond the layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaneRequests {
    /// Move the stepping cursor to this exact event instant.
    pub cursor_to: Option<f64>,
    /// Cross-probe this `D()` signal.
    pub probe: Option<super::logic::LaneProbe>,
    /// Add this expression to the strip: a row drawn as a staircase.
    pub add_expression: Option<String>,
    /// Remove this expression from the strip: the one a row is the lane of.
    pub remove_expression: Option<String>,
}

/// The rows of `specs` that are a `digital()` expression's lane, whose
/// signal is the expression as typed.
pub fn expression_rows(specs: &[LaneSpec]) -> Vec<usize> {
    specs
        .iter()
        .enumerate()
        .filter(|(_, spec)| {
            matches!(spec, LaneSpec::Logic { signal, .. }
                if super::logic::convert::draws_as_logic(signal))
        })
        .map(|(index, _)| index)
        .collect()
}

/// The `analog()` expression that draws a row as a staircase: a net by its
/// `D()` column, a bus by its `D()` name, a `digital()` lane by its own
/// expression.
pub fn analog_expression(spec: &LaneSpec) -> String {
    match spec {
        LaneSpec::Logic { signal, .. } => format!("analog({signal})"),
        LaneSpec::Bus { label, .. } => format!("analog(D({label}))"),
    }
}

/// Apply what the reader asked of the lane stack to `layout`, whose rows
/// `specs` are as drawn, and hand back what only the host can do.
pub fn apply_response(
    layout: &mut EventLaneLayout,
    specs: &[LaneSpec],
    response: LaneStackResponse,
) -> LaneRequests {
    let key = |index: usize| specs.get(index).map(LaneSpec::key);
    if let Some((index, extend)) = response.select
        && let Some(key) = key(index)
    {
        if extend {
            if let Some(held) = layout.selected.iter().position(|held| *held == key) {
                layout.selected.remove(held);
            } else {
                layout.selected.push(key);
            }
        } else {
            layout.selected = vec![key];
        }
    }
    if let Some(index) = response.toggle_expanded
        && let Some(LaneSpec::Bus { label, .. }) = specs.get(index)
    {
        let view = layout.bus_view(label);
        layout.buses.insert(
            label.clone(),
            BusView {
                expanded: !view.expanded,
                ..view
            },
        );
    }
    if let Some((index, radix)) = response.set_radix
        && let Some(LaneSpec::Bus { label, .. }) = specs.get(index)
    {
        let view = layout.bus_view(label);
        layout
            .buses
            .insert(label.clone(), BusView { radix, ..view });
    }
    if let Some((index, names)) = response.set_value_names
        && let Some(LaneSpec::Bus { label, .. }) = specs.get(index)
    {
        if names.is_empty() {
            layout.value_names.remove(label);
        } else {
            layout.value_names.insert(label.clone(), names);
        }
    }
    if let Some(indices) = response.group {
        let members: Vec<String> = indices
            .iter()
            .filter_map(|index| match specs.get(*index) {
                Some(LaneSpec::Logic { signal, .. }) => Some(signal.clone()),
                _ => None,
            })
            .collect();
        if members.len() >= 2 {
            let name = (1..)
                .map(|n| format!("bus{n}"))
                .find(|name| {
                    !layout.user_buses.iter().any(|bus| bus.name == *name)
                        && !specs.iter().any(|spec| spec.label() == name)
                })
                .expect("an unbounded sequence has a free name");
            layout.selected = vec![LaneKey::Bus(name.clone())];
            layout.user_buses.push(UserLaneBus { name, members });
        }
    }
    if let Some(index) = response.ungroup
        && let Some(LaneSpec::Bus {
            label,
            origin: BusOrigin::User,
            ..
        }) = specs.get(index)
    {
        layout.user_buses.retain(|bus| bus.name != *label);
        layout.buses.remove(label);
        layout
            .selected
            .retain(|held| *held != LaneKey::Bus(label.clone()));
    }
    if let Some((index, down)) = response.move_row {
        let mut keys: Vec<LaneKey> = specs.iter().map(LaneSpec::key).collect();
        let to = if down {
            index + 1
        } else {
            index.wrapping_sub(1)
        };
        if index < keys.len() && to < keys.len() {
            keys.swap(index, to);
            layout.order = keys;
        }
    }
    LaneRequests {
        cursor_to: response.cursor_to,
        probe: response.probe,
        add_expression: response
            .analog
            .and_then(|index| specs.get(index))
            .map(analog_expression),
        remove_expression: response
            .remove_expression
            .and_then(|index| specs.get(index))
            .and_then(|spec| match spec {
                LaneSpec::Logic { signal, .. } if super::logic::convert::draws_as_logic(signal) => {
                    Some(signal.clone())
                }
                _ => None,
            }),
    }
}

/// Bring `layout` in line with the rows drawn: the order is theirs, and a
/// selection of a row no longer shown is dropped.
pub fn reconcile(layout: &mut EventLaneLayout, specs: &[LaneSpec]) {
    // A bus first drawn in the radix its declarer stated keeps it as the
    // reader's, so every reading of the bus agrees with the row.
    for spec in specs {
        if let LaneSpec::Bus { label, view, .. } = spec
            && *view != BusView::default()
            && !layout.buses.contains_key(label)
        {
            layout.buses.insert(label.clone(), *view);
        }
    }
    let keys: Vec<LaneKey> = specs.iter().map(LaneSpec::key).collect();
    layout.selected.retain(|held| keys.contains(held));
    if layout.order != keys {
        layout.order = keys;
    }
}

/// The row indices of `layout`'s selection among `specs`, first first.
pub fn selected_rows(layout: &EventLaneLayout, specs: &[LaneSpec]) -> Vec<usize> {
    layout
        .selected
        .iter()
        .filter_map(|key| specs.iter().position(|spec| spec.key() == *key))
        .collect()
}

#[cfg(test)]
mod tests;
