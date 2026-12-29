use super::*;

fn aligned(name: &str, count: usize, lengths: &[usize]) -> Result<()> {
    if lengths.iter().any(|length| *length != count) {
        return Err(error(format!("unaligned {name} circuit storage")));
    }
    Ok(())
}

/// A compiled current-conservation basis with the inputs it was compiled
/// from ([`compiled_current_structure`]).
pub(in crate::engine::transient::charge_event) struct CompiledCurrentStructure {
    key: Vec<u64>,
    limits: ResourceLimits,
    pub(in crate::engine::transient::charge_event) basis: Arc<CurrentConservation>,
}

/// Everything [`CurrentConservation::new`] reads, in bits: the dimensions,
/// the charge ports, the ideal sources and the impulsive current controls,
/// with the result budget already taken by the prepared circuit.
fn current_structure_key(
    nodes: usize,
    size: usize,
    ports: &[(usize, usize)],
    sources: &[EventVoltageSource],
    controls: &[EventCurrentControl],
    retained: usize,
) -> Vec<u64> {
    let word = |value: usize| value as u64;
    let mut key = Vec::with_capacity(4 + 2 * ports.len() + 9 * sources.len() + 4 * controls.len());
    key.extend([word(nodes), word(size), word(retained), word(ports.len())]);
    for &(positive, negative) in ports {
        key.extend([word(positive), word(negative)]);
    }
    key.push(word(sources.len()));
    for source in sources {
        key.extend([
            word(source.positive),
            word(source.negative),
            word(source.branch),
        ]);
        match source.equation {
            EventVoltageEquation::Affine {
                value,
                slope,
                control,
            } => {
                key.extend([0, value.to_bits(), slope.to_bits()]);
                match control {
                    Some(control) => key.extend([
                        1,
                        word(control.positive),
                        word(control.negative),
                        control.gain.to_bits(),
                    ]),
                    None => key.push(0),
                }
            }
            EventVoltageEquation::Sampled => key.push(1),
        }
    }
    for control in controls {
        key.extend([
            word(control.positive),
            word(control.negative),
            word(control.branch),
            control.gain.to_bits(),
        ]);
    }
    key
}

/// The current-conservation basis of these inputs: the one the run's events
/// compiled last if it was compiled from the same inputs, or else a new one.
///
/// A physical event prepares its circuit afresh, but a run's circuit keeps
/// its sources, controls and charge ports, so every event of the run
/// compiles the same basis; for a circuit with thousands of current-
/// controlled sources compiling it was most of an event's preparation.
/// The basis is a function of the inputs the key holds, so a reused basis
/// is the one compiling would have produced.
#[allow(clippy::too_many_arguments)]
fn compiled_current_structure(
    nodes: usize,
    size: usize,
    ports: &[(usize, usize)],
    sources: &[EventVoltageSource],
    controls: &[EventCurrentControl],
    options: &EventOptions,
    retained: usize,
    abort: &dyn AbortSignal,
) -> Result<Arc<CurrentConservation>> {
    let key = current_structure_key(nodes, size, ports, sources, controls, retained);
    if let Some(basis) = options
        .compiled
        .reused(|last| last.key == key && last.limits == options.limits)
    {
        return Ok(basis);
    }
    let basis = Arc::new(with_retained_values(options, retained, |bounded| {
        CurrentConservation::new(nodes, size, ports, sources, controls, bounded, abort)
    })?);
    options.compiled.keep(CompiledCurrentStructure {
        key,
        limits: options.limits,
        basis: Arc::clone(&basis),
    });
    Ok(basis)
}

/// Disjoint node sets. A node outside the circuit answers `None`.
struct NodeSets(Vec<usize>);

impl NodeSets {
    fn new(nodes: usize) -> Self {
        Self((0..nodes).collect())
    }

    fn root(&mut self, node: usize) -> Option<usize> {
        let mut root = node;
        while *self.0.get(root)? != root {
            root = self.0[root];
        }
        let mut node = node;
        while self.0[node] != root {
            node = std::mem::replace(&mut self.0[node], root);
        }
        Some(root)
    }

    fn joined(&mut self, a: usize, b: usize) -> Option<bool> {
        Some(self.root(a)? == self.root(b)?)
    }

    /// Joins the sets of `a` and `b`; `false` when they were already one.
    fn join(&mut self, a: usize, b: usize) -> Option<bool> {
        let (a, b) = (self.root(a)?, self.root(b)?);
        self.0[a] = b;
        Some(a != b)
    }
}

/// Nodes fixed for the entire transient by independent constant voltage
/// constraints. This is an authored topology proof, not a zero sampled slope.
/// It is used only to reduce charge incidence; physical Q and its audits stay.
fn constant_voltage_nodes(
    circuit: &crate::CircuitData,
    options: &EventOptions,
    abort: &dyn AbortSignal,
) -> Result<Vec<usize>> {
    check_abort(abort)?;
    let nodes = circuit.num_nodes();
    ResourceLimitError::ensure(
        ResourceKind::ResultValues,
        circuit
            .matrix_size()
            .saturating_mul(64)
            .saturating_add(nodes.saturating_add(1))
            .saturating_add(
                circuit
                    .bjts
                    .len()
                    .saturating_mul(std::mem::size_of::<Bjt>().div_ceil(8)),
            ),
        options.limits.max_result_values,
    )?;
    let mut roots = Vec::new();
    roots.try_reserve_exact(nodes + 1).map_err(|source| {
        SimulationError::reserve_failed(
            &roots,
            nodes + 1,
            "constant event voltage constraints",
            source,
        )
    })?;
    roots.extend(0..=nodes);
    fn root(roots: &mut [usize], mut node: usize) -> usize {
        while roots[node] != node {
            roots[node] = roots[roots[node]];
            node = roots[node];
        }
        node
    }
    let sources = &circuit.voltage_sources;
    for index in 0..sources.len() {
        check_abort(abort)?;
        let p = sources.node_pos[index];
        let n = sources.node_neg[index];
        if p > nodes || n > nodes {
            return Err(error(
                "constant voltage terminal outside the prepared circuit",
            ));
        }
        if sources.source_specs[index]
            .as_ref()
            .is_none_or(crate::netlist::SourceSpec::is_constant_in_transient)
        {
            let p = root(&mut roots, p);
            let n = root(&mut roots, n);
            roots[p.max(n)] = p.min(n);
        }
    }
    for node in 0..=nodes {
        check_abort(abort)?;
        roots[node] = root(&mut roots, node);
    }
    Ok(roots)
}

