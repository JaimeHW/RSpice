//! Circuit ownership of digital execution and per-model observation banks.
use super::super::host::{DeferredHost, DigitalActiveExchange, DigitalActiveParticipant};
use super::super::store::{ExternalBitDriverId, StoreError};
use super::*;
#[doc(hidden)]
pub mod checkpoint;
mod lookahead;
pub(crate) use lookahead::CodeModelReach;
#[cfg(test)]
pub(crate) use lookahead::RESTART_AHEAD_EVERY_POINT;
mod observations;
mod views;
use crate::xspice::event_scheduler::EventLattice;
use crate::xspice::event_scheduler::EventTarget;
use crate::xspice::event_scheduler::ForeignEventTick;
use crate::xspice::event_scheduler::SchedulerError;
use rspice_veriloga::canonical_ir::digital::CanonicalDigitalPlan;
use rspice_veriloga::canonical_ir::digital_link::{
    DigitalLinkDirection, DigitalLinkInstance, DigitalLinkNet, DigitalLinkPort,
    DigitalLinkedInstance, link_digital_plans,
};
use rspice_veriloga_runtime::absdelta::AbsDeltaState;
use views::{TrialHosts, ViewReaders, ViewRollback, ViewsSynced};

/// An analog model observes resolved values; it owns no process, driver or queue.
#[derive(Clone)]
pub(super) struct SignalView {
    plan: Arc<CanonicalDigitalPlan>,
    bits: Vec<FourStateValue>,
    reals: Vec<f64>,
    /// The circuit latch's digital edges for this instance's signals, for its
    /// analog event controls; see `digital_edges.rs`. Empty when none.
    edges: Vec<u8>,
}

impl SignalView {
    fn new(plan: Arc<CanonicalDigitalPlan>) -> Self {
        let bits = plan
            .signals
            .iter()
            .map(|signal| {
                FourStateValue::splat(
                    signal.width,
                    if signal.procedurally_assignable {
                        FourStateBit::Unknown
                    } else {
                        FourStateBit::HighImpedance
                    },
                )
            })
            .collect();
        Self {
            reals: vec![0.0; plan.signals.len()],
            plan,
            bits,
            edges: Vec::new(),
        }
    }

    fn check(
        &self,
        signal: DigitalSignalId,
        value: &FourStateValue,
    ) -> Result<(), DigitalRunError> {
        let declared = self
            .plan
            .signal(signal)
            .ok_or(StoreError::UndeclaredSignal(signal))?;
        if declared.kind.is_real() {
            return Err(StoreError::RealPortDrivenWithBits {
                signal,
                name: declared.name.to_string(),
            }
            .into());
        }
        if declared.width != value.width() {
            return Err(StoreError::WidthMismatch {
                signal,
                name: declared.name.to_string(),
                declared: declared.width,
                offered: value.width(),
            }
            .into());
        }
        Ok(())
    }

    fn force_many(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
    ) -> Result<(), DigitalRunError> {
        for (signal, value) in drives {
            self.check(*signal, value)?;
        }
        for (signal, value) in drives {
            self.bits[usize::from(*signal)].clone_from(value);
        }
        Ok(())
    }
}

/// Standalone hosts execute locally. Enrolled circuit models hold only values;
/// the owning circuit supplies every process activation and resolved output.
///
/// The host is boxed because an enrolled instance carries the `View` variant
/// and every mixed instance's digital state is cloned out of its `Arc` on the
/// trial path: inlining the host would make each of those clones allocate and
/// copy a whole `DigitalHost`'s worth of bytes to hold a handful of signal
/// values.
#[derive(Clone)]
pub(super) enum MixedDigital {
    Owned(Box<DigitalHost>),
    View(SignalView),
}

impl MixedDigital {
    pub(super) fn plan(&self) -> &Arc<CanonicalDigitalPlan> {
        match self {
            Self::Owned(host) => host.plan(),
            Self::View(view) => &view.plan,
        }
    }
    pub(super) fn is_view(&self) -> bool {
        matches!(self, Self::View(_))
    }
    pub(super) fn fresh(&self) -> Self {
        match self {
            Self::Owned(host) => Self::Owned(Box::new(host.fresh())),
            Self::View(view) => Self::View(SignalView::new(Arc::clone(&view.plan))),
        }
    }
    pub(super) fn signal(&self, name: &str) -> Result<DigitalSignalId, DigitalRunError> {
        self.plan()
            .signals
            .iter()
            .find(|signal| signal.name == name)
            .map(|signal| signal.id)
            .ok_or_else(|| DigitalRunError::UnknownSignal { name: name.into() })
    }
    pub(super) fn read(&self, signal: DigitalSignalId) -> Option<&FourStateValue> {
        match self {
            Self::Owned(host) => host.read(signal),
            Self::View(view) => view.bits.get(usize::from(signal)),
        }
    }
    pub(super) fn read_real(&self, signal: DigitalSignalId) -> Option<f64> {
        match self {
            Self::Owned(host) => host.read_real(signal),
            Self::View(view) => view.reals.get(usize::from(signal)).copied(),
        }
    }
    pub(super) fn is_real(&self, signal: DigitalSignalId) -> bool {
        self.plan()
            .signal(signal)
            .is_some_and(|signal| signal.kind.is_real())
    }
    /// The watched digital edges seen on a signal in the open trial.
    pub(super) fn analog_edge(&self, signal: DigitalSignalId) -> u8 {
        match self {
            Self::Owned(host) => host.analog_edges().seen(signal),
            Self::View(view) => view.edges.get(usize::from(signal)).copied().unwrap_or(0),
        }
    }
    pub(super) fn has_analog_edges(&self) -> bool {
        match self {
            Self::Owned(host) => host.analog_edges().is_raised(),
            Self::View(view) => !view.edges.is_empty(),
        }
    }
    pub(super) fn clear_analog_edges(&mut self) {
        match self {
            Self::Owned(host) => host.analog_edges_mut().clear(),
            Self::View(view) => view.edges.clear(),
        }
    }
    pub(super) fn declared_range(&self, signal: DigitalSignalId) -> VectorBounds {
        match self {
            Self::Owned(host) => host.declared_range(signal),
            Self::View(view) => view
                .plan
                .signal(signal)
                .map_or(VectorBounds::SCALAR, |signal| signal.declared_range()),
        }
    }
    pub(super) fn next_tick(&self) -> Option<u64> {
        match self {
            Self::Owned(host) => host.next_tick(),
            Self::View(_) => None,
        }
    }
    pub(super) fn sample_analog_probes(&mut self, values: &[Option<f64>]) {
        if let Self::Owned(host) = self {
            host.sample_analog_probes(values);
        }
    }
    pub(super) fn prepare_start(&mut self) -> Result<(), DigitalRunError> {
        match self {
            Self::Owned(host) => host.prepare_start(),
            Self::View(_) => Ok(()),
        }
    }
    pub(super) fn start(&mut self) -> Result<(), DigitalRunError> {
        match self {
            Self::Owned(host) => host.start(),
            Self::View(_) => Ok(()),
        }
    }
    pub(super) fn advance_to(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        match self {
            Self::Owned(host) => host.advance_to(tick),
            Self::View(_) => Ok(()),
        }
    }
    #[cfg(test)]
    pub(super) fn force_many(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
        tick: u64,
    ) -> Result<(), DigitalRunError> {
        match self {
            Self::Owned(host) => host.force_many(drives, tick),
            Self::View(view) => view.force_many(drives),
        }
    }
    /// `clock_seconds` dates the event, `candidate_seconds` names the analog
    /// timepoint. See `DigitalHost::force_many_from_analog_at`.
    pub(super) fn force_many_from_analog_at(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
        tick: u64,
        clock_seconds: f64,
        candidate_seconds: f64,
    ) -> Result<(), DigitalRunError> {
        match self {
            Self::Owned(host) => {
                host.force_many_from_analog_ordered(drives, tick, clock_seconds, candidate_seconds)
            }
            Self::View(view) => view.force_many(drives),
        }
    }
}

/// The circuit's one HDL process/driver/queue state. Instance maps are aligned
/// with CircuitData's analog-host order, independently of linked process order.
#[derive(Clone)]
#[doc(hidden)]
pub struct MixedDigitalCoordinator {
    digital: SharedDigital,
    /// The image the last trial left behind, refilled by the next trial's
    /// first write instead of a fresh copy of the host.
    ///
    /// Every candidate images `digital` and its first write copies it — once
    /// per Newton probe on a circuit whose code models settle through the
    /// wheel. The two images alternate: a rollback hands the written copy
    /// here and restores the image, a commit hands the image here and keeps
    /// the copy.
    spare: MixedSpare<DigitalHost>,
    maps: Vec<DigitalLinkedInstance>,
    /// Linked process index to its position in `maps`, or `usize::MAX` for a
    /// process no instance claimed.
    ///
    /// The linker hands every instance its own process ids, so inverting the
    /// maps once at enrollment turns "which module scheduled this activation"
    /// into an index. [`Self::execution_error`] answers the same question by
    /// scanning, which it can afford to because it runs on the way to a
    /// refusal; [`Self::next_event_time`] is asked at every accepted transient
    /// point.
    instance_of_process: Vec<usize>,
    port_signals: Vec<Vec<DigitalSignalId>>,
    event_nodes: Vec<usize>,
    /// One linked bit of each event net, aligned with `event_nodes`: what
    /// [`Self::event_node_drive`] asks [`Self::boundary_drive`] about.
    event_bits: Arc<[super::super::store::DigitalBitConnection]>,
    real_event_nodes: Vec<(usize, DigitalSignalId)>,
    resolution: TimeResolution,
    enabled: bool,
    /// Checkpoints cannot capture or replace the wheel while a cursor owns a
    /// speculative trial. The circuit returns that cursor on every exit.
    trial_open: bool,
    accepted_time: Option<f64>,
    accepted_observers: Vec<AbsDeltaState>,
    accepted_observation_probes: Vec<Option<f64>>,
    max_interval_events: usize,
    /// Smallest interval the analog solver is allowed to advance by, or zero
    /// when nothing has declared one.
    ///
    /// See [`Self::set_analog_step_floor`]: this is what separates an
    /// activation the stepper skipped from one it could not have landed on.
    analog_step_floor: f64,
    /// The expression tolerance of an `absdelta` that omits `expr_tol`, or
    /// zero when no solver has declared one; see
    /// [`Self::set_absdelta_expression_tolerance`].
    absdelta_expression_tolerance: f64,
    /// The tick a wake from the XSPICE kernel is dated at, by the dialect;
    /// see [`Self::set_foreign_event_tick`].
    foreign_event_tick: ForeignEventTick,
    probes: Vec<Option<f64>>,
    drives: Vec<(DigitalSignalId, FourStateValue)>,
    /// Every A/D bit one settle pass moved, across every enrolled instance,
    /// ordered by the instant it crossed. Scratch, refilled per pass.
    publications: Vec<AdcPublication>,
    /// Receives the HDL output each committed trial produced. Output of a
    /// trial the solver rejects never reaches it.
    hdl_output: Option<Arc<dyn crate::config::HdlOutputSink>>,
    /// Each module instance RSpice wrote for a PSpice device, by its scope in
    /// upper case: its records name the card, and their text the nets.
    hdl_cards: Arc<std::collections::HashMap<String, GeneratedHdlInstance>>,
    /// The wheel run ahead of the accepted point, which decides the
    /// activations the analog stepper lands on; see `lookahead.rs`.
    lookahead: lookahead::Lookahead,
    /// The instances that read each store signal, and where the store's
    /// change log stood when every view last matched the store, now and when
    /// the open trial opened; see `views.rs`.
    view_readers: Arc<ViewReaders>,
    views_synced: ViewsSynced,
    views_synced_at_open: ViewsSynced,
    /// The instances one refresh visits. Scratch.
    view_visits: Vec<u32>,
    /// The instances that take every trial past time zero, and the views of
    /// the others a rollback puts back; see `views.rs`.
    trial_hosts: TrialHosts,
    view_rollback: ViewRollback,
}

