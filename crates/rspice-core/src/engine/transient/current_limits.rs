//! The transient row holds the incoming solution at a physical event.
//! Keep the finite outgoing value as a companion store column only for
//! voltages, currents and powers integrated by a TRAN measurement.
//! Impulses are separate.
use super::{
    AbortSignal, DerivedTransientBranchCurrentKind,
    charge_event::{EventOptions, circuit::PreparedEventCircuit},
};
use super::{
    DerivedTransientBranchCurrent, DiodeTransientHistory, Engine, Netlist, SimulationError,
    TransientRows, Value,
};
use crate::analysis::measure::canonical_measure_signal_name;
use crate::circuit::{CircuitData, SourceTimeSide};
use crate::engine::TransientStoreTrace;

#[derive(Clone, Copy)]
enum Probe {
    Voltage(usize),
    Branch(usize),
}

/// Terminal voltages in the packed capture row and the full MNA solution.
/// Power needs just one outgoing column, even when both leads jump.
struct PowerDrop {
    row: [Option<usize>; 2],
    state: [Option<usize>; 2],
}

fn across(values: &[Value], [positive, negative]: [Option<usize>; 2]) -> Value {
    positive.map_or(0.0, |i| values[i]) - negative.map_or(0.0, |i| values[i])
}

pub(super) struct CurrentLimit {
    power: Option<Box<PowerDrop>>,
    probe: Probe,
    slot: usize,
    trace: usize,
    outgoing: Option<Value>,
    warned_unavailable: bool,
}

impl CurrentLimit {
    fn value(&self, row: &[Value]) -> Value {
        self.outgoing.unwrap_or_else(|| match &self.power {
            Some(power) => row[self.slot] * across(row, power.row),
            None => row[self.slot],
        })
    }
}

