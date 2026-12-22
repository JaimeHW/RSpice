//! Where each net the HDL half of a circuit publishes reads its value.
//!
//! An accepted point publishes the nets that changed since the last one, and
//! asks for each by name. [`CircuitData::append_mixed_digital_snapshot`]
//! answers for all of them at once, by walking every module's boundary; this
//! is the same answer for one net, looked up. The wiring is fixed once the
//! circuit is elaborated, so the lookup is built once per run, and debug
//! builds hold every accepted point's answers against the walk's.
use crate::circuit::{CircuitData, NodeId};
use crate::xspice::verilog::BoundaryBitSource;
use crate::xspice::{DigitalState, DigitalStrength, DigitalValue};
use rspice_veriloga::canonical_ir::ids::DigitalSignalId;
use rspice_veriloga::four_state::FourStateBit;

/// What a net carries, in the precedence
/// [`CircuitData::append_mixed_digital_snapshot`] states.
#[derive(Debug, Clone, Copy)]
enum DigitalSource {
    /// The value event net `0` of the shared store resolved to.
    EventNet(usize),
    /// A bit one module drives onto the net or reads off it.
    Boundary {
        host: u32,
        signal: DigitalSignalId,
        bit: u32,
    },
}

/// The nets the HDL half publishes, each with where it reads its value.
#[derive(Debug, Clone, Default)]
pub(in crate::circuit) struct PublishedHdlNets {
    /// Ascending by net, and per net by precedence.
    digital: Vec<(NodeId, DigitalSource)>,
    /// Ascending by net.
    real: Vec<(NodeId, DigitalSignalId)>,
}

impl PublishedHdlNets {
    fn new(circuit: &CircuitData) -> Self {
        let scheduler = &circuit.scheduler;
        let Some(coordinator) = &scheduler.mixed_digital_coordinator else {
            return Self::default();
        };
        let mut digital: Vec<_> = coordinator
            .event_net_nodes()
            .map(|(node, net)| (node, 0u8, DigitalSource::EventNet(net)))
            .collect();
        let mut real: Vec<_> = coordinator
            .real_event_net_nodes()
            .map(|(node, signal)| (node, 0u8, signal))
            .collect();
        if let Some(bindings) = &scheduler.mixed_xspice_bindings {
            let nets: std::collections::BTreeMap<_, _> = coordinator.event_net_nodes().collect();
            for host in &circuit.mixed_signal_hosts {
                host.traced_port_endpoints(|deck, endpoint| {
                    if bindings.code_model_drives(endpoint)
                        && let Some(&net) = nets.get(&endpoint)
                    {
                        digital.push((deck, 0, DigitalSource::EventNet(net)));
                    }
                });
            }
        }
        let endpoints: std::collections::BTreeMap<_, _> =
            coordinator.real_event_net_nodes().collect();
        for (index, host) in circuit.mixed_signal_hosts.iter().enumerate() {
            let rank = |source| match source {
                BoundaryBitSource::Driven => 1,
                BoundaryBitSource::Sampled => 2,
            };
            host.boundary_trace_bindings(|node, signal, bit, source| {
                let host = index as u32;
                digital.push((
                    node,
                    rank(source),
                    DigitalSource::Boundary { host, signal, bit },
                ));
            });
            host.real_boundary_trace_bindings(|node, endpoint, source| {
                if let Some(&signal) = endpoints.get(&endpoint) {
                    real.push((node, rank(source), signal));
                }
            });
        }
        // Stable: of equal claims the first enumerated wins.
        digital.sort_by_key(|&(node, rank, _)| (node, rank));
        real.sort_by_key(|&(node, rank, _)| (node, rank));
        real.dedup_by_key(|&mut (node, ..)| node);
        Self {
            digital: digital
                .into_iter()
                .filter(|&(node, ..)| node > 0)
                .map(|(node, _, source)| (node, source))
                .collect(),
            real: real
                .into_iter()
                .map(|(node, _, signal)| (node, signal))
                .collect(),
        }
    }
}

impl CircuitData {
    /// Look the published HDL nets up from now on. Called when a run
    /// configures its traces, which is after elaboration.
    pub(in crate::circuit) fn prepare_published_hdl_nets(&mut self) {
        self.scheduler.published_hdl_nets = PublishedHdlNets::new(self);
    }

    /// The value the HDL half publishes for digital net `node`, if it
    /// publishes that net.
    pub(in crate::circuit) fn published_hdl_digital_value(
        &self,
        node: NodeId,
    ) -> Option<DigitalValue> {
        let nets = &self.scheduler.published_hdl_nets.digital;
        let coordinator = self.scheduler.mixed_digital_coordinator.as_ref()?;
        let first = nets.partition_point(|&(other, _)| other < node);
        nets[first..]
            .iter()
            .take_while(|&&(other, _)| other == node)
            .find_map(|&(_, source)| match source {
                DigitalSource::EventNet(net) => coordinator.event_net_value(net),
                DigitalSource::Boundary { host, signal, bit } => {
                    let state = match coordinator.instance_bit(host as usize, signal, bit)? {
                        FourStateBit::Zero => DigitalState::Zero,
                        FourStateBit::One => DigitalState::One,
                        FourStateBit::Unknown => DigitalState::Unknown,
                        FourStateBit::HighImpedance => DigitalState::HighZ,
                    };
                    Some(DigitalValue::new(state, DigitalStrength::Strong))
                }
            })
    }

    /// The value the HDL half publishes for real net `node`, if it publishes
    /// that net.
    pub(in crate::circuit) fn published_hdl_real_value(&self, node: NodeId) -> Option<f64> {
        let nets = &self.scheduler.published_hdl_nets.real;
        let coordinator = self.scheduler.mixed_digital_coordinator.as_ref()?;
        let at = nets.binary_search_by_key(&node, |&(other, _)| other).ok()?;
        coordinator.real_event_net_value(nets[at].1)
    }
}