/// A module instance RSpice wrote for a PSpice device: the device's card,
/// and the nets its ports bind, in port order, which its reports mark.
#[derive(Debug, Clone)]
pub(crate) struct GeneratedHdlInstance {
    pub(crate) card: crate::config::HdlCard,
    pub(crate) nodes: Vec<String>,
}

/// A design-requested end of run, with where it was requested.
#[doc(hidden)]
pub struct CoordinatorFinish<'a> {
    /// The enrolled instance whose process executed it.
    pub instance: &'a str,
    /// That instance's module.
    pub module: &'a str,
    /// The file and line of the call, when the compile placed it.
    pub source: Option<rspice_veriloga_runtime::AnalogTaskSource<'a>>,
    pub finish: &'a super::super::effects::HdlFinishRequest,
}

impl<'a> CoordinatorFinish<'a> {
    /// The request as the event an analog finish makes, under its own task
    /// name, with the `$fatal` message after the level.
    #[doc(hidden)]
    pub fn analog_task_event(&self, time: f64) -> rspice_veriloga_runtime::AnalogTaskEvent<'a> {
        use super::super::effects::HdlFinishKind;
        use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskKind};
        let level = AnalogTaskArgument::Integer(i64::from(self.finish.level));
        let (kind, arguments): (_, Box<[AnalogTaskArgument]>) = match self.finish.kind {
            HdlFinishKind::Finish => (AnalogTaskKind::Finish, Box::new([level])),
            HdlFinishKind::Stop => (AnalogTaskKind::Stop, Box::new([level])),
            HdlFinishKind::Fatal => (
                AnalogTaskKind::Fatal,
                Box::new([
                    level,
                    AnalogTaskArgument::String(self.finish.message.clone().unwrap_or_default()),
                ]),
            ),
        };
        rspice_veriloga_runtime::AnalogTaskEvent {
            instance: self.instance,
            model: self.module,
            call: rspice_veriloga_runtime::AnalogTaskInvocation {
                kind,
                site: self.finish.site,
                time,
                arguments,
            },
            source: self.source,
            files: None,
        }
    }
}

/// The coordinator's half of a held-equilibrium image; see
/// [`MixedDigitalCoordinator::equilibrium_image`].
#[derive(Clone)]
#[doc(hidden)]
pub struct CoordinatorEquilibriumImage {
    topology: [u8; 32],
    digital: SharedDigital,
    observers: Vec<AbsDeltaState>,
    probes: Vec<Option<f64>>,
}

impl fmt::Debug for CoordinatorEquilibriumImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoordinatorEquilibriumImage")
            .field("observers", &self.observers.len())
            .finish()
    }
}

/// One enrolled instance's A/D bit, dated by the instant it crossed.
#[derive(Clone, Copy)]
struct AdcPublication {
    /// The interpolated threshold crossing, or the trial's endpoint for a
    /// transition a D/A move inside this interval caused.
    crossing: f64,
    /// The tick that instant's event lands on.
    tick: u64,
    /// Position in the circuit's host order.
    host: usize,
    /// Index into that host's A/D bridge table.
    bridge: usize,
    bit: FourStateBit,
}

impl fmt::Debug for MixedDigitalCoordinator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MixedDigitalCoordinator")
            .field("instances", &self.maps.len())
            .field("accepted_time", &self.accepted_time)
            .finish()
    }
}

/// The linked net one instance's discrete port joins, unique per instance
/// and port signal. The port's own name ends it so that what reports the
/// design's signals (its own `$dumpvars`) can show the port as the source
/// wrote it; [`crate::xspice::verilog::effects::dump::port_net_spelling`]
/// reads it back.
fn port_net_name(instance: &str, signal: DigitalSignalId, port: &str) -> String {
    format!(
        "@port:{}:{}:{}:{port}",
        instance.len(),
        instance,
        usize::from(signal)
    )
}

/// [`port_net_name`]'s net as a diagnostic names it, `port xi.y`; any other
/// name unchanged.
fn readable_net_name(name: &str) -> String {
    let port = name.strip_prefix("@port:").and_then(|rest| {
        let (length, rest) = rest.split_once(':')?;
        let length = length.parse::<usize>().ok()?;
        let instance = rest.get(..length)?;
        let (_, port) = rest.get(length..)?.strip_prefix(':')?.split_once(':')?;
        Some(format!("port {instance}.{port}"))
    });
    port.unwrap_or_else(|| name.to_string())
}

impl MixedDigitalCoordinator {
    #[doc(hidden)]
    pub fn enroll(
        hosts: &mut [MixedSignalHost],
        event_nodes: &std::collections::BTreeSet<usize>,
        control: &dyn rspice_veriloga::PipelineControl,
    ) -> Result<Self, MixedSignalError> {
        Self::enroll_with_connect_modules(hosts, event_nodes, control, &Default::default())
    }