pub(super) fn plan(
    netlist: &Netlist,
    nodes: &[String],
    branches: &[String],
    saved: &super::TransientCapturePlan,
    powers: &[super::lead_power::LeadPowerRequest],
    traces: &mut Vec<TransientStoreTrace>,
    abort: &dyn AbortSignal,
) -> Result<Vec<CurrentLimit>, SimulationError> {
    let reads = crate::analysis::measure_signals::transient_integrand_reads(netlist, abort)?;
    if reads.is_empty() {
        return Ok(Vec::new());
    }
    // Resolve each operand once, including the two sides of V(p,n).
    // A formal pin and its physical node share a single outgoing trace.
    let mut voltage_reads = rustc_hash::FxHashSet::default();
    let mut current_reads = rustc_hash::FxHashSet::default();
    let mut power_reads = rustc_hash::FxHashSet::default();
    for read in &reads {
        let operand = match read.strip_suffix(')').and_then(|r| r.split_once('(')) {
            Some(("V" | "VR" | "VI" | "VM" | "VP" | "VDB", arguments)) => {
                voltage_reads.extend(arguments.split(','));
                continue;
            }
            Some((operator, branch))
                if crate::netlist::is_current_projection_accessor(operator) =>
            {
                current_reads.insert(branch);
                continue;
            }
            Some(("P" | "W", device)) => {
                power_reads.insert(device);
                continue;
            }
            Some(("N", node)) => node,
            None => read.as_str(),
            _ => continue,
        };
        voltage_reads.insert(operand);
        // A branch or power can also be read as @device[i] or device:p.
        // The expression binder normalizes hierarchy separators to dots.
        if let Some(device) = operand
            .strip_prefix('@')
            .and_then(|s| s.strip_suffix("[I]"))
            .or_else(|| operand.strip_suffix(".I"))
        {
            current_reads.insert(device);
        }
        if !powers.is_empty()
            && let Some(device) = operand
                .strip_prefix('@')
                .and_then(|s| s.strip_suffix("[P]"))
                .or_else(|| operand.strip_suffix(".P"))
        {
            power_reads.insert(device);
        }
    }
    let mut requested = voltage_reads
        .iter()
        .filter(|name| name.contains('.'))
        .map(|name| (*name).to_owned())
        .collect::<std::collections::HashSet<_>>();
    if !requested.is_empty() {
        // A retained physical node takes precedence over a formal pin.
        for (i, name) in nodes.iter().enumerate() {
            if saved.voltages[i] && name.contains(['.', ':']) {
                requested.remove(&canonical_measure_signal_name(name));
                if requested.is_empty() {
                    break;
                }
            }
        }
    }
    let aliases = crate::netlist::collect_requested_interface_node_aliases_with_abort(
        netlist, &requested, abort,
    )
    .map_err(|error| match error {
        crate::netlist::ParseWithAbortError::Aborted => SimulationError::Aborted,
        crate::netlist::ParseWithAbortError::Parse(error) => {
            SimulationError::Circuit(format!("failed to collect interface-node aliases: {error}"))
        }
    })?;
    voltage_reads.extend(aliases.iter().map(|(_, target)| target));
    let mut limits = Vec::new();
    // Use the same node-then-branch order as the row capture plan.
    let voltages = nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| saved.voltages[*i])
        .map(|(i, name)| (Probe::Voltage(i), 'V', name));
    let currents = branches
        .iter()
        .enumerate()
        .filter(|(i, _)| saved.branch_currents[*i])
        .map(|(i, name)| (Probe::Branch(i), 'I', name));
    for (slot, (probe, kind, name)) in voltages.chain(currents).enumerate() {
        let wanted = match probe {
            Probe::Voltage(_) => &voltage_reads,
            Probe::Branch(_) => &current_reads,
        };
        if wanted.is_empty() {
            continue;
        }
        let name = canonical_measure_signal_name(name);
        if wanted.contains(name.as_str()) {
            let key = format!("{kind}({name})");
            limits.push(CurrentLimit {
                power: None,
                probe,
                slot,
                trace: traces.len(),
                outgoing: None,
                warned_unavailable: false,
            });
            traces.push(TransientStoreTrace::outgoing_limit(&key));
        }
    }
    if !power_reads.is_empty() {
        let indices = |kept: &[bool]| {
            kept.iter()
                .enumerate()
                .filter_map(|(i, &keep)| keep.then_some(i))
                .collect::<Vec<_>>()
        };
        let voltage_nodes = indices(&saved.voltages);
        let current_branches = indices(&saved.branch_currents);
        let slots = super::lead_power::RowSlots {
            node_names: nodes,
            branch_names: branches,
            voltage_nodes: &voltage_nodes,
            current_branches: &current_branches,
            device_values: None,
        };
        for request in powers {
            let device = canonical_measure_signal_name(request.device());
            if !power_reads.contains(device.as_str()) {
                continue;
            }
            let Some((slot, row)) = request.terminal_slots(&slots) else {
                continue;
            };
            let branch = current_branches[slot - voltage_nodes.len()];
            let state = row.map(|node| node.map(|i| voltage_nodes[i]));
            limits.push(CurrentLimit {
                power: Some(Box::new(PowerDrop { row, state })),
                probe: Probe::Branch(branch),
                slot,
                trace: traces.len(),
                outgoing: None,
                warned_unavailable: false,
            });
            traces.push(TransientStoreTrace::outgoing_limit(&format!("P({device})")));
        }
    }
    Ok(limits)
}

/// An ordinary breakpoint advances from the same storage as the incoming
/// solve. The algebraic solution and the finite rates can nevertheless jump.
/// Physical events already carry their own outgoing solution.
pub(super) struct LimitPoint<'a> {
    pub matrix: &'a mut crate::solver::StaticMatrix,
    pub physical: bool,
    pub side: SourceTimeSide,
    pub time: Value,
    pub options: &'a EventOptions,
    pub flux_tolerance: Value,
}

pub(super) fn jumps(circuit: &CircuitData, time: Value) -> bool {
    use SourceTimeSide::{LeftLimit, RightLimit};
    let i = &circuit.current_sources;
    let v = &circuit.voltage_sources;
    (0..i.len()).any(|k| {
        i.value_at_time_on_side(k, time, LeftLimit) != i.value_at_time_on_side(k, time, RightLimit)
    }) || (0..v.len()).any(|k| {
        v.transient_value_at_on_side(k, time, LeftLimit)
            != v.transient_value_at_on_side(k, time, RightLimit)
    })
}

