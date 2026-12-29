//! Choose a current unknown before a large link conductance can obscure a
//! much weaker incident conductance in either the DC or AC nodal equations.

mod physical;

use super::{CircuitData, ResistorValues, xyce_load::XyceDeviceRef};
use crate::abort_signal::AbortSignal;
use crate::netlist::SourceSpec;
use crate::resource::{ResourceKind, ResourceLimitError};
use crate::{NodeId, SimulationError, Value};

// A diagonal g + h must still represent h after eliminating the -g mutual
// stamp. Even compensated accumulation leaves the factorization using a
// rounded diagonal. Bound its ulp relative to the *other* element, allowing
// one part per million for this subtraction. This is invariant under a change
// of resistance scale and does not rely on a rounded-matrix residual.
const RELATIVE_CURRENT_ERROR: Value = 1e-6;

// Contacts of a passive component between held terminals.
const GENERATED: u16 = 1;
const CURRENT_LOAD: u16 = 2;
const OTHER_RETURN: u16 = 4;
const SEEN_LOAD: u16 = 8;
const FREE_LOAD: u16 = 16;
const HELD: u16 = 32;
const LOAD_PATH: u16 = 64;
const PASSIVE_LOAD: u16 = 128;
const SEEN_SOURCE: u16 = 256;
const ONE_LINK: u16 = 512;
const MORE_LINKS: u16 = 1024;
const BIASED_WINDING: u16 = 2048;

fn count_link(contacts: &mut [u16], p: NodeId, n: NodeId) {
    if !contacts.is_empty() && p != n {
        for node in [p, n] {
            contacts[node] |= if contacts[node] & ONE_LINK == 0 {
                ONE_LINK
            } else {
                MORE_LINKS
            };
        }
    }
}

fn at_risk(strong: Value, weak: Value) -> bool {
    strong * (Value::EPSILON / RELATIVE_CURRENT_ERROR) > weak
}