    /// [`Self::enroll`], where `connect_modules` names the hosts that are
    /// inserted connect modules: a net the bidirectional digital port of one
    /// joins is segregated (Verilog-AMS LRM 2.4 section 7.8.4).
    #[doc(hidden)]
    pub fn enroll_with_connect_modules(
        hosts: &mut [MixedSignalHost],
        event_nodes: &std::collections::BTreeSet<usize>,
        control: &dyn rspice_veriloga::PipelineControl,
        connect_modules: &std::collections::BTreeSet<String>,
    ) -> Result<Self, MixedSignalError> {
        for host in hosts.iter() {
            host.require_idle("link circuit digital execution")?;
            if host.digital_started || host.state.started || host.state.digital.is_view() {
                return Err(MixedSignalError::TrialProtocol {
                    detail: "digital linking requires fresh, unenrolled instances".into(),
                });
            }
        }
        let mut ports = Vec::with_capacity(hosts.len());
        let mut private_nets = Vec::new();
        let mut real_nets = std::collections::BTreeMap::<usize, Vec<(String, String)>>::new();
        let mut node_domains = std::collections::BTreeMap::new();
        for host in hosts.iter() {
            host.validate_direct_event_ports(event_nodes)?;
            let mut directions = std::collections::BTreeMap::new();
            for (signal, positive, negative, direction) in host
                .state
                .bridges
                .adc
                .iter()
                .filter(|bridge| !bridge.root_only)
                .map(|bridge| {
                    (
                        bridge.driven_signal(),
                        bridge.positive,
                        bridge.negative,
                        DigitalLinkDirection::Input,
                    )
                })
                .chain(host.state.bridges.dac.iter().map(|bridge| {
                    (
                        bridge.signal,
                        bridge.positive,
                        bridge.negative,
                        DigitalLinkDirection::Output,
                    )
                }))
                .chain(
                    host.event_ports
                        .iter()
                        .map(|port| (port.signal, port.node, 0, port.direction)),
                )
            {
                if !event_nodes.contains(&positive) {
                    continue;
                }
                if negative != 0 {
                    return Err(MixedSignalError::InvalidBridge {
                        detail: "a differential electrical bridge cannot become an event net"
                            .into(),
                    });
                }
                let real = host.state.digital.is_real(signal);
                if node_domains
                    .insert(positive, real)
                    .is_some_and(|previous| previous != real)
                {
                    return Err(MixedSignalError::InvalidBridge {
                        detail: format!(
                            "event node {positive} connects real-valued and four-state ports without a conversion"
                        ),
                    });
                }
                directions
                    .entry(signal)
                    .and_modify(|previous| {
                        if *previous != direction {
                            *previous = DigitalLinkDirection::Inout;
                        }
                    })
                    .or_insert(direction);
            }
            let instance_ports: Vec<_> = directions
                .into_iter()
                .map(|(signal, direction)| {
                    let name = host
                        .state
                        .digital
                        .plan()
                        .signal(signal)
                        .unwrap()
                        .name
                        .to_string();
                    if host.state.digital.is_real(signal) {
                        let node = host
                            .event_ports
                            .iter()
                            .find(|port| port.signal == signal)
                            .unwrap()
                            .node;
                        real_nets
                            .entry(node)
                            .or_default()
                            .push((host.instance.clone(), name.clone()));
                    } else {
                        private_nets.push(DigitalLinkNet {
                            name: port_net_name(&host.instance, signal, &name),
                            ports: vec![(host.instance.clone(), name.clone())],
                        });
                    }
                    DigitalLinkPort {
                        name,
                        signal,
                        direction,
                    }
                })
                .collect();
            ports.push(instance_ports);
        }
        private_nets.extend(real_nets.iter().map(|(&node, ports)| DigitalLinkNet {
            name: format!("@real:{node}"),
            ports: ports.clone(),
        }));
        let instances: Vec<_> = hosts
            .iter()
            .zip(&ports)
            .map(|(host, ports)| DigitalLinkInstance {
                name: &host.instance,
                plan: host.state.digital.plan(),
                ports,
            })
            .collect();
        // Variable ports keep an explicit continuous connection process. The
        // bit graph below only aliases wires and cannot bypass HDL regions.
        let linked = link_digital_plans(&instances, &private_nets, control).map_err(|errors| {
            MixedSignalError::Compile {
                detail: errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            }
        })?;
        let resolution = TimeResolution::new(linked.plan.timing.precision_exponent)
            .map_err(DigitalRunError::from)?;
        let mut maps: std::collections::BTreeMap<_, _> = linked
            .instances
            .into_iter()
            .map(|map| (map.name.clone(), map))
            .collect();
        let maps: Vec<_> = hosts
            .iter()
            .map(|host| {
                maps.remove(&host.instance)
                    .expect("linker retained every instance")
            })
            .collect();
        let port_signals: Vec<_> = hosts
            .iter()
            .zip(&maps)
            .zip(&ports)
            .map(|((host, map), ports)| {
                let mut signals = map.signals.clone();
                for port in ports {
                    let net = if host.state.digital.is_real(port.signal) {
                        let node = host
                            .event_ports
                            .iter()
                            .find(|binding| binding.signal == port.signal)
                            .unwrap()
                            .node;
                        format!("@real:{node}")
                    } else {
                        port_net_name(&host.instance, port.signal, &port.name)
                    };
                    signals[usize::from(port.signal)] = linked.signal_names[&net];
                }
                signals
            })
            .collect();
        let mut bit_nets = std::collections::BTreeMap::<
            usize,
            Vec<super::super::store::DigitalBitConnection>,
        >::new();
        // The bits of an inserted connect module's bidirectional digital
        // port: the nets they join are segregated (LRM 2.4 section 7.8.4).
        let mut converter_bits = Vec::new();
        for (host, signals) in hosts.iter().zip(&port_signals) {
            let converter = connect_modules.contains(&host.instance)
                || crate::xspice::is_auto_bridge_name(&host.instance);
            for port in host.event_ports.iter().filter(|port| {
                converter
                    && port.direction == DigitalLinkDirection::Inout
                    && event_nodes.contains(&port.node)
            }) {
                if let Some(bit) = port.bit {
                    converter_bits.push(super::super::store::DigitalBitConnection {
                        signal: signals[usize::from(port.signal)],
                        bit,
                    });
                }
            }
            for (signal, bit, node) in host
                .state
                .bridges
                .adc
                .iter()
                .filter(|bridge| !bridge.root_only)
                .map(|bridge| (bridge.driven_signal(), bridge.bit, bridge.positive))
                .chain(
                    host.state
                        .bridges
                        .dac
                        .iter()
                        .map(|bridge| (bridge.signal, bridge.bit, bridge.positive)),
                )
                .chain(
                    host.event_ports
                        .iter()
                        .filter_map(|port| port.bit.map(|bit| (port.signal, bit, port.node))),
                )
            {
                if event_nodes.contains(&node) {
                    bit_nets.entry(node).or_default().push(
                        super::super::store::DigitalBitConnection {
                            signal: signals[usize::from(signal)],
                            bit,
                        },
                    );
                }
            }
        }
        let (event_node_ids, bit_groups): (Vec<_>, Vec<_>) = bit_nets.into_iter().unzip();
        let event_bits = bit_groups.iter().map(|group| group[0]).collect();
        let real_event_nodes = real_nets
            .keys()
            .map(|&node| (node, linked.signal_names[&format!("@real:{node}")]))
            .collect();
        let views: Vec<_> = hosts
            .iter()
            .map(|host| {
                MixedCell::new(MixedDigital::View(SignalView::new(Arc::clone(
                    host.state.digital.plan(),
                ))))
            })
            .collect();
        let probes = vec![None; linked.plan.analog_probes.len()];
        // Global execution honors the strictest participant's configured
        // ceilings; enrolling a model must never silently relax its limits.
        let limits = hosts
            .iter()
            .map(|host| {
                let MixedDigital::Owned(digital) = &*host.state.digital else {
                    unreachable!("validated unenrolled instance")
                };
                digital.scheduler_limits()
            })
            .reduce(|left, right| SchedulerLimits {
                max_delta_cycles_per_tick: left
                    .max_delta_cycles_per_tick
                    .min(right.max_delta_cycles_per_tick),
                max_events_per_tick: left.max_events_per_tick.min(right.max_events_per_tick),
                max_reported_oscillating_entities: left
                    .max_reported_oscillating_entities
                    .min(right.max_reported_oscillating_entities),
            })
            .unwrap_or_default();
        let mut instance_of_process = vec![usize::MAX; linked.plan.processes.len()];
        for (owner, map) in maps.iter().enumerate() {
            for process in map.processes.iter().chain(&map.connection_processes) {
                if let Some(slot) = instance_of_process.get_mut(usize::from(*process)) {
                    *slot = owner;
                }
            }
        }
        let mut digital = DigitalHost::from_plan(Arc::new(linked.plan), resolution, limits);
        let dependencies: Vec<_> = hosts
            .iter()
            .zip(&maps)
            .flat_map(|(host, map)| {
                host.analog_probes
                    .iter()
                    .enumerate()
                    .filter(|(_, probe)| matches!(probe, AnalogProbeWiring::Variable { .. }))
                    .map(move |(index, _)| {
                        (
                            map.analog_probes[index],
                            host.discrete_inputs
                                .iter()
                                .map(|input| map.signals[usize::from(input.signal)])
                                .collect(),
                        )
                    })
            })
            .collect();
        digital.bind_analog_variable_inputs(&dependencies)?;
        super::digital_edges::watch_enrolled(&mut digital, hosts, &maps);
        if !bit_groups.is_empty() {
            digital.connect_bits(&bit_groups)?;
            digital.segregate_bits(&converter_bits)?;
        }
        // A connect module's driver access functions count every driver of
        // its port's net but a connect module's own (LRM 2.4 section 9.22).
        let connect_owned: Vec<_> = hosts
            .iter()
            .zip(&maps)
            .zip(&port_signals)
            .filter(|((host, _), _)| connect_modules.contains(&host.instance))
            .flat_map(|((_, map), signals)| map.signals.iter().chain(signals).copied())
            .collect();
        digital.enable_driver_access(&connect_owned)?;
        // The operating point and analog points that share a tick settle it
        // again: `$strobe` and `$monitor` print once, when time leaves it.
        digital.hold_monitor_region();
        let view_readers = Arc::new(ViewReaders::new(digital.plan().signals.len(), &maps));
        digital.linked_changes_mut().watch(view_readers.watched());
        for (host, view) in hosts.iter_mut().zip(views) {
            if !event_nodes.is_empty() {
                host.strip_event_boundaries(event_nodes);
            }
            host.state.digital = view;
            host.resolution = resolution;
        }
        Ok(Self {
            max_interval_events: crate::ResourceLimits::default().max_mixed_interval_events,
            accepted_observers: vec![AbsDeltaState::default(); digital.plan().absdelta.len()],
            accepted_observation_probes: if digital.plan().absdelta.is_empty() {
                Vec::new()
            } else {
                probes.clone()
            },
            digital: SharedDigital::new(digital),
            spare: MixedSpare::default(),
            maps,
            instance_of_process,
            port_signals,
            event_nodes: event_node_ids,
            event_bits,
            real_event_nodes,
            resolution,
            enabled: false,
            trial_open: false,
            accepted_time: None,
            analog_step_floor: 0.0,
            absdelta_expression_tolerance: 0.0,
            foreign_event_tick: ForeignEventTick::default(),
            probes,
            drives: Vec::new(),
            publications: Vec::new(),
            hdl_output: None,
            hdl_cards: Default::default(),
            lookahead: Default::default(),
            view_readers,
            views_synced: ViewsSynced::default(),
            views_synced_at_open: ViewsSynced::default(),
            view_visits: Vec::new(),
            trial_hosts: TrialHosts::every(hosts.len()),
            view_rollback: ViewRollback::default(),
        })
    }

    /// Name in each record of a generated module's instance the deck card
    /// it was written for, and the nets its text marks; `cards` is by scope
    /// in upper case.
    pub(crate) fn set_hdl_cards(
        &mut self,
        cards: std::collections::HashMap<String, GeneratedHdlInstance>,
    ) {
        self.hdl_cards = Arc::new(cards);
    }

    /// Install the run's HDL options and output receiver before execution
    /// starts; `run` holds the files the run's earlier analyses wrote.
    pub(crate) fn configure_hdl(
        &mut self,
        config: &crate::config::HdlRunConfig,
        run: &crate::config::HdlRunFiles,
    ) {
        use super::super::effects::files::HdlFileOptions;
        self.hdl_output = config.output.clone();
        self.lookahead.forget();
        let digital = self.digital.make_mut();
        digital.configure_effects(super::super::effects::HdlEffectsConfig {
            delay_select: config.delay_select,
            plusargs: config.plusargs.clone(),
            seed: config.seed,
            files: HdlFileOptions::for_run(config, run),
        });
        if !config.path_delays {
            digital.drop_path_delays();
        }
        if !config.timing_checks {
            digital.drop_timing_checks();
        }
    }

    /// The run's HDL file options, which the analog instances share with
    /// the digital design.
    pub(crate) fn hdl_file_options(&self) -> &super::super::effects::files::HdlFileOptions {
        self.digital.hdl_file_options()
    }

