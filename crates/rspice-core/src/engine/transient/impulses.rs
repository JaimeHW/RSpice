//! Bounded, explicitly covered current observations before joint acceptance.
use super::*;
use crate::{CurrentImpulseOwner, CurrentImpulsePoint, CurrentImpulseTrace};
use state_commit::physical_event::{PhysicalDeviceImpulses, PreparedPhysicalEvent};

mod descriptor;

fn failure(message: impl std::fmt::Display) -> SimulationError {
    SimulationError::Circuit(format!("physical current impulse observation: {message}"))
}

fn allocated<T>(count: usize) -> Result<Vec<T>, SimulationError> {
    let mut values = Vec::new();
    values.try_reserve_exact(count).map_err(failure)?;
    Ok(values)
}

fn copied(name: &str) -> Result<String, SimulationError> {
    let mut value = String::new();
    value.try_reserve_exact(name.len()).map_err(failure)?;
    value.push_str(name);
    Ok(value)
}

pub(super) struct Plan {
    num_nodes: usize,
    solved_branches: usize,
    /// The coordinates of the currents in the ties the build added to
    /// isolated parts, which no result publishes.
    tie_currents: Vec<usize>,
    capacitors: Vec<Option<usize>>,
    diodes: Vec<Option<usize>>,
    bjt_terminals: Vec<[usize; 4]>,
    controlled_currents: Vec<Vec<(usize, Value)>>,
    descriptor: Option<descriptor::Plan>,
}