impl<'a> PreparedEventCircuit<'a> {
    /// Nodal inputs and genuinely constitutive current coordinates are finite
    /// at this event boundary. Ideal-source/zero-impedance currents may carry
    /// actions and cannot be substituted into a nonlinear expression.
    fn finite_behavioral_current_controls(
        circuit: &crate::CircuitData,
        source: &crate::device::behavioral::BehavioralCurrentSource,
    ) -> bool {
        source.bound_solution_indices().all(|column| {
            if column < circuit.num_nodes() {
                return true;
            }
            if column >= circuit.matrix_size() {
                return false;
            }
            let ordinal = column - circuit.num_nodes() + 1;
            let inductors = &circuit.inductors;
            let resistors = &circuit.resistor_branches;
            (!circuit
                .coupled_inductor_pairs
                .iter()
                .any(|pair| pair.branch1_ordinal == ordinal || pair.branch2_ordinal == ordinal)
                && inductors
                    .branch_indices
                    .iter()
                    .position(|&branch| branch == ordinal)
                    .and_then(|index| inductors.inductances.get(index))
                    .is_some_and(|&value| value.is_finite() && value > 0.0))
                || resistors
                    .branch_indices
                    .iter()
                    .position(|&branch| branch == ordinal)
                    .and_then(|index| resistors.resistances.get(index))
                    .is_some_and(|&value| value.is_finite() && value != 0.0)
        })
    }

    fn admitted_family(family: PeriodicDeviceFamily) -> bool {
        use PeriodicDeviceFamily::{
            BehavioralSource, Bjt, Capacitor, Cccs, Ccvs, CoupledInductorPair, CurrentSource,
            Diode, Inductor, InductorCoupling, Resistor, ResistorBranch, TransmissionLine, Vccs,
            Vcvs, VoltageSource,
        };
        matches!(
            family,
            Resistor
                | ResistorBranch
                | Capacitor
                | Inductor
                | VoltageSource
                | CurrentSource
                | BehavioralSource
                | Vcvs
                | Vccs
                | Cccs
                | Ccvs
                | Bjt
                | Diode
                | InductorCoupling
                | CoupledInductorPair
                | TransmissionLine
        )
    }

    /// Eliminate a finite, nonzero resistive control using its authored
    /// equation Vp - Vn = R*I. The resistor current stays in the MNA system;
    /// only the CCVS constraint is reduced. This holds across finite voltage
    /// jumps and for their regular rates, including nonlinear output loads.
    /// Other controls may carry impulses and need the full descriptor owner.
    fn ccvs_equation(circuit: &crate::CircuitData, index: usize) -> Option<EventVoltageEquation> {
        let control_branch = *circuit.ccvs.ctrl_branch.get(index)?;
        let transresistance = *circuit.ccvs.transresistances.get(index)?;
        if control_branch == 0
            || control_branch > circuit.num_branches()
            || !transresistance.is_finite()
        {
            return None;
        }
        let control = if transresistance == 0.0 {
            None
        } else {
            let resistors = &circuit.resistor_branches;
            let index = resistors
                .branch_indices
                .iter()
                .position(|&branch| branch == control_branch)?;
            let resistance = *resistors.resistances.get(index)?;
            if !resistance.is_finite() || resistance == 0.0 {
                return None;
            }
            let gain = transresistance / resistance;
            if !gain.is_finite() || gain == 0.0 {
                return None;
            }
            let positive = *resistors.node_pos.get(index)?;
            let negative = *resistors.node_neg.get(index)?;
            if positive > circuit.num_nodes() || negative > circuit.num_nodes() {
                return None;
            }
            Some(EventVoltageControl {
                positive,
                negative,
                gain,
            })
        };
        Some(EventVoltageEquation::Affine {
            value: 0.0,
            slope: 0.0,
            control,
        })
    }

    /// Constant linear equations can retain every required voltage/current
    /// action through a descriptor transition. A nonlinear Jacobian is never
    /// substituted for these authored equations.
    pub(in crate::engine::transient) fn supports_linear_events(
        circuit: &crate::CircuitData,
    ) -> bool {
        // A purely algebraic circuit has no charge/flux to transfer and
        // keeps its established DC/IC startup contract.
        (!circuit.capacitors.is_empty() || !circuit.inductors.is_empty())
            && Self::has_linear_equations(circuit)
    }

    /// With each storage coordinate held, a block disconnected from every
    /// stepping drive has zero response to that excitation. Keep its original
    /// LTE correction. In particular, holding a capacitor across an unrelated
    /// voltage source can leave its branch row empty in the restricted solve.
    #[cfg(feature = "veriloga")]
    pub(in crate::engine::transient) fn isolate_driven_rows(
        matrix: &StaticMatrix,
        held: &mut [bool],
        drive: &[bool],
        abort: &dyn AbortSignal,
    ) -> Result<()> {
        let mut sets = NodeSets::new(held.len());
        for (i, (row, col, value)) in matrix.stored_entries().enumerate() {
            if i % 2048 == 0 {
                check_abort(abort)?;
            }
            if value != 0.0 && !held[row] && !held[col] {
                sets.join(row, col);
            }
        }
        let mut active = vec![false; held.len()];
        let mut root = |row| {
            sets.root(row)
                .ok_or_else(|| error("drive outside the solver rows"))
        };
        for (row, &source) in drive.iter().enumerate() {
            if source && !held[row] {
                active[root(row)?] = true;
            }
        }
        for (row, fixed) in held.iter_mut().enumerate() {
            *fixed |= !active[root(row)?];
        }
        Ok(())
    }