/// No charge or flux constraints are needed in an algebraic linear
/// network. Assemble its ordinary sparse MNA in scratch, reusing the live
/// pattern rather than constructing a separate event topology.
fn algebraic_outgoing(
    circuit: &CircuitData,
    point: &mut LimitPoint<'_>,
    abort: &dyn AbortSignal,
) -> Result<(Vec<Value>, Vec<Value>), SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    point.matrix.with_probe_values(|matrix, rhs| {
        let gmin = point.options.nodal_gmin;
        Engine::stamp_nodal_gmin_stage(circuit, matrix, gmin, gmin);
        circuit.stamp_transient_linear_direct(matrix, rhs);
        circuit.voltage_sources.update_transient_rhs_on_side(
            rhs,
            point.time,
            |i| circuit.num_nodes() + i,
            SourceTimeSide::RightLimit,
        );
        circuit.current_sources.stamp_transient_rhs_on_side(
            rhs,
            point.time,
            SourceTimeSide::RightLimit,
        );
        circuit.stamp_transient_injections(rhs, point.time);
        Ok((
            matrix.solve(rhs).map_err(SimulationError::Solver)?,
            Vec::new(),
        ))
    })
}

/// Solve only for the requested outgoing observations. The sampler reads the
/// accepted voltages, inductor currents and source table without accepting a
/// second timestep or touching device history.
fn finite_outgoing(
    circuit: &CircuitData,
    incoming: &[Value],
    point: &LimitPoint<'_>,
    abort: &dyn AbortSignal,
) -> Result<(Vec<Value>, Vec<Value>), SimulationError> {
    use SourceTimeSide::{LeftLimit, RightLimit};
    let (time, options) = (point.time, point.options);
    let mut sampler =
        PreparedEventCircuit::for_measured_limit(circuit, point.flux_tolerance, options, abort)?;
    let (solution, rates) = if let Some(descriptor) = sampler.linear_descriptor() {
        // The physical event owner already handles any forced impulses.
        // A measurement reads only finite values and never commits history.
        let storage = descriptor.storage(incoming, options, abort)?;
        let state = descriptor.evaluate(circuit, time, &storage, options, abort)?;
        (
            state.finite().to_vec(),
            state.rates().iter().copied().map(Some).collect(),
        )
    } else {
        let left = sampler.sample(time, LeftLimit, incoming, &[], options, abort)?;
        let topology = sampler.topology(time, RightLimit, options, abort)?;
        let right = topology.solve(
            incoming,
            left.charge_values(),
            options,
            abort,
            |solution, abort| sampler.sample(time, RightLimit, solution, &[], options, abort),
        )?;
        (right.solution, right.coordinate_rates)
    };
    let rate = |node: usize| -> Result<Value, SimulationError> {
        if node == 0 {
            return Ok(0.);
        }
        rates[node - 1].ok_or_else(|| {
            SimulationError::Circuit(
                "missing capacitor voltage derivative at a current measurement breakpoint".into(),
            )
        })
    };
    let caps = &circuit.capacitors;
    let mut currents = Vec::with_capacity(caps.len());
    for (k, cap) in caps.stamps.iter().enumerate() {
        currents.push(if let Some(ordinal) = caps.ic_branch_indices[k] {
            solution[circuit.num_nodes() + ordinal - 1]
        } else {
            caps.capacitances[k] * (rate(cap.pp.row)? - rate(cap.nn.row)?)
        });
    }
    Ok((solution, currents))
}

