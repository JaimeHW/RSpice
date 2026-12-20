//! Bit-level net identities over the compiled signal view.
//! Only wires are collapsed here. Variable ports first receive the linker's
//! explicit continuous connection process, preserving HDL scheduling semantics.
use super::strength::{NetResolution, StrengthBit};
use super::*;
use crate::xspice::event_scheduler::EventTarget;
use crate::xspice::logic_map;
use crate::xspice::{DigitalState, DigitalValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct ExternalBitDriverId(pub(super) usize);

impl ExternalBitDriverId {
    #[doc(hidden)]
    pub fn index(self) -> usize {
        self.0
    }
}

/// One resolved-net change. The first change of each atomic publication is
/// marked so an event participant can reconstruct simultaneous vector updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct DigitalBitChange {
    pub net: usize,
    pub previous: DigitalValue,
    pub value: DigitalValue,
    pub starts_publication: bool,
}

#[doc(hidden)]
pub use rspice_veriloga::canonical_ir::digital::DigitalNetBit as DigitalBitConnection;

#[derive(Clone, serde::Serialize)]
struct BitNet {
    members: Vec<DigitalBitConnection>,
    contributions: Vec<(usize, u32)>,
    external_nets: Vec<usize>,
    /// The net's driver-receiver segregation, when a bidirectional connect
    /// module joins it.
    segregation: Option<Segregation>,
    /// The `driver_update` counters of the connect module ports on the net
    /// (Verilog-AMS LRM 2.4 section 9.22.4), each advanced whenever one of
    /// the net's drivers takes a new value.
    driver_counters: Vec<DigitalSignalId>,
}

/// Driver-receiver segregation on a net a bidirectional connect module
/// joins (Verilog-AMS LRM 2.4 sections 7.8.4 and 9.22.5): every other
/// driver of the net resolves together, and that resolution is what the
/// connect module's digital port reads; the connect module's own drive, an
/// authored module's assignment to that port or the built-in bidirectional
/// converter's A/D half, is all the net's receivers see.
#[derive(Clone, Default, serde::Serialize)]
struct Segregation {
    /// Members that are a bidirectional connect module's digital port.
    converter_members: Vec<DigitalBitConnection>,
    /// Their contributions: the connect module's assignments to the port.
    converter_contributions: Vec<(usize, u32)>,
    /// Every other member: the net's receivers, and drivers where they drive.
    driver_members: Vec<DigitalBitConnection>,
    /// Every other contribution: the net's drivers in the design.
    driver_contributions: Vec<(usize, u32)>,
    /// The external drivers that are a built-in bidirectional converter's
    /// A/D half.
    converter_externals: Vec<usize>,
}

/// Whether `signal` is a connect module's, whose drivers the driver access
/// functions do not count (Verilog-AMS LRM 2.4 section 9.22).
fn connect_owned(topology: &BitTopology, signal: DigitalSignalId) -> bool {
    topology
        .connect_owned
        .get(usize::from(signal))
        .copied()
        .unwrap_or(false)
}

impl Segregation {
    /// A net none of whose members or contributions is a converter's yet.
    fn all_drivers(members: &[DigitalBitConnection], contributions: &[(usize, u32)]) -> Self {
        Self {
            driver_members: members.to_vec(),
            driver_contributions: contributions.to_vec(),
            ..Self::default()
        }
    }
}

/// What a connected net reads as: the drive of the design `hdl`, what its
/// receivers see, and what a converter reading the net's other drivers sees.
/// The last two differ only on a segregated net.
#[derive(Clone, Copy)]
struct NetReading {
    hdl: StrengthBit,
    receivers: DigitalValue,
    drivers: DigitalValue,
}

#[derive(Clone, serde::Serialize)]
struct BitTopology {
    nets: Vec<BitNet>,
    /// Stable caller net identities mapped onto connected components.
    external_nets: Vec<usize>,
    by_signal: Vec<Vec<usize>>,
    external_sources: Vec<(usize, EventTarget)>,
    external_by_net: Vec<Vec<usize>>,
    other_driver_observers: Vec<bool>,
    observed: Vec<bool>,
    external_attached: bool,
    /// The signals of connect modules, whose drivers the driver access
    /// functions do not count (section 9.22); empty when no connect module
    /// reads its drivers.
    connect_owned: Vec<bool>,
}

pub(super) struct ConnectedBits {
    topology: Arc<BitTopology>,
    /// Each net's value as its receivers, the design's and XSPICE's, see it:
    /// every driver resolved, but on a segregated net the converter's drive.
    resolved: Paged<DigitalValue>,
    external_values: Paged<DigitalValue>,
    other_driver_values: Paged<DigitalValue>,
    /// Each net's drivers as the driver access functions read them, at the
    /// last resolution, for a net with `driver_update` counters; empty for
    /// every other net.
    driver_values: Paged<Vec<(i8, i8)>>,
    pending: Paged<Option<FourStateValue>>,
    touched: Vec<DigitalSignalId>,
}

/// Written out so a trial image refills these tables in place; see
/// `host/image.rs`. Both methods destructure, so a new field must be placed.
impl Clone for ConnectedBits {
    fn clone(&self) -> Self {
        let Self {
            topology,
            resolved,
            external_values,
            other_driver_values,
            driver_values,
            pending,
            touched,
        } = self;
        Self {
            topology: Arc::clone(topology),
            resolved: resolved.clone(),
            external_values: external_values.clone(),
            other_driver_values: other_driver_values.clone(),
            driver_values: driver_values.clone(),
            pending: pending.clone(),
            touched: touched.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            topology,
            resolved,
            external_values,
            other_driver_values,
            driver_values,
            pending,
            touched,
        } = self;
        let Self {
            topology: source_topology,
            resolved: source_resolved,
            external_values: source_external_values,
            other_driver_values: source_other_driver_values,
            driver_values: source_driver_values,
            pending: source_pending,
            touched: source_touched,
        } = source;
        topology.clone_from(source_topology);
        resolved.clone_from(source_resolved);
        external_values.clone_from(source_external_values);
        other_driver_values.clone_from(source_other_driver_values);
        driver_values.clone_from(source_driver_values);
        pending.clone_from(source_pending);
        touched.clone_from(source_touched);
    }
}

impl ConnectedBits {
    /// Whether this is, for the rest of the time step being settled, the
    /// state `saved` was; see `DigitalHost::repeats`.
    pub(super) fn same_step_state(&self, saved: &Self) -> bool {
        let Self {
            topology: _,
            resolved,
            external_values,
            other_driver_values,
            driver_values,
            pending,
            touched,
        } = self;
        *resolved == saved.resolved
            && *external_values == saved.external_values
            && *other_driver_values == saved.other_driver_values
            && *driver_values == saved.driver_values
            && *pending == saved.pending
            && *touched == saved.touched
    }