/// `accepted_time` is the time of the run's one written row: the result's
/// time column lives in the run's result sink while it runs.
#[allow(clippy::too_many_arguments)]
pub(super) fn initialize(
    result: &mut TransientResult,
    accepted_time: Value,
    circuit: &crate::CircuitData,
    derived: &[DerivedTransientBranchCurrent],
    options: &charge_event::EventOptions,
    flux_tolerance: Value,
    retained_values: usize,
    abort: &dyn AbortSignal,
) -> Result<(Plan, usize), SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    if result.current_impulses.is_some() || result.voltage_impulses.is_some() {
        return Err(failure("history was already initialized"));
    }
    // Coverage is a physical claim. Run the complete admitted model census
    // before declaring any owner known, including on a checkpoint resume.
    let linear =
        charge_event::circuit::PreparedEventCircuit::new(circuit, flux_tolerance, options, abort)?
            .linear_descriptor()
            .is_some();
    let solved_branches = circuit.num_branches();
    if result.num_nodes != circuit.num_nodes()
        || result.branch_names.len() != solved_branches.saturating_add(derived.len())
    {
        return Err(failure("unaligned current owner inventory"));
    }
    let bytes =
        |length: usize| 1usize.saturating_add(length.div_ceil(std::mem::size_of::<Value>()));
    let mut added_values = result.branch_names.iter().fold(0usize, |count, name| {
        count.saturating_add(bytes(name.len()))
    });
    let controlled_count = derived
        .iter()
        .filter(|branch| {
            matches!(
                branch.kind,
                DerivedTransientBranchCurrentKind::CurrentControlledCurrentSource
            )
        })
        .count();
    if controlled_count != 0 {
        added_values = added_values
            .saturating_add(solved_branches.saturating_mul(3))
            .saturating_add(controlled_count.saturating_mul(8));
    }
    added_values = added_values.saturating_add(circuit.diodes.len());
    for model in &circuit.bjts.devices {
        added_values = added_values
            .saturating_add(bytes(model.name.len().saturating_add(2)).saturating_mul(4));
    }
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ResultValues,
        retained_values.saturating_add(added_values),
        options.limits.max_result_values,
    )?;
    let count = result
        .branch_names
        .len()
        .saturating_add(circuit.bjts.len().saturating_mul(4));
    let mut traces = allocated(count)?;
    for name in &result.branch_names {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        traces.push(CurrentImpulseTrace {
            derivatives: Vec::new(),
            owner: CurrentImpulseOwner::Branch {
                branch_name: copied(name)?,
            },
            complete: true,
            points: Vec::new(),
        });
    }
    let mut capacitors = allocated(circuit.capacitors.len())?;
    capacitors.resize(circuit.capacitors.len(), None);
    let mut diodes = allocated(circuit.diodes.len())?;
    diodes.resize(circuit.diodes.len(), None);
    let mut controlled_currents = allocated(if controlled_count == 0 {
        0
    } else {
        solved_branches
    })?;
    if controlled_count != 0 {
        controlled_currents.resize_with(solved_branches, Vec::new);
    }
    for (ordinal, branch) in derived.iter().enumerate() {
        match branch.kind {
            DerivedTransientBranchCurrentKind::CurrentControlledCurrentSource => {
                let source = &circuit.cccs;
                let control = source.ctrl_branch.get(branch.index).copied()
                    .and_then(|branch| branch.checked_sub(1))
                    .filter(|&branch| branch < solved_branches)
                    .ok_or_else(|| failure("CCCS control has no physical branch owner"))?;
                let fanout = &mut controlled_currents[control];
                fanout.try_reserve(1).map_err(failure)?;
                fanout.push((solved_branches + ordinal, source.gains[branch.index]));
            }
            DerivedTransientBranchCurrentKind::NativeDiode => {
                let target = diodes.get_mut(branch.index)
                    .ok_or_else(|| failure("unknown diode owner"))?;
                if target.replace(solved_branches + ordinal).is_some() {
                    return Err(failure("duplicate diode owner"));
                }
            }
            DerivedTransientBranchCurrentKind::LinearCapacitor => {
                let target = capacitors
                    .get_mut(branch.index)
                    .ok_or_else(|| failure("unknown capacitor owner"))?;
                if target.replace(solved_branches + ordinal).is_some() {
                    return Err(failure("duplicate capacitor owner"));
                }
            }
            DerivedTransientBranchCurrentKind::LinearResistor
            | DerivedTransientBranchCurrentKind::IndependentCurrentSource
            // Native VCCS output is finite for the finite-voltage event class.
            | DerivedTransientBranchCurrentKind::VoltageControlledCurrentSource
            // Admitted B-currents depend on finite nodal values and time.
            // They have no current impulse across a finite voltage jump.
            | DerivedTransientBranchCurrentKind::BehavioralCurrentSource => {}
            _ => {
                return Err(failure(
                    "derived current has no qualified physical impulse owner",
                ));
            }
        }
    }
    // A split RSW sidewall's charge jump lands on its owner's I(D) trace.
    for index in 0..diodes.len() {
        if let Some(sidewall) = circuit.diodes.split_sidewall_of(index) {
            diodes[sidewall] = diodes[index];
        }
    }
    let mut bjt_terminals = allocated(circuit.bjts.len())?;
    for model in &circuit.bjts.devices {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let first = traces.len();
        for parameter in ["ic", "ib", "ie", "is"] {
            traces.push(CurrentImpulseTrace {
                derivatives: Vec::new(),
                owner: CurrentImpulseOwner::DeviceLead {
                    device_name: copied(&model.name)?,
                    parameter: copied(parameter)?,
                },
                complete: true,
                points: Vec::new(),
            });
        }
        bjt_terminals.push(std::array::from_fn(|index| first + index));
    }
    crate::transient_observation::validate_current_impulse_traces(
        Some(&traces),
        Some(accepted_time),
        Some(accepted_time),
        result.branch_names.iter().map(String::as_str),
    )
    .map_err(failure)?;
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let descriptor = if linear {
        let (plan, voltage_traces, count) = descriptor::initialize(
            circuit,
            derived,
            result,
            retained_values.saturating_add(added_values),
            &options.limits,
            abort,
        )?;
        added_values = added_values.saturating_add(count);
        result.voltage_impulses = Some(voltage_traces);
        Some(plan)
    } else {
        None
    };
    result.current_impulses = Some(traces);
    Ok((
        Plan {
            num_nodes: result.num_nodes,
            solved_branches,
            tie_currents: circuit.part_tie_rows().collect(),
            capacitors,
            diodes,
            bjt_terminals,
            controlled_currents,
            descriptor,
        },
        added_values,
    ))
}

