//! A project result document's event lanes: projected into the strip's
//! session layout before the pane is drawn, and kept after it.
//!
//! The document holds a lane as its trace's kind (logic or real), a bus's
//! radix and expansion and the reader's groupings as user buses, and the row
//! order as the pane's event-lane order. A bus the run declared is no column
//! of the source, so the document names it the only way it can: as a user
//! bus over its member traces under the declared `name[msb:lsb]`, written only
//! once the reader reads it in another radix, opens it or names its words.
//!
//! A native mixed run keeps its nets only as event history, so the source has
//! no column and the document no trace for them. The document holds such a
//! net by its `D()` or `E()` name instead: listed in the pane's order while
//! it is plotted, and named as a member of a bus over such nets.
use std::collections::{HashMap, HashSet};

use crate::results::visualization_document::{
    DocumentEdit, EventLaneOrder, EventLaneRef, PaneId, Trace, TraceId, TraceLane, TraceLaneKind,
    UserBus, VisualizationDocument,
};
use crate::state::{AnalysisResult, AnalysisResultPayload};
use rspice_results_ui::signal_index::SignalIndex;
use rspice_results_ui::waves::lanes::{BusView, EventLaneLayout, LaneKey, UserLaneBus};

/// What a run's event history names: its digital and real nets, each
/// declared bus's label with its members' `D()` columns, and the `D()` and
/// `E()` names of the nets the analysis has no column for.
pub(in crate::workbench::documents::result_document) struct EventNames {
    digital: HashSet<String>,
    real: HashSet<String>,
    buses: Vec<(String, Vec<String>)>,
    history_only: Vec<String>,
    /// The same names, to look one up.
    history_set: HashSet<String>,
}

/// Whether `analysis` draws event lanes: whether it keeps an event history.
pub(in crate::workbench::documents::result_document) fn has_event_lanes(
    analysis: &AnalysisResult,
) -> bool {
    matches!(
        analysis.result_payload.as_ref(),
        Some(AnalysisResultPayload::TransientEvents { .. })
    )
}

impl EventNames {
    /// What `analysis`' event history names; with its signal `index`, the
    /// nets it has a column for are found there, not by reading every
    /// column's name.
    pub(in crate::workbench::documents::result_document) fn of(
        analysis: &AnalysisResult,
        index: Option<&SignalIndex>,
    ) -> Option<Self> {
        let Some(AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            digital_buses,
            ..
        }) = analysis.result_payload.as_ref()
        else {
            return None;
        };
        let nets: Vec<String> = digital_traces
            .iter()
            .map(|trace| format!("D({})", trace.node_name))
            .chain(
                real_traces
                    .iter()
                    .map(|trace| format!("E({})", trace.node_name)),
            )
            .collect();
        let names: Vec<&str> = nets.iter().map(String::as_str).collect();
        let held: Vec<bool> = match index {
            Some(index) => index
                .first_columns(&analysis.data, &names)
                .into_iter()
                .map(|column| column.is_some())
                .collect(),
            None => {
                let wanted: HashSet<&str> = names.iter().copied().collect();
                let columns: HashSet<&str> = analysis
                    .waveforms
                    .iter()
                    .map(|waveform| waveform.name.as_str())
                    .filter(|name| wanted.contains(name))
                    .collect();
                names.iter().map(|name| columns.contains(name)).collect()
            }
        };
        let history_only: Vec<String> = nets
            .into_iter()
            .zip(held)
            .filter_map(|(name, held)| (!held).then_some(name))
            .collect();
        Some(Self {
            history_set: history_only.iter().cloned().collect(),
            history_only,
            digital: digital_traces
                .iter()
                .map(|trace| trace.node_name.clone())
                .collect(),
            real: real_traces
                .iter()
                .map(|trace| trace.node_name.clone())
                .collect(),
            buses: digital_buses
                .iter()
                .map(|bus| {
                    (
                        format!("{}[{}:{}]", bus.name, bus.msb, bus.lsb),
                        bus.members.iter().map(|net| format!("D({net})")).collect(),
                    )
                })
                .collect(),
        })
    }

    /// The lane kind a column draws as, when the history records its net.
    fn lane_kind(&self, column: &str) -> Option<TraceLaneKind> {
        let inner = |prefix: &str| {
            column
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(')'))
        };
        if inner("D(").is_some_and(|net| self.digital.contains(net)) {
            Some(TraceLaneKind::Logic)
        } else if inner("E(").is_some_and(|net| self.real.contains(net)) {
            Some(TraceLaneKind::Real)
        } else {
            None
        }
    }

    /// The `D()` and `E()` names of the nets the analysis has no column for.
    pub(in crate::workbench::documents::result_document) fn history_only(&self) -> &[String] {
        &self.history_only
    }

    fn declares(&self, label: &str, members: &[String]) -> bool {
        self.buses
            .iter()
            .any(|(declared, columns)| declared == label && columns == members)
    }

    /// What each bus row would plot. A saved bus definition also holds
    /// radix, expansion and value names while its row is off the plot.
    fn bus_members<'a>(
        &'a self,
        buses: impl Iterator<Item = &'a UserBus>,
    ) -> HashMap<&'a str, &'a [String]> {
        self.buses
            .iter()
            .map(|(label, members)| (label.as_str(), members.as_slice()))
            .chain(
                buses
                    .filter(|bus| !bus.nets.is_empty())
                    .map(|bus| (bus.name.as_str(), bus.nets.as_slice())),
            )
            .collect()
    }
}

