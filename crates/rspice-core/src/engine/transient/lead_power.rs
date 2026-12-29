//! Xyce's lead power, `P(dev)` and its alias `W(dev)`, over an accepted
//! transient: each lead current times the voltage across that lead, summed
//! as `N_IO_Op.C` (`BranchData*PowerOp::get`, 1296-1450) sums them.
//!
//! - a two-terminal device, and a controlled source or switch through its
//!   output leads: `I * (V+ - V-)`;
//! - a BJT: `|IB * (VB - VE)| + |IC * (VC - VE)|`;
//! - a MOSFET, JFET or MESFET: `ID * (VD - VS) + IG * (VG - VS)`.
//!
//! The lead currents are the run's own records (a derived or solved branch
//! for a two-terminal device, the device trace for a transistor), and the
//! voltages are the device's external nodes. A power request retains those
//! nodes' voltages and those lead currents, not every node's and device's.
//!
//! A run writing its rows to a sink sums each power into the row as it
//! writes it, from the row's own lead values, so the sink keeps the power as
//! a column and nothing reads the rows back to sum it after the run.

use std::borrow::Cow;
use std::cell::OnceCell;

use rustc_hash::FxHashMap;

use crate::Value;
use crate::analysis::transient::{TransientDeviceOpTrace, TransientResult};
use crate::engine::SimulationError;
use crate::netlist::{
    ElementKind, Netlist, OutputAnalysisKind, OutputSymbolKind, canonical_symbol,
    measure_output_dependencies,
};

/// How one device's power is summed from its leads.
#[derive(Debug, Clone, PartialEq)]
enum Leads {
    TwoTerminal {
        positive: String,
        negative: String,
    },
    Bjt {
        collector: String,
        base: String,
        emitter: String,
    },
    Fet {
        drain: String,
        gate: String,
        source: String,
    },
}

/// One `P()`/`W()` request, resolved against the flattened deck.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LeadPowerRequest {
    device: String,
    leads: Leads,
}