    /// The `$finish`, `$stop` or `$fatal` the design executed, with the
    /// enrolled instance and module it ran in.
    #[doc(hidden)]
    pub fn hdl_finish(&self) -> Option<CoordinatorFinish<'_>> {
        let finish = self.digital.hdl_finish()?;
        let plan = self.digital.plan();
        let site = plan.system_calls.get(finish.site as usize)?;
        let scope = plan.scopes.get(site.scope.index());
        // The scope's root is the instance it was linked as, named by its
        // SPICE path, which has dots of its own inside a subcircuit (`x1.xtb`).
        let instance = scope.map_or("", |scope| {
            self.maps
                .iter()
                .map(|map| map.name.as_str())
                .filter(|name| {
                    scope
                        .path
                        .strip_prefix(name)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                })
                .max_by_key(|name| name.len())
                .unwrap_or("")
        });
        Some(CoordinatorFinish {
            instance,
            module: scope.map_or("", |scope| scope.module.as_str()),
            source: site
                .origin
                .as_ref()
                .map(|origin| rspice_veriloga_runtime::AnalogTaskSource {
                    file: &origin.file,
                    line: origin.line,
                }),
            finish,
        })
    }

    #[doc(hidden)]
    pub fn fresh(&self) -> Self {
        Self {
            accepted_observers: vec![AbsDeltaState::default(); self.accepted_observers.len()],
            accepted_observation_probes: vec![None; self.accepted_observation_probes.len()],
            max_interval_events: self.max_interval_events,
            digital: SharedDigital::new(self.digital.fresh()),
            spare: MixedSpare::default(),
            maps: self.maps.clone(),
            instance_of_process: self.instance_of_process.clone(),
            port_signals: self.port_signals.clone(),
            event_nodes: self.event_nodes.clone(),
            event_bits: Arc::clone(&self.event_bits),
            real_event_nodes: self.real_event_nodes.clone(),
            resolution: self.resolution,
            enabled: false,
            trial_open: false,
            accepted_time: None,
            analog_step_floor: self.analog_step_floor,
            absdelta_expression_tolerance: self.absdelta_expression_tolerance,
            foreign_event_tick: self.foreign_event_tick,
            probes: vec![None; self.probes.len()],
            drives: Vec::new(),
            publications: Vec::new(),
            hdl_output: self.hdl_output.clone(),
            hdl_cards: self.hdl_cards.clone(),
            lookahead: Default::default(),
            view_readers: Arc::clone(&self.view_readers),
            views_synced: ViewsSynced::default(),
            views_synced_at_open: ViewsSynced::default(),
            view_visits: Vec::new(),
            trial_hosts: self.trial_hosts.clone(),
            view_rollback: ViewRollback::default(),
        }
    }

    /// Resolve scheduler process identities back to their circuit instances.
    /// This runs only on failure and leaves the structured diagnostic intact.
    fn execution_error(&self, mut error: DigitalRunError) -> MixedSignalError {
        if let DigitalRunError::Scheduler(SchedulerError::Oscillation(diagnostic)) = &mut error {
            let plan = self.digital.plan();
            for (target, _) in &mut diagnostic.entities {
                if self.digital.is_external_target(target) {
                    continue;
                }
                let Some(process) = plan.processes.get(target.node_id) else {
                    continue;
                };
                let is_this = |process: &rspice_veriloga::canonical_ir::ids::DigitalProcessId| {
                    usize::from(*process) == target.node_id
                };
                // A process is numbered as its own module numbers it, not by
                // where the link placed it among every instance's processes.
                let Some((owner, label)) = self.maps.iter().find_map(|map| {
                    if let Some(local) = map.processes.iter().position(is_this) {
                        Some((map, super::super::host::process_label(process, local)))
                    } else if map.connection_processes.iter().any(is_this) {
                        Some((map, "port connection".to_string()))
                    } else {
                        None
                    }
                }) else {
                    continue;
                };
                target.instance = format!("{}.{label}", owner.name);
                target.port_name = target
                    .port_name
                    .split(", ")
                    .map(readable_net_name)
                    .collect::<Vec<_>>()
                    .join(", ");
            }
            if let Some(cycle) = diagnostic.zero_delay_loop.as_deref_mut() {
                for net in &mut cycle.nets {
                    *net = readable_net_name(net);
                }
            }
        }
        error.into()
    }

    /// Translate and validate an external input bank for a one-host adapter.
    #[cfg(test)]
    pub(super) fn standalone_input_bank(
        &self,
        drives: &[(DigitalSignalId, FourStateValue)],
    ) -> Result<Vec<(DigitalSignalId, FourStateValue)>, MixedSignalError> {
        let [map] = &*self.maps else {
            return Err(MixedSignalError::TrialProtocol {
                detail: "standalone input requires exactly one enrolled instance".into(),
            });
        };
        let bank = drives
            .iter()
            .map(|(local, value)| (map.signals[usize::from(*local)], value.clone()))
            .collect::<Vec<_>>();
        self.digital.check_forces(&bank)?;
        Ok(bank)
    }

    #[doc(hidden)]
    pub fn start(&mut self) -> Result<(), MixedSignalError> {
        self.lookahead.forget();
        if !self.enabled {
            self.digital.make_mut().prepare_start()?;
            self.enabled = true;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn event_bindings(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.event_nodes
            .iter()
            .enumerate()
            .map(|(net, &node)| (node, net))
    }

    #[doc(hidden)]
    pub fn real_event_bindings(&self) -> &[(usize, DigitalSignalId)] {
        &self.real_event_nodes
    }

    /// `fallbacks` names the receiving drivers by index into `drivers`.
    #[doc(hidden)]
    pub fn attach_external_reals(
        &mut self,
        observed: &[DigitalSignalId],
        drivers: &[(DigitalSignalId, EventTarget)],
        fallbacks: &[usize],
    ) -> Result<Vec<super::super::store::ExternalRealDriverId>, DigitalRunError> {
        self.lookahead.forget();
        self.digital
            .make_mut()
            .attach_external_reals_with_fallbacks(observed, drivers, fallbacks)
    }

    #[doc(hidden)]
    pub fn attach_external_bits(
        &mut self,
        observed: &[usize],
        drivers: &[(usize, EventTarget)],
    ) -> Result<Vec<ExternalBitDriverId>, DigitalRunError> {
        self.lookahead.forget();
        self.digital
            .make_mut()
            .attach_external_bits(observed, drivers)
    }

    #[doc(hidden)]
    pub fn observe_other_drivers(
        &mut self,
        drivers: &[ExternalBitDriverId],
    ) -> Result<(), DigitalRunError> {
        self.lookahead.forget();
        self.digital.make_mut().observe_other_drivers(drivers)
    }

    #[doc(hidden)]
    pub fn segregate_external_bits(
        &mut self,
        drivers: &[ExternalBitDriverId],
    ) -> Result<(), DigitalRunError> {
        self.lookahead.forget();
        self.digital.make_mut().segregate_external_bits(drivers)
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn event_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.event_domains().map(|(node, _)| node)
    }

    #[doc(hidden)]
    pub fn event_domains(&self) -> impl Iterator<Item = (usize, bool)> + '_ {
        self.event_nodes
            .iter()
            .copied()
            .map(|node| (node, false))
            .chain(self.real_event_nodes.iter().map(|(node, _)| (*node, true)))
            .filter(|(node, _)| *node > 0)
    }

    /// Match the snapshot's resolved / driven / sampled precedence. Resolve
    /// once at capture setup, rather than scanning every net on every event.
    #[doc(hidden)]
    pub fn configure_traces(&mut self, hosts: &[MixedSignalHost], retained: Arc<[bool]>) {
        use super::super::store::TraceSource;
        let mut claims = Vec::new();
        for (net, &node) in self.event_nodes.iter().enumerate() {
            claims.push((node, 0u8, TraceSource::ResolvedBit(net)));
        }
        let nets: std::collections::BTreeMap<_, _> = self.event_net_nodes().collect();
        let mut followers = Vec::new();
        for (host, map) in hosts.iter().zip(&self.maps) {
            host.traced_port_endpoints(|deck, endpoint| {
                if let Some(&net) = nets.get(&endpoint) {
                    followers.push((deck, TraceSource::FollowsNet(net)));
                }
            });
            host.boundary_trace_bindings(|node, signal, bit, source| {
                let priority = match source {
                    BoundaryBitSource::Driven => 1,
                    BoundaryBitSource::Sampled => 2,
                };
                claims.push((
                    node,
                    priority,
                    TraceSource::SignalBit(map.signals[usize::from(signal)], bit),
                ));
            });
        }
        claims.sort_by_key(|&(node, priority, _)| (node, priority));
        claims.dedup_by_key(|entry| entry.0);
        let mut sources: Vec<_> = claims
            .into_iter()
            .map(|(node, _, source)| (node, source))
            .collect();
        sources.extend(
            self.real_event_nodes
                .iter()
                .map(|&(node, signal)| (node, TraceSource::Real(signal))),
        );
        // A real port moved onto a converter's endpoint records its value on
        // the deck net as well, with a driver ahead of a reader.
        let mut real_claims = Vec::new();
        for host in hosts {
            host.real_boundary_trace_bindings(|node, endpoint, source| {
                let priority = match source {
                    BoundaryBitSource::Driven => 1u8,
                    BoundaryBitSource::Sampled => 2,
                };
                if let Some(&(_, signal)) = self
                    .real_event_nodes
                    .iter()
                    .find(|(event_node, _)| *event_node == endpoint)
                {
                    real_claims.push((node, priority, TraceSource::Real(signal)));
                }
            });
        }
        real_claims.sort_by_key(|&(node, priority, _)| (node, priority));
        real_claims.dedup_by_key(|entry| entry.0);
        let deck_reals: Vec<_> = real_claims
            .into_iter()
            .filter(|(node, _, _)| sources.iter().all(|(claimed, _)| claimed != node))
            .map(|(node, _, source)| (node, source))
            .collect();
        sources.extend(deck_reals);
        sources.extend(followers);
        self.lookahead.forget();
        self.digital.make_mut().configure_traces(&sources, retained);
    }

    #[doc(hidden)]
    pub fn drain_traces(&mut self, changes: &mut crate::xspice::event_trace::EventChanges) {
        if self.digital.has_traces() {
            self.digital.make_mut().drain_traces(changes);
        }
    }

    /// Each circuit node carrying an event net, with the net.
    pub(crate) fn event_net_nodes(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.event_nodes
            .iter()
            .enumerate()
            .map(|(net, &node)| (node, net))
    }

    /// The value event net `net` resolved to, as [`Self::event_value`] reads
    /// it by node.
    pub(crate) fn event_net_value(&self, net: usize) -> Option<crate::xspice::DigitalValue> {
        self.digital.connected_value(net)
    }

    /// Each circuit node carrying a real event net, with the net's signal.
    pub(crate) fn real_event_net_nodes(
        &self,
    ) -> impl Iterator<Item = (usize, DigitalSignalId)> + '_ {
        self.real_event_nodes.iter().copied()
    }

    /// The value the real event net of `signal` holds, as
    /// [`Self::real_event_values`] reads every one.
    pub(crate) fn real_event_net_value(&self, signal: DigitalSignalId) -> Option<f64> {
        self.digital.read_real(signal)
    }

    /// Bit `bit` of enrolled instance `instance`'s own signal `signal`, which
    /// its view matches at every accepted point.
    pub(crate) fn instance_bit(
        &self,
        instance: usize,
        signal: DigitalSignalId,
        bit: u32,
    ) -> Option<FourStateBit> {
        let global = *self.maps.get(instance)?.signals.get(usize::from(signal))?;
        self.digital.read(global).map(|value| value.bit(bit))
    }

    /// Publish HDL variables as traces: each one an instance's own signal,
    /// named by the instance's place among the enrolled hosts, with whether
    /// it is a real and the slot its first value goes to.
    #[doc(hidden)]
    pub fn trace_variables(&mut self, vars: &[(usize, DigitalSignalId, bool, usize)]) {
        let vars = vars
            .iter()
            .map(
                |&(host, signal, real, slot)| super::super::effects::dump::TracedVariable {
                    signal: self.maps[host].signals[usize::from(signal)],
                    real,
                    slot,
                },
            )
            .collect();
        self.lookahead.forget();
        self.digital.make_mut().trace_variables(vars);
    }

    /// The traced variables' publications since the last accepted point,
    /// then every one's value at `time`, the point being accepted.
    #[doc(hidden)]
    pub fn drain_variable_traces(
        &mut self,
        time: f64,
        points: &mut Vec<crate::xspice::event_trace::EventTracePoint>,
    ) {
        if self.digital.has_variable_traces() {
            self.digital.make_mut().drain_variable_traces(points);
        }
        self.digital.variable_snapshot(time, points);
    }

    #[doc(hidden)]
    pub fn real_event_values(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.real_event_nodes
            .iter()
            .filter_map(|&(node, signal)| self.digital.read_real(signal).map(|value| (node, value)))
    }

    #[doc(hidden)]
    pub fn checkpoint_other_drivers(
        &self,
        driver: ExternalBitDriverId,
    ) -> Option<crate::xspice::DigitalValue> {
        self.digital.checkpoint_other_drivers(driver)
    }

    #[doc(hidden)]
    pub fn external_contributions(
        &self,
    ) -> impl Iterator<Item = (&EventTarget, crate::xspice::EventValue)> + '_ {
        self.digital.external_contributions()
    }

    /// What the design drives onto bit `bit` of the linked signal `signal`
    /// at the analog boundary: its value and the strongest 0-side and 1-side
    /// strengths (IEEE 1364-2005 section 7.10). XSPICE reads the class this
    /// maps to through [`Self::event_values`]; a converter on an HDL port
    /// reads the levels themselves, through [`Self::event_node_drive`].
    pub(crate) fn boundary_drive(
        &self,
        signal: DigitalSignalId,
        bit: u32,
    ) -> Option<crate::xspice::verilog::store::BitDrive> {
        self.digital.boundary_drive(signal, bit)
    }

    /// What a converter on the circuit's event node `node` converts: the
    /// design's drive on the event net it carries, with every XSPICE driver
    /// of the net but `excluded`, or `None` for a node that is not the
    /// design's.
    #[doc(hidden)]
    pub fn event_node_drive(
        &self,
        node: usize,
        excluded: &[crate::xspice::verilog::store::ExternalBitDriverId],
    ) -> Option<crate::xspice::verilog::store::BitDrive> {
        let net = self.event_nodes.iter().position(|&event| event == node)?;
        self.digital.connected_drive(net, excluded).or_else(|| {
            let bit = self.event_bits[net];
            self.boundary_drive(bit.signal, bit.bit)
        })
    }

    /// The value the event net the circuit's event node `node` carries
    /// resolved to, or `None` for a node that is not the design's. On a net a
    /// bidirectional connect module segregates, that is the module's drive
    /// alone, which every receiver on the net sees.
    pub(crate) fn event_value(&self, node: usize) -> Option<crate::xspice::DigitalValue> {
        let net = self.event_nodes.iter().position(|&event| event == node)?;
        self.digital.connected_value(net)
    }

    #[doc(hidden)]
    pub fn event_values(&self) -> impl Iterator<Item = (usize, crate::xspice::DigitalValue)> + '_ {
        self.event_nodes
            .iter()
            .enumerate()
            .map(|(index, &node)| {
                (
                    node,
                    self.digital
                        .connected_value(index)
                        .expect("elaborated event bit"),
                )
            })
            .filter(|(node, _)| *node > 0)
    }

    /// The earliest activation the one shared queue holds, in seconds, and the
    /// enrolled instance whose process scheduled it.
    ///
    /// Enrolling collapses every instance's queue into this one, so a caller
    /// that only reads the time cannot say which module is driving a run — and
    /// a diagnostic that has to name one would otherwise have nothing to name
    /// as soon as a deck holds two mixed instances. The kernel does know: the
    /// earliest event carries the driver it belongs to, and every process was
    /// handed out to an instance at link time.
    ///
    /// The instance is still optional. The queue also holds the host's
    /// nonblocking-update wakeup and external bit drivers, which belong to no
    /// module, and an answer of `None` there is the honest one.
    #[doc(hidden)]
    ///
    /// Once a transient has started the wheel running ahead
    /// ([`Self::run_ahead`]), the activation reported is the first one the
    /// analog side can see, within the reach the stepper gave: the others run
    /// inside the steps that contain them (see `lookahead.rs`).
    pub fn next_event_time(&self) -> Result<Option<(Option<&str>, f64)>, MixedSignalError> {
        let next = match self.visible_activation(self.ahead_horizon())? {
            Some(visible) => visible,
            None => self.digital.next_tick_process(),
        };
        let Some((tick, process)) = next else {
            return Ok(None);
        };
        let seconds = self
            .resolution
            .ticks_to_seconds(tick)
            .map_err(DigitalRunError::from)?;
        let owner = process
            .and_then(|process| self.instance_of_process.get(process).copied())
            .and_then(|owner| self.maps.get(owner))
            .map(|map| map.name.as_str());
        Ok(Some((owner, seconds)))
    }

    /// Declare the expression tolerance an `absdelta` event that omits
    /// `expr_tol` locates its crossings to.
    ///
    /// VAMS-2.4 section 5.10.3.4 leaves that default to the simulator. RSpice
    /// takes the analog solver's absolute voltage tolerance (`vntol`), as
    /// Spectre takes `vabstol`: an expression that moves by less than the
    /// solver resolves is a wiggle of the solution, not a change of direction.
    /// Zero — the default for a host no transient stepper drives — falls back
    /// to a few units in the last place of the expression's magnitude.
    #[doc(hidden)]
    pub fn set_absdelta_expression_tolerance(&mut self, tolerance: f64) {
        self.absdelta_expression_tolerance = if tolerance.is_finite() && tolerance > 0.0 {
            tolerance
        } else {
            0.0
        };
    }

    /// Date a wake from the XSPICE kernel by `rule`
    /// ([`Instant::foreign_event_tick`]): the nearest tick by default, the
    /// tick at or before the event under the ngspice dialect.
    pub(crate) fn set_foreign_event_tick(&mut self, rule: ForeignEventTick) {
        self.foreign_event_tick = rule;
    }

    /// How a wake from the XSPICE kernel is dated.
    pub(super) fn foreign_event_tick(&self) -> ForeignEventTick {
        self.foreign_event_tick
    }

    /// The `expr_tol` an observer runs with: its own when it gave a positive
    /// one, otherwise the declared default.
    pub(super) fn absdelta_expression_tolerance(&self, given: f64) -> f64 {
        if given > 0.0 {
            given
        } else {
            self.absdelta_expression_tolerance
        }
    }

    /// Declare the smallest interval the analog solver may advance by.
    ///
    /// Zero — the default — means no solver has declared one, and every
    /// activation the analog side steps past is a synchronization fault. A
    /// positive floor is the transient stepper's hard minimum timestep, and it
    /// is what makes [`Self::open_trial`] able to tell the two cases apart.
    #[doc(hidden)]
    pub fn set_analog_step_floor(&mut self, floor: f64) {
        self.analog_step_floor = if floor.is_finite() && floor > 0.0 {
            floor
        } else {
            0.0
        };
    }

    /// The published copy of the circuit's one floor this wheel measures a
    /// stepped-past activation against.
    #[doc(hidden)]
    pub fn analog_step_floor(&self) -> f64 {
        self.analog_step_floor
    }

    /// The kernel's tick lattice under that floor: what a coupled code-model
    /// output is made canonical on, and what a wake from one is dated with
    /// ([`Instant::foreign_event_tick`]).
    #[doc(hidden)]
    pub fn event_lattice(&self) -> EventLattice {
        EventLattice::new(self.resolution, self.analog_step_floor)
    }

    /// Whether an activation the analog side stepped past was one it could
    /// have landed on.
    ///
    /// A digital tick more than one hard-minimum step after the accepted
    /// analog time is reachable: the stepper had a legal interval to it and
    /// did not take it, which is the missed-breakpoint fault this refuses.
    /// One closer than that is not reachable at all — there is no analog time
    /// between the accepted point and it — so refusing it would end a run over
    /// a schedule the analog side is simply too coarse to resolve, which is
    /// not what Spectre/AMS Designer does with one.
    fn activation_was_reachable(&self, scheduled_seconds: f64) -> bool {
        let floor = self.analog_step_floor();
        if floor <= 0.0 {
            return true;
        }
        let accepted = self.accepted_time.unwrap_or(0.0);
        scheduled_seconds - accepted >= floor
    }

    /// Open a trial at an analog time.
    ///
    /// # Contract for a schedule finer than the analog resolution
    ///
    /// The digital scheduler owns the exact tick and the ordering of every
    /// activation; the analog solver owes an activation only a timepoint at or
    /// after it. So a trial whose time is past a pending activation is opened,
    /// not refused, whenever that activation is closer to the accepted analog
    /// time than [`Self::set_analog_step_floor`]'s interval: the queue is then
    /// drained to this trial's tick in tick order, and every activation inside
    /// that window coalesces onto this one analog timepoint. The refusal is
    /// kept for an activation the stepper could have landed on, because that
    /// one is a lost breakpoint rather than a resolution limit.
    #[doc(hidden)]
    pub fn open_trial(
        &mut self,
        time: f64,
        probe: bool,
    ) -> Result<SharedTrialCursor, MixedSignalError> {
        if self.trial_open {
            return Err(MixedSignalError::TrialProtocol {
                detail: "circuit digital execution already has an open trial".into(),
            });
        }
        if !self.enabled {
            return Err(MixedSignalError::TrialProtocol {
                detail: "circuit digital execution must start before a trial".into(),
            });
        }
        let tick = hdl_tick(time, |at| at.floor_tick(self.resolution))?;
        if !probe && self.accepted_time.is_some_and(|accepted| time <= accepted) {
            return Err(MixedSignalError::TrialProtocol {
                detail: "circuit digital acceptance must advance time".into(),
            });
        }
        // The activations the analog side cannot see run inside this step;
        // only the first one it can see is owed a landing (`lookahead.rs`).
        let landing = if self.runs_ahead() {
            self.extend_ahead(tick)?;
            match self.visible_activation(tick)? {
                Some(visible) => visible.map(|(at, _)| at),
                None => self.digital.next_tick(),
            }
        } else {
            self.digital.next_tick()
        };
        if let Some(next) = landing
            && next < tick
        {
            let scheduled_seconds = self
                .resolution
                .ticks_to_seconds(next)
                .map_err(DigitalRunError::from)?;
            // A trial at the activation's own seconds has landed on it, even
            // where those seconds are a later tick's too and floor to it.
            if scheduled_seconds < time && self.activation_was_reachable(scheduled_seconds) {
                return Err(MixedSignalError::MissedDigitalBreakpoint {
                    scheduled_seconds,
                    trial_seconds: time,
                });
            }
        }
        // Read before the queue is drained, and reported to the instances by
        // the circuit trial: see `ActiveTrial::scheduled_activation`.
        let scheduled_activation = landing.is_some_and(|next| next <= tick);
        super::digital_edges::open_trial(&mut self.digital);
        self.views_synced_at_open.0 = self.views_synced.0;
        let rollback = self.digital.clone();
        let cursor = SharedTrialCursor {
            observers: self.accepted_observers.clone(),
            observation_probes: self.accepted_observation_probes.clone(),
            observation_time: self.accepted_time,
            observation_refinement: None,
            observation_work: 0,
            rollback: Some(rollback),
            time,
            tick,
            published_tick: if self.accepted_observers.is_empty() {
                tick
            } else {
                hdl_tick(self.accepted_time.unwrap_or(0.0), |at| {
                    at.nearest_tick(self.resolution)
                })?
            },
            probe,
            scheduled_activation,
        };
        self.trial_open = true;
        self.view_rollback.open();
        Ok(cursor)
    }
}