    pub(super) fn checkpoint(&self) -> Result<BitCheckpoint, String> {
        if !self.touched.is_empty() || self.pending.iter().any(Option::is_some) {
            return Err("bit publication is not drained".into());
        }
        Ok(BitCheckpoint {
            topology: super::checkpoint::fingerprint(self.topology.as_ref())?,
            resolved: self.resolved.to_vec(),
            external: self.external_values.to_vec(),
            other_drivers: self.other_driver_values.to_vec(),
            driver_values: self.driver_values.to_vec(),
        })
    }

    pub(super) fn restore_checkpoint(&self, image: &BitCheckpoint) -> Result<Self, String> {
        if image.topology != super::checkpoint::fingerprint(self.topology.as_ref())?
            || image.resolved.len() != self.resolved.len()
            || image.external.len() != self.external_values.len()
            || image.other_drivers.len() != self.other_driver_values.len()
            || image.driver_values.len() != self.driver_values.len()
        {
            return Err("bit checkpoint topology or dimensions differ".into());
        }
        let mut restored = Self::fresh(Arc::clone(&self.topology));
        restored.resolved = image.resolved.clone().into();
        restored.external_values = image.external.clone().into();
        restored.other_driver_values = image.other_drivers.clone().into();
        restored.driver_values = image.driver_values.clone().into();
        Ok(restored)
    }

    fn fresh(topology: Arc<BitTopology>) -> Self {
        Self {
            resolved: vec![DigitalValue::high_z(); topology.nets.len()].into(),
            external_values: vec![DigitalValue::high_z(); topology.external_sources.len()].into(),
            other_driver_values: vec![DigitalValue::high_z(); topology.external_sources.len()]
                .into(),
            driver_values: vec![Vec::new(); topology.nets.len()].into(),
            pending: vec![None; topology.by_signal.len()].into(),
            touched: Vec::new(),
            topology,
        }
    }

    fn edit<'a>(
        &'a mut self,
        signal: DigitalSignalId,
        current: &FourStateValue,
    ) -> &'a mut FourStateValue {
        let slot = &mut self.pending[usize::from(signal)];
        if slot.is_none() {
            *slot = Some(current.clone());
            self.touched.push(signal);
        }
        slot.as_mut().unwrap()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct BitCheckpoint {
    topology: [u8; 32],
    resolved: Vec<DigitalValue>,
    external: Vec<DigitalValue>,
    other_drivers: Vec<DigitalValue>,
    driver_values: Vec<Vec<(i8, i8)>>,
}

impl DigitalSignalStore {
    /// Install elaborated wire-bit groups before any process execution.
    /// Validation and allocation finish before the existing topology changes.
    pub(crate) fn connect_bits(
        &mut self,
        nets: &[Vec<DigitalBitConnection>],
    ) -> Result<(), String> {
        if self.connected.as_ref().is_some_and(|bits| {
            !bits.topology.external_nets.is_empty() || bits.topology.external_attached
        }) {
            return Err("digital bit connections are already installed".into());
        }
        // Source aliases and circuit event nets share one union graph. Caller
        // net IDs stay stable even when HDL hierarchy joins two circuit nets.
        let mut groups = nets.to_vec();
        groups.extend(
            self.plan
                .bit_aliases
                .iter()
                .map(|alias| vec![alias.left, alias.right]),
        );
        let mut parents: Vec<_> = (0..groups.len()).collect();
        fn root(parents: &mut [usize], mut index: usize) -> usize {
            while parents[index] != index {
                parents[index] = parents[parents[index]];
                index = parents[index];
            }
            index
        }
        let mut claimed = std::collections::BTreeMap::new();
        for (group, members) in groups.iter().enumerate() {
            if members.is_empty() {
                return Err(format!("digital event net {group} has no endpoints"));
            }
            for &member in members {
                let signal = usize::from(member.signal);
                if signal >= self.values.len()
                    || self.kinds[signal].is_real()
                    || self.variables[signal]
                    || member.bit >= self.widths[signal]
                {
                    return Err(format!(
                        "digital event net {group} requires a declared wire bit, got signal {signal} bit {}",
                        member.bit
                    ));
                }
                // A joined net resolves without a `trireg`'s charge (IEEE
                // 1364-2005 section 4.6.3), so the join is refused.
                if self
                    .strengths
                    .charges
                    .get(signal)
                    .is_some_and(Option::is_some)
                {
                    return Err(format!(
                        "`{}` is a `trireg`, and a charge storage net joined to a circuit net \
                         has no lowered form yet",
                        super::signal_name(&self.plan, member.signal)
                    ));
                }
                if let Some(&previous) = claimed.get(&member) {
                    let left = root(&mut parents, previous);
                    let right = root(&mut parents, group);
                    parents[left.max(right)] = left.min(right);
                } else {
                    claimed.insert(member, group);
                }
            }
        }
        let mut topology = BitTopology {
            nets: Vec::new(),
            external_nets: Vec::with_capacity(nets.len()),
            by_signal: vec![Vec::new(); self.values.len()],
            external_sources: Vec::new(),
            external_by_net: Vec::new(),
            other_driver_observers: Vec::new(),
            observed: vec![false; nets.len()],
            external_attached: false,
            connect_owned: Vec::new(),
        };
        let mut components = std::collections::BTreeMap::new();
        for (group, members) in groups.into_iter().enumerate() {
            let representative = root(&mut parents, group);
            let net = *components.entry(representative).or_insert_with(|| {
                let index = topology.nets.len();
                topology.nets.push(BitNet {
                    members: Vec::new(),
                    contributions: Vec::new(),
                    external_nets: Vec::new(),
                    segregation: None,
                    driver_counters: Vec::new(),
                });
                index
            });
            topology.nets[net].members.extend(members);
            if group < nets.len() {
                topology.external_nets.push(net);
                topology.nets[net].external_nets.push(group);
            }
        }
        for (net_index, net) in topology.nets.iter_mut().enumerate() {
            net.members.sort_unstable();
            net.members.dedup();
            let mut contributions = BTreeSet::new();
            for member in &net.members {
                let signal = usize::from(member.signal);
                if topology.by_signal[signal].last() != Some(&net_index) {
                    topology.by_signal[signal].push(net_index);
                }
                let span = self.spans[signal];
                for slot in span.start..span.start + span.count {
                    if let Ok(offset) =
                        u32::try_from(i64::from(member.bit) - self.contributions[slot].low)
                    {
                        contributions.insert((slot, offset));
                    }
                }
            }
            net.contributions = contributions.into_iter().collect();
        }
        topology.external_by_net = vec![Vec::new(); topology.nets.len()];
        self.connected = Some(ConnectedBits::fresh(Arc::new(topology)));
        Ok(())
    }