impl Plan {
    fn source_index(&self, coordinate: usize) -> Result<usize, SimulationError> {
        coordinate
            .checked_sub(self.num_nodes)
            .filter(|&index| index < self.solved_branches)
            .ok_or_else(|| failure("impulse coordinate is not a solved branch"))
    }

    /// `last_accepted` is the time of the last row the run wrote; an event
    /// before it is refused.
    pub(super) fn prepare<'a>(
        &self,
        result: &'a mut TransientResult,
        last_accepted: Value,
        event: &PreparedPhysicalEvent,
        retained_values: usize,
        limits: &crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Prepared<'a>, SimulationError> {
        if let Some(plan) = &self.descriptor {
            return plan
                .prepare(result, last_accepted, event, retained_values, limits, abort)
                .map(Prepared::Descriptor);
        }
        let (capacitors, diodes, terminals): (&[Value], &[Value], &[[Value; 4]]) =
            match event.device_impulses() {
                PhysicalDeviceImpulses::Continuous => (&[], &[], &[]),
                PhysicalDeviceImpulses::Jumps {
                    capacitors,
                    diodes,
                    bjt_terminals,
                } => {
                    if capacitors.len() != self.capacitors.len()
                        || diodes.len() != self.diodes.len()
                        || bjt_terminals.len() != self.bjt_terminals.len()
                    {
                        return Err(failure("unaligned physical device impulse population"));
                    }
                    (capacitors, diodes, bjt_terminals)
                }
            };
        let published = event
            .impulses()
            .filter(|(coordinate, _)| !self.tie_currents.contains(coordinate));
        let sources = published.flat_map(|(coordinate, charge)| {
            let source = self.source_index(coordinate);
            let fanout = source
                .as_ref()
                .ok()
                .and_then(|&index| self.controlled_currents.get(index))
                .map_or(&[][..], Vec::as_slice);
            std::iter::once(source.map(|index| (index, charge))).chain(fanout.iter().map(
                move |&(owner, gain)| {
                    let charge = rspice_veriloga_runtime::arithmetic::sum_products(
                        [(charge, gain)].into_iter(),
                    )
                    .map_err(|error| {
                        failure(format!("CCCS impulse is unrepresentable: {error:?}"))
                    })?;
                    Ok((owner, charge))
                },
            ))
        });
        let capacitors = capacitors
            .iter()
            .enumerate()
            .filter_map(|(index, &charge)| self.capacitors[index].map(|owner| Ok((owner, charge))));
        let diodes = diodes
            .iter()
            .enumerate()
            .filter_map(|(index, &charge)| self.diodes[index].map(|owner| Ok((owner, charge))));
        let terminals = terminals
            .iter()
            .zip(&self.bjt_terminals)
            .flat_map(|(charges, owners)| {
                charges
                    .iter()
                    .zip(owners)
                    .map(|(&charge, &owner)| Ok((owner, charge)))
            });
        prepare(
            result,
            last_accepted,
            event.time(),
            sources.chain(capacitors).chain(diodes).chain(terminals),
            retained_values,
            limits,
            abort,
        )
    }
}

/// Exclusive ownership keeps the prepared target unchanged until acceptance.
/// Dropping publishes nothing; commit has no allocation or fallible work.
#[must_use]
pub(super) enum Prepared<'a> {
    Current(CurrentPrepared<'a>),
    Descriptor(descriptor::Prepared<'a>),
}

pub(super) struct CurrentPrepared<'a> {
    target: &'a mut Vec<CurrentImpulseTrace>,
    additions: Vec<(usize, CurrentImpulsePoint)>,
    added_values: usize,
}