pub(super) fn accept(
    limits: &mut [CurrentLimit],
    mut point: LimitPoint<'_>,
    circuit: &mut CircuitData,
    solution: &[Value],
    derived: &[DerivedTransientBranchCurrent],
    diodes: &DiodeTransientHistory,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let time = point.time;
    let jump = !point.physical && point.side == SourceTimeSide::LeftLimit && jumps(circuit, time);
    let branches = circuit.num_branches();
    let independent = |limit: &CurrentLimit| {
        let Probe::Branch(branch) = limit.probe else {
            return false;
        };
        // Current alone is prescribed. Its power also needs the solved voltage.
        limit.power.is_none()
            && branch.checked_sub(branches).is_some_and(|index| {
                matches!(
                    derived[index].kind,
                    DerivedTransientBranchCurrentKind::IndependentCurrentSource
                )
            })
    };
    let outgoing = if !jump || limits.iter().all(independent) {
        None
    } else if circuit.capacitors.is_empty()
        && circuit.inductors.is_empty()
        && PreparedEventCircuit::has_linear_equations(circuit)
    {
        Some(algebraic_outgoing(circuit, &mut point, abort)?)
    } else if PreparedEventCircuit::supports_finite_observations(circuit) {
        Some(finite_outgoing(circuit, solution, &point, abort)?)
    } else {
        if let Some(first) = limits.first_mut()
            && !first.warned_unavailable
        {
            log::warn!(
                "A source jumps at {time:e} s but the circuit has no finite event equations for all models. \
                 Integrated TRAN measurements of circuit responses may include interpolation across this edge."
            );
            first.warned_unavailable = true;
        }
        None
    };
    let state = outgoing.as_ref().map_or(solution, |(x, _)| x.as_slice());
    for limit in limits {
        if !point.physical && outgoing.is_none() && !(jump && independent(limit)) {
            limit.outgoing = None;
            continue;
        }
        let index = match limit.probe {
            Probe::Branch(index) => index,
            Probe::Voltage(node) => {
                limit.outgoing = Some(state[node]);
                continue;
            }
        };
        let current = if let Some(index) = index.checked_sub(branches) {
            let branch = derived[index];
            if matches!(
                branch.kind,
                DerivedTransientBranchCurrentKind::LinearCapacitor
            ) {
                circuit.capacitor_lead_current_with_capacitors(
                    branch.index,
                    state,
                    outgoing
                        .as_ref()
                        .map_or(&circuit.capacitors.i_prev, |(_, i)| i),
                )
            } else {
                Engine::derived_transient_branch_current(
                    circuit,
                    state,
                    (time, SourceTimeSide::RightLimit),
                    Some(diodes),
                    branch,
                )?
            }
        } else {
            circuit.transient_lead_current_with_capacitors(
                index,
                state,
                state[circuit.num_nodes() + index],
                outgoing
                    .as_ref()
                    .map_or(&circuit.capacitors.i_prev, |(_, i)| i),
            )
        };
        limit.outgoing = Some(match &limit.power {
            Some(power) => current * across(state, power.state),
            None => current,
        });
    }
    Ok(())
}

pub(super) fn initial(
    limits: &[CurrentLimit],
    rows: &mut TransientRows<'_>,
    traces: &mut [TransientStoreTrace],
) -> Result<(), SimulationError> {
    for limit in limits {
        let row = rows.last_row();
        let current = limit.value(row.values);
        match rows.layout().store_slots() {
            Some(first) => rows.amend_first(first + limit.trace, current)?,
            None => traces[limit.trace].values[0] = current,
        }
    }
    Ok(())
}

pub(super) fn write(
    limits: &[CurrentLimit],
    row: &mut [Value],
    store_slots: Option<usize>,
    traces: &mut [TransientStoreTrace],
) -> usize {
    for limit in limits {
        let current = limit.value(row);
        match store_slots {
            Some(first) => row[first + limit.trace] = current,
            None => traces[limit.trace].values.push(current),
        }
    }
    if store_slots.is_some() {
        0
    } else {
        limits.len()
    }
}

#[cfg(test)]
mod tests {
    use crate::analysis::{TranMeasureStream, evaluate_tran_measurements};
    use crate::engine::TransientStartupMode;
    use crate::{Engine, Netlist, NoAbort};