    /// Segregate the nets that `members`, the bits of a bidirectional
    /// connect module's digital port, join; see [`Segregation`]. Runs after
    /// [`Self::connect_bits`] and before any process executes.
    pub(crate) fn segregate_bits(
        &mut self,
        members: &[DigitalBitConnection],
    ) -> Result<(), String> {
        if members.is_empty() {
            return Ok(());
        }
        let connected = self.connected.as_mut().ok_or("no connected bit topology")?;
        let topology = Arc::make_mut(&mut connected.topology);
        for member in members {
            let index = topology
                .by_signal
                .get(usize::from(member.signal))
                .into_iter()
                .flatten()
                .copied()
                .find(|&index| topology.nets[index].members.contains(member))
                .ok_or_else(|| {
                    format!(
                        "connect module port bit {} of signal {} joins no event net",
                        member.bit,
                        usize::from(member.signal)
                    )
                })?;
            let net = &mut topology.nets[index];
            let segregation = net
                .segregation
                .get_or_insert_with(|| Segregation::all_drivers(&net.members, &net.contributions));
            if !segregation.converter_members.contains(member) {
                segregation.converter_members.push(*member);
            }
        }
        for net in &mut topology.nets {
            let Some(segregation) = &mut net.segregation else {
                continue;
            };
            let converter = &segregation.converter_members;
            let owned = |&(slot, offset): &(usize, u32)| {
                converter.iter().any(|member| {
                    let span = self.spans[usize::from(member.signal)];
                    (span.start..span.start + span.count).contains(&slot)
                        && i64::from(member.bit) - self.contributions[slot].low == i64::from(offset)
                })
            };
            let (converter_contributions, driver_contributions) = net
                .contributions
                .iter()
                .partition(|contribution| owned(contribution));
            segregation.converter_contributions = converter_contributions;
            segregation.driver_contributions = driver_contributions;
            segregation.driver_members = net
                .members
                .iter()
                .filter(|member| !converter.contains(member))
                .copied()
                .collect();
        }
        Ok(())
    }

    /// Segregate the nets that the external `drivers`, a built-in
    /// bidirectional converter's A/D half each, drive; see [`Segregation`].
    pub(crate) fn segregate_external_bits(
        &mut self,
        drivers: &[ExternalBitDriverId],
    ) -> Result<(), String> {
        if drivers.is_empty() {
            return Ok(());
        }
        let connected = self.connected.as_mut().ok_or("no connected bit topology")?;
        let topology = Arc::make_mut(&mut connected.topology);
        for driver in drivers {
            let (net, _) = topology
                .external_sources
                .get(driver.0)
                .ok_or_else(|| format!("unknown external bit driver {}", driver.0))?;
            let net = &mut topology.nets[topology.external_nets[*net]];
            let segregation = net
                .segregation
                .get_or_insert_with(|| Segregation::all_drivers(&net.members, &net.contributions));
            if !segregation.converter_externals.contains(&driver.0) {
                segregation.converter_externals.push(driver.0);
            }
        }
        Ok(())
    }

    /// Give the connect modules whose signals are `owned` their drivers'
    /// view (Verilog-AMS LRM 2.4 section 9.22): each `driver_update`
    /// counter the plan declares watches the net its port joins, and the
    /// driver access functions count every driver of that net but a connect
    /// module's own. Runs after the external drivers are attached, if any,
    /// and before any process executes.
    pub(crate) fn enable_driver_access(&mut self, owned: &[DigitalSignalId]) -> Result<(), String> {
        let Some(mut connected) = self.connected.take() else {
            return match self.plan.driver_updates.first() {
                None => Ok(()),
                Some(update) => Err(format!(
                    "`driver_update` watches the drivers of the net port `{}` joins, and it \
                     joins none",
                    super::signal_name(&self.plan, update.port)
                )),
            };
        };
        let watched = self.watch_driver_updates(&mut connected, owned);
        self.connected = Some(connected);
        watched
    }

    /// [`Self::enable_driver_access`] on the connected bits, taken out of
    /// the store while their topology changes.
    fn watch_driver_updates(
        &self,
        connected: &mut ConnectedBits,
        owned: &[DigitalSignalId],
    ) -> Result<(), String> {
        let updates = &self.plan.driver_updates;
        let topology = Arc::make_mut(&mut connected.topology);
        topology.connect_owned = vec![false; self.values.len()];
        for signal in owned {
            if let Some(owned) = topology.connect_owned.get_mut(usize::from(*signal)) {
                *owned = true;
            }
        }
        for update in updates {
            let member = DigitalBitConnection {
                signal: update.port,
                bit: 0,
            };
            let net = topology
                .by_signal
                .get(usize::from(update.port))
                .into_iter()
                .flatten()
                .copied()
                .find(|&index| topology.nets[index].members.contains(&member))
                .ok_or_else(|| {
                    format!(
                        "`driver_update` watches the drivers of the net port `{}` joins, and it \
                         joins none",
                        super::signal_name(&self.plan, update.port)
                    )
                })?;
            let watched = &topology.nets[net];
            let delayed = watched.contributions.iter().any(|&(slot, _)| {
                self.delayed_driver(slot) && !self.connect_owned_slot(topology, watched, slot)
            }) || watched.members.iter().any(|member| {
                !connect_owned(topology, member.signal) && self.delays_net(member.signal)
            });
            if delayed {
                return Err(format!(
                    "`driver_update` on port `{}` watches a net with a delayed driver: a \
                     driver update is the moment a new value is scheduled on a driver \
                     (Verilog-AMS LRM 2.4 section 9.22.4), ahead of the value itself, and \
                     RSpice does not expose a driver's pending value to a connect module yet",
                    super::signal_name(&self.plan, update.port)
                ));
            }
            topology.nets[net].driver_counters.push(update.counter);
        }
        Ok(())
    }

    /// Whether a connect module makes contribution `slot` of `net`, which
    /// the driver access functions do not count.
    fn connect_owned_slot(&self, topology: &BitTopology, net: &BitNet, slot: usize) -> bool {
        // A net's contributions are its members' (`connect_bits`).
        net.members.iter().any(|member| {
            let span = self.spans[usize::from(member.signal)];
            connect_owned(topology, member.signal)
                && (span.start..span.start + span.count).contains(&slot)
        })
    }