fn prepare<'a>(
    result: &'a mut TransientResult,
    last_accepted: Value,
    time: Value,
    impulses: impl Iterator<Item = Result<(usize, Value), SimulationError>>,
    retained_values: usize,
    limits: &crate::resource::ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Prepared<'a>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    if !time.is_finite() || time < 0.0 || time < last_accepted {
        return Err(failure("invalid accepted event time"));
    }
    let target = result
        .current_impulses
        .as_mut()
        .ok_or_else(|| failure("physical history is unavailable"))?;
    let mut additions: Vec<(usize, CurrentImpulsePoint)> = Vec::new();
    let mut added_values = 0usize;
    for impulse in impulses {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (index, charge_coulombs) = impulse?;
        let trace = target
            .get_mut(index)
            .filter(|trace| trace.complete)
            .ok_or_else(|| failure("impulse owner has no complete physical coverage"))?;
        if !charge_coulombs.is_finite() {
            return Err(failure("nonfinite charge"));
        }
        if charge_coulombs == 0.0 {
            continue;
        }
        if additions.iter().any(|(owner, _)| *owner == index) {
            return Err(failure("duplicate current impulse in one accepted event"));
        }
        if trace.points.last().is_some_and(|point| point.time >= time) {
            return Err(failure("impulse would replay or precede an accepted event"));
        }
        added_values = added_values.saturating_add(2);
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            retained_values.saturating_add(added_values),
            limits.max_result_values,
        )?;
        additions.try_reserve(1).map_err(failure)?;
        trace.points.try_reserve(1).map_err(failure)?;
        additions.push((
            index,
            CurrentImpulsePoint {
                time,
                charge_coulombs,
            },
        ));
    }
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    Ok(Prepared::Current(CurrentPrepared {
        target,
        additions,
        added_values,
    }))
}

impl Prepared<'_> {
    pub(super) fn commit(self) -> usize {
        match self {
            Self::Current(prepared) => prepared.commit(),
            Self::Descriptor(prepared) => prepared.commit(),
        }
    }
}