/// One circuit trial's place on the shared wheel.
///
/// Data, not a guard: the wheel's pre-trial image travels in here rather than
/// behind a borrow of the coordinator, because the circuit trial that opens one
/// also owns the coordinator, the instances and the code-model lane, and a
/// borrow of the coordinator would lend out the one thing every other lane of
/// that trial has to reach. What replaces the borrow is the circuit trial's own
/// `Drop`, which hands this back to
/// [`MixedDigitalCoordinator::rollback_trial`] on every exit that is not an
/// explicit [`MixedDigitalCoordinator::commit_trial`] — the same discipline,
/// enforced in the one place that owns both halves.
#[derive(Clone)]
#[doc(hidden)]
pub struct SharedTrialCursor {
    observers: Vec<AbsDeltaState>,
    observation_probes: Vec<Option<f64>>,
    observation_time: Option<f64>,
    observation_refinement: Option<f64>,
    /// Work persists across repeated settlement within this trial.
    observation_work: usize,
    rollback: Option<SharedDigital>,
    time: f64,
    tick: u64,
    /// The highest tick this trial has published an A/D bank at, carried for
    /// the life of the trial rather than for one settle pass.
    ///
    /// The same running maximum `ActiveTrial::published_tick` keeps on the
    /// standalone path, and monotone for the same reason: a settle pass is one
    /// Newton iteration of this trial, the next one solves a different
    /// candidate over the same interval, and a root it finds can interpolate
    /// behind a crossing this pass already published and ran the discrete half
    /// on. Re-seeding at the trial's floored tick each pass would let the
    /// store's clock go backwards inside one trial.
    published_tick: u64,
    probe: bool,
    /// Whether the shared queue held an activation due at or before this
    /// trial's tick when it opened. Read once, at the only instant it is
    /// readable — see `MixedSignalHost::note_scheduled_activation`.
    scheduled_activation: bool,
}