    /// The drivers of connected net `net_index` the driver access functions
    /// count (Verilog-AMS LRM 2.4 section 9.22): its contributions that no
    /// connect module makes, in slot order; the pull a `tri0` or `tri1`
    /// member's net type adds, the kernel's driver of section 9.23.4; then
    /// its XSPICE drivers but a built-in converter's, in their order. A
    /// contribution with no value yet is a driver at `HiZ`.
    fn access_drivers(&self, connected: &ConnectedBits, net_index: usize) -> Vec<StrengthBit> {
        let topology = &connected.topology;
        let net = &topology.nets[net_index];
        let owned_signal = |signal: DigitalSignalId| connect_owned(topology, signal);
        let owned = |slot: usize| self.connect_owned_slot(topology, net, slot);
        let converter = |slot: &usize| {
            crate::xspice::is_auto_bridge_name(&topology.external_sources[*slot].1.instance)
                || net
                    .segregation
                    .as_ref()
                    .is_some_and(|segregation| segregation.converter_externals.contains(slot))
        };
        let mut drivers: Vec<StrengthBit> = net
            .contributions
            .iter()
            .filter(|(slot, _)| !owned(*slot))
            .map(|&(slot, offset)| match &self.contributions[slot].value {
                ContributionValue::FourState(Some(value))
                    if offset < value.width() - u32::from(self.slot_gate(slot).is_some()) =>
                {
                    self.contribution_bit(slot, value, offset)
                }
                _ => StrengthBit::HIGH_Z,
            })
            .collect();
        let mut seen = None;
        for member in &net.members {
            if seen == Some(member.signal) {
                continue;
            }
            seen = Some(member.signal);
            if owned_signal(member.signal) {
                continue;
            }
            if let NetResolution::Strength(Some(implicit)) =
                self.strengths.nets[usize::from(member.signal)]
            {
                drivers.push(implicit);
            }
        }
        drivers.extend(
            topology.external_by_net[net_index]
                .iter()
                .filter(|slot| !converter(slot))
                .map(|&slot| logic_map::hdl_strength(connected.external_values[slot])),
        );
        drivers
    }

    /// The port of the first `driver_update` that no net watches for, which
    /// would never wake: a connect module not enrolled with the nets its
    /// port joins.
    pub(crate) fn unwatched_driver_update(&self) -> Option<String> {
        let topology = self.connected.as_ref().map(|connected| &connected.topology);
        self.plan
            .driver_updates
            .iter()
            .find(|update| {
                !topology.is_some_and(|topology| {
                    topology
                        .nets
                        .iter()
                        .any(|net| net.driver_counters.contains(&update.counter))
                })
            })
            .map(|update| super::signal_name(&self.plan, update.port))
    }