/// The column a document trace was provisioned from.
fn column(trace: &Trace) -> &str {
    trace.source_signal().unwrap_or(&trace.label)
}

/// The layout the document records for `pane`, keeping the session's
/// selection, which is the reader's and not the document's. A pane that
/// records no lanes yet takes the session's whole: a view saved from the
/// strip keeps the lanes the reader was looking at.
pub(in crate::workbench::documents::result_document) fn projected_layout(
    document: &VisualizationDocument,
    pane: PaneId,
    names: &EventNames,
    session: Option<&EventLaneLayout>,
) -> EventLaneLayout {
    if let Some(session) = session
        && document.event_lane_order(pane).is_empty()
        && !document.user_buses().iter().any(|bus| bus.pane_id == pane)
    {
        return session.clone();
    }
    let columns: HashMap<TraceId, &str> = document
        .traces()
        .iter()
        .filter(|trace| trace.pane_id == pane)
        .map(|trace| (trace.id, column(trace)))
        .collect();
    let mut layout = EventLaneLayout {
        selected: session
            .map(|layout| layout.selected.clone())
            .unwrap_or_default(),
        ..EventLaneLayout::default()
    };
    layout.order = document
        .event_lane_order(pane)
        .iter()
        .filter_map(|lane| match lane {
            EventLaneRef::Trace { trace_id } => columns
                .get(trace_id)
                .map(|column| LaneKey::Signal((*column).to_owned())),
            EventLaneRef::Bus { name } => Some(LaneKey::Bus(name.clone())),
            // A real net is a step trace, not a row of the stack.
            EventLaneRef::Net { name } => name
                .starts_with("D(")
                .then(|| LaneKey::Signal(name.clone())),
        })
        .collect();
    for bus in document
        .user_buses()
        .iter()
        .filter(|bus| bus.pane_id == pane)
    {
        let Some(members) = bus
            .members
            .iter()
            .map(|id| columns.get(id).map(|column| (*column).to_owned()))
            .chain(bus.nets.iter().map(|net| Some(net.clone())))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        layout.buses.insert(
            bus.name.clone(),
            BusView {
                radix: bus.radix,
                expanded: bus.expanded,
            },
        );
        if !bus.value_names.is_empty() {
            layout
                .value_names
                .insert(bus.name.clone(), bus.value_names.clone());
        }
        if !names.declares(&bus.name, &members) {
            layout.user_buses.push(UserLaneBus {
                name: bus.name.clone(),
                members,
            });
        }
    }
    layout
}

