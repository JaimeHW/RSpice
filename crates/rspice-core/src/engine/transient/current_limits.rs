//! The transient row holds the incoming solution at a physical event.
//! Keep the finite outgoing value as a companion store column only for
//! branch currents integrated by a TRAN measurement. Impulses are separate.
use super::{
    AbortSignal, DerivedTransientBranchCurrentKind,
    charge_event::{EventOptions, circuit::PreparedEventCircuit},
};
use super::{
    DerivedTransientBranchCurrent, DiodeTransientHistory, Engine, Netlist, SimulationError,
    TransientRows, Value,
};
use crate::analysis::measure::{MeasureType, canonical_measure_signal_name};
use crate::circuit::{CircuitData, SourceTimeSide};
use crate::engine::TransientStoreTrace;

pub(super) struct CurrentLimit {
    branch: usize,
    slot: usize,
    trace: usize,
    outgoing: Option<Value>,
}

pub(super) fn plan(
    netlist: &Netlist,
    branches: &[String],
    saved: &[bool],
    traces: &mut Vec<TransientStoreTrace>,
) -> Vec<CurrentLimit> {
    let reads = netlist
        .measurements
        .iter()
        .filter_map(|m| {
            if !m.analysis.eq_ignore_ascii_case("TRAN") {
                return None;
            }
            match &m.measure_type {
                MeasureType::Integ { signal, .. }
                | MeasureType::Avg { signal, .. }
                | MeasureType::Rms { signal, .. } => {
                    let signal = canonical_measure_signal_name(signal);
                    signal.contains("I(").then_some(signal)
                }
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    if reads.is_empty() {
        return Vec::new();
    }
    let mut limits = Vec::new();
    for (slot, (branch, name)) in branches
        .iter()
        .enumerate()
        .filter(|(i, _)| saved[*i])
        .enumerate()
    {
        let probe = canonical_measure_signal_name(&format!("I({name})"));
        if reads
            .iter()
            .any(|read| read == &probe || (read.starts_with('{') && read.contains(&probe)))
        {
            limits.push(CurrentLimit {
                branch,
                slot,
                trace: traces.len(),
                outgoing: None,
            });
            traces.push(TransientStoreTrace::current_limit(&probe));
        }
    }
    limits
}

/// An ordinary breakpoint advances from the same storage as the incoming
/// solve. The algebraic solution and the finite rates can nevertheless jump.
/// Physical events already carry their own outgoing solution.
pub(super) struct LimitPoint<'a> {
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
        PreparedEventCircuit::for_finite_voltages(circuit, point.flux_tolerance, options, abort)?;
    let left = sampler.sample(time, LeftLimit, incoming, &[], options, abort)?;
    let topology = sampler.topology(time, RightLimit, options, abort)?;
    let right = topology.solve(
        incoming,
        left.charge_values(),
        options,
        abort,
        |solution, abort| sampler.sample(time, RightLimit, solution, &[], options, abort),
    )?;
    let rate = |node: usize| -> Result<Value, SimulationError> {
        if node == 0 {
            return Ok(0.);
        }
        right.coordinate_rates[node - 1].ok_or_else(|| {
            SimulationError::Circuit(
                "missing capacitor voltage derivative at a current measurement breakpoint".into(),
            )
        })
    };
    let caps = &circuit.capacitors;
    let mut currents = Vec::with_capacity(caps.len());
    for (k, cap) in caps.stamps.iter().enumerate() {
        currents.push(if let Some(ordinal) = caps.ic_branch_indices[k] {
            right.solution[circuit.num_nodes() + ordinal - 1]
        } else {
            caps.capacitances[k] * (rate(cap.pp.row)? - rate(cap.nn.row)?)
        });
    }
    Ok((right.solution, currents))
}

pub(super) fn accept(
    limits: &mut [CurrentLimit],
    point: LimitPoint<'_>,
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
        limit.branch.checked_sub(branches).is_some_and(|index| {
            matches!(
                derived[index].kind,
                DerivedTransientBranchCurrentKind::IndependentCurrentSource
            )
        })
    };
    let outgoing = if jump
        && !limits.iter().all(independent)
        && PreparedEventCircuit::has_linear_equations(circuit)
    {
        Some(finite_outgoing(circuit, solution, &point, abort)?)
    } else {
        None
    };
    let state = outgoing.as_ref().map_or(solution, |(x, _)| x.as_slice());
    for limit in limits {
        limit.outgoing = if !point.physical && outgoing.is_none() && !(jump && independent(limit)) {
            None
        } else if let Some(index) = limit.branch.checked_sub(branches) {
            let branch = derived[index];
            if matches!(
                branch.kind,
                DerivedTransientBranchCurrentKind::LinearCapacitor
            ) {
                Some(
                    circuit.capacitor_lead_current_with_capacitors(
                        branch.index,
                        state,
                        outgoing
                            .as_ref()
                            .map_or(&circuit.capacitors.i_prev, |(_, i)| i),
                    ),
                )
            } else {
                Some(Engine::derived_transient_branch_current(
                    circuit,
                    state,
                    (time, SourceTimeSide::RightLimit),
                    Some(diodes),
                    branch,
                )?)
            }
        } else {
            let value = state[circuit.num_nodes() + limit.branch];
            Some(
                circuit.transient_lead_current_with_capacitors(
                    limit.branch,
                    state,
                    value,
                    outgoing
                        .as_ref()
                        .map_or(&circuit.capacitors.i_prev, |(_, i)| i),
                ),
            )
        };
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
        let current = limit
            .outgoing
            .unwrap_or(row.values[row.voltage_nodes.len() + limit.slot]);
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
    voltages: usize,
    store_slots: Option<usize>,
    traces: &mut [TransientStoreTrace],
) -> usize {
    for limit in limits {
        let current = limit.outgoing.unwrap_or(row[voltages + limit.slot]);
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