    /// A connect module's driver access function on its port `port`
    /// (Verilog-AMS LRM 2.4 section 9.22); see
    /// [`DigitalEnvironment::driver_query`].
    pub(super) fn connected_driver_query(
        &self,
        port: DigitalSignalId,
        query: rspice_veriloga::canonical_ir::DigitalDriverQuery,
        index: Option<u64>,
    ) -> Result<FourStateValue, String> {
        use rspice_veriloga::canonical_ir::DigitalDriverQuery as Query;
        let name = query.name();
        let port_name = super::signal_name(&self.plan, port);
        let member = DigitalBitConnection {
            signal: port,
            bit: 0,
        };
        let net = self.connected.as_ref().and_then(|connected| {
            connected
                .topology
                .by_signal
                .get(usize::from(port))
                .into_iter()
                .flatten()
                .copied()
                .find(|&index| connected.topology.nets[index].members.contains(&member))
                .map(|index| (connected, index))
        });
        let Some((connected, net)) = net else {
            return Err(format!(
                "`{name}` reads the drivers of the net port `{port_name}` joins, and it joins none"
            ));
        };
        let drivers = self.access_drivers(connected, net);
        if query == Query::Count {
            return Ok(FourStateValue::from_u64(32, drivers.len() as u64));
        }
        let Some(driver) = index
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| drivers.get(index))
        else {
            return Err(format!(
                "`{name}({port_name}, {})` names no driver: the net `{port_name}` joins has {} \
                 driver{}, numbered from 0 (Verilog-AMS LRM 2.4 section 9.22.1)",
                index.map_or_else(|| "x".to_string(), |index| index.to_string()),
                drivers.len(),
                if drivers.len() == 1 { "" } else { "s" },
            ));
        };
        Ok(match query {
            Query::State => FourStateValue::from_bits_msb_first(&[driver.value()]),
            Query::Strength => FourStateValue::from_u64(32, driver.driver_strength_code()),
            // `DRIVER_UNKNOWN`: section 9.23.4's answer from a simulator that
            // does not classify its drivers.
            Query::Type | Query::Count => FourStateValue::from_u64(32, 0),
        })
    }

    pub(crate) fn inherit_bit_connections(&mut self, source: &Self) {
        self.connected = source
            .connected
            .as_ref()
            .map(|connected| ConnectedBits::fresh(Arc::clone(&connected.topology)));
        self.external_reals = source
            .external_reals
            .as_ref()
            .map(|reals| reals.fresh(&self.kinds));
    }

    /// What the design drives onto bit `bit` (a storage position) of
    /// `signal`, at its strengths (IEEE 1364-2005 section 7.10): the connected
    /// net's drivers when the bit is a member of one, and the signal's own
    /// otherwise.
    pub(crate) fn boundary_drive(
        &self,
        signal: DigitalSignalId,
        bit: u32,
    ) -> Option<super::strength::BitDrive> {
        if let Some(connected) = &self.connected {
            let topology = &connected.topology;
            let member = topology
                .by_signal
                .get(usize::from(signal))
                .into_iter()
                .flatten()
                .map(|&index| &topology.nets[index])
                .find(|net| {
                    net.members
                        .iter()
                        .any(|member| member.signal == signal && member.bit == bit)
                });
            if let Some(net) = member {
                return Some(self.net_drive(net));
            }
        }
        self.strengths_of(signal)
            .get(bit as usize)
            .map(|strength| strength.drive())
    }

    /// A connected net's drive at the boundary: its drivers at their
    /// strengths, or a forced member's value, driven strong, while the force
    /// lasts (section 9.3.2), as [`Self::forced_connected_value`] reads it.
    fn net_drive(&self, net: &BitNet) -> super::strength::BitDrive {
        let forced = if self.overrides.is_empty() {
            None
        } else {
            net.members
                .iter()
                .find_map(|member| self.forced_bit(member.signal, member.bit))
        };
        forced
            .map_or_else(|| self.driver_strength(net), StrengthBit::strong)
            .drive()
    }

    pub(crate) fn connected_value(&self, net: usize) -> Option<DigitalValue> {
        let bits = self.connected.as_ref()?;
        bits.resolved
            .get(*bits.topology.external_nets.get(net)?)
            .copied()
    }

    /// What a converter on the caller's event net `net` converts: the
    /// [`Self::boundary_drive`] of its member bits, resolved with every
    /// XSPICE driver of the net but `excluded` (the inserted converters',
    /// which read the analog side back) as one net under IEEE 1364-2005
    /// section 7.10. Verilog-AMS
    /// resolves a digital segment's drivers before its connect module reads
    /// it, so a code model driving the net beside the design is converted
    /// with it, and a strong 0 against a strong 1 converts as `StX`. A forced
    /// member decides the net, as [`Self::net_drive`] reads it.
    pub(crate) fn connected_drive(
        &self,
        net: usize,
        excluded: &[ExternalBitDriverId],
    ) -> Option<super::strength::BitDrive> {
        let bits = self.connected.as_ref()?;
        let index = *bits.topology.external_nets.get(net)?;
        let net = bits.topology.nets.get(index)?;
        let mut drivers = bits.topology.external_by_net[index]
            .iter()
            .filter(|&&slot| !excluded.contains(&ExternalBitDriverId(slot)))
            .map(|&slot| bits.external_values[slot])
            .filter(|value| value.state != DigitalState::HighZ)
            .peekable();
        if drivers.peek().is_none() || self.forced_connected_value(net).is_some() {
            return Some(self.net_drive(net));
        }
        let resolved = drivers.fold(self.driver_strength(net), |resolved, value| {
            resolved.resolve(logic_map::hdl_strength(value))
        });
        Some(resolved.drive())
    }

    /// Validate the complete external topology before assigning any identity.
    pub(crate) fn attach_external_bits(
        &mut self,
        observed: &[usize],
        drivers: &[(usize, EventTarget)],
    ) -> Result<Vec<ExternalBitDriverId>, String> {
        let connected = self.connected.as_mut().ok_or("no connected bit topology")?;
        if connected.topology.external_attached {
            return Err("external bit participants are already attached".into());
        }
        let count = connected.topology.external_nets.len();
        if let Some(net) = observed
            .iter()
            .copied()
            .chain(drivers.iter().map(|(net, _)| *net))
            .find(|net| *net >= count)
        {
            return Err(format!(
                "external participant refers to unknown event net {net}"
            ));
        }
        let mut identities = std::collections::HashSet::new();
        for (_, target) in drivers {
            if !identities.insert(target.clone()) {
                return Err(format!(
                    "external output driver {}.{}[{}] is declared twice",
                    target.instance, target.port_name, target.driver_index
                ));
            }
        }
        if let Some((_, target)) = drivers.iter().find(|(net, target)| {
            !crate::xspice::is_auto_bridge_name(&target.instance)
                && !connected.topology.nets[connected.topology.external_nets[*net]]
                    .driver_counters
                    .is_empty()
        }) {
            return Err(format!(
                "`driver_update` watches a net the XSPICE code model `{}` drives: a driver \
                 update is the moment a new value is scheduled on a driver (Verilog-AMS LRM \
                 2.4 section 9.22.4), and an XSPICE driver's pending values are not visible \
                 to the driver access functions",
                target.instance
            ));
        }
        let topology = Arc::make_mut(&mut connected.topology);
        topology.external_attached = true;
        topology.external_sources.extend_from_slice(drivers);
        topology.other_driver_observers.resize(drivers.len(), false);
        for &net in observed {
            topology.observed[net] = true;
        }
        for (index, (net, _)) in drivers.iter().enumerate() {
            topology.external_by_net[topology.external_nets[*net]].push(index);
            topology.observed[*net] = true;
        }
        let sources = &topology.external_sources;
        for slots in &mut topology.external_by_net {
            slots.sort_unstable_by(|left, right| sources[*left].1.cmp(&sources[*right].1));
        }
        connected
            .external_values
            .resize(drivers.len(), DigitalValue::high_z());
        connected
            .other_driver_values
            .resize(drivers.len(), DigitalValue::high_z());
        Ok((0..drivers.len()).map(ExternalBitDriverId).collect())
    }

    /// Inout receivers observe the net with their own contribution excluded.
    /// This observation can change while the ordinary resolved bit stays still.
    pub(crate) fn observe_other_drivers(
        &mut self,
        drivers: &[ExternalBitDriverId],
    ) -> Result<(), String> {
        let connected = self.connected.as_mut().ok_or("no connected bit topology")?;
        if let Some(driver) = drivers
            .iter()
            .find(|driver| driver.0 >= connected.external_values.len())
        {
            return Err(format!("unknown external bit observer {}", driver.0));
        }
        let topology = Arc::make_mut(&mut connected.topology);
        for driver in drivers {
            topology.other_driver_observers[driver.0] = true;
        }
        Ok(())
    }

    pub(crate) fn other_driver_value(&self, driver: ExternalBitDriverId) -> Option<DigitalValue> {
        let connected = self.connected.as_ref()?;
        connected
            .topology
            .other_driver_observers
            .get(driver.0)
            .copied()
            .filter(|observed| *observed)?;
        connected.other_driver_values.get(driver.0).copied()
    }

    pub(crate) fn has_external_participants(&self) -> bool {
        self.connected
            .as_ref()
            .is_some_and(|bits| bits.topology.external_attached)
            || self.external_reals.is_some()
    }

    pub(crate) fn external_sources(&self) -> &[(usize, EventTarget)] {
        self.connected
            .as_ref()
            .map_or(&[], |bits| bits.topology.external_sources.as_slice())
    }

    /// Original external contributions, before resolution with HDL drivers.
    pub(crate) fn external_bit_contributions(
        &self,
    ) -> impl Iterator<Item = (&EventTarget, DigitalValue)> + '_ {
        self.connected.iter().flat_map(|bits| {
            bits.topology
                .external_sources
                .iter()
                .zip(&bits.external_values)
                .map(|((_, target), value)| (target, *value))
        })
    }

    #[cfg(test)]
    pub(crate) fn take_external_bit_changes(&mut self) -> Vec<DigitalBitChange> {
        self.take_external_changes()
            .into_iter()
            .filter_map(|change| match change {
                ExternalNetChange::Bits(change) => Some(change),
                ExternalNetChange::Real { .. }
                | ExternalNetChange::DriverInput { .. }
                | ExternalNetChange::RealDrive { .. } => None,
            })
            .collect()
    }

    pub(crate) fn check_external_drives(
        &self,
        drives: &[(ExternalBitDriverId, DigitalValue)],
    ) -> Result<(), String> {
        let count = self
            .connected
            .as_ref()
            .map_or(0, |bits| bits.external_values.len());
        for (driver, _) in drives {
            if driver.0 >= count {
                return Err(format!("unknown external bit driver {}", driver.0));
            }
        }
        Ok(())
    }

    /// The caller has checked every identity. Driver values enter as one bank;
    /// no resolved alias is ever copied back into a contribution slot.
    pub(crate) fn publish_external_drives(
        &mut self,
        drives: &[(ExternalBitDriverId, DigitalValue)],
    ) {
        if drives.is_empty() {
            return;
        }
        let mut connected = self.connected.take().expect("validated external drives");
        let mut nets = BTreeSet::new();
        for (driver, value) in drives {
            connected.external_values[driver.0] = *value;
            nets.insert(
                connected.topology.external_nets[connected.topology.external_sources[driver.0].0],
            );
        }
        let publication_start = self.external_changes.len();
        for net in nets {
            self.resolve_connected_net(&mut connected, net, publication_start);
        }
        self.flush_connected_values(&mut connected);
        self.connected = Some(connected);
    }

    /// Project one driver's update into all aliases before observing any
    /// expression/event subscription. Aliases never become extra drivers.
    pub(super) fn publish_connected(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        self.publish_connected_with(signal, value, true);
    }

    /// Publish an overridden signal's effective value, re-resolving its
    /// connected bits, which consult the forced bits themselves.
    pub(super) fn publish_effective(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        self.publish_connected_with(signal, value, false);
    }

    fn publish_connected_with(
        &mut self,
        signal: DigitalSignalId,
        value: FourStateValue,
        admit: bool,
    ) {
        let Some(mut connected) = self.connected.take() else {
            if admit {
                self.publish(signal, value);
            } else {
                self.publish_unadmitted(signal, value);
            }
            return;
        };
        if connected.topology.by_signal[usize::from(signal)].is_empty() {
            self.connected = Some(connected);
            if admit {
                self.publish(signal, value);
            } else {
                self.publish_unadmitted(signal, value);
            }
            return;
        }
        let value = if admit && !self.overrides.is_empty() {
            self.admit(signal, value)
        } else {
            value
        };
        connected
            .edit(signal, &self.values[usize::from(signal)])
            .clone_from(&value);
        let topology = Arc::clone(&connected.topology);
        let publication_start = self.external_changes.len();
        for &net_index in &topology.by_signal[usize::from(signal)] {
            self.resolve_connected_net(&mut connected, net_index, publication_start);
        }
        self.flush_connected_values(&mut connected);
        self.connected = Some(connected);
    }

    /// What the design drives onto a connected net: its contributions at
    /// their drive strengths in a design with strengths, and otherwise the
    /// table 4-1 resolution of its four-state values, driven strong.
    fn connected_hdl_drive(&self, net: &BitNet) -> StrengthBit {
        self.hdl_drive_of(&net.contributions, &net.members)
    }

    /// [`Self::connected_hdl_drive`] of some of a net's contributions and
    /// members.
    fn hdl_drive_of(
        &self,
        contributions: &[(usize, u32)],
        members: &[DigitalBitConnection],
    ) -> StrengthBit {
        if self.strengths.any {
            self.strength_of(contributions, members)
        } else {
            StrengthBit::strong(self.four_state_of(contributions))
        }
    }

    /// What a net's drivers in the design drive, at their strengths: every
    /// contribution but a bidirectional connect module's on a segregated net.
    fn driver_strength(&self, net: &BitNet) -> StrengthBit {
        match &net.segregation {
            Some(segregation) => self.strength_of(
                &segregation.driver_contributions,
                &segregation.driver_members,
            ),
            None => self.connected_strength(net),
        }
    }

    /// How the net reads; see [`NetReading`]. A forced member decides both
    /// readings of a segregated net.
    fn read_connected_net(&self, connected: &ConnectedBits, net_index: usize) -> NetReading {
        let net = &connected.topology.nets[net_index];
        let forced = self.forced_connected_value(net);
        let Some(segregation) = &net.segregation else {
            let hdl = self.connected_hdl_drive(net);
            let resolved = forced
                .unwrap_or_else(|| self.connected_external_value(connected, net_index, hdl, None));
            return NetReading {
                hdl,
                receivers: resolved,
                drivers: resolved,
            };
        };
        let converters = &segregation.converter_externals;
        let hdl = self.hdl_drive_of(
            &segregation.converter_contributions,
            &segregation.converter_members,
        );
        let receivers = forced.unwrap_or_else(|| {
            self.external_value_with(connected, net_index, hdl, &|slot| {
                converters.contains(&slot)
            })
        });
        let drivers = forced.unwrap_or_else(|| {
            let hdl = self.hdl_drive_of(
                &segregation.driver_contributions,
                &segregation.driver_members,
            );
            self.external_value_with(connected, net_index, hdl, &|slot| {
                !converters.contains(&slot)
            })
        });
        // Every receiver on the segment sees the converter's drive (section
        // 7.8.4 rule 2), a code model's input among them: the XSPICE event
        // node carries `receivers` too.
        NetReading {
            hdl,
            receivers,
            drivers,
        }
    }

    /// What the external driver `slot` of a net, an inout one, reads of it:
    /// every driver but itself, or on a segregated net, the other drivers
    /// when it is the converter and the converter's drive when it is not.
    fn observer_reading(
        &self,
        connected: &ConnectedBits,
        net_index: usize,
        slot: usize,
        reading: NetReading,
    ) -> DigitalValue {
        match &connected.topology.nets[net_index].segregation {
            None => self.connected_external_value(connected, net_index, reading.hdl, Some(slot)),
            Some(segregation) if segregation.converter_externals.contains(&slot) => reading.drivers,
            Some(_) => reading.receivers,
        }
    }

    /// The bit member `member` of a net reads.
    fn member_reading(
        net: &BitNet,
        member: &DigitalBitConnection,
        reading: NetReading,
    ) -> DigitalValue {
        match &net.segregation {
            Some(segregation) if segregation.converter_members.contains(member) => reading.drivers,
            _ => reading.receivers,
        }
    }

    /// A connected net's contributions, or some of them, under IEEE 1364-2005
    /// table 4-1.
    fn four_state_of(&self, contributions: &[(usize, u32)]) -> FourStateBit {
        contributions
            .iter()
            .fold(FourStateBit::HighImpedance, |resolved, &(slot, offset)| {
                let ContributionValue::FourState(Some(value)) = &self.contributions[slot].value
                else {
                    return resolved;
                };
                if offset >= value.width() {
                    return resolved;
                }
                resolve_bit(resolved, value.bit(offset))
            })
    }

    /// A connected net's contributions at their drive strengths, with the
    /// driver each member's net type adds (section 7.10): the members are one
    /// net, so a `tri0` port pulls the net it is connected to.
    fn connected_strength(&self, net: &BitNet) -> StrengthBit {
        self.strength_of(&net.contributions, &net.members)
    }

    /// [`Self::connected_strength`] of some of a net's contributions and
    /// members.
    fn strength_of(
        &self,
        contributions: &[(usize, u32)],
        members: &[DigitalBitConnection],
    ) -> StrengthBit {
        let mut resolved =
            contributions
                .iter()
                .fold(StrengthBit::HIGH_Z, |resolved, &(slot, offset)| {
                    let ContributionValue::FourState(Some(value)) = &self.contributions[slot].value
                    else {
                        return resolved;
                    };
                    let gated = self.slot_gate(slot).is_some();
                    if offset >= value.width() - u32::from(gated) {
                        return resolved;
                    }
                    resolved.resolve(self.contribution_bit(slot, value, offset))
                });
        let mut seen = None;
        for member in members {
            if seen == Some(member.signal) {
                continue;
            }
            seen = Some(member.signal);
            if let NetResolution::Strength(Some(implicit)) =
                self.strengths.nets[usize::from(member.signal)]
            {
                resolved = resolved.resolve(implicit);
            }
        }
        resolved
    }

    /// The XSPICE value a connected net resolves to: the design's drive `hdl`
    /// with every XSPICE driver of the net but `excluded`.
    ///
    /// - A net the design leaves undriven resolves by ngspice's table, so a
    ///   net only XSPICE drives reads exactly as it does in ngspice.
    /// - Strong values resolve by the same table, which is IEEE 1364-2005
    ///   resolution restricted to them.
    /// - Once an XSPICE driver is not strong, or the design has strengths,
    ///   the net resolves as 1364 does (section 7.10) over the values
    ///   `logic_map` maps, and XSPICE reads the result mapped back.
    fn connected_external_value(
        &self,
        connected: &ConnectedBits,
        net_index: usize,
        hdl: StrengthBit,
        excluded: Option<usize>,
    ) -> DigitalValue {
        self.external_value_with(connected, net_index, hdl, &|slot| excluded != Some(slot))
    }

    /// [`Self::connected_external_value`] with the XSPICE drivers `include`
    /// admits.
    fn external_value_with(
        &self,
        connected: &ConnectedBits,
        net_index: usize,
        hdl: StrengthBit,
        include: &dyn Fn(usize) -> bool,
    ) -> DigitalValue {
        let drivers = || {
            connected.topology.external_by_net[net_index]
                .iter()
                .filter(move |&&slot| include(slot))
                .map(|&slot| connected.external_values[slot])
                .filter(|value| value.state != DigitalState::HighZ)
        };
        if hdl == StrengthBit::HIGH_Z {
            return drivers()
                .reduce(|resolved, value| resolved.resolve(&value))
                .unwrap_or_else(DigitalValue::high_z);
        }
        // Event codes 0-2 are the strong band.
        if !self.strengths.any && drivers().all(|value| value.event_code() <= 2) {
            let hdl = logic_map::xspice_value(hdl.drive());
            return drivers().fold(hdl, |resolved, value| resolved.resolve(&value));
        }
        let resolved = drivers().fold(hdl, |resolved, value| {
            resolved.resolve(logic_map::hdl_strength(value))
        });
        logic_map::xspice_value(resolved.drive())
    }

    /// A connected net named for a diagnostic: its first member's signal,
    /// with the bit when the signal is a vector.
    fn connected_net_name(&self, net: &BitNet) -> String {
        let Some(member) = net.members.first() else {
            return "an empty net".into();
        };
        let name = super::signal_name(&self.plan, member.signal);
        if self.widths[usize::from(member.signal)] > 1 {
            format!("`{name}` bit {}", member.bit)
        } else {
            format!("`{name}`")
        }
    }

    pub(super) fn validate_connected_checkpoint(
        &self,
    ) -> Result<BTreeSet<DigitalBitConnection>, String> {
        let mut members = BTreeSet::new();
        let Some(connected) = &self.connected else {
            return Ok(members);
        };
        for (index, net) in connected.topology.nets.iter().enumerate() {
            members.extend(net.members.iter().copied());
            let reading = self.read_connected_net(connected, index);
            if connected.resolved[index] != reading.receivers
                || net.members.iter().any(|member| {
                    self.values[usize::from(member.signal)].bit(member.bit)
                        != hdl_bit(Self::member_reading(net, member, reading))
                })
            {
                return Err(format!(
                    "the connected value of net {} differs from its drivers' resolution",
                    self.connected_net_name(net)
                ));
            }
            if !net.driver_counters.is_empty()
                && !connected.driver_values[index].is_empty()
                && connected.driver_values[index]
                    != self
                        .access_drivers(connected, index)
                        .into_iter()
                        .map(StrengthBit::ends)
                        .collect::<Vec<_>>()
            {
                return Err(format!(
                    "the drivers of net {} differ from the ones its connect module last saw",
                    self.connected_net_name(net)
                ));
            }
            for &slot in &connected.topology.external_by_net[index] {
                let expected = if connected.topology.other_driver_observers[slot] {
                    self.observer_reading(connected, index, slot, reading)
                } else {
                    DigitalValue::high_z()
                };
                if connected.other_driver_values[slot] != expected {
                    return Err(format!(
                        "an XSPICE driver's view of net {} differs from the other drivers' \
                         resolution",
                        self.connected_net_name(net)
                    ));
                }
            }
        }
        Ok(members)
    }

    fn resolve_connected_net(
        &mut self,
        connected: &mut ConnectedBits,
        net_index: usize,
        publication_start: usize,
    ) {
        let topology = Arc::clone(&connected.topology);
        let net = &topology.nets[net_index];
        // A forced member bit decides the whole connected net (IEEE 1364-2005
        // section 9.3.2): a converter reading it sees the forced value, and a
        // drive from outside the design is overridden while the force lasts.
        let reading = self.read_connected_net(connected, net_index);
        let resolved = reading.receivers;
        for &slot in &topology.external_by_net[net_index] {
            if topology.other_driver_observers[slot] {
                let value = self.observer_reading(connected, net_index, slot, reading);
                let previous = std::mem::replace(&mut connected.other_driver_values[slot], value);
                if previous != value {
                    self.external_changes.push(ExternalNetChange::DriverInput {
                        driver: ExternalBitDriverId(slot),
                        previous,
                        value,
                        starts_publication: self.external_changes.len() == publication_start,
                    });
                }
            }
        }
        let previous = std::mem::replace(&mut connected.resolved[net_index], resolved);
        if previous != resolved {
            for &net in &net.external_nets {
                self.trace_resolved_bit(net, resolved);
                if topology.observed[net] {
                    self.external_changes
                        .push(ExternalNetChange::Bits(DigitalBitChange {
                            net,
                            previous,
                            value: resolved,
                            starts_publication: self.external_changes.len() == publication_start,
                        }));
                }
            }
        }
        for member in &net.members {
            let value = Self::member_reading(net, member, reading);
            connected
                .edit(member.signal, &self.values[usize::from(member.signal)])
                .set_bit(member.bit, hdl_bit(value));
        }
        // A driver that took a new value is a driver update (section
        // 9.22.4), whether or not the net's value moved.
        if !net.driver_counters.is_empty() {
            let drivers: Vec<_> = self
                .access_drivers(connected, net_index)
                .into_iter()
                .map(StrengthBit::ends)
                .collect();
            if connected.driver_values[net_index] != drivers {
                connected.driver_values[net_index] = drivers;
                for &counter in &net.driver_counters {
                    let count = connected.edit(counter, &self.values[usize::from(counter)]);
                    let next = count.to_u64().unwrap_or(0).wrapping_add(1) & u64::from(u32::MAX);
                    *count = FourStateValue::from_u64(32, next);
                }
            }
        }
    }

    fn flush_connected_values(&mut self, connected: &mut ConnectedBits) {
        // A whole-vector write changes every connected bit as one publication.
        // Install the complete bank before computed sensitivity can read it.
        for &member in &connected.touched {
            let index = usize::from(member);
            let value = connected.pending[index].take().unwrap();
            if self.values[index] != value {
                connected.pending[index] = Some(std::mem::replace(&mut self.values[index], value));
            }
        }
        for &member in &connected.touched {
            if let Some(previous) = connected.pending[usize::from(member)].take() {
                self.record_bit_change(member, previous, self.values[usize::from(member)].clone());
            }
        }
        connected.touched.clear();
    }

    pub(super) fn force_changes_connected_bit(
        &self,
        signal: DigitalSignalId,
        value: &FourStateValue,
    ) -> bool {
        let Some(connected) = &self.connected else {
            return false;
        };
        connected.topology.by_signal[usize::from(signal)]
            .iter()
            .any(|&net| {
                connected.topology.nets[net].members.iter().any(|member| {
                    member.signal == signal
                        && value.bit(member.bit) != self.values[usize::from(signal)].bit(member.bit)
                })
            })
    }
}