/// The history-only nets the document has on `pane`: those its order lists
/// and the members of the buses in that order. `None` while the pane
/// records no lanes at all, when the reader's own choice stands.
pub(in crate::workbench::documents::result_document) fn plotted_history_nets(
    document: &VisualizationDocument,
    pane: PaneId,
    names: &EventNames,
) -> Option<HashSet<String>> {
    let order = document.event_lane_order(pane);
    let buses: Vec<&UserBus> = document
        .user_buses()
        .iter()
        .filter(|bus| bus.pane_id == pane)
        .collect();
    if order.is_empty() && buses.is_empty() {
        return None;
    }
    let members = names.bus_members(buses.into_iter());
    let mut plotted = HashSet::new();
    for lane in order {
        match lane {
            EventLaneRef::Net { name } => {
                plotted.insert(name.clone());
            }
            EventLaneRef::Bus { name } => {
                if let Some(nets) = members.get(name.as_str()) {
                    plotted.extend(nets.iter().cloned());
                }
            }
            EventLaneRef::Trace { .. } => {}
        }
    }
    plotted.retain(|name| names.history_set.contains(name));
    Some(plotted)
}

/// The edits that bring `pane`'s lanes in the document in line with
/// `layout`, the rows as drawn, and `plotted`, the history-only nets on the
/// plot: each plotted event column's lane kind, the buses, then the order,
/// which lists a plotted history-only net by name. Nothing when they already
/// agree.
pub(in crate::workbench::documents::result_document) fn lane_edits(
    document: &VisualizationDocument,
    pane: PaneId,
    names: &EventNames,
    layout: &EventLaneLayout,
    plotted: &[&str],
) -> Vec<DocumentEdit> {
    let traces: Vec<&Trace> = document
        .traces()
        .iter()
        .filter(|trace| trace.pane_id == pane)
        .collect();
    let history_only = |name: &str| names.history_set.contains(name);
    let mut edits = Vec::new();
    // The first trace of each column, and each trace by its identity.
    let mut by_column: HashMap<&str, &Trace> = HashMap::with_capacity(traces.len());
    for &trace in &traces {
        by_column.entry(column(trace)).or_insert(trace);
    }
    let by_id: HashMap<TraceId, &Trace> = traces.iter().map(|trace| (trace.id, *trace)).collect();
    let trace_of = |column_name: &str| by_column.get(column_name).copied();
    let on_plot: HashSet<&str> = plotted.iter().copied().collect();
    let mut logic: HashSet<TraceId> = HashSet::new();
    for trace in traces.iter().filter(|trace| trace.visible) {
        if let Some(kind) = names.lane_kind(column(trace)) {
            mark(&mut edits, &mut logic, trace, kind);
        }
    }

    // A user bus as the reader grouped it; a declared bus only once it is
    // read other than the default way.
    let mut desired: Vec<UserBus> = Vec::new();
    // Members are all traces, or all nets the source keeps only as history.
    let bus = |name: &str, members: &[String]| -> Option<UserBus> {
        let (members, nets) = match members
            .iter()
            .map(|member| trace_of(member))
            .collect::<Option<Vec<_>>>()
        {
            Some(traces) => (traces.iter().map(|trace| trace.id).collect(), Vec::new()),
            None if members.iter().all(|member| history_only(member)) => {
                (Vec::new(), members.to_vec())
            }
            None => return None,
        };
        let view = layout.bus_view(name);
        Some(UserBus {
            pane_id: pane,
            name: name.to_owned(),
            members,
            nets,
            radix: view.radix,
            expanded: view.expanded,
            value_names: layout.value_names(name).to_vec(),
        })
    };
    for user in &layout.user_buses {
        desired.extend(bus(&user.name, &user.members));
    }
    for (label, members) in &names.buses {
        if layout.bus_view(label) != BusView::default() || !layout.value_names(label).is_empty() {
            desired.extend(bus(label, members));
        }
    }
    for wanted in &desired {
        for member in &wanted.members {
            if let Some(trace) = by_id.get(member)
                && !logic.contains(member)
            {
                mark(&mut edits, &mut logic, trace, TraceLaneKind::Logic);
            }
        }
    }
    let held: Vec<&UserBus> = document
        .user_buses()
        .iter()
        .filter(|bus| bus.pane_id == pane)
        .collect();
    let mut removed: HashSet<&str> = HashSet::new();
    for gone in held
        .iter()
        .filter(|held| !desired.iter().any(|wanted| wanted.name == held.name))
    {
        removed.insert(gone.name.as_str());
        edits.push(DocumentEdit::RemoveUserBus {
            pane_id: pane,
            name: gone.name.clone(),
        });
    }
    let members = names.bus_members(desired.iter());
    let mut order: Vec<EventLaneRef> = layout
        .order
        .iter()
        .filter_map(|key| match key {
            LaneKey::Signal(signal) if history_only(signal) => on_plot
                .contains(signal.as_str())
                .then(|| EventLaneRef::Net {
                    name: signal.clone(),
                }),
            LaneKey::Signal(signal) => trace_of(signal)
                .filter(|trace| logic.contains(&trace.id))
                .map(|trace| EventLaneRef::Trace { trace_id: trace.id }),
            // The browser may have unticked a bit since the last draw.
            // A stale bus row would plot it again on the next projection.
            // Keep the remaining bits as individual rows below.
            LaneKey::Bus(name) => members
                .get(name.as_str())
                .is_none_or(|nets| {
                    nets.iter()
                        .all(|net| !history_only(net) || on_plot.contains(net.as_str()))
                })
                .then(|| EventLaneRef::Bus { name: name.clone() }),
        })
        .collect();
    // A net ticked since the lanes were last drawn has no row yet. It is
    // listed after the rows, so the document keeps it on the plot until the
    // stack draws it where it falls; left out, the view would take it off
    // again before it was ever drawn.
    let in_rows: HashSet<&str> = order
        .iter()
        .flat_map(|lane| -> Vec<&str> {
            match lane {
                EventLaneRef::Net { name } => vec![name.as_str()],
                EventLaneRef::Bus { name } => members
                    .get(name.as_str())
                    .into_iter()
                    .flat_map(|nets| nets.iter().map(String::as_str))
                    .collect(),
                EventLaneRef::Trace { .. } => Vec::new(),
            }
        })
        .collect();
    let unlisted: Vec<EventLaneRef> = plotted
        .iter()
        .filter(|name| name.starts_with("D(") && !in_rows.contains(**name))
        .map(|name| EventLaneRef::Net {
            name: (*name).to_owned(),
        })
        .collect();
    order.extend(unlisted);
    for wanted in desired {
        if !held.iter().any(|held| **held == wanted) {
            edits.push(DocumentEdit::DefineUserBus(wanted));
        }
    }
    // A plotted real net is a step trace, in no row, and is listed after
    // the rows so the document still knows it is on the pane.
    order.extend(
        plotted
            .iter()
            .filter(|name| name.starts_with("E("))
            .map(|name| EventLaneRef::Net {
                name: (*name).to_owned(),
            }),
    );
    // Removing a user bus takes its row out of the order too. A declared bus
    // read the default way again is still a row, the one that keeps its
    // members on the plot, so the order is compared with what the document
    // holds once the removals are made.
    let held_order = document.event_lane_order(pane).iter().filter(
        |lane| !matches!(lane, EventLaneRef::Bus { name } if removed.contains(name.as_str())),
    );
    if !order.iter().eq(held_order) {
        edits.push(DocumentEdit::SetEventLaneOrder(EventLaneOrder {
            pane_id: pane,
            lanes: order,
        }));
    }
    edits
}

/// Record `trace` as a lane of `kind` when the document still holds it as a
/// value trace, and note the logic lanes an order or a bus may name.
fn mark(
    edits: &mut Vec<DocumentEdit>,
    logic: &mut HashSet<TraceId>,
    trace: &Trace,
    kind: TraceLaneKind,
) {
    if kind == TraceLaneKind::Logic {
        logic.insert(trace.id);
    }
    if trace.lane.kind == TraceLaneKind::Value {
        edits.push(DocumentEdit::SetTraceLane {
            trace_id: trace.id,
            lane: TraceLane { kind, ..trace.lane },
        });
    }
}