/// The coordinator's digital host, shared copy-on-write with the trial images
/// that may restore it, and the event clock a quiet endpoint settle opened
/// without copying it.
///
/// An endpoint settle in which nothing is due writes exactly one thing of the
/// host's own: the event clock it opens at the trial's endpoint (see
/// [`DigitalHost::endpoint_settle_is_idle`]). Holding that clock here, beside
/// the image rather than in it, is what lets such a trial leave the payload a
/// rollback image shares untouched. The pair is the host: every mutable view
/// writes the held clock into the image before anything else, every capture
/// (`Clone`) carries it, and a read of the image that can see the clock goes
/// through [`Self::settled`].
#[derive(Clone)]
pub(crate) struct SharedDigital {
    image: MixedCell<DigitalHost>,
    clock: Option<rspice_veriloga::canonical_ir::DigitalClock>,
}

impl std::ops::Deref for SharedDigital {
    type Target = DigitalHost;

    #[inline]
    fn deref(&self) -> &DigitalHost {
        &self.image
    }
}

impl SharedDigital {
    pub(crate) fn new(host: DigitalHost) -> Self {
        Self {
            image: MixedCell::new(host),
            clock: None,
        }
    }

    pub(crate) fn make_mut(&mut self) -> &mut DigitalHost {
        let host = self.image.make_mut();
        if let Some(clock) = self.clock.take() {
            host.adopt_event_clock(clock);
        }
        host
    }

    fn make_mut_recycling(&mut self, spare: &mut MixedSpare<DigitalHost>) -> &mut DigitalHost {
        let host = self.image.make_mut_recycling(spare);
        if let Some(clock) = self.clock.take() {
            host.adopt_event_clock(clock);
        }
        host
    }

    fn retire(self, spare: &mut MixedSpare<DigitalHost>) {
        self.image.retire(spare);
    }

    /// Whether a capture still shares the image, so a write would copy it.
    fn is_shared(&self) -> bool {
        Arc::strong_count(&self.image.0) > 1
    }

    /// Read the host with its held clock in place: the image itself when no
    /// clock is held, otherwise a copy of it with the clock written. Only
    /// checkpoints read the clock outside a settle.
    fn settled<R>(&self, read: impl FnOnce(&DigitalHost) -> R) -> R {
        match self.clock {
            None => read(&self.image),
            Some(clock) => {
                let mut host = DigitalHost::clone(&self.image);
                host.adopt_event_clock(clock);
                read(&host)
            }
        }
    }
}

/// Whether an endpoint settle may leave a shared image uncopied. Tests turn it
/// off to compare the quiet settle with the copying one it replaces.
fn quiet_endpoints() -> bool {
    #[cfg(test)]
    {
        !COPY_EVERY_ENDPOINT.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static COPY_EVERY_ENDPOINT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Settle an empty analog bank at `tick` through the Active lane, as
/// [`DigitalHost::force_many_from_analog_with`] does after
/// [`DigitalHost::sample_analog_probes`], without copying a shared image the
/// settle leaves as it found it.
///
/// Every trial with an event participant runs this at its endpoint, whether
/// or not anything is due there. When the host is idle at `tick` (see
/// [`DigitalHost::endpoint_settle_is_idle`]) and the probe bank already holds
/// `probes`, the participant's wave runs against the shared image through a
/// deferred exchange. A wave that writes nothing and has nothing more to do
/// leaves the settle nothing to do either — no dispatch, no region, no dump
/// record — so what is left of it is the event clock, held beside the image.
/// Anything else takes the mutable view at that point: the opening writes are
/// made as the copying settle makes them, and the settle goes on from the
/// wave's return, so the image it leaves is the copying settle's.
fn settle_endpoint(
    digital: &mut SharedDigital,
    spare: &mut MixedSpare<DigitalHost>,
    probes: &[Option<f64>],
    tick: u64,
    seconds: f64,
    participant: &mut CircuitAnalogParticipant<'_, '_>,
) -> Result<(), DigitalRunError> {
    if !(quiet_endpoints()
        && digital.is_shared()
        && digital.endpoint_settle_is_idle(tick)
        && digital.analog_samples_match(probes))
    {
        let host = digital.make_mut_recycling(spare);
        host.sample_analog_probes(probes);
        return host.force_many_from_analog_with(&[], tick, seconds, participant);
    }
    let mut endpoint = EndpointSettle {
        digital,
        spare,
        probes,
        tick,
        seconds,
        begun: false,
    };
    let wave = participant.settle_active(&mut DigitalActiveExchange::deferred(
        &mut endpoint,
        tick,
        seconds,
    ));
    match wave {
        Ok(false) if !endpoint.begun => {
            endpoint.digital.clock = Some(rspice_veriloga::canonical_ir::DigitalClock {
                tick,
                absolute_seconds: seconds,
            });
            Ok(())
        }
        Ok(more) => endpoint
            .unique()
            .resume_endpoint_settle(tick, more, participant),
        Err(error) => Err(endpoint.unique().fail_endpoint_settle(error)),
    }
}

/// The host of an endpoint settle that has not yet written: see
/// [`settle_endpoint`].
struct EndpointSettle<'a> {
    digital: &'a mut SharedDigital,
    spare: &'a mut MixedSpare<DigitalHost>,
    probes: &'a [Option<f64>],
    tick: u64,
    seconds: f64,
    /// Whether the mutable view has been taken and the opening writes made.
    begun: bool,
}

impl DeferredHost for EndpointSettle<'_> {
    fn shared(&self) -> &DigitalHost {
        self.digital
    }

    fn unique(&mut self) -> &mut DigitalHost {
        let begun = std::mem::replace(&mut self.begun, true);
        let host = self.digital.make_mut_recycling(self.spare);
        if !begun {
            host.begin_endpoint_settle(self.tick, self.seconds, self.probes);
        }
        host
    }
}

struct CircuitAnalogParticipant<'a, 'p> {
    hosts: &'a mut [MixedSignalHost],
    maps: &'a [DigitalLinkedInstance],
    /// The instances that can hold an analog probe; see [`TrialHosts`].
    takers: &'a [u32],
    solution: &'a [f64],
    external: Option<&'p mut dyn DigitalActiveParticipant>,
}

impl DigitalActiveParticipant for CircuitAnalogParticipant<'_, '_> {
    fn holds_hidden_step_state(&self) -> bool {
        self.external
            .as_ref()
            .is_some_and(|external| external.holds_hidden_step_state())
    }

    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError> {
        match &mut self.external {
            Some(external) => external.settle_active(exchange),
            None => {
                exchange.require_standalone_execution()?;
                Ok(false)
            }
        }
    }
    fn sample_analog(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<(), DigitalRunError> {
        let requested = exchange.analog_sample_requests();
        let mut samples = Vec::new();
        for &index in self.takers {
            let index = index as usize;
            let (Some(host), Some(map)) = (self.hosts.get_mut(index), self.maps.get(index)) else {
                continue;
            };
            let mut producer = AnalogModelParticipant {
                instance: &host.instance,
                analog: &mut host.analog,
                inputs: &host.discrete_inputs,
                probes: &host.analog_probes,
                prepared: &mut host.prepared_analog,
                solution: self.solution,
                signals: Some(&map.signals),
                probe_ids: Some(&map.analog_probes),
                left: left_limit_image(host.trial.as_ref()),
            };
            producer.sample_into(exchange, &requested, &mut samples)?;
        }
        exchange.publish_analog_variables(&samples)
    }
}

impl SharedTrialCursor {
    /// Whether this trial opened on a tick the shared queue already had work
    /// due at.
    ///
    /// The one caller is the acceptance path, which hands the answer to every
    /// enrolled instance before a boundary move at this timepoint is judged.
    #[doc(hidden)]
    pub fn opened_on_scheduled_activation(&self) -> bool {
        self.scheduled_activation
    }

    /// The highest tick this trial has published an A/D bank at.
    ///
    /// Test-only: nothing in the engine reads the mark back, because the one
    /// thing it governs — where the next group publishes — is inside the
    /// settle. What asks is the pin that compares two trial kinds' settles.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn published_tick(&self) -> u64 {
        self.published_tick
    }
}

impl MixedDigitalCoordinator {
    /// Read every process probe before allowing any instance to run.
    #[doc(hidden)]
    pub fn advance(
        &mut self,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
    ) -> Result<(), MixedSignalError> {
        self.advance_with(cursor, hosts, solution, None)
    }