    /// A resistive solve can have two finite solutions at a source jump
    /// even though the integrator has no charge or flux to transfer.
    pub(in crate::engine::transient) fn has_linear_equations(circuit: &crate::CircuitData) -> bool {
        circuit.tlines.is_empty() && Self::has_linear_equations_except_lines(circuit)
    }

    /// The startup probe checks its line history requirements separately.
    pub(in crate::engine::transient) fn has_linear_equations_except_lines(
        circuit: &crate::CircuitData,
    ) -> bool {
        PeriodicDeviceFamily::MixedSignalHost.instance_count(circuit) == 0
            && circuit.diodes.is_empty()
            && Self::linear_except_mixed_diodes_and_lines(circuit)
    }

    /// The mixed caller separately checks host drives and diode storage.
    #[cfg(feature = "veriloga")]
    pub(in crate::engine::transient) fn linear_except_mixed_and_diodes(
        circuit: &crate::CircuitData,
    ) -> bool {
        circuit.tlines.is_empty() && Self::linear_except_mixed_diodes_and_lines(circuit)
    }

    fn linear_except_mixed_diodes_and_lines(circuit: &crate::CircuitData) -> bool {
        use PeriodicDeviceFamily::{
            Capacitor, Cccs, Ccvs, CoupledInductorPair, CurrentSource, Inductor, InductorCoupling,
            Resistor, ResistorBranch, Vccs, Vcvs, VoltageSource,
        };
        PeriodicDeviceFamily::ALL.into_iter().all(|family| {
            family.instance_count(circuit) == 0
                || matches!(
                    family,
                    PeriodicDeviceFamily::MixedSignalHost
                        | PeriodicDeviceFamily::Diode
                        | PeriodicDeviceFamily::TransmissionLine
                )
                || matches!(
                    family,
                    Resistor
                        | ResistorBranch
                        | Capacitor
                        | Inductor
                        | VoltageSource
                        | CurrentSource
                        | Vcvs
                        | Vccs
                        | Cccs
                        | Ccvs
                        | InductorCoupling
                        | CoupledInductorPair
                )
        }) && circuit.resistors.thermal.iter().all(Option::is_none)
            && circuit
                .capacitors
                .value_expressions
                .iter()
                .all(Option::is_none)
    }

