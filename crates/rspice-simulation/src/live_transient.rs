//! Stateful publication and bounded delivery of accepted transient samples.
//!
//! Native and browser hosts share event-change tracking, sparse current updates
//! and queue retention. Complete terminal results remain on their own path.

use std::sync::{Arc, Mutex};

mod impulses;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod packed;
#[cfg(not(target_arch = "wasm32"))]
pub use crate::engine_bridge::live::{LiveRows, open_live_rows};
pub use impulses::{
    CurrentImpulseBuffer, CurrentImpulseDelta, CurrentImpulseUpdate, LiveTransientQueue,
    VoltageImpulseBuffer, VoltageImpulseDelta, VoltageImpulseUpdate,
};
use impulses::{PublishedCurrentImpulses, PublishedVoltageImpulses};

/// Maximum UI-only transient deltas waiting for an application frame.
///
/// The solver owns the authoritative full result. This queue exists only for
/// live presentation, so a background tab or suspended browser must not let it
/// grow to the full multi-million-point analysis ceiling. When it fills, the
/// oldest undisplayed point is replaced by newer evidence; terminal retention
/// remains lossless and atomically replaces the live document.
const MAX_PENDING_LIVE_TRANSIENT_SAMPLES: usize = 8_192;
const MAX_PENDING_LIVE_EVENT_POINTS: usize = 8_192;
fn event_delivery_complete_default() -> bool {
    true
}

/// One fully accepted transient point published by the engine while the
/// producing analysis is still running. Only retained analog traces are
/// included, so the message is compact and has the same names as the final
/// result conversion.
///
/// Event fields carry newly accepted transitions on their own time axes.
/// Legacy endpoint-only producers are change-compressed at the sample time.
/// Delivery limits are explicit, so a preview cannot imply continuous history
/// after an event was dropped.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientSampleDelta {
    /// False means live event history lost data; terminal retention is unaffected.
    #[serde(default = "event_delivery_complete_default")]
    pub event_delivery_complete: bool,
    pub time: f64,
    pub waveforms: Vec<TransientWaveformSample>,
    /// Digital changes accepted by this sample, with independent timestamps.
    #[serde(default)]
    pub events: Vec<TransientDigitalEventSample>,
    /// Real-valued changes accepted by this sample, with independent timestamps.
    #[serde(default)]
    pub real_events: Vec<TransientRealEventSample>,
    /// The run's digital bus declarations, published once.
    ///
    /// The table is run-constant — the engine hands the same borrowed slice
    /// at every accepted point — so it rides the first message that can name
    /// its members and is empty on every one after. Repeating it would cost a
    /// name per member per step to say what the first message already said.
    #[serde(default)]
    pub buses: Vec<TransientDigitalBusSample>,
    /// Newly accepted charge observations, independently timed and sequenced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_impulses: Option<CurrentImpulseDelta>,
    /// Newly accepted voltage actions, with independent delivery coverage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voltage_impulses: Option<VoltageImpulseDelta>,
    /// The analog points the live queue let go of just before this one, while its host was too
    /// busy to take them: a gap in the live trace. The finished run keeps every point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_before: Option<DroppedSamples>,
}

/// Accepted points a live queue let go of: how many, and the times of the first and the last.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DroppedSamples {
    pub count: u64,
    pub first_s: f64,
    pub last_s: f64,
}

impl TransientSampleDelta {
    /// A point at `time` that carries nothing else.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn at(time: f64) -> Self {
        Self {
            event_delivery_complete: true,
            time,
            waveforms: Vec::new(),
            events: Vec::new(),
            real_events: Vec::new(),
            buses: Vec::new(),
            current_impulses: None,
            voltage_impulses: None,
            dropped_before: None,
        }
    }

    /// Whether the point carries no value, event, bus or charge: a point whose analog values the
    /// host reads from the run's segment and which changed nothing else.
    fn carries_nothing(&self) -> bool {
        self.event_delivery_complete
            && self.waveforms.is_empty()
            && self.events.is_empty()
            && self.real_events.is_empty()
            && self.buses.is_empty()
            && self.current_impulses.is_none()
            && self.voltage_impulses.is_none()
    }
}