impl DigitalSignalStore {
    /// The value a `force` on one of its members gives a connected net.
    fn forced_connected_value(&self, net: &BitNet) -> Option<DigitalValue> {
        if self.overrides.is_empty() {
            return None;
        }
        let bit = net
            .members
            .iter()
            .find_map(|member| self.forced_bit(member.signal, member.bit))?;
        Some(match bit {
            FourStateBit::Zero => DigitalValue::zero(),
            FourStateBit::One => DigitalValue::one(),
            FourStateBit::Unknown => DigitalValue::unknown(),
            FourStateBit::HighImpedance => DigitalValue::high_z(),
        })
    }
}

/// The bit the design reads for a connected net's resolved value: the logic
/// value of its 1364 reading. A released XSPICE tristate (`1z`) reads `z`,
/// and an undetermined `0u` or `1u` (an `L` or `H`) reads `x`.
fn hdl_bit(value: DigitalValue) -> FourStateBit {
    logic_map::hdl_strength(value).value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_alias_connections_join_external_groups_without_renumbering_or_feedback() {
        let source = "module leaf(io); inout io; wire io; endmodule module top(bus); inout [3:2] bus; wire [3:2] bus; leaf child(bus[2]); endmodule";
        let artifact = rspice_veriloga::VerilogACompiler::new(Default::default())
            .compile_canonical_ir_module(source, Some("top"))
            .unwrap();
        let plan = Arc::new(artifact.digital);
        let signal = |name: &str| {
            plan.signals
                .iter()
                .find(|signal| signal.name == name)
                .unwrap()
                .id
        };
        let bus = signal("bus");
        let child = signal("child.io");
        let mut store = DigitalSignalStore::from_plan(plan);
        store
            .connect_bits(&[
                vec![DigitalBitConnection {
                    signal: bus,
                    bit: 0,
                }],
                vec![DigitalBitConnection {
                    signal: child,
                    bit: 0,
                }],
            ])
            .unwrap();
        let target = |node_id, instance: &str| EventTarget {
            node_id,
            instance: instance.into(),
            port_name: "io".into(),
            driver_index: 0,
        };
        let drivers = store
            .attach_external_bits(&[0, 1], &[(0, target(10, "a")), (1, target(20, "b"))])
            .unwrap();
        store.observe_other_drivers(&drivers).unwrap();
        for (left, right, expected) in [
            (
                DigitalValue::one(),
                DigitalValue::high_z(),
                DigitalValue::one(),
            ),
            (
                DigitalValue::one(),
                DigitalValue::zero(),
                DigitalValue::unknown(),
            ),
            (
                DigitalValue::high_z(),
                DigitalValue::zero(),
                DigitalValue::zero(),
            ),
            (
                DigitalValue::high_z(),
                DigitalValue::high_z(),
                DigitalValue::high_z(),
            ),
        ] {
            store.publish_external_drives(&[(drivers[0], left), (drivers[1], right)]);
            for net in [0, 1] {
                assert_eq!(store.connected_value(net), Some(expected));
            }
            assert_eq!(store.other_driver_value(drivers[0]), Some(right));
            assert_eq!(store.other_driver_value(drivers[1]), Some(left));
            let changes = store.take_external_bit_changes();
            assert_eq!(
                changes.iter().map(|change| change.net).collect::<Vec<_>>(),
                [0, 1]
            );
            assert_eq!(store.values[usize::from(bus)].bit(0), hdl_bit(expected));
            assert_eq!(
                store.values[usize::from(bus)].bit(1),
                FourStateBit::HighImpedance
            );
            assert_eq!(store.values[usize::from(child)].bit(0), hdl_bit(expected));
        }
        let mut fresh = DigitalSignalStore::from_plan(Arc::clone(&store.plan));
        fresh.inherit_bit_connections(&store);
        assert_eq!(fresh.external_sources(), store.external_sources());
        fresh.publish_external_drives(&[(drivers[1], DigitalValue::one())]);
        assert_eq!(fresh.connected_value(0), Some(DigitalValue::one()));
        assert_eq!(fresh.connected_value(1), Some(DigitalValue::one()));
    }
}