/// What a run's lead powers read of it: each requested device's lead
/// voltages and the lead currents a transistor reports.
#[derive(Debug, Default)]
pub(super) struct LeadPowerReads {
    /// The lead nodes, as [`canonical_symbol`] spells them.
    pub(super) nodes: std::collections::HashSet<String>,
    /// Currents of two-terminal devices, including parameter probes.
    pub(super) branches: rustc_hash::FxHashSet<String>,
    /// `(device, parameter)` of each transistor lead current.
    pub(super) device_values: Vec<(String, &'static str)>,
}

impl LeadPowerReads {
    pub(super) fn of(requests: &[LeadPowerRequest]) -> Self {
        let mut reads = Self::default();
        for request in requests {
            let (first, second, third, values): (_, _, _, &[&'static str]) = match &request.leads {
                Leads::TwoTerminal { positive, negative } => {
                    reads.branches.insert(canonical_symbol(&request.device));
                    (positive, negative, None, &[])
                }
                Leads::Bjt {
                    collector,
                    base,
                    emitter,
                } => (collector, base, Some(emitter), &["ib", "ic"]),
                Leads::Fet {
                    drain,
                    gate,
                    source,
                } => (drain, gate, Some(source), &["id", "ig"]),
            };
            reads.nodes.extend(
                [first, second]
                    .into_iter()
                    .chain(third)
                    .map(|node| canonical_symbol(node)),
            );
            reads.device_values.extend(
                values
                    .iter()
                    .map(|&parameter| (request.device.clone(), parameter)),
            );
        }
        reads
    }
}

pub(super) fn is_power_operator(operator: &str) -> bool {
    operator.eq_ignore_ascii_case("P") || operator.eq_ignore_ascii_case("W")
}

fn requested_devices(netlist: &Netlist) -> FxHashMap<String, usize> {
    let mut devices = FxHashMap::default();
    let mut push = |symbol: &str| {
        let next = devices.len();
        devices.entry(canonical_symbol(symbol)).or_insert(next);
    };
    for request in &netlist.output_requests {
        if request
            .analysis
            .is_some_and(|analysis| analysis != OutputAnalysisKind::Tran)
        {
            continue;
        }
        for dependency in &request.dependencies {
            if dependency.kind == OutputSymbolKind::Device
                && is_power_operator(&dependency.operator)
            {
                push(&dependency.symbol);
            }
        }
    }
    for statement in &netlist.measurements {
        if OutputAnalysisKind::from_keyword(&statement.analysis) != Some(OutputAnalysisKind::Tran) {
            continue;
        }
        for dependency in measure_output_dependencies(statement) {
            if dependency.kind == OutputSymbolKind::Device
                && is_power_operator(&dependency.operator)
            {
                push(&dependency.symbol);
            }
        }
    }
    crate::circuit::visit_instance_parameters(
        netlist,
        Some(OutputAnalysisKind::Tran),
        |name, parameter| {
            if parameter.eq_ignore_ascii_case("P") && !name.contains(['*', '?']) {
                push(name);
            }
        },
    );
    devices
}

/// Resolve every requested device's leads. A device the deck does not hold,
/// or one whose power this does not define, is left to the output resolver,
/// which reports it as unavailable.
pub(super) fn requested_lead_power(
    netlist: &Netlist,
    circuit: Option<&crate::circuit::CircuitData>,
) -> Result<Vec<LeadPowerRequest>, SimulationError> {
    let devices = requested_devices(netlist);
    let saved = netlist.saves.requests_power();
    if devices.is_empty() && !saved {
        return Ok(Vec::new());
    }
    let elements = crate::netlist::flatten_netlist(netlist)
        .map_err(|error| SimulationError::Netlist(error.to_string()))?;
    // Resolve all names in a single pass. Preserve first-request order,
    // then append the additional wildcard matches in deck order.
    let mut matches = vec![None; devices.len()];
    for element in &elements {
        if !devices.is_empty()
            && let Some(&slot) = devices.get(&canonical_symbol(&element.name))
        {
            matches[slot].get_or_insert(element);
        } else if saved && netlist.saves.selects_power(&element.name) {
            matches.push(Some(element));
        }
    }
    let policy = netlist.ground_policy();
    let mut requests = Vec::with_capacity(matches.len());
    for element in matches.into_iter().flatten() {
        // Only node 0 means ground after binding. A bare GND may be
        // live, while a source return with any name can be the reference
        // the builder selected for an otherwise floating circuit.
        let node = |index: usize| {
            let name = element.nodes.get(index)?;
            Some(
                if policy.is_ground(name)
                    || circuit.is_some_and(|c| c.get_node_by_name(name) == Some(0))
                {
                    "0".to_owned()
                } else {
                    name.clone()
                },
            )
        };
        let leads = match &element.kind {
            ElementKind::Bjt { .. } => match (node(0), node(1), node(2)) {
                (Some(collector), Some(base), Some(emitter)) => Leads::Bjt {
                    collector,
                    base,
                    emitter,
                },
                _ => continue,
            },
            ElementKind::Mosfet { .. } | ElementKind::Jfet { .. } | ElementKind::Mesfet { .. } => {
                match (node(0), node(1), node(2)) {
                    (Some(drain), Some(gate), Some(source)) => Leads::Fet {
                        drain,
                        gate,
                        source,
                    },
                    _ => continue,
                }
            }
            ElementKind::Resistor { .. }
            | ElementKind::Capacitor { .. }
            | ElementKind::Inductor { .. }
            | ElementKind::VoltageSource(_)
            | ElementKind::CurrentSource(_)
            | ElementKind::Diode { .. }
            | ElementKind::XyceMemristor { .. }
            | ElementKind::Vcvs { .. }
            | ElementKind::Cccs { .. }
            | ElementKind::Vccs { .. }
            | ElementKind::Ccvs { .. }
            | ElementKind::BehavioralVoltage { .. }
            | ElementKind::BehavioralCurrent { .. }
            | ElementKind::ElectronicLoad { .. }
            | ElementKind::VSwitch { .. }
            | ElementKind::ISwitch { .. }
            | ElementKind::GenericSwitch { .. } => match (node(0), node(1)) {
                (Some(positive), Some(negative)) => Leads::TwoTerminal { positive, negative },
                _ => continue,
            },
            _ => continue,
        };
        requests.push(LeadPowerRequest {
            device: element.name.clone(),
            leads,
        });
    }
    Ok(requests)
}

impl LeadPowerRequest {
    /// The device whose power this is.
    pub(super) fn device(&self) -> &str {
        &self.device
    }