/// Whether the transient solving on this thread writes a segment its host reads live.
#[cfg(not(target_arch = "wasm32"))]
fn analog_rows_in_segment() -> bool {
    crate::results_store::live_segment_written()
}

#[cfg(target_arch = "wasm32")]
fn analog_rows_in_segment() -> bool {
    false
}

/// One digital bus a run declared, as it crosses to the live viewer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientDigitalBusSample {
    pub name: String,
    pub msb: i64,
    pub lsb: i64,
    /// Member node names, declared MSB first — the engine's node ids resolved
    /// through the run's node table, because a live viewer holds names.
    pub members: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "rspice_core::engine::WordCoding::is_unstated"
    )]
    pub coding: rspice_core::engine::WordCoding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<std::sync::Arc<rspice_core::engine::packed_word::PackedWordLayout>>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientWaveformSample {
    pub name: Arc<str>,
    pub value: f64,
    pub y_unit: Arc<str>,
}

/// One digital event node's newly committed value.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientDigitalEventSample {
    /// Physical event time; omitted legacy messages use the enclosing sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_s: Option<f64>,
    pub name: String,
    /// XSPICE 12-state event code, the same encoding the terminal result's
    /// event evidence carries.
    pub value_code: u8,
}

/// One real-valued event node's newly committed value at an accepted point.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientRealEventSample {
    /// Physical event time; omitted legacy messages use the enclosing sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_s: Option<f64>,
    pub name: String,
    pub value: f64,
}

/// A run's live sample publisher, shared by queue and callback delivery.
/// Construct one for each run so event and impulse cursors start empty.
pub struct LiveTransientPublisher {
    transient_samples: Option<Arc<Mutex<LiveTransientQueue>>>,
    transient_sample_observer: Option<TransientSampleObserver>,
    published_events: Mutex<PublishedEventValues>,
}

pub type TransientSampleObserver = fn(TransientSampleDelta);

impl LiveTransientPublisher {
    pub fn new(
        transient_samples: Option<Arc<Mutex<LiveTransientQueue>>>,
        transient_sample_observer: Option<TransientSampleObserver>,
    ) -> Self {
        Self {
            transient_samples,
            transient_sample_observer,
            published_events: Mutex::default(),
        }
    }

    pub fn observe(&self, sample: rspice_core::abort_signal::TransientSample<'_>) {
        if self.transient_samples.is_none() && self.transient_sample_observer.is_none() {
            return;
        }
        let time = sample.time;
        // A transient writing a segment its host reads live sends no analog values: the host
        // draws them from the segment, and only events and charge travel here.
        let analog = !analog_rows_in_segment();
        let mut waveforms = Vec::with_capacity(if analog { sample.row.values.len() } else { 0 });
        for (index, value) in sample.row.node_voltages().filter(|_| analog) {
            let name = sample.node_names.get(index).map_or_else(
                || (index + 1).to_string().into(),
                |name| name.as_str().into(),
            );
            waveforms.push(TransientWaveformSample {
                name,
                value,
                y_unit: "V".into(),
            });
        }
        for (index, value) in sample.row.branch_currents().filter(|_| analog) {
            let branch = sample
                .branch_names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("branch{}", index + 1));
            let name = if branch.len() >= 3
                && (branch.starts_with("I(") || branch.starts_with("i("))
                && branch.ends_with(')')
            {
                branch.into()
            } else {
                format!("I({branch})").into()
            };
            waveforms.push(TransientWaveformSample {
                name,
                value,
                y_unit: "A".into(),
            });
        }
        let (events, real_events, event_delivery_complete) = self.changed_event_values(&sample);
        let buses = self.declared_buses(&sample);
        let current_impulses = match self.published_events.lock() {
            Ok(mut published) => published.currents.publish(&sample),
            Err(poisoned) => poisoned.into_inner().currents.publish(&sample),
        };
        let voltage_impulses = match self.published_events.lock() {
            Ok(mut published) => published.voltages.publish(&sample),
            Err(poisoned) => poisoned.into_inner().voltages.publish(&sample),
        };
        let delta = TransientSampleDelta {
            dropped_before: None,
            event_delivery_complete,
            time,
            waveforms,
            events,
            real_events,
            buses,
            current_impulses,
            voltage_impulses,
        };
        if !analog && delta.carries_nothing() {
            return;
        }
        if let Some(samples) = &self.transient_samples {
            push_live_transient_sample(samples, delta.clone());
        }
        if let Some(observer) = self.transient_sample_observer {
            observer(delta);
        }
    }
}