    /// Whether a transient source event can force charge or flux, which the
    /// distributional event owner must then carry. The topology settles a
    /// regular network; the exact descriptor settles everything else.
    pub(in crate::engine::transient) fn has_linear_events(
        circuit: &'a crate::CircuitData,
        flux_tolerance: Value,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<bool> {
        if !Self::supports_linear_events(circuit) || Self::has_regular_storage(circuit, false) {
            return Ok(false);
        }
        Ok(Self::new(circuit, flux_tolerance, options, abort)?
            .linear_descriptor()
            .is_some_and(|descriptor| descriptor.has_impulses()))
    }

    /// Finite voltage jumps can force charge even when a diode or an
    /// expression rules out the constant linear descriptor. A path through
    /// capacitors and fixed voltage differences makes the jump unavoidable.
    /// A controlled voltage can also relay a jump to a different loop.
    /// Before scheduling, None tests for any such loop. Diagnose missing
    /// equations only after confirming the actual jumping sources.
    pub(in crate::engine::transient) fn needs_charge_events(
        circuit: &crate::CircuitData,
        jumps: Option<&[bool]>,
        abort: &dyn AbortSignal,
    ) -> Result<bool> {
        let mut sets = NodeSets::new(circuit.num_nodes() + 1);
        for (i, cap) in circuit.capacitors.stamps.iter().enumerate() {
            if i.is_multiple_of(1024) {
                check_abort(abort)?;
            }
            if circuit.capacitors.capacitances[i] > 0. {
                sets.join(cap.pp.row, cap.nn.row);
            }
        }
        let vs = &circuit.voltage_sources;
        if let Some(jumps) = jumps {
            for (i, &jump) in jumps.iter().enumerate() {
                if i.is_multiple_of(1024) {
                    check_abort(abort)?;
                }
                if !jump {
                    sets.join(vs.node_pos[i], vs.node_neg[i]);
                }
            }
            if !Self::has_event_equations(circuit) {
                for (i, &jump) in jumps.iter().enumerate() {
                    if jump && sets.joined(vs.node_pos[i], vs.node_neg[i]) == Some(true) {
                        return Err(error(format!(
                            "voltage source '{}' forces a capacitor charge jump, but this circuit lacks physical event equations for all devices. Use a finite rise or fall time",
                            vs.names[i]
                        )));
                    }
                }
                return Ok(false);
            }
        }
        let e = &circuit.vcvs;
        let controlled = e
            .node_pos
            .iter()
            .copied()
            .zip(e.node_neg.iter().copied())
            .chain(
                circuit
                    .ccvs
                    .node_pos
                    .iter()
                    .copied()
                    .zip(circuit.ccvs.node_neg.iter().copied()),
            )
            .chain(
                circuit
                    .behavioral_sources
                    .voltage_sources
                    .iter()
                    .map(|b| (b.node_pos, b.node_neg)),
            );
        for (i, (p, n)) in (0..vs.len())
            .filter(|&i| jumps.is_none_or(|jumps| jumps[i]))
            .map(|i| (vs.node_pos[i], vs.node_neg[i]))
            .chain(controlled)
            .enumerate()
        {
            if i.is_multiple_of(1024) {
                check_abort(abort)?;
            }
            if sets.join(p, n) == Some(false) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Positive R and C and a positive definite inductance matrix with
    /// independent sources form an MNA descriptor whose storage no source
    /// event can force, unless capacitors and voltage sources close a loop
    /// through a source (CV-loop) or inductors and current sources form a
    /// cutset through a source (LI-cutset). A cutset of inductors alone (an
    /// inductor left open at one end, say) is index 2, but its KCL row is
    /// homogeneous: it pins the sum of its currents at zero whatever the
    /// sources do, so like a loop of capacitors alone it carries no forcing.
    /// Shunts can only remove such a cutset, so ignoring them errs toward the
    /// descriptor. A capacitor's Xyce `IC=` branch pins its voltage only at
    /// the operating point; in the descriptor it is the capacitor's lead
    /// current, I = C·dv/dt, so the capacitor is the same storage and the
    /// same branch of the topology.
    fn has_regular_storage(circuit: &crate::CircuitData, require_rates: bool) -> bool {
        use PeriodicDeviceFamily::{
            Capacitor, CoupledInductorPair, CurrentSource, Inductor, InductorCoupling, Resistor,
            ResistorBranch, VoltageSource,
        };
        let positive =
            |values: &[Value]| values.iter().all(|value| *value > 0.0 && value.is_finite());
        let capacitors = &circuit.capacitors;
        let inductors = &circuit.inductors;
        let branches = &circuit.resistor_branches;
        let resistors = &circuit.resistors;
        let voltages = &circuit.voltage_sources;
        let currents = &circuit.current_sources;
        let regular = PeriodicDeviceFamily::ALL.into_iter().all(|family| {
            family.instance_count(circuit) == 0
                || matches!(
                    family,
                    Resistor
                        | ResistorBranch
                        | Capacitor
                        | Inductor
                        | InductorCoupling
                        | CoupledInductorPair
                        | VoltageSource
                        | CurrentSource
                )
        }) && positive(&capacitors.capacitances)
            && positive(&inductors.inductances)
            && positive(&branches.resistances)
            && positive(&resistors.conductances)
            && Self::has_diagonally_dominant_inductance(circuit);
        if !regular {
            return false;
        }
        let pairs = |positive: &[usize], negative: &[usize]| {
            positive
                .iter()
                .copied()
                .zip(negative.iter().copied())
                .collect::<Vec<_>>()
        };
        let capacitors = capacitors
            .stamps
            .iter()
            .map(|stamp| (stamp.pp.row, stamp.nn.row))
            .collect::<Vec<_>>();
        let resistors = resistors
            .stamps
            .iter()
            .map(|stamp| (stamp.pp.row, stamp.nn.row))
            .chain(pairs(&branches.node_pos, &branches.node_neg))
            .collect::<Vec<_>>();
        let voltages = pairs(&voltages.node_pos, &voltages.node_neg);
        let currents = pairs(&currents.node_pos, &currents.node_neg);
        let nodes = circuit.num_nodes().saturating_add(1);
        let mut loops = NodeSets::new(nodes);
        let mut joined = NodeSets::new(nodes);
        // A voltage source whose terminals capacitors and earlier sources
        // already join closes a CV-loop. A current source whose terminals no
        // resistive, capacitive or voltage branch joins lies on a cutset of
        // inductors and current sources, which it forces: an LI-cutset.
        capacitors.iter().all(|&(p, n)| loops.join(p, n).is_some())
            && voltages
                .iter()
                .all(|&(p, n)| loops.join(p, n) == Some(true))
            && resistors
                .iter()
                .chain(&capacitors)
                .chain(&voltages)
                .all(|&(p, n)| joined.join(p, n).is_some())
            && currents
                .iter()
                .all(|&(p, n)| joined.joined(p, n) == Some(true))
            // A cutset of inductors alone cannot force an impulse, but
            // recovering its finite voltage requires differentiated KCL.
            && (!require_rates || inductors.node_pos.iter().zip(&inductors.node_neg)
                .all(|(&p, &n)| joined.joined(p, n) == Some(true)))
    }

    /// Whether the inductance matrix, the self terms with the mutual term of
    /// every coupled pair, is strictly diagonally dominant once each row and
    /// column is scaled by the inverse square root of its self-inductance:
    /// enough for it to be positive definite (Gershgorin). Overlays that do
    /// not match their canonical inductors answer `false`, which leaves them
    /// to the exact descriptor and its diagnostics.
    fn has_diagonally_dominant_inductance(circuit: &crate::CircuitData) -> bool {
        let inductors = &circuit.inductors;
        let pairs = &circuit.coupled_inductor_pairs;
        let authored_pairs = circuit
            .couplings
            .iter()
            .try_fold(0usize, |count, coupling| {
                let windings = coupling.inductor_names.len();
                count.checked_add(windings.checked_mul(windings.checked_sub(1)?)? / 2)
            });
        if authored_pairs != Some(pairs.len()) {
            return false;
        }
        let by_branch = inductors
            .branch_indices
            .iter()
            .enumerate()
            .map(|(index, &branch)| (branch, index))
            .collect::<std::collections::HashMap<_, _>>();
        let mut mutual = vec![(0.0, 0usize); inductors.len()];
        for pair in pairs {
            let device = &pair.device;
            let (Some(&first), Some(&second)) = (
                by_branch.get(&pair.branch1_ordinal),
                by_branch.get(&pair.branch2_ordinal),
            ) else {
                return false;
            };
            if first == second
                || device.l1 != inductors.inductances[first]
                || device.l2 != inductors.inductances[second]
            {
                return false;
            }
            let scaled = device.m.abs() / device.l1.sqrt() / device.l2.sqrt();
            if !scaled.is_finite() {
                return false;
            }
            for index in [first, second] {
                mutual[index].0 += scaled;
                mutual[index].1 += 1;
            }
        }
        // Every scaled term carries a few roundings. The margin covers them,
        // so a perfectly coupled pair (|k| = 1), whose matrix is singular,
        // never passes.
        mutual
            .iter()
            .all(|&(sum, terms)| sum < 1.0 - 4.0 * (terms as Value + 4.0) * Value::EPSILON)
    }

    /// The ordinary line path can opt into physical events only when every
    /// device has the corresponding equations. Other populations retain
    /// their existing transient owner until their event sampler is available.
    pub(in crate::engine::transient) fn supports_scalar_line_events(
        circuit: &crate::CircuitData,
    ) -> bool {
        !circuit.tlines.is_empty() && Self::has_event_equations(circuit)
    }

    /// Ordinary jump observations have no BJT phase-history owner. Retain
    /// the physical sampler's checks for all other equations, including
    /// diode charge and static current.
    pub(in crate::engine::transient) fn supports_finite_observations(
        circuit: &crate::CircuitData,
    ) -> bool {
        circuit.bjts.is_empty()
            && circuit
                .capacitors
                .value_expressions
                .iter()
                .all(Option::is_none)
            && Self::has_event_equations(circuit)
    }

    pub(in crate::engine::transient) fn has_event_equations(circuit: &crate::CircuitData) -> bool {
        PeriodicDeviceFamily::ALL
            .into_iter()
            .all(|family| family.instance_count(circuit) == 0 || Self::admitted_family(family))
            && circuit.tlines.iter().all(|line| {
                line.supports_sided_history_events() && line.ltra_branch_matrix_indices().is_none()
            })
            && (0..circuit.ccvs.len()).all(|index| {
                Self::ccvs_equation(circuit, index).is_some()
                    || Self::ccvs_current_row(circuit, index).is_some()
            })
            && circuit.resistors.thermal.iter().all(Option::is_none)
            && circuit.behavioral_sources.has_smooth_physical_equations()
            && circuit
                .behavioral_sources
                .current_sources
                .iter()
                .all(|source| Self::finite_behavioral_current_controls(circuit, source))
            && circuit
                .capacitors
                .value_expressions
                .iter()
                .all(|expression| {
                    expression
                        .as_ref()
                        .is_none_or(|value| value.physical_time_program().is_some())
                })
            && circuit
                .bjts
                .devices
                .iter()
                .all(|model| model.uses_legacy_gummel_poon())
    }

    pub(in crate::engine::transient) fn new(
        circuit: &'a crate::CircuitData,
        flux_tolerance: Value,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<Self> {
        Self::prepare(
            circuit,
            flux_tolerance,
            options,
            abort,
            Self::supports_linear_events(circuit),
        )
    }

    /// Finite-voltage callers retain the nonlinear charge/flux owner. A
    /// voltage action requires the full transient descriptor instead.
    pub(in crate::engine::transient) fn for_finite_voltages(
        circuit: &'a crate::CircuitData,
        flux_tolerance: Value,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<Self> {
        Self::prepare(circuit, flux_tolerance, options, abort, false)
    }

    /// Preserve the ordinary sparse sampler unless a linear winding network
    /// may require its hidden rate constraints at a measured source jump.
    pub(in crate::engine::transient) fn for_measured_limit(
        circuit: &'a crate::CircuitData,
        flux_tolerance: Value,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<Self> {
        let rates = !circuit.inductors.is_empty()
            && Self::supports_linear_events(circuit)
            && !Self::has_regular_storage(circuit, true);
        Self::prepare(circuit, flux_tolerance, options, abort, rates)
    }

    fn prepare(
        circuit: &'a crate::CircuitData,
        flux_tolerance: Value,
        options: &EventOptions,
        abort: &dyn AbortSignal,
        use_descriptor: bool,
    ) -> Result<Self> {
        check_abort(abort)?;
        options.validate()?;
        let nodes = circuit.num_nodes();
        let size = circuit.matrix_size();
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            size,
            options.limits.max_matrix_unknowns,
        )?;
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            size.saturating_mul(64).saturating_add(
                circuit
                    .bjts
                    .len()
                    .saturating_mul(std::mem::size_of::<Bjt>().div_ceil(8)),
            ),
            options.limits.max_result_values,
        )?;
        if size == 0 || !flux_tolerance.is_finite() || flux_tolerance <= 0.0 {
            return Err(error("invalid event size or flux tolerance"));
        }
        for family in PeriodicDeviceFamily::ALL {
            check_abort(abort)?;
            if family.instance_count(circuit) == 0 {
                continue;
            }
            if !Self::admitted_family(family) {
                return Err(error(format!(
                    "{} require a prepared physical event sampler",
                    family.label()
                )));
            }
        }
        let r = &circuit.resistors;
        let rb = &circuit.resistor_branches;
        let c = &circuit.capacitors;
        let l = &circuit.inductors;
        let vs = &circuit.voltage_sources;
        let is = &circuit.current_sources;
        aligned(
            "resistor",
            r.len(),
            &[r.stamps.len(), r.conductances.len(), r.thermal.len()],
        )?;
        aligned(
            "resistor branch",
            rb.len(),
            &[
                rb.node_pos.len(),
                rb.node_neg.len(),
                rb.branch_indices.len(),
                rb.resistances.len(),
            ],
        )?;
        aligned(
            "capacitor",
            c.len(),
            &[
                c.stamps.len(),
                c.capacitances.len(),
                c.value_expressions.len(),
                c.value_expression_states.len(),
                c.effective_capacitances.len(),
                c.v_prev.len(),
                c.v_prev_prev.len(),
                c.v_prev_prev_prev.len(),
                c.i_prev.len(),
                c.ic_branch_indices.len(),
            ],
        )?;
        aligned(
            "inductor",
            l.len(),
            &[
                l.node_pos.len(),
                l.node_neg.len(),
                l.branch_indices.len(),
                l.inductances.len(),
            ],
        )?;
        aligned(
            "voltage source",
            vs.len(),
            &[
                vs.node_pos.len(),
                vs.node_neg.len(),
                vs.branch_indices.len(),
                vs.dc_values.len(),
                vs.source_specs.len(),
            ],
        )?;
        aligned(
            "current source",
            is.len(),
            &[
                is.node_pos.len(),
                is.node_neg.len(),
                is.dc_values.len(),
                is.source_specs.len(),
            ],
        )?;
        if r.thermal.iter().any(Option::is_some) {
            return Err(error(
                "thermal resistors require their event-state and time-partial owner",
            ));
        }
        for (index, expression) in c.value_expressions.iter().enumerate() {
            check_abort(abort)?;
            if let Some(expression) = expression {
                if expression.physical_time_program().is_none() {
                    return Err(error(format!(
                        "capacitor '{}' requires a smooth prescribed event equation; solution-controlled, switched and stateful capacitance need their event descriptor",
                        c.names[index]
                    )));
                }
                if c.value_expression_states
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_none()
                {
                    return Err(error("missing prescribed capacitor accepted state"));
                }
            }
        }
        if r.conductances
            .iter()
            .chain(&rb.resistances)
            .chain(&c.capacitances)
            .chain(&l.inductances)
            .chain(&vs.dc_values)
            .chain(&is.dc_values)
            .any(|value| !value.is_finite())
        {
            return Err(error("nonfinite prepared circuit coefficient"));
        }
        let mut ports = Vec::new();
        // Constant clamps can make charge identically invariant. Retaining
        // those ports in the free-charge basis would wrongly discard finite
        // algebraic KCL, e.g. a CCCS sensing a clamped BJT's base current and
        // driving a resistor. The full Q rows still conserve startup charge
        // and reject transitions that require an unsupported voltage impulse.
        let fixed = constant_voltage_nodes(circuit, options, abort)?;
        let mut equations = vec![None; size - nodes];
        let mut constant_sources = Vec::new();
        let mut ccvs_current_rows = Vec::new();
        let claim = |equations: &mut [Option<Option<EventBranchEquation>>],
                     ordinal: usize,
                     row: Option<EventBranchEquation>|
         -> Result<()> {
            let slot = ordinal
                .checked_sub(1)
                .and_then(|index| equations.get_mut(index))
                .ok_or_else(|| error("branch outside the prepared circuit"))?;
            if slot.replace(row).is_some() {
                return Err(error("multiple owners for an event branch"));
            }
            Ok(())
        };
        let terminals = |positive: usize, negative: usize| -> Result<()> {
            if positive > nodes || negative > nodes {
                Err(error("terminal outside the prepared circuit"))
            } else {
                Ok(())
            }
        };
        for (index, stamp) in r.stamps.iter().enumerate() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            terminals(stamp.pp.row, stamp.nn.row)?;
        }
        for line in &circuit.tlines {
            check_abort(abort)?;
            if !line.supports_sided_history_events() || line.ltra_branch_matrix_indices().is_some()
            {
                return Err(error(format!(
                    "transmission line '{}' requires a prepared distributed or branch event sampler",
                    line.name
                )));
            }
            terminals(line.node1_pos, line.node1_neg)?;
            terminals(line.node2_pos, line.node2_neg)?;
        }
        for (index, stamp) in c.stamps.iter().enumerate() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            terminals(stamp.pp.row, stamp.nn.row)?;
            if let Some(ordinal) = c.ic_branch_indices[index] {
                let equation = (!use_descriptor).then_some(EventBranchEquation::ChargeCurrent {
                    positive: stamp.pp.row,
                    negative: stamp.nn.row,
                    charge_tolerance: options.charge_tolerance,
                    current_tolerance: options.current_tolerance,
                });
                claim(&mut equations, ordinal, equation)?;
            }
            if c.capacitances[index] != 0.0
                && (c.value_expressions[index].is_some()
                    || fixed[stamp.pp.row] != 0
                    || fixed[stamp.nn.row] != 0)
            {
                ResourceLimitError::ensure(
                    ResourceKind::ResultValues,
                    size.saturating_mul(64)
                        .saturating_add(ports.len().saturating_add(1).saturating_mul(2)),
                    options.limits.max_result_values,
                )?;
                ports.push((stamp.pp.row, stamp.nn.row));
            }
        }
        for diode in &circuit.diodes.devices {
            check_abort(abort)?;
            terminals(diode.node_anode, diode.node_cathode)?;
            if diode.rs != 0.0 {
                return Err(error(format!(
                    "diode '{}' has an unprepared series-resistance node",
                    diode.reported_label()
                )));
            }
            if diode.has_charge_storage()
                && (fixed[diode.node_anode] != 0 || fixed[diode.node_cathode] != 0)
            {
                ResourceLimitError::ensure(
                    ResourceKind::ResultValues,
                    size.saturating_mul(64)
                        .saturating_add(ports.len().saturating_add(1).saturating_mul(2)),
                    options.limits.max_result_values,
                )?;
                ports.push((diode.node_anode, diode.node_cathode));
            }
        }
        for (index, &ordinal) in vs.branch_indices.iter().enumerate() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            terminals(vs.node_pos[index], vs.node_neg[index])?;
            claim(
                &mut equations,
                ordinal,
                Some(EventBranchEquation::Algebraic(options.voltage_tolerance)),
            )?;
        }
        for index in 0..is.len() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            terminals(is.node_pos[index], is.node_neg[index])?;
        }
        for source in &circuit.behavioral_sources.voltage_sources {
            check_abort(abort)?;
            if !source.has_smooth_physical_equation() {
                return Err(behavioral::unsupported(&source.name));
            }
            if source
                .bound_solution_indices()
                .any(|column| column >= nodes)
            {
                return Err(error(format!(
                    "behavioral voltage '{}' has an invalid nodal binding",
                    source.name
                )));
            }
            terminals(source.node_pos, source.node_neg)?;
            claim(
                &mut equations,
                source.branch_ordinal,
                Some(EventBranchEquation::Algebraic(options.voltage_tolerance)),
            )?;
        }
        for source in &circuit.behavioral_sources.current_sources {
            check_abort(abort)?;
            if !source.has_smooth_physical_equation() {
                return Err(behavioral::unsupported(&source.name));
            }
            if !Self::finite_behavioral_current_controls(circuit, source) {
                return Err(error(format!(
                    "behavioral current '{}' requires nodal inputs, a finite nonzero resistor current, or an uncoupled positive-inductance current control",
                    source.name
                )));
            }
            terminals(source.node_pos, source.node_neg)?;
        }
        let controlled_voltage = &circuit.vcvs;
        let controlled_current = &circuit.vccs;
        aligned(
            "VCVS",
            controlled_voltage.len(),
            &[
                controlled_voltage.node_pos.len(),
                controlled_voltage.node_neg.len(),
                controlled_voltage.ctrl_pos.len(),
                controlled_voltage.ctrl_neg.len(),
                controlled_voltage.branch_indices.len(),
                controlled_voltage.gains.len(),
            ],
        )?;
        aligned(
            "VCCS",
            controlled_current.len(),
            &[
                controlled_current.node_pos.len(),
                controlled_current.node_neg.len(),
                controlled_current.ctrl_pos.len(),
                controlled_current.ctrl_neg.len(),
                controlled_current.transconductances.len(),
            ],
        )?;
        for index in 0..controlled_voltage.len() {
            check_abort(abort)?;
            let source = controlled_voltage;
            terminals(source.node_pos[index], source.node_neg[index])?;
            terminals(source.ctrl_pos[index], source.ctrl_neg[index])?;
            if !source.gains[index].is_finite() {
                return Err(error(format!(
                    "VCVS '{}' has nonfinite gain",
                    source.names[index]
                )));
            }
            claim(
                &mut equations,
                source.branch_indices[index],
                Some(EventBranchEquation::Algebraic(options.voltage_tolerance)),
            )?;
            ResourceLimitError::ensure(
                ResourceKind::ResultValues,
                size.saturating_mul(64).saturating_add(
                    constant_sources
                        .len()
                        .saturating_add(1)
                        .saturating_mul(SOURCE_STORAGE_VALUES),
                ),
                options.limits.max_result_values,
            )?;
            constant_sources.push(EventVoltageSource {
                positive: source.node_pos[index],
                negative: source.node_neg[index],
                branch: nodes + source.branch_indices[index] - 1,
                equation: EventVoltageEquation::Affine {
                    value: 0.0,
                    slope: 0.0,
                    control: Some(EventVoltageControl {
                        positive: source.ctrl_pos[index],
                        negative: source.ctrl_neg[index],
                        gain: source.gains[index],
                    }),
                },
            });
        }
        for index in 0..controlled_current.len() {
            check_abort(abort)?;
            let source = controlled_current;
            terminals(source.node_pos[index], source.node_neg[index])?;
            terminals(source.ctrl_pos[index], source.ctrl_neg[index])?;
            if !source.transconductances[index].is_finite() {
                return Err(error(format!(
                    "VCCS '{}' has nonfinite transconductance",
                    source.names[index]
                )));
            }
        }
        let source = &circuit.ccvs;
        aligned(
            "CCVS",
            source.len(),
            &[
                source.node_pos.len(),
                source.node_neg.len(),
                source.branch_indices.len(),
                source.ctrl_branch.len(),
                source.transresistances.len(),
            ],
        )?;
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            size.saturating_mul(64).saturating_add(
                constant_sources
                    .len()
                    .saturating_add(source.len())
                    .saturating_mul(SOURCE_STORAGE_VALUES),
            ),
            options.limits.max_result_values,
        )?;
        for index in 0..source.len() {
            check_abort(abort)?;
            terminals(source.node_pos[index], source.node_neg[index])?;
            if source.ctrl_branch[index] == 0
                || source.ctrl_branch[index] > size - nodes
                || !source.transresistances[index].is_finite()
            {
                return Err(error(format!(
                    "CCVS '{}' has invalid control or gain",
                    source.names[index]
                )));
            }
            claim(
                &mut equations,
                source.branch_indices[index],
                Some(EventBranchEquation::Algebraic(options.voltage_tolerance)),
            )?;
            if !use_descriptor {
                let equation = if let Some(equation) = Self::ccvs_equation(circuit, index) {
                    equation
                } else if let Some(control) = Self::ccvs_current_row(circuit, index) {
                    ResourceLimitError::ensure(
                        ResourceKind::ResultValues,
                        size.saturating_mul(64)
                            .saturating_add(
                                constant_sources
                                    .len()
                                    .saturating_add(source.len() - index)
                                    .saturating_mul(SOURCE_STORAGE_VALUES),
                            )
                            .saturating_add(
                                ccvs_current_rows.len().saturating_add(1).saturating_mul(3),
                            ),
                        options.limits.max_result_values,
                    )?;
                    ccvs_current_rows.try_reserve_exact(1).map_err(|source| {
                        SimulationError::reserve_failed(
                            &ccvs_current_rows,
                            1,
                            "CCVS sensing cutsets",
                            source,
                        )
                    })?;
                    ccvs_current_rows.push(control);
                    EventVoltageEquation::Sampled
                } else {
                    return Err(error(format!(
                        "CCVS '{}' requires a finite nonzero resistive control, a charge-free nodal sensing cutset, or a voltage-impulse descriptor",
                        source.names[index]
                    )));
                };
                constant_sources.push(EventVoltageSource {
                    positive: source.node_pos[index],
                    negative: source.node_neg[index],
                    branch: nodes + source.branch_indices[index] - 1,
                    equation,
                });
            }
        }
        let controlled_current = &circuit.cccs;
        aligned(
            "CCCS",
            controlled_current.len(),
            &[
                controlled_current.node_pos.len(),
                controlled_current.node_neg.len(),
                controlled_current.ctrl_branch.len(),
                controlled_current.gains.len(),
            ],
        )?;
        for index in 0..controlled_current.len() {
            check_abort(abort)?;
            terminals(
                controlled_current.node_pos[index],
                controlled_current.node_neg[index],
            )?;
            if controlled_current.ctrl_branch[index] == 0
                || controlled_current.ctrl_branch[index] > size - nodes
                || !controlled_current.gains[index].is_finite()
            {
                return Err(error(format!(
                    "CCCS '{}' has invalid control or gain",
                    controlled_current.names[index]
                )));
            }
        }
        for (magnetic, count) in [(false, rb.len()), (true, l.len())] {
            for index in 0..count {
                if index % 64 == 0 {
                    check_abort(abort)?;
                }
                let (p, n, ordinal, value) = if magnetic {
                    (
                        l.node_pos[index],
                        l.node_neg[index],
                        l.branch_indices[index],
                        l.inductances[index],
                    )
                } else {
                    (
                        rb.node_pos[index],
                        rb.node_neg[index],
                        rb.branch_indices[index],
                        rb.resistances[index],
                    )
                };
                terminals(p, n)?;
                let row = if magnetic && value != 0.0 {
                    EventBranchEquation::Flux {
                        flux_tolerance,
                        voltage_tolerance: options.voltage_tolerance,
                    }
                } else {
                    EventBranchEquation::Algebraic(options.voltage_tolerance)
                };
                claim(&mut equations, ordinal, Some(row))?;
                if value == 0.0 {
                    constant_sources.push(EventVoltageSource {
                        positive: p,
                        negative: n,
                        branch: nodes + ordinal - 1,
                        equation: EventVoltageEquation::Affine {
                            value: 0.0,
                            slope: 0.0,
                            control: None,
                        },
                    });
                }
            }
        }
        let mut models = Vec::with_capacity(circuit.bjts.len());
        for original in &circuit.bjts.devices {
            check_abort(abort)?;
            if !original.uses_legacy_gummel_poon() {
                return Err(error(format!(
                    "BJT '{}' requires a prepared VBIC/thermal event sampler",
                    original.name
                )));
            }
            original.validate_legacy_excess_phase().map_err(error)?;
            let mut model = original.clone();
            if !model.mna_promoted() {
                let mut missing = false;
                model.assign_mna_internal_nodes(|_| {
                    missing = true;
                    0
                });
                if missing {
                    return Err(error(format!(
                        "BJT '{}' has unprepared internal event nodes",
                        model.name
                    )));
                }
            }
            if model.mna_coupling_nodes().iter().any(|node| *node > nodes) {
                return Err(error(format!(
                    "BJT '{}' references missing event nodes",
                    model.name
                )));
            }
            if model.needs_mna_rbi_branch() {
                let row = model
                    .mna_rbi_branch_matrix_node(nodes)
                    .ok_or_else(|| error(format!("BJT '{}' has no RBI branch", model.name)))?;
                claim(
                    &mut equations,
                    row - nodes,
                    Some(EventBranchEquation::Algebraic(options.voltage_tolerance)),
                )?;
            }
            model.resolve_mna_rbi_branch(nodes);
            ResourceLimitError::ensure(
                ResourceKind::ResultValues,
                size.saturating_mul(64).saturating_add(
                    ports
                        .len()
                        .saturating_add(model.charge_storage_nodes().len())
                        .saturating_mul(2),
                ),
                options.limits.max_result_values,
            )?;
            // GP forward charge can depend on collector bias even when its
            // incidence is only base/emitter. Prove every constitutive node
            // fixed, including promoted internal nodes, before reducing it.
            if model
                .mna_coupling_nodes()
                .iter()
                .any(|&node| fixed[node] != 0)
            {
                ports.extend(model.charge_storage_nodes().into_iter().flatten());
            }
            models.push(model);
        }
        drop(fixed);
        coupling::validate(circuit, options, abort)?;
        let equations = equations
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| error("MNA branch has no physical event owner"))?;
        let mut prepared = Self {
            circuit,
            linear: None,
            forward_charge_limits: vec![false; models.len()],
            models,
            ports,
            equations,
            constant_sources,
            ccvs_current_rows,
            current_structure: None,
            flux_structure: None,
            incoming_source_clocks: Vec::new(),
        };
        if use_descriptor {
            prepared.linear = Some(linear::LinearDescriptor::prepare(
                &mut prepared,
                options,
                abort,
            )?);
            return Ok(prepared);
        }
        if !circuit.cccs.is_empty() {
            // Coefficients and charge incidence are constant for this prepared
            // owner. Compile once; time-dependent voltage values/rates remain
            // in each event's ordinary source descriptors.
            let topology = prepared.topology(0.0, SourceTimeSide::RightLimit, options, abort)?;
            ResourceLimitError::ensure(
                ResourceKind::ResultValues,
                size.saturating_mul(64)
                    .saturating_add(circuit.cccs.len().saturating_mul(8)),
                options.limits.max_result_values,
            )?;
            let mut controls = Vec::with_capacity(circuit.cccs.len());
            for index in 0..circuit.cccs.len() {
                check_abort(abort)?;
                let branch = nodes + circuit.cccs.ctrl_branch[index] - 1;
                if topology.source_columns[branch] {
                    controls.push(EventCurrentControl {
                        positive: circuit.cccs.node_pos[index],
                        negative: circuit.cccs.node_neg[index],
                        branch,
                        gain: circuit.cccs.gains[index],
                    });
                }
            }
            let retained = prepared
                .models
                .len()
                .saturating_mul(std::mem::size_of::<Bjt>().div_ceil(8))
                .saturating_add(
                    prepared
                        .constant_sources
                        .len()
                        .saturating_mul(SOURCE_STORAGE_VALUES),
                )
                .saturating_add(prepared.ports.len().saturating_mul(2))
                .saturating_add(circuit.cccs.len().saturating_mul(8))
                .saturating_add(prepared.retained_structure_values());
            prepared.current_structure = Some(compiled_current_structure(
                nodes,
                size,
                &prepared.ports,
                &topology.sources,
                &controls,
                options,
                retained,
                abort,
            )?);
        }
        let retained = prepared
            .models
            .len()
            .saturating_mul(std::mem::size_of::<Bjt>().div_ceil(8))
            .saturating_add(
                prepared
                    .constant_sources
                    .len()
                    .saturating_mul(SOURCE_STORAGE_VALUES),
            )
            .saturating_add(prepared.ports.len().saturating_mul(2))
            .saturating_add(prepared.retained_structure_values());
        prepared.flux_structure = with_retained_values(options, retained, |bounded| {
            coupling::flux_constraints(circuit, bounded, abort)
        })?;
        Ok(prepared)
    }
}
