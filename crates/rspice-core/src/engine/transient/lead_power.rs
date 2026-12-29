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

fn requested_devices(netlist: &Netlist) -> rustc_hash::FxHashMap<String, usize> {
    let mut devices = rustc_hash::FxHashMap::default();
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
        if let Some(&slot) = devices.get(&canonical_symbol(&element.name)) {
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

/// Where a row holds the values a lead power reads, found as [`lead_power`]
/// finds them in a result.
pub(super) struct RowSlots<'a> {
    pub(super) node_names: &'a [String],
    pub(super) branch_names: &'a [String],
    /// The node of each voltage slot, from slot 0.
    pub(super) voltage_nodes: &'a [usize],
    /// The branch of each current slot, after the voltages.
    pub(super) current_branches: &'a [usize],
    /// The first device-value slot and `(device, parameter)` of each.
    pub(super) device_values: Option<(usize, &'a [(String, String)])>,
}

impl RowSlots<'_> {
    /// The slot of `node`'s voltage: `Some(None)` at ground, which has none,
    /// and `None` when the row does not hold it.
    fn voltage(&self, node: &str) -> Option<Option<usize>> {
        let key = canonical_symbol(node);
        if key == "0" {
            return Some(None);
        }
        let index = self
            .node_names
            .iter()
            .position(|name| canonical_symbol(name) == key)?;
        let slot = self.voltage_nodes.iter().position(|&node| node == index)?;
        Some(Some(slot))
    }

    /// The slot of `device`'s branch current.
    fn current(&self, device: &str) -> Option<usize> {
        let key = canonical_symbol(device);
        let index = self
            .branch_names
            .iter()
            .position(|name| canonical_symbol(name) == key)?;
        let slot = self
            .current_branches
            .iter()
            .position(|&branch| branch == index)?;
        Some(self.voltage_nodes.len() + slot)
    }

    /// The slot of `device`'s value `parameter`.
    fn device_value(&self, device: &str, parameter: &str) -> Option<usize> {
        let (first, columns) = self.device_values?;
        let slot = columns.iter().position(|(known, known_parameter)| {
            known.eq_ignore_ascii_case(device) && known_parameter.eq_ignore_ascii_case(parameter)
        })?;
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

/// Publish each request's power as the device trace `P`, which the signal
/// table also spells `W(dev)`. A request whose lead currents or voltages the
/// run did not record publishes nothing.
pub(super) fn record_lead_power(requests: &[LeadPowerRequest], result: &mut TransientResult) {
    let points = result.time.len();
    let traces: Vec<TransientDeviceOpTrace> = requests
        .iter()
        .filter(|request| {
            result
                .try_device_op_waveform_named(&request.device, "P")
                .is_none()
        })
        .filter_map(|request| {
            let values = lead_power(request, result)?;
            (values.len() == points).then(|| TransientDeviceOpTrace {
                device_name: request.device.clone(),
                parameter: "P".to_owned(),
                values,
            })
        })
        .collect();
    result.device_op_traces.extend(traces);
}

fn lead_power(request: &LeadPowerRequest, result: &TransientResult) -> Option<Vec<Value>> {
    let points = result.time.len();
    // Borrow the accepted waveforms. Ground needs no zero-filled vector
    // and each difference is consumed exactly where it contributes power.
    let voltage = |node: &str| -> Option<Option<&[Value]>> {
        let key = canonical_symbol(node);
        if key == "0" {
            return Some(None);
        }
        let index = result
            .node_names
            .iter()
            .position(|name| canonical_symbol(name) == key)?;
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
    let device_trace = |parameter: &str| {
        result
            .try_device_op_waveform_named(&request.device, parameter)
            .filter(|values| values.len() == points)
    };
    match &request.leads {
        Leads::TwoTerminal { positive, negative } => {
            let key = canonical_symbol(&request.device);
            let current = result
                .branch_names
                .iter()
                .position(|name| canonical_symbol(name) == key)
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
             .PRINT TRAN P(R1) W(C1) P(D1) P(V1) P(Q1) P(M1) I(R1) I(C1) I(D1) I(V1)\n\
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