    /// Branch slot and terminal voltages for a two-terminal power.
    /// A grounded terminal has no slot.
    pub(super) fn terminal_slots(
        &self,
        slots: &RowSlots<'_>,
    ) -> Option<(usize, [Option<usize>; 2])> {
        let Leads::TwoTerminal { positive, negative } = &self.leads else {
            return None;
        };
        Some((
            slots.current(&self.device)?,
            [slots.voltage(positive)?, slots.voltage(negative)?],
        ))
    }

    /// This power summed from the slots of each row, `None` when a row does
    /// not hold one of the lead values it reads, or holds a value the device
    /// itself names `P`, which a run publishes in its place.
    pub(super) fn in_row(&self, slots: &RowSlots<'_>) -> Option<RowPower> {
        if slots.device_value(&self.device, "P").is_some() {
            return None;
        }
        let leads = match &self.leads {
            Leads::TwoTerminal { .. } => {
                let (current, [positive, negative]) = self.terminal_slots(slots)?;
                RowLeads::TwoTerminal {
                    current,
                    positive,
                    negative,
                }
            }
            Leads::Bjt {
                collector,
                base,
                emitter,
            } => RowLeads::Bjt {
                base_current: slots.device_value(&self.device, "ib")?,
                collector_current: slots.device_value(&self.device, "ic")?,
                collector: slots.voltage(collector)?,
                base: slots.voltage(base)?,
                emitter: slots.voltage(emitter)?,
            },
            Leads::Fet {
                drain,
                gate,
                source,
            } => RowLeads::Fet {
                drain_current: slots.device_value(&self.device, "id")?,
                gate_current: slots.device_value(&self.device, "ig")?,
                drain: slots.voltage(drain)?,
                gate: slots.voltage(gate)?,
                source: slots.voltage(source)?,
            },
        };
        Some(RowPower {
            device: self.device.clone(),
            leads,
        })
    }
}

// A power batch resolves the same columns many times. Index the names
// once when it pays, and only if that kind of lead is actually needed.
const INDEX_REQUESTS: usize = 8;

struct Symbols<'a> {
    names: &'a [String],
    index: Option<OnceCell<FxHashMap<Cow<'a, str>, usize>>>,
}

impl<'a> Symbols<'a> {
    fn new(names: &'a [String], count: usize) -> Self {
        Self {
            names,
            index: (count >= INDEX_REQUESTS).then(OnceCell::new),
        }
    }

    fn get(&self, name: &str) -> Option<usize> {
        fn key(name: &str) -> Cow<'_, str> {
            let name = name.trim();
            if name.bytes().any(|c| c == b':' || c.is_ascii_lowercase()) {
                Cow::Owned(canonical_symbol(name))
            } else {
                Cow::Borrowed(name)
            }
        }
        let Some(index) = &self.index else {
            fn folded(name: &str) -> impl Iterator<Item = u8> {
                name.trim().bytes().map(|c| match c {
                    b':' => b'.',
                    _ => c.to_ascii_uppercase(),
                })
            }
            return self
                .names
                .iter()
                .position(|known| folded(known).eq(folded(name)));
        };
        index
            .get_or_init(|| {
                let mut map = FxHashMap::default();
                map.reserve(self.names.len());
                for (i, name) in self.names.iter().enumerate() {
                    map.entry(key(name)).or_insert(i);
                }
                map
            })
            .get(key(name).as_ref())
            .copied()
    }
}