/// The last event value this run published for each node, so an accepted
/// point can report changes instead of the whole committed state.
///
/// One signal serves one analysis — `run_simulation_thread` builds it after
/// the deck is prepared and drops it when the engine returns — so the map is
/// empty at the first accepted point of every run without being cleared.
/// [`AbortSignal`](rspice_core::abort_signal::AbortSignal) observes through a
/// shared reference, hence the lock; it is uncontended, because only the
/// solver thread reports samples.
#[derive(Debug, Default)]
struct PublishedEventValues {
    currents: PublishedCurrentImpulses,
    voltages: PublishedVoltageImpulses,
    digital: std::collections::HashMap<rspice_core::NodeId, u8>,
    real: std::collections::HashMap<rspice_core::NodeId, u64>,
    /// Whether this run has already published its bus declarations.
    buses: bool,
    events_lost: bool,
}

/// The netlist name of an event node, or `None` when the node table does not
/// cover it. Event values are keyed by node id, where ground is zero and never
/// appears, so `node_names[node_id - 1]` is the node's name.
fn event_node_name(node_names: &[String], node: rspice_core::NodeId) -> Option<&str> {
    node_names
        .get(node.checked_sub(1)?)
        .map(String::as_str)
        .filter(|name| !name.trim().is_empty())
}

pub fn push_live_transient_sample(
    samples: &Arc<Mutex<LiveTransientQueue>>,
    delta: TransientSampleDelta,
) {
    let mut samples = match samples.lock() {
        Ok(samples) => samples,
        Err(poisoned) => poisoned.into_inner(),
    };
    samples.push(delta);
}