    #[test]
    fn finite_ramp_charge_uses_both_limits_and_balances_kcl() {
        let engine = Engine::default();
        for (step, start, stop, sense) in [
            (1e-7, 1e-6, 5e-6, 1.0),
            (1e-7, 1e-6, 12e-6, -1.0),
            (1e-10, 2e-9, 8e-9, 1.0),
            (1e-11, 2e-9, 8e-9, -1.0),
        ] {
            let end = start + 1e-9;
            let (a, b) = if sense > 0.0 { (0, 1) } else { (1, 0) };
            let deck = Netlist::parse(&format!(
                "* one-sided currents\nV1 in 0 PWL(0 {a} {start} {a} {end} {b} {stop} {b})\n\
                 R1 in 0 1k\nC1 in 0 1n\n.tran {step} {stop}\n\
                 .meas tran charge INTEG I(C1) FROM=0 TO={stop}\n\
                 .meas tran mean AVG I(C1) FROM=0 TO={stop}\n\
                 .meas tran middle INTEG I(C1) FROM={} TO={}\n\
                 .meas tran tail INTEG I(C1) FROM={end} TO={stop}\n\
                 .meas tran balance INTEG {{I(C1)+I(R1)+I(V1)}}\n\
                 .meas tran difference INTEG PAR('I(C1)-I(R1)') FROM={start} TO={end}\n.end",
                start + 2.5e-10,
                start + 7.5e-10,
            ))
            .unwrap();
            let result = engine.run_tran(&deck, stop, step).unwrap();
            let values = evaluate_tran_measurements(&deck, &result);
            let q = sense * 1e-9;
            for (m, expected) in values
                .iter()
                .zip([q, q / stop, 0.5 * q, 0.0, 0.0, q - 0.5e-12])
            {
                assert!(
                    m.passed
                        && (m.value.unwrap() - expected).abs() <= expected.abs() * 0.02 + 1e-14,
                    "step {step} expected {expected}: {m:?}"
                );
            }
            assert_eq!(values.len(), 6);
            let limits =
                crate::ResourceLimits::default().with(|limits| limits.max_result_values = 1);
            assert!(
                crate::analysis::evaluate_tran_measurements_with_limits_and_abort(
                    &deck, &result, &limits, &NoAbort,
                )
                .is_err()
            );
            // This continuous ramp has no singular mass. Exercise the
            // finite row-only streaming path across a chunk boundary too.
            let mut finite = result.clone();
            finite.current_impulses = None;
            finite.voltage_impulses = None;
            let columns = finite
                .branch_currents
                .iter()
                .map(|v| Some(v.as_slice()))
                .chain(
                    finite
                        .store_traces
                        .iter()
                        .map(|trace| Some(trace.values.as_slice())),
                )
                .collect::<Vec<_>>();
            let mut stream = TranMeasureStream::plan(&deck, &finite, &columns, &NoAbort)
                .unwrap()
                .unwrap();
            stream.axis(&finite.time);
            let split = finite.time.partition_point(|&t| t <= end);
            for range in [0..split, split..finite.time.len()] {
                let needed = stream
                    .columns()
                    .iter()
                    .map(|&i| &columns[i].unwrap()[range.clone()])
                    .collect::<Vec<_>>();
                if stream.derives() {
                    let mut chunk = finite.clone();
                    let keep = |values: &mut Vec<f64>| {
                        if !values.is_empty() {
                            *values = values[range.clone()].to_vec();
                        }
                    };
                    keep(&mut chunk.time);
                    keep(&mut chunk.step_sizes);
                    for column in chunk.voltages.iter_mut().chain(&mut chunk.branch_currents) {
                        keep(column);
                    }
                    for trace in &mut chunk.store_traces {
                        keep(&mut trace.values);
                    }
                    for trace in &mut chunk.device_op_traces {
                        keep(&mut trace.values);
                    }
                    assert!(stream.derive(&deck, &chunk, &NoAbort).unwrap());
                }
                stream.rows(&finite.time[range], &needed);
            }
            assert!(!stream.next_pass());
            let streamed = stream.finish(&deck, &finite, &NoAbort).unwrap().unwrap();
            for (m, reference) in streamed.iter().zip(values) {
                assert!(
                    (m.value.unwrap() - reference.value.unwrap()).abs() < 1e-14,
                    "{m:?} {reference:?}"
                );
            }
        }
    }

    #[test]
    fn finite_ramp_checkpoint_seam_keeps_outgoing_current() {
        let engine = Engine::default();
        let deck = Netlist::parse(
            "* ramp split\nV1 in 0 PWL(0 0 1u 0 1.001u 1 5u 1)\n\
            R1 in 0 1k\nC1 in 0 1n\n.tran 0.1u 5u\n.meas tran charge INTEG I(C1)\n.end",
        )
        .unwrap();
        for seam in [1e-6, 1.001e-6] {
            let (first, end) = engine
                .run_tran_checkpointed_at_with_startup_mode_and_abort(
                    &deck,
                    (5e-6, 1e-7),
                    seam,
                    TransientStartupMode::OperatingPoint,
                    &NoAbort,
                )
                .unwrap();
            let checkpoint = end.into_checkpoint().unwrap();
            let (last, _) = engine
                .run_tran_resume_with_abort(&deck, &checkpoint, 5e-6, 1e-7, &NoAbort)
                .unwrap();
            let total = [&first, &last]
                .iter()
                .map(|run| evaluate_tran_measurements(&deck, run)[0].value.unwrap())
                .sum::<f64>();
            assert!((total - 1e-9).abs() < 2e-11, "seam {seam} gave {total}");
        }
    }
}