// Device names fold case only. Match device_value_position's preference
// for the exact parameter spelling, then the first insensitive match.
struct DeviceColumns<'a>(FxHashMap<(Cow<'a, str>, &'static str), (usize, bool)>);

impl<'a> DeviceColumns<'a> {
    fn key(device: &str) -> Cow<'_, str> {
        if device.bytes().any(|b| b.is_ascii_lowercase()) {
            Cow::Owned(device.to_ascii_uppercase())
        } else {
            Cow::Borrowed(device)
        }
    }

    fn new(count: usize, names: impl Iterator<Item = (&'a str, &'a str)>) -> Option<Self> {
        if count < INDEX_REQUESTS {
            return None;
        }
        let mut map = FxHashMap::default();
        for (i, (name, param)) in names.enumerate() {
            let Some(key) = ["P", "ib", "ic", "id", "ig"]
                .into_iter()
                .find(|p| param.eq_ignore_ascii_case(p))
            else {
                continue;
            };
            let exact = key == param;
            let value = map.entry((Self::key(name), key)).or_insert((i, exact));
            if exact && !value.1 {
                *value = (i, true);
            }
        }
        Some(Self(map))
    }

    fn traces(count: usize, result: &'a TransientResult) -> Option<Self> {
        Self::new(
            count,
            result
                .device_op_traces
                .iter()
                .map(|t| (t.device_name.as_str(), t.parameter.as_str())),
        )
    }

    fn get(&self, device: &str, parameter: &'static str) -> Option<usize> {
        self.0.get(&(Self::key(device), parameter)).map(|&(i, _)| i)
    }
}

/// Where a row holds the values a lead power reads, found as [`lead_power`]
/// finds them in a result.
pub(super) struct RowSlots<'a> {
    nodes: Symbols<'a>,
    branches: Symbols<'a>,
    voltage_nodes: &'a [usize],
    current_branches: &'a [usize],
    device_values: Option<(usize, &'a [(String, String)])>,
    devices: Option<DeviceColumns<'a>>,
}

impl<'a> RowSlots<'a> {
    pub(super) fn new(
        count: usize,
        node_names: &'a [String],
        branch_names: &'a [String],
        voltage_nodes: &'a [usize],
        current_branches: &'a [usize],
        device_values: Option<(usize, &'a [(String, String)])>,
    ) -> Self {
        let devices = device_values.and_then(|(_, columns)| {
            DeviceColumns::new(count, columns.iter().map(|(d, p)| (d.as_str(), p.as_str())))
        });
        Self {
            nodes: Symbols::new(node_names, count),
            branches: Symbols::new(branch_names, count),
            voltage_nodes,
            current_branches,
            device_values,
            devices,
        }
    }

    /// The slot of `node`'s voltage: `Some(None)` at ground, which has none,
    /// and `None` when the row does not hold it.
    fn voltage(&self, node: &str) -> Option<Option<usize>> {
        if node.trim() == "0" {
            return Some(None);
        }
        let index = self.nodes.get(node)?;
        Some(Some(self.voltage_nodes.binary_search(&index).ok()?))
    }

    fn current(&self, device: &str) -> Option<usize> {
        let index = self.branches.get(device)?;
        let slot = self.current_branches.binary_search(&index).ok()?;
        Some(self.voltage_nodes.len() + slot)
    }

    fn device_value(&self, device: &str, parameter: &'static str) -> Option<usize> {
        let (first, columns) = self.device_values?;
        let slot = match &self.devices {
            Some(index) => index.get(device, parameter),
            None => crate::naming::device_value_position(
                columns.iter().map(|(d, p)| (d.as_str(), p.as_str())),
                device,
                parameter,
            ),
        }?;
        Some(first + slot)
    }
}

/// One lead power summed from the slots of a row.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RowPower {
    device: String,
    leads: RowLeads,
}