impl CurrentPrepared<'_> {
    fn commit(self) -> usize {
        for (trace, point) in self.additions {
            self.target[trace].points.push(point);
        }
        self.added_values
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::{CountingAbort, NoAbort};

    fn result() -> TransientResult {
        TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            time: vec![0.0],
            step_sizes: vec![0.0],
            num_nodes: 1,
            node_names: vec!["n".into()],
            voltages: vec![vec![0.0]],
            branch_names: vec!["Vdrive".into(), "Rzero".into(), "Cderived".into()],
            branch_currents: vec![vec![0.0]; 3],
            voltage_impulses: None,
            current_impulses: Some(
                ["Vdrive", "Rzero"]
                    .into_iter()
                    .map(|name| CurrentImpulseTrace {
                        derivatives: Vec::new(),
                        owner: CurrentImpulseOwner::Branch {
                            branch_name: name.into(),
                        },
                        complete: true,
                        points: Vec::new(),
                    })
                    .collect(),
            ),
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
        }
    }

    fn charges<'a>(
        output: &'a mut TransientResult,
        time: Value,
        values: &[(usize, Value)],
        retained: usize,
        limits: &crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Prepared<'a>, SimulationError> {
        let last_accepted = output.time.last().copied().unwrap_or(f64::INFINITY);
        prepare(
            output,
            last_accepted,
            time,
            values.iter().copied().map(Ok),
            retained,
            limits,
            abort,
        )
    }

    #[test]
    fn impulse_preparation_drop_publishes_nothing_and_commit_preserves_smallest_charge() {
        let limits = crate::resource::ResourceLimits::default();
        let mut result = result();
        let before = result.current_impulses.clone();
        drop(
            charges(
                &mut result,
                0.0,
                &[(0, -1e-12), (1, 0.0)],
                0,
                &limits,
                &NoAbort,
            )
            .unwrap(),
        );
        assert_eq!(result.current_impulses, before);
        assert_eq!(
            charges(&mut result, 0.0, &[(0, -1e-12)], 0, &limits, &NoAbort)
                .unwrap()
                .commit(),
            2
        );
        assert_eq!(
            charges(
                &mut result,
                1.0,
                &[(0, Value::from_bits(1)), (1, 1e-12)],
                2,
                &limits,
                &NoAbort
            )
            .unwrap()
            .commit(),
            4
        );
        let traces = result.current_impulses.unwrap();
        assert_eq!(traces[0].points[0].charge_coulombs, -1e-12);
        assert_eq!(traces[0].points[1].charge_coulombs.to_bits(), 1);
        assert_eq!(traces[1].points[0].charge_coulombs, 1e-12);
        assert!(traces.iter().all(|trace| trace.complete));
    }

    #[test]
    fn impulse_preparation_refuses_budget_cancellation_and_bad_identity_without_publication() {
        let mut output = result();
        let before = output.current_impulses.clone();
        let retained = Engine::transient_result_value_count(&output);
        let tight = crate::resource::ResourceLimits::default()
            .with(|limits| limits.max_result_values = retained + 1);
        assert!(matches!(
            charges(&mut output, 0.0, &[(0, 1.0)], retained, &tight, &NoAbort),
            Err(SimulationError::ResourceLimit(_))
        ));
        assert_eq!(output.current_impulses, before);
        let limits = crate::resource::ResourceLimits::default();
        for values in [
            vec![(2, 1.0)],
            vec![(usize::MAX, 1.0)],
            vec![(0, Value::NAN)],
            vec![(0, 1.0), (0, 2.0)],
        ] {
            assert!(charges(&mut output, 0.0, &values, retained, &limits, &NoAbort).is_err());
            assert_eq!(output.current_impulses, before);
        }
        let census = CountingAbort::new(usize::MAX);
        drop(
            charges(
                &mut output,
                0.0,
                &[(0, 1.0), (1, 2.0)],
                retained,
                &limits,
                &census,
            )
            .unwrap(),
        );
        for poll in 0..census.count() {
            let abort = CountingAbort::new(poll);
            assert!(matches!(
                charges(
                    &mut output,
                    0.0,
                    &[(0, 1.0), (1, 2.0)],
                    retained,
                    &limits,
                    &abort
                ),
                Err(SimulationError::Aborted)
            ));
            assert_eq!(output.current_impulses, before);
            assert_eq!(abort.polls_after_abort(), 0);
        }
        output.current_impulses.as_mut().unwrap()[0].complete = false;
        assert!(charges(&mut output, 0.0, &[(0, 1.0)], retained, &limits, &NoAbort).is_err());
        let plan = Plan {
            num_nodes: 1,
            solved_branches: 2,
            tie_currents: Vec::new(),
            capacitors: Vec::new(),
            diodes: Vec::new(),
            bjt_terminals: Vec::new(),
            controlled_currents: Vec::new(),
            descriptor: None,
        };
        assert_eq!(plan.source_index(1).unwrap(), 0);
        assert_eq!(plan.source_index(2).unwrap(), 1);
        assert!(plan.source_index(0).is_err());
        assert!(
            plan.source_index(3).is_err(),
            "a derived report slot is not an MNA source"
        );
    }

    #[test]
    fn impulse_preparation_rejects_seam_replay_and_keeps_zero_events_sparse() {
        let limits = crate::resource::ResourceLimits::default();
        let mut output = result();
        let before = output.current_impulses.clone();
        assert_eq!(
            charges(
                &mut output,
                0.0,
                &[(0, 0.0), (1, -0.0)],
                0,
                &limits,
                &NoAbort
            )
            .unwrap()
            .commit(),
            0
        );
        assert_eq!(output.current_impulses, before);
        charges(&mut output, 0.0, &[(0, 1.0)], 0, &limits, &NoAbort)
            .unwrap()
            .commit();
        let before = output.current_impulses.clone();
        for time in [0.0, -1.0, Value::INFINITY, Value::NAN] {
            assert!(charges(&mut output, time, &[(0, 1.0)], 2, &limits, &NoAbort).is_err());
            assert_eq!(output.current_impulses, before);
        }
    }
}