    #[doc(hidden)]
    pub fn advance_with(
        &mut self,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
        participant: Option<&mut dyn DigitalActiveParticipant>,
    ) -> Result<(), MixedSignalError> {
        if !self.accepted_observers.is_empty() && cursor.time > 0.0 {
            if let Some(external) = participant {
                external.prepare_interpolated_execution(endpoint_root_window(
                    cursor.time,
                    self.accepted_time.unwrap_or(0.0),
                    self.analog_step_floor(),
                ))?;
                if cursor.observation_time != Some(cursor.time) {
                    return Ok(());
                }
                return self.advance_endpoint_with(cursor, hosts, solution, Some(external));
            }
            if cursor.observation_time != Some(cursor.time) {
                return Ok(());
            }
        }
        self.advance_endpoint_with(cursor, hosts, solution, participant)
    }

    fn advance_endpoint_with(
        &mut self,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
        participant: Option<&mut dyn DigitalActiveParticipant>,
    ) -> Result<(), MixedSignalError> {
        let coordinator = self;
        let pass = &mut super::SolutionPass::default();
        // An instance that takes no trial refuses a solution only for one that
        // does not reach its nodes, and would have refused it in its place.
        if solution.len() < coordinator.trial_hosts.skipped_max_node() {
            for host in hosts.iter() {
                host.validate_solution(solution, pass)?;
            }
        }
        for &index in coordinator.trial_hosts.taking() {
            let index = index as usize;
            let (Some(host), Some(map)) = (hosts.get(index), coordinator.maps.get(index)) else {
                continue;
            };
            host.validate_solution(solution, pass)?;
            for (probe, global) in host.analog_probes.iter().zip(&map.analog_probes) {
                coordinator.probes[usize::from(*global)] = probe.sample(solution);
            }
        }
        let has_external = participant.is_some();
        let mut participant = CircuitAnalogParticipant {
            hosts,
            maps: &coordinator.maps,
            takers: coordinator.trial_hosts.taking(),
            solution,
            external: participant,
        };
        if coordinator
            .digital
            .next_tick()
            .is_some_and(|next| next <= cursor.tick)
        {
            let digital = coordinator
                .digital
                .make_mut_recycling(&mut coordinator.spare);
            digital.sample_analog_probes(&coordinator.probes);
            let advanced = digital.advance_to_with(cursor.tick, &mut participant);
            advanced.map_err(|error| coordinator.execution_error(error))?;
        }
        if has_external {
            // An XSPICE event or analog input can be due without an HDL timer.
            // Run that physical boundary through the causal lane so quantizing
            // its reporting tick cannot consume an unrelated future timer.
            //
            // Dated by the dialect's own tool: the nearest tick, as an analog
            // event is (LRM 2.4 section 7.3.6.1), or under the ngspice dialect
            // the tick at or before the event, where `d_cosim` writes it into
            // Icarus — see this module's "three time bases".
            //
            // The instant is the due event's own key rather than the
            // endpoint. A coupled event landed one floor late has an endpoint
            // one rounding past its tick image, where the key is the image
            // itself. The earliest due key names the instant of every event
            // this wake delivers, because the stepper lands on the earliest
            // activation, and on the latest of any instants less than one
            // floor apart. An endpoint with no event due is an analog input's
            // wake, dated at the endpoint itself. Never before a tick this
            // trial has already run the wheel at.
            let lattice = coordinator.event_lattice();
            let wake = participant
                .external
                .as_deref()
                .and_then(DigitalActiveParticipant::next_event_time)
                .filter(|due| *due <= cursor.time)
                .unwrap_or(cursor.time);
            let rule = coordinator.foreign_event_tick;
            let tick = hdl_tick(wake, |at| at.foreign_event_tick(lattice, rule))?
                .max(cursor.tick)
                .max(cursor.published_tick);
            let advanced = settle_endpoint(
                &mut coordinator.digital,
                &mut coordinator.spare,
                &coordinator.probes,
                tick,
                cursor.time,
                &mut participant,
            );
            advanced.map_err(|error| coordinator.execution_error(error))?;
        }
        Ok(())
    }

    /// Publish newly detected converter inputs through the analog causal lane.
    /// Immediate threshold consequences use nearest-tick reporting, as the
    /// direct A/D path does. Delayed converter outputs remain queued events.
    #[doc(hidden)]
    pub fn publish_converter_inputs_with(
        &mut self,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
        external: &mut dyn DigitalActiveParticipant,
    ) -> Result<(), MixedSignalError> {
        if !self.accepted_observers.is_empty()
            && cursor.time > 0.0
            && cursor.observation_time != Some(cursor.time)
        {
            // The observer timeline will release endpoint conversion after
            // all earlier physical events have executed or requested refinement.
            return Ok(());
        }
        let tick = hdl_tick(cursor.time, |at| at.nearest_tick(self.resolution))?;
        cursor.published_tick = cursor.published_tick.max(tick);
        let mut participant = CircuitAnalogParticipant {
            hosts,
            maps: &self.maps,
            takers: self.trial_hosts.taking(),
            solution,
            external: Some(external),
        };
        let result = settle_endpoint(
            &mut self.digital,
            &mut self.spare,
            &self.probes,
            cursor.published_tick,
            cursor.time,
            &mut participant,
        );
        result.map_err(|error| self.execution_error(error))
    }

    /// Apply all A/D decisions together, preserving analog activation provenance.
    #[doc(hidden)]
    pub fn publish_adc(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
    ) -> Result<bool, MixedSignalError> {
        self.publish_adc_with(abort, cursor, hosts, solution, None)
    }

    /// Every circuit A/D transition of this settle pass, in ascending crossing
    /// order across all enrolled instances.
    ///
    /// Collected rather than published directly because the order is a
    /// property of the *circuit*, not of any one instance: two instances whose
    /// sense nodes crossed at different instants inside one analog step are
    /// two events at two ticks, and the shared wheel has to see them in the
    /// order the analog world produced them.
    fn collect_adc_publications(
        &mut self,
        cursor: &SharedTrialCursor,
        hosts: &[MixedSignalHost],
    ) -> Result<(), MixedSignalError> {
        let trial_tick = cursor.tick;
        let coordinator = self;
        coordinator.publications.clear();
        for &index in coordinator.trial_hosts.taking() {
            let index = index as usize;
            let Some(host) = hosts.get(index) else {
                continue;
            };
            // An endpoint-dated transition names no tick of its own — see
            // `settle_into`. Rounding this trial's own timestamp here would
            // publish the shared bank one tick past the instant the
            // integrator accepted, which is the same error in the shared path.
            //
            // Read per bridge, from the mark the pass left beside each
            // crossing, because one pass holds both kinds: a bridge that
            // published before the discrete half's write keeps the instant the
            // circuit gave it and the tick nearest that instant. With no trial
            // open there is no interval for anything to have been interpolated
            // across, and every transition of the pass is the timepoint's own.
            let no_trial = host.trial.is_none();
            for (position, (&(bridge, bit), &(_, crossing))) in host
                .scratch
                .bit_drives
                .iter()
                .zip(&host.scratch.crossings)
                .enumerate()
            {
                let endpoint_dated = no_trial
                    || host
                        .scratch
                        .endpoint_dated
                        .get(position)
                        .copied()
                        .unwrap_or(false);
                let tick = if endpoint_dated {
                    trial_tick
                } else {
                    hdl_tick(crossing, |at| at.nearest_tick(coordinator.resolution))?
                };
                coordinator.publications.push(AdcPublication {
                    crossing,
                    tick,
                    host: index,
                    bridge,
                    bit,
                });
            }
        }
        coordinator.publications.sort_by(|left, right| {
            left.crossing
                .total_cmp(&right.crossing)
                .then(left.host.cmp(&right.host))
                .then(left.bridge.cmp(&right.bridge))
        });
        Ok(())
    }

    #[doc(hidden)]
    pub fn publish_adc_with(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
        mut participant: Option<&mut dyn DigitalActiveParticipant>,
    ) -> Result<bool, MixedSignalError> {
        if !self.accepted_observers.is_empty() {
            return self.publish_observed_interval(abort, cursor, hosts, solution, participant);
        }
        self.collect_adc_publications(cursor, hosts)?;
        // The analog candidate instant, which every group publishes against:
        // the continuous half has a solution at the trial's endpoint and
        // nowhere else inside the step, however finely the discrete half dates
        // the transitions it found there.
        let candidate_seconds = cursor.time;
        let mut published_any = false;
        let mut group = 0;
        while group < self.publications.len() {
            let crossing = self.publications[group].crossing;
            let end = self.publications[group..]
                .iter()
                .position(|entry| entry.crossing != crossing)
                .map_or(self.publications.len(), |offset| group + offset);
            // Monotone across the trial, not merely across this pass: a
            // crossing in the lower half of a tick rounds to a slot the
            // digital world has already left, and an earlier group — of this
            // pass or of an earlier Newton iteration of this same trial — may
            // have left a later one still.
            cursor.published_tick = self.publications[group..end]
                .iter()
                .map(|entry| entry.tick)
                .fold(cursor.published_tick, u64::max);
            let published_tick = cursor.published_tick;
            let coordinator = &mut *self;
            coordinator.drives.clear();
            for entry in &coordinator.publications[group..end] {
                let host = &hosts[entry.host];
                let bridge = &host.state.bridges.adc[entry.bridge];
                let global =
                    coordinator.port_signals[entry.host][usize::from(bridge.driven_signal())];
                // Preserve event-connected bits of a partly electrical vector,
                // and bits of it that crossed at another instant. Only
                // physical A/D decisions at *this* instant are external forces.
                match coordinator
                    .drives
                    .iter()
                    .position(|(held, _)| *held == global)
                {
                    Some(slot) => coordinator.drives[slot].1.set_bit(bridge.bit, entry.bit),
                    None => {
                        let mut value = coordinator
                            .digital
                            .read(global)
                            .expect("mapped A/D port")
                            .clone();
                        value.set_bit(bridge.bit, entry.bit);
                        coordinator.drives.push((global, value));
                    }
                }
            }
            let (held, drives) = (&coordinator.digital, &mut coordinator.drives);
            drives.retain(|(global, value)| held.read(*global) != Some(value));
            group = end;
            if coordinator.drives.is_empty() {
                continue;
            }
            let digital = coordinator
                .digital
                .make_mut_recycling(&mut coordinator.spare);
            digital.sample_analog_probes(&coordinator.probes);
            // Reborrowed through a `match` rather than `Option::map`, which
            // would hand the closure's return the outer lifetime and so lend
            // the participant to every later group at once.
            let external: Option<&mut dyn DigitalActiveParticipant> = match &mut participant {
                Some(external) => Some(&mut **external),
                None => None,
            };
            let mut active = CircuitAnalogParticipant {
                hosts: &mut *hosts,
                maps: &coordinator.maps,
                takers: coordinator.trial_hosts.taking(),
                solution,
                external,
            };
            // The crossing dates the event — it is what every process this
            // publication wakes reads as `$abstime`. The trial's own timestamp
            // stays the analog candidate instant, because that is the only
            // time the continuous half has a solution at.
            let result = digital.force_many_from_analog_at(
                &coordinator.drives,
                published_tick,
                crossing,
                candidate_seconds,
                &mut active,
            );
            result.map_err(|error| coordinator.execution_error(error))?;
            published_any = true;
        }
        let counters = self.publish_counter_events_with(cursor, hosts, solution, participant)?;
        Ok(published_any || counters)
    }