/// The slots one power reads; a lead at ground has none.
#[derive(Debug, Clone, PartialEq)]
enum RowLeads {
    TwoTerminal {
        current: usize,
        positive: Option<usize>,
        negative: Option<usize>,
    },
    Bjt {
        base_current: usize,
        collector_current: usize,
        collector: Option<usize>,
        base: Option<usize>,
        emitter: Option<usize>,
    },
    Fet {
        drain_current: usize,
        gate_current: usize,
        drain: Option<usize>,
        gate: Option<usize>,
        source: Option<usize>,
    },
}

impl RowPower {
    /// The device whose power this is.
    pub(super) fn device(&self) -> &str {
        &self.device
    }

    /// The power at the row `row`, summed as [`lead_power`] sums a result's.
    pub(super) fn sum(&self, row: &[Value]) -> Value {
        let voltage = |slot: Option<usize>| slot.map_or(0.0, |slot| row[slot]);
        let across = |positive: Option<usize>, negative: Option<usize>| {
            voltage(positive) - voltage(negative)
        };
        match self.leads {
            RowLeads::TwoTerminal {
                current,
                positive,
                negative,
            } => row[current] * across(positive, negative),
            RowLeads::Bjt {
                base_current,
                collector_current,
                collector,
                base,
                emitter,
            } => {
                (row[base_current] * across(base, emitter)).abs()
                    + (row[collector_current] * across(collector, emitter)).abs()
            }
            RowLeads::Fet {
                drain_current,
                gate_current,
                drain,
                gate,
                source,
            } => {
                row[drain_current] * across(drain, source)
                    + row[gate_current] * across(gate, source)
            }
        }
    }
}

struct PowerTraces<'a> {
    result: &'a TransientResult,
    devices: Option<DeviceColumns<'a>>,
    nodes: Symbols<'a>,
    branches: Symbols<'a>,
}

impl<'a> PowerTraces<'a> {
    fn new(count: usize, result: &'a TransientResult) -> Self {
        Self {
            result,
            devices: DeviceColumns::traces(count, result),
            nodes: Symbols::new(&result.node_names, count),
            branches: Symbols::new(&result.branch_names, count),
        }
    }