impl LiveTransientPublisher {
    /// The event nodes whose committed value differs from the one this run
    /// last published, and the record of what was published updated to match.
    ///
    /// A node the node table cannot name is skipped without being recorded:
    /// it stays a candidate, so the first accepted point at which a name does
    /// resolve reports it rather than treating it as already seen.
    fn changed_event_values(
        &self,
        sample: &rspice_core::abort_signal::TransientSample<'_>,
    ) -> (
        Vec<TransientDigitalEventSample>,
        Vec<TransientRealEventSample>,
        bool,
    ) {
        use rspice_core::abort_signal::{TransientEventChange, TransientEventValue};
        let endpoint = sample.time;
        let mut published = match self.published_events.lock() {
            Ok(published) => published,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut events = Vec::new();
        let mut real_events = Vec::new();
        let mut publish = |change: TransientEventChange| {
            let Some(name) = event_node_name(sample.node_names, change.node) else {
                return;
            };
            if !change.time.is_finite() || change.time < 0.0 || change.time > endpoint {
                published.events_lost = true;
                return;
            }
            if events.len() + real_events.len() >= MAX_PENDING_LIVE_EVENT_POINTS {
                published.events_lost = true;
                return;
            }
            match change.value {
                TransientEventValue::Digital(code) => {
                    if code.0 > 12 {
                        published.events_lost = true;
                        return;
                    }
                    if published.digital.insert(change.node, code.0) != Some(code.0) {
                        events.push(TransientDigitalEventSample {
                            time_s: Some(change.time),
                            name: name.to_owned(),
                            value_code: code.0,
                        });
                    }
                }
                TransientEventValue::Real(value) => {
                    if !value.is_finite() {
                        published.events_lost = true;
                        return;
                    }
                    if published.real.insert(change.node, value.to_bits()) != Some(value.to_bits())
                    {
                        real_events.push(TransientRealEventSample {
                            time_s: Some(change.time),
                            name: name.to_owned(),
                            value,
                        });
                    }
                }
            }
        };
        if let Some(changes) = sample.event_changes {
            for &change in changes {
                publish(change);
            }
        } else {
            for &(node, code) in sample.digital_values {
                publish(TransientEventChange {
                    time: endpoint,
                    node,
                    value: TransientEventValue::Digital(code),
                });
            }
            for &(node, value) in sample.real_values {
                publish(TransientEventChange {
                    time: endpoint,
                    node,
                    value: TransientEventValue::Real(value),
                });
            }
        }
        (events, real_events, !published.events_lost)
    }

    /// The run's bus declarations, the first time they can be stated.
    ///
    /// The engine's table names members by node id; a live message names them
    /// the way the terminal evidence does, so a bus whose members the node
    /// table cannot name yet is not published *and not recorded* — the next
    /// accepted point tries again rather than the run losing its table to one
    /// early sample.
    fn declared_buses(
        &self,
        sample: &rspice_core::abort_signal::TransientSample<'_>,
    ) -> Vec<TransientDigitalBusSample> {
        if sample.digital_buses.is_empty() {
            return Vec::new();
        }
        let mut published = match self.published_events.lock() {
            Ok(published) => published,
            Err(poisoned) => poisoned.into_inner(),
        };
        if published.buses {
            return Vec::new();
        }
        let mut buses = Vec::with_capacity(sample.digital_buses.len());
        for bus in sample.digital_buses {
            let mut members = Vec::with_capacity(bus.members.len());
            for &node in &bus.members {
                let Some(name) = event_node_name(sample.node_names, node) else {
                    return Vec::new();
                };
                members.push(name.to_owned());
            }
            buses.push(TransientDigitalBusSample {
                name: bus.name.clone(),
                msb: bus.msb,
                lsb: bus.lsb,
                members,
                coding: bus.coding,
                layout: bus.layout.clone(),
            });
        }
        published.buses = true;
        buses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publisher_streams_live_current_impulses_as_sparse_accepted_suffixes() {
        use rspice_core::{CurrentImpulseOwner, CurrentImpulsePoint, CurrentImpulseTrace};
        let samples = Arc::new(Mutex::new(LiveTransientQueue::default()));
        let signal = LiveTransientPublisher::new(Some(Arc::clone(&samples)), None);
        let mut traces = vec![CurrentImpulseTrace {
            derivatives: Vec::new(),
            owner: CurrentImpulseOwner::DeviceLead {
                device_name: "Q1".into(),
                parameter: "ic".into(),
            },
            complete: true,
            points: vec![],
        }];
        let mut received = CurrentImpulseBuffer::default();
        for index in 0..4 {
            if index == 1 || index == 3 {
                traces[0].points.push(CurrentImpulsePoint {
                    time: index as f64 - 0.2,
                    charge_coulombs: if index == 1 { -0.002 } else { 0.004 },
                });
            }
            LiveTransientPublisher::observe(
                &signal,
                rspice_core::abort_signal::TransientSample {
                    event_changes: None,
                    time: index as f64,
                    start: 0.0,
                    points: 2,
                    node_names: &[],
                    branch_names: &[],
                    row: rspice_core::abort_signal::TransientRow::default(),
                    voltage_impulses: None,
                    current_impulses: Some(&traces),
                    digital_values: &[],
                    digital_buses: &[],
                    real_values: &[],
                },
            );
            let mut drained = samples.lock().unwrap().drain();
            let delta = drained.pop().unwrap().current_impulses.unwrap();
            if index == 2 {
                assert!(
                    delta.traces.is_empty(),
                    "unchanged cumulative history is not retransmitted"
                );
            }
            if index == 3 {
                assert_eq!(
                    delta.traces[0].points.len(),
                    1,
                    "only the new suffix crosses the boundary"
                );
            }
            received.ingest(delta);
        }
        let history = received.history().unwrap();
        history.validate().unwrap();
        assert!(history.delivery_complete);
        assert_eq!(history.traces, traces);
    }

    #[test]
    fn publisher_publishes_only_the_latest_committed_transient_point() {
        let samples = Arc::new(Mutex::new(LiveTransientQueue::default()));
        let signal = LiveTransientPublisher::new(Some(Arc::clone(&samples)), None);
        let result = rspice_core::engine::TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 2.5e-9],
            step_sizes: vec![0.0, 2.5e-9],
            voltages: vec![vec![0.0, 1.25], Vec::new()],
            branch_currents: vec![vec![0.0, -2.0e-3]],
            num_nodes: 2,
            node_names: vec!["out".to_owned(), "discarded".to_owned()],
            branch_names: vec!["V1".to_owned()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        LiveTransientPublisher::observe(
            &signal,
            rspice_core::abort_signal::TransientSample {
                event_changes: None,
                time: 2.5e-9,
                start: 0.0,
                points: 2,
                node_names: &result.node_names,
                branch_names: &result.branch_names,
                // The row a run that saves `out` and `I(V1)` but not
                // `discarded` writes at its second point.
                row: rspice_core::abort_signal::TransientRow {
                    values: &[1.25, -2.0e-3],
                    voltage_nodes: &[0],
                    current_branches: &[0],
                },
                voltage_impulses: result.voltage_impulses.as_deref(),
                current_impulses: result.current_impulses.as_deref(),
                digital_values: &[],
                digital_buses: &[],
                real_values: &[],
            },
        );

        let sample = samples.lock().unwrap().drain().remove(0);
        assert_eq!(sample.time, 2.5e-9);
        assert_eq!(sample.waveforms.len(), 2);
        assert_eq!(&*sample.waveforms[0].name, "out");
        assert_eq!(sample.waveforms[0].value, 1.25);
        assert_eq!(&*sample.waveforms[0].y_unit, "V");
        assert_eq!(&*sample.waveforms[1].name, "I(V1)");
        assert_eq!(sample.waveforms[1].value, -2.0e-3);
        assert_eq!(&*sample.waveforms[1].y_unit, "A");
        assert!(sample.events.is_empty());
        assert!(sample.real_events.is_empty());
    }

    #[test]
    fn publisher_publishes_event_nodes_only_when_their_value_changes() {
        use rspice_core::abort_signal::{DigitalEventCode, TransientSample};

        let samples = Arc::new(Mutex::new(LiveTransientQueue::default()));
        let signal = LiveTransientPublisher::new(Some(Arc::clone(&samples)), None);
        let node_names = vec!["clk".to_owned(), "d".to_owned(), "vsense".to_owned()];
        // Node 4 has no entry in the node table, so it cannot be named and is
        // never reported; nodes 1 and 2 are digital, node 3 is real-valued.
        let observe = |time: &[f64],
                       digital: &[(rspice_core::NodeId, DigitalEventCode)],
                       real: &[(rspice_core::NodeId, f64)]| {
            signal.observe(TransientSample {
                event_changes: None,
                time: *time.last().unwrap(),
                start: time[0],
                points: time.len(),
                node_names: &node_names,
                branch_names: &[],
                // `clk` is the one saved voltage.
                row: rspice_core::abort_signal::TransientRow {
                    values: &[0.0],
                    voltage_nodes: &[0],
                    current_branches: &[],
                },
                voltage_impulses: None,
                current_impulses: None,
                digital_values: digital,
                digital_buses: &[],
                real_values: real,
            });
        };

        observe(
            &[0.0],
            &[(1, DigitalEventCode(0)), (2, DigitalEventCode(12))],
            &[(3, 1.5), (4, 2.5)],
        );
        observe(
            &[0.0, 1.0e-9],
            &[(1, DigitalEventCode(0)), (2, DigitalEventCode(12))],
            &[(3, 1.5), (4, 2.5)],
        );
        observe(
            &[0.0, 1.0e-9, 2.0e-9],
            &[(1, DigitalEventCode(1)), (2, DigitalEventCode(12))],
            &[(3, 1.5), (4, 9.0)],
        );

        let queued = samples.lock().expect("live queue").drain();
        assert_eq!(queued.len(), 3);

        assert_eq!(
            queued[0].events,
            vec![
                TransientDigitalEventSample {
                    time_s: Some(0.0),
                    name: "clk".to_owned(),
                    value_code: 0,
                },
                TransientDigitalEventSample {
                    time_s: Some(0.0),
                    name: "d".to_owned(),
                    value_code: 12,
                },
            ]
        );
        assert_eq!(
            queued[0].real_events,
            vec![TransientRealEventSample {
                time_s: Some(0.0),
                name: "vsense".to_owned(),
                value: 1.5,
            }]
        );

        assert!(
            queued[1].events.is_empty() && queued[1].real_events.is_empty(),
            "an unchanged committed state must publish nothing"
        );

        assert_eq!(
            queued[2].events,
            vec![TransientDigitalEventSample {
                time_s: Some(2.0e-9),
                name: "clk".to_owned(),
                value_code: 1,
            }]
        );
        assert!(
            queued[2].real_events.is_empty(),
            "the only real node that changed has no name in the node table"
        );
    }

    #[test]
    fn live_event_changes_keep_every_physical_time_and_report_queue_loss() {
        use rspice_core::abort_signal::{
            DigitalEventCode, TransientEventChange, TransientEventValue, TransientSample,
        };
        let queue = Arc::new(Mutex::new(LiveTransientQueue::default()));
        let publisher = LiveTransientPublisher::new(Some(queue.clone()), None);
        let names = vec!["q".into(), "r".into(), "excluded".into()];
        let changes: Vec<_> = (0..4)
            .flat_map(|index| {
                [
                    TransientEventChange {
                        time: index as f64 * 0.25,
                        node: 1,
                        value: TransientEventValue::Digital(DigitalEventCode((index % 2) as u8)),
                    },
                    TransientEventChange {
                        time: index as f64 * 0.25,
                        node: 2,
                        value: TransientEventValue::Real(index as f64),
                    },
                ]
            })
            .collect();
        publisher.observe(TransientSample {
            time: 1.0,
            start: 1.0,
            points: 1,
            node_names: &names,
            branch_names: &[],
            row: rspice_core::abort_signal::TransientRow::default(),
            current_impulses: None,
            voltage_impulses: None,
            event_changes: Some(&changes),
            digital_values: &[(1, DigitalEventCode(1)), (3, DigitalEventCode(1))],
            real_values: &[(2, 3.0)],
            digital_buses: &[],
        });
        let delivered = queue.lock().unwrap().drain().remove(0);
        assert!(delivered.event_delivery_complete);
        assert_eq!(
            delivered
                .events
                .iter()
                .map(|event| (event.time_s.unwrap(), event.value_code))
                .collect::<Vec<_>>(),
            vec![(0.0, 0), (0.25, 1), (0.5, 0), (0.75, 1)]
        );
        assert_eq!(
            delivered
                .real_events
                .iter()
                .map(|event| (event.time_s.unwrap(), event.value))
                .collect::<Vec<_>>(),
            vec![(0.0, 0.0), (0.25, 1.0), (0.5, 2.0), (0.75, 3.0)]
        );
        assert!(
            delivered.events.iter().all(|event| event.name == "q"),
            "the unretained snapshot must not leak into live history"
        );
        let wire = serde_json::to_string(&delivered).unwrap();
        assert_eq!(
            serde_json::from_str::<TransientSampleDelta>(&wire).unwrap(),
            delivered
        );
        let legacy: TransientDigitalEventSample =
            serde_json::from_str(r#"{"name":"q","value_code":1}"#).unwrap();
        assert_eq!(legacy.time_s, None);

        let mut queue = LiveTransientQueue::default();
        for batch in 0..2 {
            let mut message = delivered.clone();
            message.time = (batch + 1) as f64 * 5000.0;
            message.real_events.clear();
            message.events = (0..5000)
                .map(|index| TransientDigitalEventSample {
                    time_s: Some((batch * 5000 + index) as f64),
                    name: "q".into(),
                    value_code: (index % 2) as u8,
                })
                .collect();
            queue.push(message);
        }
        let retained = queue.drain();
        assert_eq!(
            retained.len(),
            1,
            "event point capacity bounds batches independently of analog point count"
        );
        assert!(
            !retained[0].event_delivery_complete,
            "lost transitions must not look like complete delivery"
        );
        queue.clear();
        queue.push(delivered);
        assert!(queue.drain()[0].event_delivery_complete);
    }

    #[test]
    fn live_transient_queue_is_bounded_for_suspended_ui_consumers() {
        let samples = Arc::new(Mutex::new(LiveTransientQueue::default()));
        for index in 0..MAX_PENDING_LIVE_TRANSIENT_SAMPLES + 17 {
            push_live_transient_sample(
                &samples,
                TransientSampleDelta {
                    dropped_before: None,
                    event_delivery_complete: true,
                    voltage_impulses: None,
                    current_impulses: None,
                    time: index as f64,
                    waveforms: Vec::new(),
                    events: Vec::new(),
                    real_events: Vec::new(),
                    buses: Vec::new(),
                },
            );
        }

        let samples = samples.lock().expect("live queue");
        assert_eq!(samples.samples.len(), MAX_PENDING_LIVE_TRANSIENT_SAMPLES);
        assert_eq!(samples.samples.front().expect("oldest retained").time, 17.0);
        assert_eq!(
            samples.samples.back().expect("latest retained").time,
            (MAX_PENDING_LIVE_TRANSIENT_SAMPLES + 16) as f64
        );
    }

    #[test]
    fn an_overflowing_queue_names_the_points_it_let_go_of_on_the_first_point_it_kept() {
        let samples = Arc::new(Mutex::new(LiveTransientQueue::default()));
        let point = |time: f64| TransientSampleDelta {
            dropped_before: None,
            event_delivery_complete: true,
            voltage_impulses: None,
            current_impulses: None,
            time,
            waveforms: vec![TransientWaveformSample {
                name: "out".into(),
                value: time,
                y_unit: "V".into(),
            }],
            events: Vec::new(),
            real_events: Vec::new(),
            buses: Vec::new(),
        };
        for index in 0..MAX_PENDING_LIVE_TRANSIENT_SAMPLES + 17 {
            push_live_transient_sample(&samples, point(index as f64));
        }
        let drained = samples.lock().expect("live queue").drain();
        assert_eq!(
            drained[0].dropped_before,
            Some(DroppedSamples {
                count: 17,
                first_s: 0.0,
                last_s: 16.0,
            })
        );
        assert!(
            drained[1..]
                .iter()
                .all(|point| point.dropped_before.is_none())
        );
        // The next drain starts clean.
        push_live_transient_sample(&samples, point(1e6));
        let drained = samples.lock().expect("live queue").drain();
        assert_eq!(drained[0].dropped_before, None);
    }
}