// Scan dense source or resistor columns without building per-node state
// unless their dynamic range could affect the requested precision.
fn scan_magnitudes(
    values: &[Value],
    abort: &dyn AbortSignal,
    mut visit: impl FnMut(Value),
) -> Result<(), SimulationError> {
    for chunk in values.chunks(4096) {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        for &value in chunk {
            if value != 0.0 && value.is_finite() {
                visit(value.abs());
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct VoltageBounds {
    levels: Vec<Value>,
    offsets: Vec<(NodeId, Value)>,
    weak_plates: Vec<(NodeId, Value)>,
}

/// Drives that share one resistor layout. Sensitivity keys are the
/// flattened element names copied into the circuit at construction.
#[derive(Clone, Copy)]
pub(crate) enum DcSourceSweep<'a> {
    Single(&'a str, &'a [Value]),
    Bias(&'a std::collections::HashMap<&'a str, [Value; 3]>),
}

impl<'a> DcSourceSweep<'a> {
    fn points(self, source: &str) -> Option<&'a [Value]> {
        match self {
            Self::Single(name, points) => name.eq_ignore_ascii_case(source).then_some(points),
            Self::Bias(levels) => levels.get(source).map(|values| values.as_slice()),
        }
    }
}

#[derive(Clone, Copy)]
enum Excitation<'a> {
    Dc {
        sweep: Option<DcSourceSweep<'a>>,
        initial: &'a [(NodeId, NodeId, Value)],
        current_abstol: Value,
    },
    Ac {
        current_abstol: Value,
    },
}

// Index the G sources first and the behavioral current sources second.
#[derive(Clone, Copy)]
pub(crate) struct LocalConductance {
    index: usize,
    p: NodeId,
    n: NodeId,
    g: Value,
}

// Append switch edges after the ordinary resistor indices in the
// preflight graph. Their device order is voltage then current controls.
#[derive(Clone, Copy)]
struct SwitchLink {
    p: NodeId,
    n: NodeId,
    strong: Value,
    weak: Value,
}

impl SwitchLink {
    fn new(p: NodeId, n: NodeId, on: Value, off: Value) -> Self {
        Self {
            p,
            n,
            strong: on.min(off).recip(),
            weak: on.max(off).recip(),
        }
    }
}

// At a zero crossing the allowable current error is absolute. The risk
// test compares against a one-ppm fraction of the supplied scale.
fn load_scale(amps: Value, current_abstol: Value) -> Value {
    if amps == 0.0 {
        current_abstol / RELATIVE_CURRENT_ERROR
    } else {
        amps.abs()
    }
}

// Read only levels already in the circuit. Do not open a PWL file or
// evaluate a noise generator. A random train already expanded by the
// transient builder is an ordinary in-memory PWL here.
fn waveform_levels(
    mut spec: &SourceSpec,
    abort: &dyn AbortSignal,
    mut visit: impl FnMut(Value),
) -> Result<bool, SimulationError> {
    use SourceSpec::{
        AcTransient, DcAcTransient, DcTransient, Distortion, Exp, Pat, Pulse, Pwl, RfPort, Sffm,
        Sin,
    };
    let mut last = 0.0_f64;
    let mut level = |value: Value| {
        if value.is_finite() {
            if (last < 0. && value > 0.) || (last > 0. && value < 0.) {
                visit(0.);
            }
            visit(value);
            last = value;
        }
    };
    let (first, second) = loop {
        match spec {
            Distortion { inner, .. }
            | RfPort { inner, .. }
            | DcTransient {
                transient: inner, ..
            }
            | AcTransient {
                transient: inner, ..
            }
            | DcAcTransient {
                transient: inner, ..
            } => spec = inner,
            Pulse { v1, v2, .. } | Exp { v1, v2, .. } => break (*v1, *v2),
            Pat { vlo, vhi, .. } => break (*vlo, *vhi),
            Sin {
                offset, amplitude, ..
            }
            | Sffm {
                offset, amplitude, ..
            } => {
                break (offset - amplitude, offset + amplitude);
            }
            Pwl { points, .. } => {
                for chunk in points.chunks(4096) {
                    if abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    for &(_, value) in chunk {
                        level(value);
                    }
                }
                return Ok(true);
            }
            _ => return Ok(spec.is_constant_in_transient()),
        }
    };
    level(first);
    level(second);
    Ok(!matches!(spec, Sin { damping, .. } if *damping < 0.))
}

pub(super) fn root(parents: &mut [usize], mut node: usize) -> usize {
    while parents[node] != node {
        parents[node] = parents[parents[node]];
        node = parents[node];
    }
    node
}

impl CircuitData {
    // Thermal states and compact-device internals have their own update
    // and reporting contracts. Both resistance values must survive inversion.
    fn can_promote_link(&self, i: usize) -> bool {
        let r = &self.resistors;
        r.thermal[i].is_none()
            && r.device_owners[i].is_none()
            && [r.conductances[i], r.small_signal_conductances[i]]
                .iter()
                .all(|x| x.is_finite() && x.recip().is_finite())
    }

    // An ordinary G and a static, offset-free B sensing their own
    // terminals stamp the same mutual entries, including reversed sense.
    // Classify once before checking the two excitation scales.
    fn local_conductances(
        &self,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<LocalConductance>, SimulationError> {
        let mut local = Vec::new();
        // A lead meter may separate the physical terminal from the
        // external node that the expression still reads.
        let external = |n| self.terminal_probe_nodes.get(&n).copied().unwrap_or(n);
        let mut record = |index, p, n, sense, gm: Value| {
            let (p, n) = (external(p), external(n));
            if p == n || !gm.is_finite() || !gm.recip().is_finite() {
                return;
            }
            let g = if sense == (p, n) {
                gm
            } else if sense == (n, p) {
                -gm
            } else {
                return;
            };
            local.push(LocalConductance { index, p, n, g });
        };
        let sources = &self.vccs;
        for i in 0..sources.len() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            record(
                i,
                sources.node_pos[i],
                sources.node_neg[i],
                (sources.ctrl_pos[i], sources.ctrl_neg[i]),
                sources.transconductances[i],
            );
        }
        let node = |name: &str| {
            if Self::is_ground_name(name) {
                Some(0)
            } else {
                self.get_node_by_name(name)
            }
        };
        for (i, b) in self.behavioral_sources.current_sources.iter().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Some((a, z, gain)) = b.static_differential_conductance()
                && let (Some(a), Some(z)) = (node(a), node(z))
            {
                record(sources.len() + i, b.node_pos, b.node_neg, (a, z), gain);
            }
        }
        Ok(local)
    }

    /// A finite branch current can span an unrepresentable voltage
    /// difference. Retry just that exceptional case as one exact ratio.
    pub(crate) fn uic_link_current(
        name: &str,
        positive: Value,
        negative: Value,
        gain: Value,
        resistance: Value,
    ) -> Result<Value, SimulationError> {
        let current = (positive - negative) * gain / resistance;
        if current.is_finite() {
            return Ok(current);
        }
        rspice_veriloga_runtime::arithmetic::sum_products_ratio(
            [(positive, gain), (negative, -gain)].into_iter(),
            [(resistance, 1.)].into_iter(),
        )
        .map_err(|error| {
            SimulationError::Circuit(format!(
                "non-finite UIC current through '{name}': {error:?}"
            ))
        })
    }

    /// A control reading a branchless source inserts a zero-volt meter.
    /// UIC skips the equations that copy the external voltage onto the
    /// private pin and put the same current through both branches.
    pub(crate) fn seed_uic_link_meters(
        &self,
        solution: &mut [Value],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if self.terminal_probe_nodes.is_empty() {
            return Ok(());
        }
        let (voltages, branches) = solution.split_at_mut(self.num_nodes());
        let mut seed =
            |name: &str, private: NodeId, n: NodeId, g: Value, physical: Option<NodeId>| {
                let Some(&p) = self.terminal_probe_nodes.get(&private) else {
                    return Ok(());
                };
                let Some(lead) = self.get_branch_by_name(name) else {
                    return Ok(());
                };
                if lead == 0 || private == 0 || physical == Some(lead) {
                    return Ok(());
                }
                let v = |node: NodeId| if node == 0 { 0. } else { voltages[node - 1] };
                let positive = v(p);
                let current = Self::uic_link_current(name, positive, v(n), g, 1.)?;
                voltages[private - 1] = positive;
                branches[lead - 1] = current;
                if let Some(ordinal) = physical
                    && ordinal != 0
                {
                    branches[ordinal - 1] = current;
                }
                Ok::<_, SimulationError>(())
            };
        let r = &self.resistor_branches;
        for i in r.conditioned_vccs.clone() {
            seed(
                &r.names[i],
                r.node_pos[i],
                r.node_neg[i],
                r.resistances[i].recip(),
                Some(r.branch_indices[i]),
            )?;
        }
        for (index, name) in self.resistors.names.iter().enumerate() {
            let stamp = &self.resistors.stamps[index];
            seed(
                name,
                stamp.pp.row,
                stamp.nn.row,
                self.resistors.output_conductance(index),
                None,
            )?;
        }
        // Only static, offset-free laws can be evaluated without advancing
        // an expression or solving a control loop.
        let g = &self.vccs;
        for link in self.local_conductances(abort)? {
            let i = link.index;
            let (name, private) = if i < g.len() {
                (&g.names[i], g.node_pos[i])
            } else {
                let b = &self.behavioral_sources.current_sources[i - g.len()];
                (&b.name, b.node_pos)
            };
            seed(name, private, link.n, link.g, None)?;
        }
        Ok(())
    }

    /// Voltage sources tie their terminals into supernodes. Those held
    /// to ground have representative zero and stop weak-load propagation.
    fn voltage_groups(&self, contacts: &mut [u16], bounds: &mut VoltageBounds) -> Vec<usize> {
        let levels = &mut bounds.levels;
        let size = self.num_nodes() + 1;
        let mut parents: Vec<usize> = (0..size).collect();
        let mut join = |p: NodeId, n: NodeId| {
            if p < size && n < size {
                let (p, n) = (root(&mut parents, p), root(&mut parents, n));
                // Carry a generated voltage through a series meter before
                // joining grounded supernodes, which can have unrelated drives.
                if !contacts.is_empty() {
                    if p == 0 || n == 0 {
                        contacts[p.max(n)] |= HELD;
                        return;
                    }
                    if !levels.is_empty() {
                        levels[p.min(n)] = levels[p].max(levels[n]);
                    }
                    let flags = contacts[p.max(n)];
                    contacts[p.min(n)] |= flags & (GENERATED | HELD);
                }
                // The smaller root wins, so ground roots its own set.
                parents[p.max(n)] = p.min(n);
            }
        };
        let sources = &self.voltage_sources;
        for (&p, &n) in sources.node_pos.iter().zip(&sources.node_neg) {
            join(p, n);
        }
        for (&p, &n) in self.vcvs.node_pos.iter().zip(&self.vcvs.node_neg) {
            join(p, n);
        }
        for (&p, &n) in self.ccvs.node_pos.iter().zip(&self.ccvs.node_neg) {
            join(p, n);
        }
        for source in &self.behavioral_sources.voltage_sources {
            join(source.node_pos, source.node_neg);
        }
        if !contacts.is_empty() {
            // Add each series source once, while a held supernode still
            // has its own representative. Free groups are handled below.
            for &(node, drop) in &bounds.offsets {
                let id = root(&mut parents, node);
                if contacts[id] & HELD != 0 {
                    levels[id] += drop;
                }
            }
            // Every parent precedes its children. Collapse it last.
            for node in (1..size).rev() {
                let representative = root(&mut parents, node);
                if !levels.is_empty() {
                    levels[node] = levels[representative];
                }
                let flags = contacts[representative];
                contacts[node] |= flags & GENERATED;
                if flags & HELD != 0 {
                    parents[node] = 0;
                }
            }
        }
        parents
    }

    /// Keep a large mutual susceptance from swallowing a weak imaginary
    /// load. Compare in farads: a winding contributes 1/(ω²L), smallest
    /// at the highest frequency of the sweep. Most circuits need no graph.
    pub(crate) fn ac_capacitor_links(
        &self,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(usize, Value)>, SimulationError> {
        let caps = &self.capacitors;
        let mut links = Vec::new();
        if caps.is_empty() {
            return Ok(links);
        }
        let mut max = 0.0_f64;
        let mut min = Value::INFINITY;
        scan_magnitudes(&caps.effective_capacitances, abort, |c| {
            max = max.max(c);
            min = min.min(c);
        })?;
        let mut peak = 0.0_f64;
        if !self.inductors.is_empty() {
            scan_magnitudes(frequencies, abort, |f| peak = peak.max(f))?;
        }
        let omega = std::f64::consts::TAU * peak;
        let equivalent = |l: Value| l.abs().recip() / omega / omega;
        scan_magnitudes(&self.inductors.inductances, abort, |l| {
            min = min.min(equivalent(l))
        })?;
        if !at_risk(max, min) {
            return Ok(links);
        }

        let mut group = self.voltage_groups(&mut [], &mut VoltageBounds::default());
        let mut weakest = vec![Value::INFINITY; group.len()];
        let mut connect = |p: usize, n: usize, load: Value| {
            if p == n {
                return;
            }
            weakest[p] = weakest[p].min(load);
            weakest[n] = weakest[n].min(load);
            let a = root(&mut group, p);
            let b = root(&mut group, n);
            if a != 0 && b != 0 {
                group[a.max(b)] = a.min(b);
            }
        };
        for (i, stamp) in caps.stamps.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let c = caps.effective_capacitances[i].abs();
            if c > 0. && c.is_finite() {
                connect(stamp.pp.row, stamp.nn.row, c);
            }
        }
        let l = &self.inductors;
        for (i, &value) in l.inductances.iter().enumerate() {
            connect(l.node_pos[i], l.node_neg[i], equivalent(value));
        }
        // A series resistance can still pass a tiny reactive load.
        for stamp in &self.resistors.stamps {
            connect(stamp.pp.row, stamp.nn.row, Value::INFINITY);
        }
        let r = &self.resistor_branches;
        for (&p, &n) in r.node_pos.iter().zip(&r.node_neg) {
            connect(p, n, Value::INFINITY);
        }
        for node in 1..group.len() {
            let owner = root(&mut group, node);
            group[node] = owner;
            weakest[owner] = weakest[owner].min(weakest[node]);
        }
        weakest[0] = Value::INFINITY;
        for (i, stamp) in caps.stamps.iter().enumerate() {
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            let strong = caps.effective_capacitances[i].abs();
            let weak = weakest[group[p].max(group[n])];
            if p != 0
                && n != 0
                && p != n
                && caps.value_expression(i).is_none()
                && strong.is_finite()
                && at_risk(strong, weak)
            {
                links.push((i, (weak / strong).max(Value::MIN_POSITIVE)));
            }
        }
        Ok(links)
    }

    fn has_generated_drive(&self) -> bool {
        !self.vcvs.is_empty()
            || !self.ccvs.is_empty()
            || !self.behavioral_sources.voltage_sources.is_empty()
    }

    // Independent drives bound a passive island only through the terminals
    // that actually feed it. Save those bounds when a zero current could
    // lose ABSTOL. Also retain them for E sources with directly held inputs.
    fn dc_drive_levels(
        &self,
        current_abstol: Value,
        sweep: Option<DcSourceSweep<'_>>,
        initial: &[(NodeId, NodeId, Value)],
        max: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(Value, VoltageBounds), SimulationError> {
        let v = &self.voltage_sources;
        let e = &self.vcvs;
        let mut peak = 0.0_f64;
        let mut levels = Vec::new();
        let mut offsets = Vec::new();
        let mut total_offset = 0.0;
        let mut largest = 0.0_f64;
        let mut held = rustc_hash::FxHashMap::default();
        let pair = |a: NodeId, b: NodeId| (a.min(b), a.max(b));
        // A small held level can still matter beneath a series source.
        if self.has_generated_drive()
            || v.node_pos
                .iter()
                .zip(&v.node_neg)
                .any(|(&p, &n)| p != 0 && n != 0)
        {
            levels.resize(self.num_nodes() + 1, 0.0_f64);
        }
        let mut record = |p: NodeId, n: NodeId, level: Value| {
            largest = largest.max(level);
            if !levels.is_empty() || at_risk(max, load_scale(0., current_abstol) / level) {
                levels.resize(self.num_nodes() + 1, 0.);
                levels[p] = levels[p].max(level);
                levels[n] = levels[n].max(level);
            }
        };
        for (i, &voltage) in v.dc_values.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let mut level = voltage.abs();
            let mut bound = true;
            if let Some(points) = sweep.and_then(|s| s.points(&v.names[i])) {
                scan_magnitudes(points, abort, |v| level = level.max(v))?;
            } else if !matches!(sweep, Some(DcSourceSweep::Single(..)))
                && let Some(spec) = &v.source_specs[i]
            {
                bound = waveform_levels(spec, abort, |v| level = level.max(v.abs()))?;
            }
            let (p, n) = (v.node_pos[i], v.node_neg[i]);
            if !e.is_empty() {
                held.insert(pair(p, n), if bound { level } else { Value::INFINITY });
            }
            if bound && p != 0 && n != 0 && level != 0. {
                total_offset += level;
                offsets.push((p, level));
            } else {
                peak = peak.max(level);
                record(p, n, if bound { level } else { Value::INFINITY });
            }
        }
        // Stored charge can supply a large common mode with no independent
        // source at all. Neither a capacitor IC nor a .IC card is a permanent
        // voltage constraint, so these levels do not join supernodes.
        for &(p, n, value) in initial {
            record(p, n, value.abs());
        }
        for (i, &ic) in self.capacitors.ic.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Some(value) = ic {
                let stamp = self.capacitors.stamps[i];
                record(stamp.pp.row, stamp.nn.row, value.abs());
            }
        }
        // The global sum can rule out cancellation without a graph.
        // Otherwise each component adds only its own voltage offsets.
        peak += total_offset;
        if !self.has_generated_drive()
            && !at_risk(
                max,
                load_scale(0., current_abstol) / (largest + total_offset),
            )
        {
            return Ok((peak, VoltageBounds::default()));
        }
        if self.has_generated_drive() {
            held.insert((0, 0), 0.);
            let sense = |node| held.get(&(0, node)).copied().unwrap_or(Value::INFINITY);
            for (i, &gain) in e.gains.iter().enumerate() {
                let (p, n) = (e.node_pos[i], e.node_neg[i]);
                let (a, b) = (e.ctrl_pos[i], e.ctrl_neg[i]);
                let level = if gain == 0. || a == b {
                    0.
                } else {
                    // A floating input source fixes its differential
                    // voltage even when neither terminal is held to ground.
                    gain.abs()
                        * held
                            .get(&pair(a, b))
                            .copied()
                            .unwrap_or_else(|| sense(a) + sense(b))
                };
                if p != 0 && n != 0 && level != 0. {
                    offsets.push((p, level));
                } else {
                    levels[p] = levels[p].max(level);
                    levels[n] = levels[n].max(level);
                }
            }
            for &node in self.ccvs.node_pos.iter().chain(&self.ccvs.node_neg) {
                levels[node] = Value::INFINITY;
            }
            for source in &self.behavioral_sources.voltage_sources {
                levels[source.node_pos] = Value::INFINITY;
                levels[source.node_neg] = Value::INFINITY;
            }
        }
        if !levels.is_empty() {
            levels[0] = 0.;
        }
        Ok((
            peak,
            VoltageBounds {
                levels,
                offsets,
                weak_plates: Vec::new(),
            },
        ))
    }

    // In a current-fed group a controlled voltage can move every node
    // together without changing a load. A current entering another node can
    // do the same through a return resistance. Neither common mode is
    // bounded by the independent voltages. Do not sample a behavioral
    // program or guess its gain before a transient freezes the layout.
    fn generated_load_contacts(
        &self,
        excitation: Excitation<'_>,
        tracks_voltage: bool,
        switches: &[SwitchLink],
        local: &[LocalConductance],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<u16>, SimulationError> {
        let currents = self.current_sources.node_pos.len()
            + self.cccs.node_pos.len()
            + self.vccs.len()
            + self.behavioral_sources.current_sources.len()
            - local.len();
        if !matches!(excitation, Excitation::Dc { .. })
            || (!tracks_voltage
                && currents == 0
                && !self.inductors.has_explicit_initial_conditions())
            || (switches.is_empty()
                && local.is_empty()
                && !self
                    .resistors
                    .stamps
                    .iter()
                    .any(|s| s.pp.row != 0 && s.nn.row != 0 && s.pp.row != s.nn.row))
        {
            return Ok(Vec::new());
        }
        let mut contacts = vec![0; self.num_nodes() + 1];
        for (kind, positives, negatives) in [
            (GENERATED, &self.vcvs.node_pos, &self.vcvs.node_neg),
            (GENERATED, &self.ccvs.node_pos, &self.ccvs.node_neg),
            (CURRENT_LOAD, &self.cccs.node_pos, &self.cccs.node_neg),
        ] {
            for (i, (&p, &n)) in positives.iter().zip(negatives).enumerate() {
                if i.is_multiple_of(4096) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if p != n {
                    contacts[p] |= kind;
                    contacts[n] |= kind;
                }
            }
        }
        let loads = &self.current_sources;
        for (i, &value) in loads.dc_values.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (loads.node_pos[i], loads.node_neg[i]);
            if p != n
                && (value != 0.
                    || loads.source_specs[i]
                        .as_ref()
                        .is_some_and(|s| !s.is_constant_in_transient())
                    || matches!(excitation, Excitation::Dc { sweep: Some(sweep), .. } if sweep.points(&loads.names[i]).is_some()))
            {
                contacts[p] |= CURRENT_LOAD;
                contacts[n] |= CURRENT_LOAD;
            }
        }
        // Before a winding builds up current, its series link can have
        // an arbitrarily small drop even at full drive. A nonzero initial
        // current also supplies the network before the first step.
        let coils = &self.inductors;
        let mut biased = false;
        for (i, &ic) in coils.ic.iter().enumerate() {
            let (p, n) = (coils.node_pos[i], coils.node_neg[i]);
            if p != n {
                let kind = if ic.is_some_and(|v| v != 0.) {
                    biased = true;
                    CURRENT_LOAD | BIASED_WINDING
                } else {
                    PASSIVE_LOAD
                };
                contacts[p] |= kind;
                contacts[n] |= kind;
            }
        }
        // A zero-volt meter anywhere in a series path is another link.
        // Otherwise either of its pins can look like a dangling load
        // supplied by the winding's bias.
        if biased {
            let v = &self.voltage_sources;
            for (i, &dc) in v.dc_values.iter().enumerate() {
                if i.is_multiple_of(4096) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let (p, n) = (v.node_pos[i], v.node_neg[i]);
                if p != 0
                    && n != 0
                    && dc == 0.
                    && v.source_specs[i]
                        .as_ref()
                        .is_none_or(SourceSpec::is_constant_in_transient)
                    && !matches!(excitation, Excitation::Dc { sweep: Some(sweep), .. } if sweep.points(&v.names[i]).is_some())
                {
                    count_link(&mut contacts, p, n);
                }
            }
        }
        for source in &self.behavioral_sources.voltage_sources {
            contacts[source.node_pos] |= GENERATED;
            contacts[source.node_neg] |= GENERATED;
        }
        // Locally controlled conductances are passive paths, not
        // independent current injections.
        let g = &self.vccs;
        let mut local = local.iter().peekable();
        for (i, (p, n)) in g
            .node_pos
            .iter()
            .copied()
            .zip(g.node_neg.iter().copied())
            .chain(
                self.behavioral_sources
                    .current_sources
                    .iter()
                    .map(|s| (s.node_pos, s.node_neg)),
            )
            .enumerate()
        {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if local.next_if(|link| link.index == i).is_none() && p != n {
                contacts[p] |= CURRENT_LOAD;
                contacts[n] |= CURRENT_LOAD;
            }
        }
        // A junction or capacitor can draw a small current, but two
        // such loads alone do not establish a generated drive.
        for d in &self.diodes.devices {
            contacts[d.node_anode] |= PASSIVE_LOAD;
            contacts[d.node_cathode] |= PASSIVE_LOAD;
        }
        for c in &self.capacitors.stamps {
            contacts[c.pp.row] |= PASSIVE_LOAD;
            contacts[c.nn.row] |= PASSIVE_LOAD;
        }
        contacts[0] = OTHER_RETURN;
        Ok(contacts)
    }

    // A loaded path can share a divider tap with another, well-driven
    // network. Stop at the tap, so a small current on one side does not
    // give every resistor on the other side a branch equation.
    fn mark_load_paths(
        &self,
        contacts: &mut [u16],
        switches: &[SwitchLink],
        local: &[LocalConductance],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let mut path = self.voltage_groups(&mut [], &mut VoltageBounds::default());
        for (node, &flags) in contacts.iter().enumerate() {
            if flags & OTHER_RETURN != 0 {
                let owner = root(&mut path, node);
                path[owner] = 0;
            }
        }
        let mut taps = Vec::new();
        let mut join = |p, n| {
            let a = root(&mut path, p);
            let b = root(&mut path, n);
            if a != 0 && b != 0 {
                path[a.max(b)] = a.min(b);
            } else if a != b {
                let (tap, node) = if a == 0 { (p, b) } else { (n, a) };
                if contacts[tap] & (OTHER_RETURN | CURRENT_LOAD) == (OTHER_RETURN | CURRENT_LOAD) {
                    taps.push((node, tap));
                }
            }
        };
        for (i, r) in self.resistors.stamps.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            join(r.pp.row, r.nn.row);
        }
        for (p, n) in [
            (
                &self.resistor_branches.node_pos,
                &self.resistor_branches.node_neg,
            ),
            (&self.inductors.node_pos, &self.inductors.node_neg),
        ] {
            for (&p, &n) in p.iter().zip(n) {
                join(p, n);
            }
        }
        for sw in switches {
            join(sw.p, sw.n);
        }
        for link in local {
            join(link.p, link.n);
        }
        // A bridge can span several links. Its interior touches two
        // distinct loaded taps, unlike an unrelated divider or side arm.
        let mut first = rustc_hash::FxHashMap::default();
        for (node, tap) in taps {
            let owner = root(&mut path, node);
            if *first.entry(owner).or_insert(tap) != tap {
                contacts[owner] |= LOAD_PATH;
            }
        }
        for node in 1..path.len() {
            let owner = root(&mut path, node);
            path[node] = owner;
            if owner != 0 && contacts[node] & (CURRENT_LOAD | PASSIVE_LOAD) != 0 {
                contacts[owner] |= LOAD_PATH;
            }
        }
        for node in 1..path.len() {
            let flag = contacts[path[node]] & LOAD_PATH;
            contacts[node] |= flag;
        }
        Ok(())
    }

    fn has_controlled_loads(&self) -> bool {
        !self.vccs.names.is_empty()
            || !self.cccs.names.is_empty()
            || !self.behavioral_sources.current_sources.is_empty()
    }

    // Evaluating g * (Vp - Vn) loses about g * ulp(V) at common
    // mode V, even without a weak diagonal stamp. Compare |I| / |V|
    // with conductance using this analysis's independent drives.
    // Only the load's own terminals seed a walk.
    fn weak_current_loads(
        &self,
        excitation: Excitation<'_>,
        local: &[LocalConductance],
        max: Value,
        min: &mut Value,
        weakest: &mut Vec<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<VoltageBounds, SimulationError> {
        let loads = &self.current_sources;
        let controlled = self.has_controlled_loads();
        let (mut voltage, levels, currents) = match excitation {
            Excitation::Dc {
                current_abstol,
                sweep,
                initial,
            } => {
                let (peak, levels) =
                    self.dc_drive_levels(current_abstol, sweep, initial, max, abort)?;
                (peak, levels, &loads.dc_values)
            }
            Excitation::Ac { .. } => {
                if !controlled && loads.is_empty() && self.capacitors.is_empty() {
                    return Ok(VoltageBounds::default());
                }
                let mut peak = 0.0_f64;
                scan_magnitudes(&self.voltage_sources.ac_magnitudes, abort, |v| {
                    peak = peak.max(v)
                })?;
                (peak, VoltageBounds::default(), &loads.ac_magnitudes)
            }
        };
        if let Excitation::Dc {
            sweep: Some(DcSourceSweep::Single(name, points)),
            ..
        } = excitation
            && loads.index_by_name(name).is_none()
        {
            scan_magnitudes(points, abort, |v| voltage = voltage.max(v))?;
        }
        if controlled {
            // A G source can put its transconductance directly on a weak
            // diagonal. An arbitrary current law may approach zero, so
            // also budget the roundoff of the common-mode voltage against
            // ABSTOL, as for an independent sweep through zero. Do not
            // evaluate behavioral programs speculatively during planning.
            let floor = match excitation {
                Excitation::Dc { current_abstol, .. } => {
                    load_scale(0., current_abstol) / voltage.max(1.)
                }
                Excitation::Ac { .. } => Value::INFINITY,
            };
            let mut record = |p: usize, n: usize, weak: Value| {
                if p != n && at_risk(max, weak) {
                    weakest.resize(self.num_nodes() + 1, Value::INFINITY);
                    *min = min.min(weak);
                    weakest[p] = weakest[p].min(weak);
                    weakest[n] = weakest[n].min(weak);
                }
            };
            let g = &self.vccs;
            let mut local = local.iter().peekable();
            for (i, &gm) in g.transconductances.iter().enumerate() {
                if local.next_if(|link| link.index == i).is_none() && gm != 0. && gm.is_finite() {
                    record(g.node_pos[i], g.node_neg[i], gm.abs().min(floor));
                }
            }
            for (i, source) in self.behavioral_sources.current_sources.iter().enumerate() {
                if local.next_if(|link| link.index == g.len() + i).is_none() {
                    record(source.node_pos, source.node_neg, floor);
                }
            }
            for (&p, &n) in self.cccs.node_pos.iter().zip(&self.cccs.node_neg) {
                record(p, n, floor);
            }
        }
        if voltage == 0.0 {
            return Ok(levels);
        }
        // At low frequency a capacitor can be the only AC load, however
        // small its current. Protect the real component against cancellation
        // at the AC drive level independently of the source's DC bias.
        if let Excitation::Ac { current_abstol } = excitation
            && !self.capacitors.is_empty()
            && at_risk(max, load_scale(0., current_abstol) / voltage)
        {
            let weak = load_scale(0., current_abstol) / voltage;
            weakest.resize(self.num_nodes() + 1, Value::INFINITY);
            *min = min.min(weak);
            for (i, cap) in self.capacitors.stamps.iter().enumerate() {
                if i.is_multiple_of(4096) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                for node in [cap.pp.row, cap.nn.row] {
                    weakest[node] = weakest[node].min(weak);
                }
            }
        }
        // At high common mode the net current at a shared terminal
        // can need protection even if each source alone is well resolved.
        // One current can also divide among several parallel links.
        // Start with an upper bound, then test the actual diagonal below.
        let current_bound = max * self.resistors.len().max(1) as Value;
        let combine = currents.len() > 1
            && matches!(excitation, Excitation::Dc { current_abstol, .. }
                if at_risk(current_bound, load_scale(0., current_abstol) / voltage));
        let mut net = rustc_hash::FxHashMap::default();
        for (index, &current) in currents.iter().enumerate() {
            if index.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (loads.node_pos[index], loads.node_neg[index]);
            let swept = match excitation {
                Excitation::Dc {
                    sweep: Some(sweep), ..
                } => sweep.points(&loads.names[index]),
                _ => None,
            };
            if combine && p != n {
                let varies = swept.is_some()
                    || loads.source_specs[index]
                        .as_ref()
                        .is_some_and(|s| !s.is_constant_in_transient());
                for (node, amps) in [(p, current), (n, -current)] {
                    if node == 0 || (amps == 0. && !varies) {
                        continue;
                    }
                    let (sum, tail, count, dynamic) =
                        net.entry(node).or_insert((0., 0., 0usize, false));
                    crate::numerics::compensated_add(sum, tail, amps);
                    *count += 1;
                    *dynamic |= varies;
                }
            }
            let mut load = if current == 0.0 {
                Value::INFINITY
            } else {
                current.abs()
            };
            if let Excitation::Dc {
                sweep,
                current_abstol,
                ..
            } = excitation
            {
                if let Some(points) = swept {
                    // Sweep points are per copy, but the RHS uses M copies.
                    let m = loads.dc_multipliers.get(&index).copied().unwrap_or(1.);
                    for chunk in points.chunks(4096) {
                        if abort.is_aborted() {
                            return Err(SimulationError::Aborted);
                        }
                        for &i in chunk {
                            load = load.min(load_scale(i * m, current_abstol));
                        }
                    }
                } else if !matches!(sweep, Some(DcSourceSweep::Single(..)))
                    && let Some(spec) = &loads.source_specs[index]
                {
                    waveform_levels(spec, abort, |i| {
                        load = load.min(load_scale(i, current_abstol))
                    })?;
                }
            }
            if !load.is_finite() {
                continue;
            }
            let weak = load / voltage;
            if !at_risk(current_bound, weak) {
                continue;
            }
            if p != n {
                if weakest.is_empty() {
                    weakest.resize(self.num_nodes() + 1, Value::INFINITY);
                }
                *min = min.min(weak);
                weakest[p] = weakest[p].min(weak);
                weakest[n] = weakest[n].min(weak);
            }
        }
        for (node, (sum, tail, count, dynamic)) in net {
            // Over a sweep or transient the combined load can cross zero.
            let weak = if dynamic {
                0.
            } else {
                (sum + tail).abs() / voltage
            };
            if count > 1 && at_risk(current_bound, weak) {
                weakest.resize(self.num_nodes() + 1, Value::INFINITY);
                *min = min.min(weak);
                weakest[node] = weakest[node].min(weak);
            }
        }
        Ok(levels)
    }

    // A shunted current ramp can drive an ordinary passive RC ladder.
    // Its open-circuit voltage bounds every node when the links are
    // positive and the grounded plates start discharged. For either
    // drive type, budget C*dV/dt at the slowest ramp as well.
    fn passive_ramp_loads(
        &self,
        excitation: Excitation<'_>,
        max: Value,
        local: &[LocalConductance],
        bounds: &mut VoltageBounds,
        abort: &dyn AbortSignal,
    ) -> Result<bool, SimulationError> {
        use crate::engine::periodic_capability::PeriodicDeviceFamily as Family;
        let Excitation::Dc {
            sweep: None,
            initial: [],
            current_abstol,
        } = excitation
        else {
            return Ok(false);
        };
        let v = &self.voltage_sources;
        let i = &self.current_sources;
        let (spec, p, n, is_voltage) = match (v.source_specs.as_slice(), i.source_specs.as_slice())
        {
            ([], [Some(s)])
                if i.dc_multipliers.is_empty() && i.dc_values[0] == 0. && local.is_empty() =>
            {
                (s, i.node_pos[0], i.node_neg[0], false)
            }
            ([Some(s)], [])
                if v.dc_values[0] == 0.
                    && !self.capacitors.is_empty()
                    && bounds.levels.is_empty() =>
            {
                (s, v.node_pos[0], v.node_neg[0], true)
            }
            _ => return Ok(false),
        };
        let SourceSpec::Pwl {
            points,
            repeat_from: None,
            delay,
        } = spec
        else {
            return Ok(false);
        };
        let [(first, 0.), .., (_, peak)] = points.as_slice() else {
            return Ok(false);
        };
        if (p != 0 && n != 0)
            || self.global_shunt_conductance < 0.
            || *delay < 0.
            || *first < 0.
            || *peak == 0.
            || local.len() != self.vccs.len() + self.behavioral_sources.len()
            || local.iter().any(|link| link.g <= 0.)
            || Family::ALL.into_iter().any(|f| {
                !matches!(
                    f,
                    Family::CurrentSource
                        | Family::VoltageSource
                        | Family::Resistor
                        | Family::Capacitor
                        | Family::Vccs
                        | Family::BehavioralSource
                ) && f.instance_count(self) != 0
            })
        {
            return Ok(false);
        }
        let mut slew = Value::INFINITY;
        for (i, pair) in points.windows(2).enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (dt, di) = (pair[1].0 - pair[0].0, pair[1].1 - pair[0].1);
            if dt <= 0. || (di != 0. && di.signum() != peak.signum()) {
                return Ok(false);
            }
            if di != 0. {
                slew = slew.min((di / dt).abs());
            }
        }
        if !slew.is_finite() {
            return Ok(false);
        }
        let peak = peak.abs();
        let caps = &self.capacitors;
        let mut weak = Vec::new();
        for (i, stamp) in caps.stamps.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (a, b) = (stamp.pp.row, stamp.nn.row);
            if (a != 0 && b != 0)
                || caps.capacitances[i] <= 0.
                || caps.value_expressions[i].is_some()
                || caps.ic[i].is_some_and(|v| v != 0.)
            {
                return Ok(false);
            }
            let load = caps.capacitances[i] * (slew / peak);
            if at_risk(max, load) {
                if !is_voltage {
                    return Ok(false);
                }
                weak.push((a.max(b), load));
            }
        }
        if is_voltage && weak.is_empty() {
            return Ok(false);
        }
        let mut shunt = 0.0_f64;
        for (i, stamp) in self.resistors.stamps.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let g = self.resistors.conductances[i];
            if g <= 0. || !self.can_promote_link(i) {
                return Ok(false);
            }
            let pair = (stamp.pp.row, stamp.nn.row);
            if pair == (p, n) || pair == (n, p) {
                shunt = shunt.max(g);
            }
        }
        if is_voltage {
            bounds.levels.resize(self.num_nodes() + 1, 0.);
            bounds.levels[p.max(n)] = peak;
            bounds.weak_plates = weak;
            return Ok(false);
        }
        Ok(shunt > 0. && !at_risk(max, load_scale(0., current_abstol) / (peak / shunt)))
    }

    fn vulnerable_links(
        &self,
        excitation: Excitation<'_>,
        switches: &[SwitchLink],
        local: &[LocalConductance],
        promote: &mut Vec<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        // GSHUNT belongs only to the large-signal equations, while
        // RSHUNT also appears on the AC diagonal.
        let r = &self.resistors;
        let (conductances, branch_resistances, shunt) =
            if matches!(excitation, Excitation::Ac { .. }) {
                (
                    &r.small_signal_conductances,
                    &self.resistor_branches.small_signal_resistances,
                    self.small_signal_shunt_conductance,
                )
            } else {
                (
                    &r.conductances,
                    &self.resistor_branches.resistances,
                    self.global_shunt_conductance,
                )
            };
        let mut min = if shunt > 0.0 { shunt } else { Value::INFINITY };
        if let Some(device) = &self.intrinsic_shunts
            && device.rshunt > 0.0
        {
            min = min.min(device.rshunt);
        }
        let mut max = 0.0_f64;
        scan_magnitudes(conductances, abort, |g| {
            min = min.min(g);
            max = max.max(g);
        })?;
        scan_magnitudes(branch_resistances, abort, |r| min = min.min(r.recip()))?;
        for link in local {
            min = min.min(link.g.abs());
            max = max.max(link.g.abs());
        }
        for link in switches {
            if link.strong.is_finite() {
                max = max.max(link.strong);
            }
            if link.weak > 0. && link.p != link.n {
                min = min.min(link.weak);
            }
        }
        if max == 0. {
            return Ok(());
        }

        let mut weakest = Vec::new();
        let mut bounds =
            self.weak_current_loads(excitation, local, max, &mut min, &mut weakest, abort)?;
        if (!at_risk(max, min) || self.current_sources.is_empty())
            && self.passive_ramp_loads(excitation, max, local, &mut bounds, abort)?
        {
            return Ok(());
        }
        let mut contacts = self.generated_load_contacts(
            excitation,
            !bounds.levels.is_empty(),
            switches,
            local,
            abort,
        )?;
        let shared = r.len() > 1 && at_risk(max * r.len() as Value, min);
        if contacts.is_empty() && !shared && !at_risk(max, min) {
            return Ok(());
        }
        // Elimination carries a weak load through series branches even
        // when each intermediate link is itself well conditioned. Group
        // the passive paths between held nodes. A held voltage supplies
        // its own current, so risks on opposite sides are independent.
        let mut group = self.voltage_groups(&mut contacts, &mut bounds);
        let VoltageBounds {
            mut levels,
            offsets,
            weak_plates,
        } = bounds;
        weakest.resize(group.len(), Value::INFINITY);
        let mut incident = if shared {
            vec![(0., 0usize); group.len()]
        } else {
            Vec::new()
        };
        let mut join = |p: usize, n: usize, resistive: bool| {
            // At a passive leaf the entire signal may be zero. A one-ulp
            // mismatch of its rounded terminal voltages still fabricates
            // a current when the common mode is large.
            count_link(&mut contacts, p, n);
            let a = root(&mut group, p);
            let b = root(&mut group, n);
            if a != 0 && b != 0 {
                group[a.max(b)] = a.min(b);
            } else if !contacts.is_empty() && a != b {
                let (held, free) = if a == 0 { (p, n) } else { (n, p) };
                if !levels.is_empty() {
                    levels[free] = levels[free].max(levels[held]);
                }
                if contacts[held] & GENERATED != 0 {
                    contacts[free] |= GENERATED;
                } else if resistive {
                    contacts[free] |= OTHER_RETURN;
                }
            }
        };
        for (i, stamp) in r.stamps.iter().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            let g = conductances[i].abs();
            if p != n && g != 0. && g.is_finite() {
                join(p, n, true);
                if shared && p != 0 && n != 0 && conductances[i] > 0. {
                    for node in [p, n] {
                        incident[node].0 += g;
                        incident[node].1 += 1;
                    }
                }
                weakest[p] = weakest[p].min(g);
                weakest[n] = weakest[n].min(g);
            }
        }
        // Resistors read as currents have their own branch equations.
        // They can still be the weak arms of a divider, or a series short.
        let branches = &self.resistor_branches;
        for (i, &resistance) in branch_resistances.iter().enumerate() {
            let (p, n) = (branches.node_pos[i], branches.node_neg[i]);
            if p != n && resistance.is_finite() {
                join(p, n, true);
                let g = resistance.abs().recip();
                weakest[p] = weakest[p].min(g);
                weakest[n] = weakest[n].min(g);
            }
        }
        for (&p, &n) in self.inductors.node_pos.iter().zip(&self.inductors.node_neg) {
            join(p, n, false);
        }
        for sw in switches {
            join(sw.p, sw.n, false);
        }
        for &LocalConductance { p, n, g, .. } in local {
            join(p, n, true);
            weakest[p] = weakest[p].min(g.abs());
            weakest[n] = weakest[n].min(g.abs());
        }
        for node in 1..group.len() {
            if node.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let owner = root(&mut group, node);
            group[node] = owner;
            if owner != 0 {
                weakest[owner] = weakest[owner].min(weakest[node]);
                // The current can stay divided through several series
                // sections. Bound both the diagonal and the fan-out over
                // the same passive group that carries the weak load.
                if shared {
                    let (total, count) = incident[node];
                    incident[owner].0 = incident[owner].0.max(total);
                    incident[owner].1 = incident[owner].1.max(count);
                }
                let load = self.shunt_at(node - 1, shunt);
                if load > 0. {
                    weakest[owner] = weakest[owner].min(load);
                    if !contacts.is_empty() {
                        contacts[node] |= OTHER_RETURN;
                    }
                }
                if !contacts.is_empty() {
                    if !levels.is_empty() {
                        levels[owner] = levels[owner].max(levels[node]);
                    }
                    if contacts[node] & (ONE_LINK | MORE_LINKS) == ONE_LINK {
                        contacts[node] |= PASSIVE_LOAD;
                    }
                    let local = contacts[node];
                    contacts[owner] |= local & (GENERATED | BIASED_WINDING);
                    if local & (CURRENT_LOAD | PASSIVE_LOAD) != 0 {
                        // Distinct load nodes can supply a common mode to
                        // one another only if one injects a current.
                        if contacts[owner] & SEEN_LOAD != 0
                            && (contacts[owner] & SEEN_SOURCE != 0 || local & CURRENT_LOAD != 0)
                        {
                            contacts[owner] |= GENERATED;
                        }
                        contacts[owner] |= SEEN_LOAD;
                        if local & CURRENT_LOAD != 0 {
                            contacts[owner] |= SEEN_SOURCE;
                        }
                        if local & OTHER_RETURN == 0 {
                            contacts[owner] |= FREE_LOAD;
                        }
                    }
                }
            }
        }
        for (node, drop) in offsets {
            let id = group[node];
            if id != 0 {
                levels[id] += drop;
            }
        }
        // Only a group that the ramp actually reaches can lose a
        // displacement current in its common-mode voltage.
        for (node, load) in weak_plates {
            let id = group[node];
            if id != 0 && levels[id] > 0. {
                weakest[id] = weakest[id].min(load);
            }
        }
        // A link either joins one group to a held terminal (group zero)
        // or has both ends in the same group. Held-to-held links need no
        // promotion, and a shunt to ground has no mutual stamp to cancel.
        let owner = |p: usize, n: usize| {
            if p == n || p == 0 || n == 0 {
                0
            } else {
                group[p].max(group[n])
            }
        };
        let split = contacts.iter().enumerate().any(|(node, flags)| {
            let owner = contacts[group[node]];
            flags & OTHER_RETURN != 0
                && owner & GENERATED != 0
                && (owner & FREE_LOAD != 0 || flags & CURRENT_LOAD != 0)
        });
        if split {
            self.mark_load_paths(&mut contacts, switches, local, abort)?;
        }
        let absolute = match excitation {
            Excitation::Dc { current_abstol, .. } => load_scale(0., current_abstol),
            Excitation::Ac { .. } => Value::INFINITY,
        };
        let load_at = |p: usize, n: usize, load: Value| {
            let id = owner(p, n);
            if contacts.is_empty() || id == 0 {
                return load;
            }
            let flags = contacts[id];
            // Keep a winding's bias as a source for other loads. When it
            // is the only load, budget for the link drop vanishing at a
            // current zero crossing, just as for a passive load.
            let use_drive_bound = flags & (SEEN_LOAD | SEEN_SOURCE) == SEEN_LOAD
                || flags & (GENERATED | BIASED_WINDING) == BIASED_WINDING;
            let budget = if use_drive_bound && !levels.is_empty() {
                absolute / levels[id]
            } else {
                0.
            };
            if flags & GENERATED == 0 {
                return if use_drive_bound && !levels.is_empty() && !self.has_global_shunt() {
                    load.min(budget)
                } else {
                    load
                };
            }
            // A bridge between two loaded taps can have almost zero
            // differential voltage even when both taps have returns.
            let bridge = contacts[p] & contacts[n] & CURRENT_LOAD != 0;
            let path = if split {
                (contacts[p] | contacts[n]) & LOAD_PATH != 0
            } else {
                contacts[id] & FREE_LOAD != 0
            };
            if bridge || path {
                load.min(budget)
            } else {
                load
            }
        };
        weakest[0] = Value::INFINITY;

        // A switch cannot be both ON and its own weak OFF load. When
        // it supplies the weakest load, remember the next one for it.
        let mut alternate = rustc_hash::FxHashMap::default();
        for (i, sw) in switches.iter().enumerate() {
            if sw.weak <= 0. || sw.p == sw.n || !at_risk(max, sw.weak) {
                continue;
            }
            // A grounded switch can load the group too.
            let id = group[sw.p].max(group[sw.n]);
            if id == 0 {
                continue;
            }
            if sw.weak < weakest[id] {
                alternate.insert(id, (i, weakest[id]));
                weakest[id] = sw.weak;
            } else if let Some((_, next)) = alternate.get_mut(&id) {
                *next = next.min(sw.weak);
            }
        }
        for (i, stamp) in r.stamps.iter().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            let id = owner(p, n);
            let g = conductances[i].abs();
            // Limit the bound by the link's own strength so that weak
            // arms stay nodal. Held-to-held and grounded links use id 0.
            let strong = if shared && conductances[i] > 0. {
                let (total, count) = incident[id];
                g.max(total.min(g * count as Value))
            } else {
                g
            };
            if at_risk(strong, load_at(p, n, weakest[id])) && self.can_promote_link(i) {
                promote.push(i);
            }
        }
        for (i, sw) in switches.iter().enumerate() {
            let id = owner(sw.p, sw.n);
            let load = match alternate.get(&id) {
                Some(&(source, next)) if source == i => next,
                _ => weakest[id],
            };
            if sw.strong.is_finite() && at_risk(sw.strong, load_at(sw.p, sw.n, load)) {
                promote.push(r.len() + i);
            }
        }
        let first_source = r.len() + switches.len();
        for (i, link) in local.iter().enumerate() {
            if at_risk(
                link.g.abs(),
                load_at(link.p, link.n, weakest[owner(link.p, link.n)]),
            ) {
                promote.push(first_source + i);
            }
        }
        Ok(())
    }

    // For a low-loss interconnect a small difference can be lost twice,
    // first between the terminal voltages and then when converting the
    // resulting waves to an admittance. Keep the branch current when
    // (Z0/R)^2 * epsilon reaches sqrt(epsilon).
    fn rf_links<'a>(
        &self,
        ports: impl Clone + Iterator<Item = (&'a str, &'a str, Value)>,
        promote: &mut Vec<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let r = &self.resistors;
        let guard = Value::EPSILON.sqrt().sqrt();
        let largest = ports.clone().map(|(_, _, z)| z).fold(0.0, Value::max);
        let mut candidate = false;
        scan_magnitudes(&r.small_signal_conductances, abort, |g| {
            candidate |= g * (guard * largest) > 1.0;
        })?;
        if !candidate {
            return Ok(());
        }
        let mut planes = rustc_hash::FxHashMap::default();
        for (index, (p, n, z0)) in ports.enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for name in [p, n] {
                if let Some(node) = self.get_node_by_name(name).filter(|&id| id != 0) {
                    let (port, reference) = planes.entry(node).or_insert((Some(index), z0));
                    if *port != Some(index) {
                        *port = None; // return shared by several ports
                    }
                    *reference = reference.max(z0);
                }
            }
        }
        // A numerical branch must not make an otherwise unavailable
        // F/H or current-switch control legal.
        let mut controls = rustc_hash::FxHashSet::default();
        for (i, (_, name)) in self
            .pending_cccs
            .iter()
            .chain(&self.pending_ccvs)
            .chain(&self.pending_iswitch)
            .enumerate()
        {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            controls.insert(name.to_uppercase());
        }
        for (i, stamp) in r.stamps.iter().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            if p != n
                && let (Some(&(a, za)), Some(&(b, zb))) = (planes.get(&p), planes.get(&n))
                && (a.is_none() || a != b)
                && r.small_signal_conductances[i].abs() * (guard * za.max(zb)) > 1.0
                && self.can_promote_link(i)
                && (controls.is_empty() || !controls.contains(&r.names[i].to_uppercase()))
            {
                promote.push(i);
            }
        }
        Ok(())
    }

    pub(crate) fn condition_resistors<'a>(
        &mut self,
        sweep: Option<DcSourceSweep<'_>>,
        initial: &[(NodeId, NodeId, Value)],
        ports: impl Clone + ExactSizeIterator<Item = (&'a str, &'a str, Value)>,
        current_abstol: Value,
        max_unknowns: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<LocalConductance>, SimulationError> {
        let r = &self.resistors;
        let switches = self
            .vswitches
            .iter()
            .map(|sw| SwitchLink::new(sw.node_pos, sw.node_neg, sw.ron, sw.roff))
            .chain(
                self.iswitches
                    .iter()
                    .map(|sw| SwitchLink::new(sw.node_pos, sw.node_neg, sw.ron, sw.roff)),
            )
            .collect::<Vec<_>>();
        let local = self.local_conductances(abort)?;
        if switches.is_empty() && r.is_empty() && local.is_empty() {
            return Ok(local);
        }
        // A grounded resistor has no mutual stamp. With just one resistor
        // we can exclude it before inspecting any source or sweep columns.
        if switches.is_empty()
            && local.is_empty()
            && let [stamp] = r.stamps.as_slice()
        {
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            if p == 0
                || n == 0
                || p == n
                || (self.voltage_sources.is_empty()
                    && initial.is_empty()
                    && self.capacitors.is_empty()
                    && self.inductors.is_empty()
                    && self.resistor_branches.is_empty()
                    && !self.has_global_shunt()
                    && !self.has_controlled_loads()
                    && !self.has_generated_drive())
            {
                return Ok(local);
            }
        }
        // Keep DC and AC scales separate. They never share a diagonal.
        let mut promote = Vec::new();
        self.vulnerable_links(
            Excitation::Dc {
                sweep,
                initial,
                current_abstol,
            },
            &switches,
            &local,
            &mut promote,
            abort,
        )?;
        // A lone link may still carry a small AC capacitive current.
        if r.len() > 1
            || !self.resistor_branches.is_empty()
            || !switches.is_empty()
            || !self.current_sources.is_empty()
            || !self.capacitors.is_empty()
            || self.has_controlled_loads()
            || self.small_signal_shunt_conductance != 0.0
        {
            self.vulnerable_links(
                Excitation::Ac { current_abstol },
                &switches,
                &local,
                &mut promote,
                abort,
            )?;
        }
        if ports.len() > 1 {
            self.rf_links(ports, &mut promote, abort)?;
        }
        self.reserve_resistive_links(promote, &local, max_unknowns)?;
        Ok(local)
    }

    // The netlist walk leaves controlled currents open. An installed,
    // offset-free self conductance proves a DC path, whether it kept its
    // nodal stamp or acquired a branch equation. Merge only those paths
    // before the current audit and transient reference selection.
    pub(crate) fn join_conductive_links(&mut self, links: Vec<LocalConductance>) {
        let count = self.dc_floating_component_nodes.len();
        if count == 0 || links.is_empty() {
            return;
        }
        // Group zero represents nodes already held through a DC path.
        let component =
            |node: NodeId| self.dc_floating_component_by_node[node].map_or(0, |i| i + 1);
        let mut parent: Vec<_> = (0..=count).collect();
        let mut changed = false;
        for link in links {
            let a = root(&mut parent, component(link.p));
            let b = root(&mut parent, component(link.n));
            if a != b {
                parent[a.max(b)] = a.min(b);
                changed = true;
            }
        }
        if !changed {
            return;
        }
        let mut remap = vec![None; count];
        let mut certain = Vec::new();
        let mut passive = Vec::new();
        let mut module = Vec::new();
        let groups = std::mem::take(&mut self.dc_floating_component_nodes);
        for (i, nodes) in groups.into_iter().enumerate() {
            let Some(owner) = root(&mut parent, i + 1).checked_sub(1) else {
                continue;
            };
            let id = *remap[owner].get_or_insert_with(|| {
                certain.push(true);
                passive.push(true);
                module.push(false);
                self.dc_floating_component_nodes.push(Vec::new());
                certain.len() - 1
            });
            remap[i] = Some(id);
            self.dc_floating_component_nodes[id].extend(nodes);
            certain[id] &= self.dc_floating_component_is_certain[i];
            passive[id] &= self.dc_floating_component_is_passive[i];
            module[id] |= self.dc_floating_component_has_module_terminal[i];
        }
        self.dc_floating_component_is_certain = certain;
        self.dc_floating_component_is_passive = passive;
        self.dc_floating_component_has_module_terminal = module;
        for id in &mut self.dc_floating_component_by_node {
            *id = id.and_then(|i| remap[i]);
        }
        let mut missing = std::mem::take(&mut self.no_dc_path_nodes);
        missing.retain(|name| {
            self.get_node_by_name(name)
                .is_none_or(|node| self.dc_floating_component_by_node[node].is_some())
        });
        self.no_dc_path_nodes = missing;
    }

    /// Bridges and machine internals can add nodes after link conditioning.
    /// Keep each physical switch's branch ordinal even when its public name
    /// has since been assigned to a series meter.
    pub(crate) fn rebase_switch_current_rows(&mut self, original_nodes: usize) {
        let nodes = self.num_nodes();
        if nodes == original_nodes {
            return;
        }
        let rows = self
            .vswitches
            .iter_mut()
            .map(|sw| &mut sw.current_row)
            .chain(self.iswitches.iter_mut().map(|sw| &mut sw.current_row));
        for row in rows.flatten() {
            let ordinal = *row - original_nodes;
            *row = nodes + ordinal;
        }
    }

    fn reserve_resistive_links(
        &mut self,
        mut promote: Vec<usize>,
        local: &[LocalConductance],
        max_unknowns: usize,
    ) -> Result<(), SimulationError> {
        let r = &self.resistors;
        promote.sort_unstable();
        promote.dedup();
        if promote.is_empty() {
            return Ok(());
        }
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            self.matrix_size().saturating_add(promote.len()),
            max_unknowns,
        )?;
        log::debug!(
            "using branch equations for {} high-contrast resistive links",
            promote.len()
        );
        let count = r.len();
        let first_source = count + self.vswitches.len() + self.iswitches.len();
        let split = promote.partition_point(|&i| i < first_source);
        if split < promote.len() {
            let sources = &mut promote[split..];
            let start = self.resistor_branches.len();
            let first_behavioral = self.vccs.len();
            for index in sources.iter_mut() {
                let link = local[*index - first_source];
                let r = link.g.recip();
                *index = link.index;
                let (name, p, n) = if link.index < first_behavioral {
                    let g = &mut self.vccs;
                    let i = link.index;
                    (
                        std::mem::take(&mut g.names[i]),
                        g.node_pos[i],
                        g.node_neg[i],
                    )
                } else {
                    let b =
                        &mut self.behavioral_sources.current_sources[link.index - first_behavioral];
                    (std::mem::take(&mut b.name), b.node_pos, b.node_neg)
                };
                let branch = self.allocate_branch_named(&name);
                self.resistor_branches.add(name, p, n, branch, r, r);
                self.resistor_branches.set_last_noisy(false);
            }
            self.resistor_branches.conditioned_vccs = start..self.resistor_branches.len();
            let split_sources = sources.partition_point(|&i| i < first_behavioral);
            let (sources, behavioral) = sources.split_at_mut(split_sources);
            for index in behavioral.iter_mut() {
                *index -= first_behavioral;
            }
            remove(&mut self.behavioral_sources.current_sources, behavioral);
            let g = &mut self.vccs;
            remove(&mut g.names, sources);
            remove(&mut g.node_pos, sources);
            remove(&mut g.node_neg, sources);
            remove(&mut g.ctrl_pos, sources);
            remove(&mut g.ctrl_neg, sources);
            remove(&mut g.transconductances, sources);
            promote.truncate(split);
        }
        let first_switch = promote.partition_point(|&i| i < count);
        for &index in &promote[first_switch..] {
            let index = index - count;
            let nv = self.vswitches.len();
            let name = if index < nv {
                self.vswitches[index].name.clone()
            } else {
                self.iswitches[index - nv].name.clone()
            };
            let branch = self.allocate_branch_named(&name);
            let row = Some(self.get_branch_matrix_index(branch));
            if index < nv {
                self.vswitches[index].current_row = row;
            } else {
                self.iswitches[index - nv].current_row = row;
            }
        }
        promote.truncate(first_switch);
        if promote.is_empty() {
            return Ok(());
        }
        for &i in &promote {
            let name = std::mem::take(&mut self.resistors.names[i]);
            let branch = self.allocate_branch_named(&name);
            let r = &self.resistors;
            let temperature = self.resistor_absolute_noise_temperature(i);
            let b = &mut self.resistor_branches;
            b.add_with_reported(
                name,
                r.stamps[i].pp.row,
                r.stamps[i].nn.row,
                branch,
                ResistorValues {
                    resistance: r.conductances[i].recip(),
                    small_signal_resistance: r.small_signal_conductances[i].recip(),
                    reported_resistance: r.reported_resistances[i],
                },
            );
            if let Some(kelvin) = temperature {
                b.set_last_absolute_noise_temperature(kelvin);
            } else {
                b.set_last_noise_temperature_offset(r.noise_temperature_offsets[i]);
            }
            b.set_last_noisy(r.noisy[i]);
            if let Some(flicker) = r.flicker[i] {
                b.set_last_flicker_noise(flicker);
            }
        }

        // Keep original branch ordinals and relative device order. At this
        // stage only the pending Xyce plan uses nodal resistor indices.
        self.xyce_topology_order.retain_mut(|device| {
            if let XyceDeviceRef::Resistor(index) = device {
                match promote.binary_search(index) {
                    Ok(_) => return false,
                    Err(skipped) => *index -= skipped,
                }
            }
            true
        });
        let r = &mut self.resistors;
        remove(&mut r.names, &promote);
        remove(&mut r.device_owners, &promote);
        remove(&mut r.stamps, &promote);
        remove(&mut r.conductances, &promote);
        remove(&mut r.small_signal_conductances, &promote);
        remove(&mut r.reported_resistances, &promote);
        remove(&mut r.noise_temperature_offsets, &promote);
        remove(&mut r.noisy, &promote);
        remove(&mut r.flicker, &promote);
        remove(&mut r.thermal, &promote);
        if let Some(provenance) = &mut self.resistor_noise_temperature_provenance {
            remove(&mut provenance.absolute_by_resistor, &promote);
            provenance.trim_ambient();
            if provenance.is_empty() {
                self.resistor_noise_temperature_provenance = None;
            }
        }
        Ok(())
    }
}

/// Linear in the column length even when many links need current unknowns.
fn remove<T>(column: &mut Vec<T>, mut selected: &[usize]) {
    let mut index = 0;
    column.retain(|_| {
        let remove = selected.first() == Some(&index);
        if remove {
            selected = &selected[1..];
        }
        index += 1;
        !remove
    });
}