    fn device(&self, device: &str, param: &'static str) -> Option<&'a [Value]> {
        match &self.devices {
            Some(index) => Some(&self.result.device_op_traces[index.get(device, param)?].values),
            None => self.result.try_device_op_waveform_named(device, param),
        }
    }
}

pub(super) fn has_lead_powers(requests: &[LeadPowerRequest], result: &TransientResult) -> bool {
    let traces = PowerTraces::new(requests.len(), result);
    requests
        .iter()
        .all(|request| traces.device(&request.device, "P").is_some())
}

/// Publish each request's power as the device trace `P`, which the signal
/// table also spells `W(dev)`. A request whose lead currents or voltages the
/// run did not record publishes nothing.
pub(super) fn record_lead_power(requests: &[LeadPowerRequest], result: &mut TransientResult) {
    if requests.is_empty() {
        return;
    }
    let points = result.time.len();
    let columns = PowerTraces::new(requests.len(), result);
    let traces: Vec<TransientDeviceOpTrace> = requests
        .iter()
        .filter(|request| columns.device(&request.device, "P").is_none())
        .filter_map(|request| {
            let values = lead_power(request, &columns)?;
            (values.len() == points).then(|| TransientDeviceOpTrace {
                device_name: request.device.clone(),
                parameter: "P".to_owned(),
                values,
            })
        })
        .collect();
    result.device_op_traces.extend(traces);
}

fn lead_power(request: &LeadPowerRequest, columns: &PowerTraces<'_>) -> Option<Vec<Value>> {
    let result = columns.result;
    let points = result.time.len();

    let voltage = |node: &str| -> Option<Option<&[Value]>> {
        if node.trim() == "0" {
            return Some(None);
        }
        let index = columns.nodes.get(node)?;
        result
            .voltages
            .get(index)
            .filter(|values| values.len() == points)
            .map(|values| Some(values.as_slice()))
    };
    let across = |positive: &str, negative: &str| {
        let (positive, negative) = (voltage(positive)?, voltage(negative)?);
        Some(move |k: usize| positive.map_or(0.0, |v| v[k]) - negative.map_or(0.0, |v| v[k]))
    };
    let device_trace = |parameter| {
        columns
            .device(&request.device, parameter)
            .filter(|values| values.len() == points)
    };
    match &request.leads {
        Leads::TwoTerminal { positive, negative } => {
            let current = columns
                .branches
                .get(&request.device)
                .and_then(|index| result.branch_currents.get(index))
                .filter(|values| values.len() == points)?;
            let across = across(positive, negative)?;
            Some(
                current
                    .iter()
                    .enumerate()
                    .map(|(k, i)| i * across(k))
                    .collect(),
            )
        }
        Leads::Bjt {
            collector,
            base,
            emitter,
        } => {
            let (ib, ic) = (device_trace("ib")?, device_trace("ic")?);
            let (vbe, vce) = (across(base, emitter)?, across(collector, emitter)?);
            Some(
                (0..points)
                    .map(|k| (ib[k] * vbe(k)).abs() + (ic[k] * vce(k)).abs())
                    .collect(),
            )
        }
        Leads::Fet {
            drain,
            gate,
            source,
        } => {
            let (id, ig) = (device_trace("id")?, device_trace("ig")?);
            let (vds, vgs) = (across(drain, source)?, across(gate, source)?);
            Some(
                (0..points)
                    .map(|k| id[k] * vds(k) + ig[k] * vgs(k))
                    .collect(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::abort_signal::NoAbort;
    use crate::analysis::measure_signals::evaluate_tran_output_requests_with_abort;
    use crate::netlist::Netlist;

    #[test]
    fn indexed_power_preserves_the_first_alias_and_prefers_exact_parameters() {
        let nodes = ["unused", " X1:base ", "x1.base", "OUT"].map(String::from);
        let branches = ["X1:R", "X1.R"].map(String::from);
        let columns = [
            ("Q1", "IB"),
            ("q1", "ib"),
            ("q1", "ib"),
            ("Q1", "Ic"),
            ("Q1", "IC"),
            ("X1:R", "p"),
        ]
        .map(|(d, p)| (d.to_owned(), p.to_owned()));
        let request = super::LeadPowerRequest {
            device: "Q1".to_owned(),
            leads: super::Leads::Bjt {
                base: "x1.base".to_owned(),
                collector: "out".to_owned(),
                emitter: "0".to_owned(),
            },
        };
        for count in [1, super::INDEX_REQUESTS] {
            let slots =
                super::RowSlots::new(count, &nodes, &branches, &[1, 3], &[0], Some((3, &columns)));
            assert_eq!(slots.current("x1.r"), Some(2));
            assert_eq!(slots.device_value("x1.r", "P"), None);
            assert_eq!(slots.device_value("x1:r", "P"), Some(8));
            // Prefer the first exact "ib" and the first case variant of "ic".
            let row = [2., 3., 0., -7., 1., 9., -2., 16., 0.];
            assert_eq!(request.in_row(&slots).unwrap().sum(&row), 8.);
            let sparse = super::RowSlots::new(count, &nodes, &branches, &[2, 3], &[1], None);
            assert_eq!(sparse.voltage("x1.base"), None);
            assert_eq!(sparse.current("X1:R"), None);
        }
    }

    #[test]
    fn a_transient_prints_each_device_lead_power_as_xyce_sums_it() {
        let netlist = Netlist::parse_with_options(
            "lead power\n\
             V1 1 0 PWL 0 0 1u 2\n\
             R1 1 2 100\n\
             C1 2 0 1n\n\
             D1 2 3 DM\n\
             R2 3 0 50\n\
             Q1 4 2 0 QM\n\
             RC 1 4 1k\n\
             M1 5 2 0 0 NM L=1u W=10u\n\
             RD 1 5 1k\n\
             .MODEL DM D IS=1e-14\n\
             .MODEL QM NPN BF=100 IS=1e-16\n\
             .MODEL NM NMOS LEVEL=1 VTO=0.5 KP=1e-4\n\
             .TRAN 0 1u\n\
             .PRINT TRAN P(R1) W(C1) P(D1) P(V1) P(Q1) P(M1) P(RC) P(RD) I(R1) I(C1) I(D1) I(V1) I(RC) I(RD)\n\
             + IB(Q1) IC(Q1) ID(M1) IG(M1) V(1) V(2) V(3) V(4) V(5)\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce deck parses");
        let engine = crate::Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::config::SpiceDialect::Xyce),
        );
        let result = engine
            .run_tran(&netlist, 1e-6, 1e-8)
            .expect("transient runs");
        let columns = evaluate_tran_output_requests_with_abort(
            &netlist,
            &result,
            Default::default(),
            &NoAbort,
        )
        .expect("every lead power resolves");
        let column = |name: &str| {
            &columns
                .iter()
                .find(|(column, _, _)| column == name)
                .unwrap_or_else(|| panic!("no column {name}"))
                .2
        };
        let rows = result.time.len();
        let at = |name: &str, row: usize| column(name)[row];
        for row in 0..rows {
            let v = |node: &str| at(&format!("V({node})"), row);
            let expected = [
                ("P(R1)", at("I(R1)", row) * (v("1") - v("2"))),
                ("W(C1)", at("I(C1)", row) * v("2")),
                ("P(D1)", at("I(D1)", row) * (v("2") - v("3"))),
                ("P(V1)", at("I(V1)", row) * v("1")),
                ("P(RC)", at("I(RC)", row) * (v("1") - v("4"))),
                ("P(RD)", at("I(RD)", row) * (v("1") - v("5"))),
                (
                    "P(Q1)",
                    (at("IB(Q1)", row) * v("2")).abs() + (at("IC(Q1)", row) * v("4")).abs(),
                ),
                (
                    "P(M1)",
                    at("ID(M1)", row) * v("5") + at("IG(M1)", row) * v("2"),
                ),
            ];
            for (name, expected) in expected {
                let actual = at(name, row);
                assert!(
                    (actual - expected).abs() <= 1e-12 * expected.abs() + 1e-30,
                    "{name} row {row}: {actual} != {expected}"
                );
            }
        }
        // Xyce 7.10 at 1us: P(R1) 1.32486976e-2, P(D1) 2.23902902e-3,
        // P(V1) -2.71004978e-2, P(Q1) 6.99625551e-3, P(M1) 1.18072558e-4.
        // The capacitor's current at the PWL corner depends on the step that
        // lands there, so W(C1) is held to the identity above only.
        for (name, xyce) in [
            ("P(R1)", 1.32486976e-2),
            ("P(D1)", 2.23902902e-3),
            ("P(V1)", -2.71004978e-2),
            ("P(Q1)", 6.99625551e-3),
            ("P(M1)", 1.18072558e-4),
        ] {
            let actual = at(name, rows - 1);
            assert!(
                (actual - xyce).abs() <= 1e-2 * xyce.abs(),
                "{name} at 1us: {actual} against Xyce {xyce}"
            );
        }
    }
}