    fn publish_counter_events_with(
        &mut self,
        cursor: &mut SharedTrialCursor,
        hosts: &mut [MixedSignalHost],
        solution: &[f64],
        mut participant: Option<&mut dyn DigitalActiveParticipant>,
    ) -> Result<bool, MixedSignalError> {
        let mut published_any = false;
        // Prepare occurrences at the candidate solution before publishing them.
        // Preserve each instance's source occurrence order, including different
        // cells and equal-value writes. Unrelated instances use elaborated order.
        let mut targets = Vec::new();
        for &index in self.trial_hosts.taking() {
            let index = index as usize;
            let (Some(host), Some(map)) = (hosts.get_mut(index), self.maps.get(index)) else {
                continue;
            };
            targets.extend(
                host.analog_event_targets(solution)?
                    .into_iter()
                    .map(|group| {
                        group
                            .into_iter()
                            .map(|(signal, value)| (map.signals[usize::from(signal)], value))
                            .collect::<Vec<_>>()
                    }),
            );
            // Analog-owned integer ports publish in the same lane, as one
            // co-timed group per instance; see `analog_drivers.rs`.
            let driven = host.analog_driver_targets(solution)?;
            if !driven.is_empty() {
                targets.push(
                    driven
                        .into_iter()
                        .map(|(signal, value)| (map.signals[usize::from(signal)], value))
                        .collect(),
                );
            }
        }
        // A trial that has located an event inside its step is never
        // accepted: it is solved again at the event's own instant, and the
        // event is published there, on the tick nearest that instant
        // (Verilog-AMS LRM 2.4 section 7.3.6.1). Running its consequences at
        // this endpoint's tick first would only be undone, and anything they
        // refuse — a zero-delay loop the event enables — would be refused at
        // a tick that depends on the step rather than the event. The
        // observation lane holds back the same way. An interpolated
        // observation marks every instance's trial and the cursor alike, and
        // an analog event only the trial of an instance taking every trial.
        let refining = cursor.observation_refinement.is_some()
            || self.trial_hosts.taking().iter().any(|&index| {
                hosts.get(index as usize).is_some_and(|host| {
                    host.trial
                        .as_ref()
                        .is_some_and(|trial| trial.observation_refinement.is_some())
                })
            });
        if !targets.is_empty() && !refining {
            let tick = hdl_tick(cursor.time, |at| at.nearest_tick(self.resolution))?;
            cursor.published_tick = cursor.published_tick.max(tick);
            for group in targets {
                let drives: Vec<_> = group
                    .into_iter()
                    .map(|(signal, value)| (signal, FourStateValue::from_u64(32, u64::from(value))))
                    .collect();
                let external = participant
                    .as_mut()
                    .map(|external| &mut **external as &mut dyn DigitalActiveParticipant);
                let mut active = CircuitAnalogParticipant {
                    hosts: &mut *hosts,
                    maps: &self.maps,
                    takers: self.trial_hosts.taking(),
                    solution,
                    external,
                };
                let digital = self.digital.make_mut_recycling(&mut self.spare);
                digital.sample_analog_probes(&self.probes);
                let result = digital.force_many_from_analog_at(
                    &drives,
                    cursor.published_tick,
                    cursor.time,
                    cursor.time,
                    &mut active,
                );
                result.map_err(|error| self.execution_error(error))?;
                published_any = true;
            }
        }
        Ok(published_any)
    }

    /// Promote the candidate this cursor opened. The image it carries is
    /// dropped rather than applied.
    #[doc(hidden)]
    pub fn commit_trial(&mut self, mut cursor: SharedTrialCursor) {
        assert!(
            !cursor.probe,
            "a numerical probe cannot commit shared digital state"
        );
        // The accepted trial's HDL output is released now and only now: a
        // rejected trial's records were rolled back with its host image.
        self.release_hdl_output(crate::config::HdlPoint::Transient { time: cursor.time });
        self.accepted_time = Some(cursor.time);
        self.accepted_observers = std::mem::take(&mut cursor.observers);
        self.accepted_observation_probes = std::mem::take(&mut cursor.observation_probes);
        self.trial_open = false;
        self.view_rollback.close();
        if let Some(image) = cursor.rollback.take() {
            image.retire(&mut self.spare);
        }
        self.restart_view_log();
    }

    /// The held equilibrium this coordinator keeps, as an image a rebuilt
    /// circuit of the same digital structure can adopt.
    ///
    /// In-memory and time-zero only: the store is shared copy-on-write rather
    /// than serialized, because the image never leaves the analysis that
    /// rebuilds the circuit, and it is captured between DC sweep points where
    /// no trial is open and no time has been accepted.
    #[doc(hidden)]
    pub fn equilibrium_image(&self) -> Result<CoordinatorEquilibriumImage, String> {
        if !self.enabled || self.trial_open || self.accepted_time.is_some() {
            return Err(
                "the held equilibrium image requires a started, idle time-zero coordinator".into(),
            );
        }
        Ok(CoordinatorEquilibriumImage {
            topology: self.checkpoint_topology()?,
            digital: self.digital.clone(),
            observers: self.accepted_observers.clone(),
            probes: self.accepted_observation_probes.clone(),
        })
    }

    /// Adopt a held equilibrium captured on another elaboration of this
    /// circuit, iff its digital structure is this one's. Returns `false`,
    /// leaving this coordinator as it was, when the structures differ.
    #[doc(hidden)]
    pub fn adopt_equilibrium_image(
        &mut self,
        image: &CoordinatorEquilibriumImage,
    ) -> Result<bool, String> {
        if !self.enabled || self.trial_open || self.accepted_time.is_some() {
            return Err("a held equilibrium is adopted only by a started, idle coordinator".into());
        }
        if image.topology != self.checkpoint_topology()?
            || image.observers.len() != self.accepted_observers.len()
            || image.probes.len() != self.accepted_observation_probes.len()
        {
            return Ok(false);
        }
        self.digital = image.digital.clone();
        self.views_synced.0 = None;
        self.lookahead.forget();
        self.accepted_observers.clone_from(&image.observers);
        self.accepted_observation_probes.clone_from(&image.probes);
        Ok(true)
    }

    /// Keep the time-zero store this cursor's trial settled as the held
    /// equilibrium. The image it carries is dropped rather than applied, and
    /// no time is accepted: the next trial at time zero opens on this store,
    /// so it is the operating point again rather than a repeated timepoint.
    #[doc(hidden)]
    pub fn commit_equilibrium(
        &mut self,
        mut cursor: SharedTrialCursor,
    ) -> Result<(), MixedSignalError> {
        assert!(
            !cursor.probe,
            "a numerical probe cannot commit shared digital state"
        );
        // Output is printed once per committed equilibrium, which ends its
        // time step: the `initial` blocks and the operating point settled
        // time zero, and a held monitor region prints what they left. The
        // store kept here has run its time-zero activations, so a transient
        // that continues from it does not print them again.
        let held = self.release_monitor_region();
        self.lookahead.forget();
        self.release_hdl_output(crate::config::HdlPoint::OperatingPoint);
        self.accepted_observers = std::mem::take(&mut cursor.observers);
        self.accepted_observation_probes = std::mem::take(&mut cursor.observation_probes);
        self.trial_open = false;
        self.view_rollback.close();
        cursor.rollback = None;
        held
    }

    /// Print the monitor region held at the accepted tick, which the
    /// operating point or the run's end closes.
    fn release_monitor_region(&mut self) -> Result<(), MixedSignalError> {
        if !self.digital.monitor_region_held() {
            return Ok(());
        }
        let released = self.digital.make_mut().release_monitor_region();
        released.map_err(|error| self.execution_error(error))
    }

    /// The transient's last accepted point, at `time`, ends its time step: a
    /// monitor region held there prints now, before the run's final
    /// checkpoint captures the design, so a run resumed from that checkpoint
    /// does not print it again.
    pub(crate) fn end_hdl_step(&mut self, time: f64) -> Result<(), MixedSignalError> {
        self.release_monitor_region()?;
        self.release_hdl_output(crate::config::HdlPoint::Transient { time });
        Ok(())
    }

    /// The transient ended at `time`, its stop time, without the design's
    /// `$finish`, `$stop` or `$fatal`. The design's dump closes with the tick
    /// that time reached, as a digital run's closes with its last event's,
    /// and the closing line is released with the run's output.
    pub(crate) fn end_hdl_run(&mut self, time: f64) -> Result<(), MixedSignalError> {
        self.end_hdl_step(time)?;
        if !self.digital.hdl_dump_open() {
            return Ok(());
        }
        let tick = hdl_tick(time, |at| at.floor_tick(self.resolution))?;
        self.digital.make_mut().end_hdl_run(tick, time);
        self.release_hdl_output(crate::config::HdlPoint::Transient { time });
        Ok(())
    }

    /// Hand the digital host's journal to the run's sink, stamped with the
    /// point that accepted it.
    fn release_hdl_output(&mut self, point: crate::config::HdlPoint) {
        if self.digital.has_hdl_output() {
            let records = self.digital.make_mut().drain_hdl_output();
            if let Some(sink) = &self.hdl_output {
                for mut record in records {
                    record.point = point;
                    if let Some(instance) = self
                        .hdl_cards
                        .get(&record.origin.scope.to_ascii_uppercase())
                    {
                        let (check, text) =
                            crate::netlist::pspice_report(&record.text, &instance.nodes);
                        record.text = text;
                        record.origin.card = Some(crate::config::HdlCard {
                            check,
                            ..instance.card.clone()
                        });
                    }
                    sink.emit(&record);
                }
            }
        }
    }

    /// Put the wheel back where the cursor's trial found it.
    ///
    /// Called from the circuit trial's `Drop` on every exit that did not
    /// commit, which is what makes a rejected trial's publications, process
    /// resumptions and queued events disappear together.
    #[doc(hidden)]
    pub fn rollback_trial(&mut self, mut cursor: SharedTrialCursor) {
        if let Some(rollback) = cursor.rollback.take() {
            std::mem::replace(&mut self.digital, rollback).retire(&mut self.spare);
        }
        // The views go back with the store: each instance restores the view
        // its trial opened on, and the circuit has put back the views of the
        // instances that took none (`Self::restore_untried_views`).
        self.views_synced.0 = self.views_synced_at_open.0;
        self.trial_open = false;
        self.view_rollback.close();
    }
}
