//! Derivatives of qualified linear physical equations.
//! Design-parameter directions come from binding and construction sites;
//! eligible primitive-value fields contribute their native unit direction.

use super::*;
use crate::engine::transfer::{DirectTransfer, TerminalProbe, adjoint_branch_drop, cancellation};
use crate::expr::Derivative;
use crate::netlist::expr::ComplexDirection;
use crate::netlist::{Element, ElementParameterDirection, ElementProvenance};

/// One qualified linear response: the output phasors at every requested
/// frequency, and their derivative with respect to the swept parameter.
pub(super) type LinearParameterResponse = (Vec<Complex64>, Vec<Complex64>);

pub(super) struct LinearBatch {
    pub(super) output: String,
    pub(super) nominal: Vec<Complex64>,
    pub(super) derivatives: HashMap<usize, Vec<Complex64>>,
}

enum Direction<'a> {
    Parameter(&'a crate::netlist::ParameterDirectionCapture, &'a str),
    Device {
        element: &'a Element,
        name: &'a str,
        direction: ElementParameterDirection,
        copies: Option<(&'a [Element], Value)>,
    },
}

/// A literal passive with only instance scaling and, for a resistor,
/// an optional AC value. Keep model, temperature, duplicate and deferred
/// fields on the construction replay.
#[derive(Default)]
struct LiteralPassive {
    scale: Option<Value>,
    multiplier: Option<Value>,
    ac: Option<Value>,
}

impl LiteralPassive {
    fn fields(params: &[(String, Value)]) -> Option<Self> {
        let mut fields = Self::default();
        for (name, value) in params {
            let slot = if name.eq_ignore_ascii_case("SCALE") && *value > 0. {
                &mut fields.scale
            } else if (name.eq_ignore_ascii_case("M") || name.eq_ignore_ascii_case("MULT"))
                && *value != 0.
            {
                &mut fields.multiplier
            } else if name.eq_ignore_ascii_case("AC") {
                &mut fields.ac
            } else {
                return None;
            };
            if !value.is_finite() || slot.replace(*value).is_some() {
                return None;
            }
        }
        Some(fields)
    }

    fn scaled(&self, raw: Value, capacitive: bool) -> Option<Value> {
        let value = crate::netlist::PassiveScaleDirections::scaled_value(
            raw,
            self.scale,
            self.multiplier,
            capacitive,
        );
        (value.is_finite() && (raw == 0. || value != 0.)).then_some(value)
    }

    fn direction(
        self,
        netlist: &Netlist,
        value: Value,
        capacitive: bool,
        ac: bool,
        parameter: &str,
    ) -> Option<ElementParameterDirection> {
        let selected = self
            .ac
            .filter(|&r| ac && Engine::uses_resistor_ac_override(netlist, r));
        let scale = self.scale.unwrap_or(1.);
        let multiplier = self.multiplier.unwrap_or(1.);
        let raw = selected.unwrap_or(value);
        let value = self.scaled(raw, capacitive)?;
        // Parallel copies add capacitance and divide impedance. Retain
        // the exponent of the direction until the final contraction.
        let copies = |v: Value| {
            if capacitive {
                Derivative::from(v) * multiplier
            } else {
                Derivative::from(v) / multiplier
            }
        };
        let direction = match parameter {
            "C" | "L" | "R" if selected.is_none() => copies(scale),
            "AC" if selected.is_some() => copies(scale),
            // AC=0 can select a different field than any neighboring
            // value. Leave this discontinuity to the refinement checks.
            "AC" if ac => return None,
            "AC" | "R" => Derivative::from(0.),
            "SCALE" => copies(raw),
            "M" | "MULT" if capacitive => Derivative::from(raw) * scale,
            "M" | "MULT" => -Derivative::from(value) / multiplier,
            _ => return None,
        };
        Some(ElementParameterDirection::Passive { value, direction })
    }
}

// The parser emits up to four passive helpers (Lser, Rser, Rpar, Cpar)
// immediately before their owner. Require the explicit provenance too.
// A manually reordered deck keeps the general construction replay.
const MAX_HELPERS: usize = 4;

fn generated_for(element: &Element, name: &str) -> bool {
    matches!(&element.provenance, ElementProvenance::GeneratedPassiveHelper { owner, .. }
        if owner.eq_ignore_ascii_case(name))
}

fn helper_owner(elements: &[Element], index: usize) -> Option<&Element> {
    let ElementProvenance::GeneratedPassiveHelper { owner, .. } = &elements[index].provenance
    else {
        return None;
    };
    let parent = elements[index + 1..]
        .iter()
        .take(MAX_HELPERS)
        .find(|candidate| !generated_for(candidate, owner))?;
    (parent.name.eq_ignore_ascii_case(owner)
        && !matches!(
            parent.provenance,
            ElementProvenance::GeneratedPassiveHelper { .. }
        ))
    .then_some(parent)
}

fn passive_fields(element: &Element) -> Option<(Value, LiteralPassive)> {
    match &element.kind {
        ElementKind::Resistor {
            value,
            instance_params,
            ..
        }
        | ElementKind::Capacitor {
            value,
            instance_params,
            ..
        }
        | ElementKind::Inductor {
            value,
            instance_params,
            ..
        } => Some((*value, LiteralPassive::fields(instance_params)?)),
        _ => None,
    }
}

fn passive_multiplier(element: &Element) -> Option<Value> {
    passive_fields(element)?.1.multiplier
}

/// The builder copies the final owner M to each parasitic, overwriting
/// any flat helper M inherited from an X line. None denotes the owner's
/// M direction, Some the helper's own field.
fn copied_direction(
    element: &Element,
    multiplier: Value,
    field: Option<&str>,
) -> Option<ElementParameterDirection> {
    let (raw, capacitive, params) = match &element.kind {
        ElementKind::Resistor {
            value,
            instance_params,
            ..
        }
        | ElementKind::Inductor {
            value,
            instance_params,
            ..
        } => (*value, false, instance_params),
        ElementKind::Capacitor {
            value,
            instance_params,
            ..
        } => (*value, true, instance_params),
        _ => return None,
    };
    if params
        .iter()
        .any(|(key, _)| !key.eq_ignore_ascii_case("M") && !key.eq_ignore_ascii_case("MULT"))
    {
        return None;
    }
    let value = if capacitive {
        raw * multiplier
    } else {
        raw / multiplier
    };
    if !value.is_finite() || (raw != 0. && value == 0.) {
        return None;
    }
    let direction = match field {
        None if capacitive => Derivative::from(raw),
        None => -Derivative::from(value) / multiplier,
        Some("M" | "MULT") => Derivative::from(0.),
        Some(_) if capacitive => Derivative::from(multiplier),
        Some(_) => Derivative::from(1.) / multiplier,
    };
    Some(ElementParameterDirection::Passive { value, direction })
}

fn weighted(forcing: ComplexDirection, weight: Complex64) -> ComplexDirection {
    ComplexDirection {
        re: forcing.re * weight.re - forcing.im * weight.im,
        im: forcing.re * weight.im + forcing.im * weight.re,
    }
}

fn linear_element(kind: &ElementKind, ac: bool, parameter: bool) -> bool {
    let supported = crate::netlist::PassiveScaleDirections::supports;
    match kind {
        ElementKind::Resistor {
            value,
            value_expr,
            model,
            instance_params,
            deferred_params,
        } => {
            model.is_none()
                && deferred_params.is_empty()
                && if parameter {
                    (value_expr.is_some() || (value.is_finite() && *value > 0.))
                        && supported(instance_params)
                } else {
                    value_expr.is_none()
                        && value.is_finite()
                        && *value >= 0.
                        // DC skips the residual probe when this deck qualifies.
                        // AC can still refine a single refused field by itself.
                        && LiteralPassive::fields(instance_params)
                            .is_some_and(|fields| ac || fields.scaled(*value, false).is_some())
                }
        }
        ElementKind::Capacitor {
            value,
            value_expr,
            model,
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Inductor {
            value,
            value_expr,
            model,
            instance_params,
            deferred_params,
            ..
        } => {
            value.is_finite()
                && *value > 0.0
                && value_expr.is_none()
                && model.is_none()
                && deferred_params.is_empty()
                && if parameter {
                    supported(instance_params)
                } else {
                    LiteralPassive::fields(instance_params).is_some_and(|fields| {
                        fields.ac.is_none()
                            && fields.multiplier.is_none_or(|m| m > 0.)
                            && fields
                                .scaled(*value, matches!(kind, ElementKind::Capacitor { .. }))
                                .is_some()
                    })
                }
        }
        ElementKind::Vcvs { gain_expr, .. } | ElementKind::Cccs { gain_expr, .. } => {
            gain_expr.is_none()
        }
        ElementKind::Ccvs {
            transresistance_expr,
            ..
        } => transresistance_expr.is_none(),
        ElementKind::Vccs {
            transconductance_expr,
            multiplicity,
            ..
        } => {
            transconductance_expr.is_none()
                && multiplicity.value_expr.is_none()
                && multiplicity.value.is_finite()
        }
        ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => {
            spec.supports_parameter_direction(ac)
        }
        _ => false,
    }
}

fn times_phasor(direction: Derivative, value: Complex64) -> ComplexDirection {
    ComplexDirection {
        re: direction * value.re,
        im: direction * value.im,
    }
}

fn branch_row(circuit: &CircuitData, name: &str) -> Result<usize, SimulationError> {
    circuit
        .get_branch_by_name(name)
        .map(|ordinal| circuit.get_branch_matrix_index(ordinal) - 1)
        .ok_or_else(|| {
            SimulationError::Circuit(format!("Sensitivity branch '{name}' was not found"))
        })
}

fn node_index(circuit: &CircuitData, name: &str) -> Result<Option<usize>, SimulationError> {
    circuit
        .get_node_by_name(name)
        .map(|node| node.checked_sub(1))
        .ok_or_else(|| SimulationError::Circuit(format!("Sensitivity node '{name}' was not found")))
}

/// The solved state and the terminal-voltage readout of that same solve.
#[derive(Clone, Copy)]
pub(super) struct DirectionPoint<'a, V> {
    pub(super) solution: &'a [Complex64],
    pub(super) frequency: Option<Value>,
    pub(super) rshunt: Option<Value>,
    pub(super) voltage: V,
}

/// A lead meter takes the device's public name and can split a terminal.
/// Keep public indices for observations and controls, but differentiate the
/// physical stamp. Resolve only moved rows, once for the entire sweep.
#[derive(Default)]
pub(super) struct MeteredRows {
    // Physical matrix row and, for a metered resistor, its storage index.
    branches: HashMap<String, (usize, Option<usize>)>,
    ac_capacitors: HashMap<String, (usize, Value)>,
    nodes: HashMap<String, [Option<usize>; 2]>,
    ordered_resistors: bool,
    // Nonlocal terms in resistor current columns, sorted by controlling row.
    // Each entry is (control, equation, coefficient).
    controls: Vec<(usize, usize, Value)>,
}

impl MeteredRows {
    pub(super) fn new(circuit: &CircuitData) -> Self {
        let mut rows = Self {
            ordered_resistors: circuit.resistor_branches.branch_indices.is_sorted(),
            ..Self::default()
        };
        let links = &circuit.resistor_branches.branch_indices;
        if !links.is_empty() {
            let mut record = |control, equation, coefficient| {
                if control != 0
                    && equation != 0
                    && (!rows.ordered_resistors || links.binary_search(&control).is_ok())
                {
                    rows.controls.push((
                        circuit.get_branch_matrix_index(control) - 1,
                        equation - 1,
                        coefficient,
                    ));
                }
            };
            let f = &circuit.cccs;
            for (i, &control) in f.ctrl_branch.iter().enumerate() {
                record(control, f.node_pos[i], f.gains[i]);
                record(control, f.node_neg[i], -f.gains[i]);
            }
            let h = &circuit.ccvs;
            for (i, &control) in h.ctrl_branch.iter().enumerate() {
                if h.branch_indices[i] != 0 {
                    record(
                        control,
                        circuit.get_branch_matrix_index(h.branch_indices[i]),
                        -h.transresistances[i],
                    );
                }
            }
            rows.controls.sort_unstable_by_key(|entry| entry.0);
        }
        for (i, &row) in circuit.capacitors.ac_current_rows.iter().enumerate() {
            if let Some(row) = row {
                rows.ac_capacitors
                    .insert(circuit.capacitors.names[i].clone(), row);
            }
        }
        if circuit.terminal_probe_nodes.is_empty() {
            return rows;
        }
        for (i, (name, &branch)) in circuit
            .resistor_branches
            .names
            .iter()
            .zip(&circuit.resistor_branches.branch_indices)
            .chain(
                circuit
                    .inductors
                    .names
                    .iter()
                    .zip(&circuit.inductors.branch_indices),
            )
            .enumerate()
        {
            if circuit.get_branch_by_name(name) != Some(branch) {
                let index = (i < circuit.resistor_branches.names.len()).then_some(i);
                rows.branches.insert(
                    name.clone(),
                    (circuit.get_branch_matrix_index(branch) - 1, index),
                );
            }
        }
        for (name, stamp) in circuit
            .resistors
            .names
            .iter()
            .zip(&circuit.resistors.stamps)
            .chain(
                circuit
                    .capacitors
                    .names
                    .iter()
                    .zip(&circuit.capacitors.stamps),
            )
        {
            let nodes = [stamp.pp.row, stamp.nn.row];
            if nodes
                .iter()
                .any(|n| circuit.terminal_probe_nodes.contains_key(n))
            {
                rows.nodes
                    .insert(name.clone(), nodes.map(|n| n.checked_sub(1)));
            }
        }
        rows
    }

    /// A shunt's two terminal voltages can round equal. Use its owner's
    /// resolved V = R I instead, only for a parallel nodal stamp on the
    /// very same terminals. A helper with its own current row uses that row.
    fn shunt_forcing(
        &self,
        circuit: &CircuitData,
        element: &Element,
        field: ElementParameterDirection,
        solution: &[Complex64],
        frequency: Option<Value>,
    ) -> Option<(usize, Value, ComplexDirection)> {
        use crate::netlist::GeneratedPassiveHelperRole as Role;
        let ElementProvenance::GeneratedPassiveHelper { owner, role } = &element.provenance else {
            return None;
        };
        if !matches!(role, Role::ParallelCapacitance | Role::ParallelResistance) {
            return None;
        }
        let ElementParameterDirection::Passive { value, direction } = field else {
            return None;
        };
        let links = &circuit.resistor_branches;
        let index = if let Some(&(_, index)) = self.branches.get(owner) {
            index?
        } else {
            // A device without a lead meter exposes the physical branch.
            if !self.ordered_resistors {
                return None;
            }
            links
                .branch_indices
                .binary_search(&circuit.get_branch_by_name(owner)?)
                .ok()?
        };
        let terminals = match self.nodes.get(&element.name) {
            Some(&nodes) => nodes,
            None => [
                circuit.get_node_by_name(&element.nodes[0])?.checked_sub(1),
                circuit.get_node_by_name(&element.nodes[1])?.checked_sub(1),
            ],
        };
        if !links.names[index].eq_ignore_ascii_case(owner)
            || terminals
                != [
                    links.node_pos[index].checked_sub(1),
                    links.node_neg[index].checked_sub(1),
                ]
        {
            return None;
        }
        let row = circuit.get_branch_matrix_index(links.branch_indices[index]) - 1;
        let r = if frequency.is_some() {
            links.small_signal_resistances[index]
        } else {
            links.resistances[index]
        };
        let current = solution[row];
        let forcing = match (role, &element.kind) {
            (Role::ParallelCapacitance, ElementKind::Capacitor { .. })
                if !self.ac_capacitors.contains_key(&element.name) =>
            {
                times_phasor(
                    direction * std::f64::consts::TAU * frequency? * r,
                    Complex64::new(-current.im, current.re),
                )
            }
            (Role::ParallelResistance, ElementKind::Resistor { .. })
                if circuit.get_branch_by_name(&element.name).is_none() =>
            {
                times_phasor(-direction / value / value * r, current)
            }
            _ => return None,
        };
        Some((row, r, forcing))
    }
}

/// Assemble db - dA*x without narrowing a field derivative before its owning
/// physical factors have been applied. The adjoint also remains outside this
/// conversion, so a very large forcing can yield a representable output.
fn add_element_direction(
    mut add: impl FnMut(usize, ComplexDirection),
    mut project: impl FnMut([usize; 2], ComplexDirection) -> bool,
    circuit: &CircuitData,
    meters: &MeteredRows,
    element: &Element,
    direction: ElementParameterDirection,
    point: DirectionPoint<'_, impl Fn([usize; 2]) -> Complex64>,
) -> Result<(), SimulationError> {
    let DirectionPoint {
        solution,
        frequency,
        voltage,
        ..
    } = point;
    let voltage = |pair: [Option<usize>; 2]| voltage(pair.map(|i| i.map_or(0, |i| i + 1)));
    let terminals = match meters.nodes.get(&element.name) {
        Some(&nodes) => nodes,
        None => [
            node_index(circuit, &element.nodes[0])?,
            node_index(circuit, &element.nodes[1])?,
        ],
    };
    let passive_row = || {
        meters
            .branches
            .get(&element.name)
            .map(|&(row, _)| row)
            .or_else(|| {
                circuit
                    .get_branch_by_name(&element.name)
                    .map(|b| circuit.get_branch_matrix_index(b) - 1)
            })
    };
    let mut inject = |current: ComplexDirection| {
        // Keep a nodal pair intact until its possible adjoint projection.
        // Positive terminal current leaves p, so the RHS is +i at n, -i at p.
        if let [Some(p), Some(n)] = terminals
            && (p == n || project([n, p], current))
        {
            return;
        }
        if let Some(index) = terminals[0] {
            add(index, -current);
        }
        if let Some(index) = terminals[1] {
            add(index, current);
        }
    };
    match (&element.kind, direction) {
        (ElementKind::Resistor { .. }, ElementParameterDirection::Passive { value, direction }) => {
            // R*x is the voltage equation when this resistor owns a current unknown.
            if let Some(row) = passive_row() {
                add(row, times_phasor(direction, solution[row]));
            } else {
                inject(times_phasor(-direction / value / value, voltage(terminals)));
            }
        }
        (
            ElementKind::Capacitor { .. },
            ElementParameterDirection::Passive { value, direction },
        ) => {
            if let Some(frequency) = frequency {
                if let Some(&(row, scale)) = meters.ac_capacitors.get(&element.name) {
                    // Differentiate I - jωC(Vp - Vn) with the resolved
                    // branch current, even if Vp and Vn round equal.
                    add(row, times_phasor(direction / value * scale, solution[row]));
                    return Ok(());
                }
                let value = voltage(terminals);
                inject(times_phasor(
                    direction * (2.0 * std::f64::consts::PI) * frequency,
                    Complex64::new(-value.im, value.re),
                ));
            }
        }
        (ElementKind::Inductor { .. }, ElementParameterDirection::Passive { direction, .. }) => {
            if let Some(frequency) = frequency {
                let row = passive_row().ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity branch '{}' was not found",
                        element.name
                    ))
                })?;
                let value = solution[row];
                add(
                    row,
                    times_phasor(
                        direction * (2.0 * std::f64::consts::PI) * frequency,
                        Complex64::new(-value.im, value.re),
                    ),
                );
            }
        }
        (
            ElementKind::Vcvs { control_nodes, .. } | ElementKind::Vccs { control_nodes, .. },
            ElementParameterDirection::Gain(direction),
        ) => {
            let control = [
                node_index(circuit, &control_nodes.0)?,
                node_index(circuit, &control_nodes.1)?,
            ];
            let effect = times_phasor(direction, voltage(control));
            if matches!(element.kind, ElementKind::Vcvs { .. }) {
                let row = branch_row(circuit, &element.name)?;
                add(row, effect);
            } else if let Some((row, r)) = passive_row().and_then(|row| {
                let links = &circuit.resistor_branches;
                let sources = &links.conditioned_vccs;
                let i = links.branch_indices[sources.clone()]
                    .binary_search_by_key(&row, |&b| circuit.get_branch_matrix_index(b) - 1)
                    .ok()?;
                Some((row, links.resistances[sources.start + i]))
            }) {
                // A high-contrast self-sensing G uses V - R I = 0.
                // Differentiate R = +/- 1/g using the solved current
                // even when the controlling voltage rounds to zero.
                let sign = if control == terminals { -1. } else { 1. };
                add(row, times_phasor(direction * sign * r * r, solution[row]));
            } else {
                inject(effect);
            }
        }
        (
            ElementKind::Cccs {
                control_element, ..
            }
            | ElementKind::Ccvs {
                control_element, ..
            },
            ElementParameterDirection::Gain(direction),
        ) => {
            let effect = times_phasor(direction, solution[branch_row(circuit, control_element)?]);
            if matches!(element.kind, ElementKind::Ccvs { .. }) {
                let row = branch_row(circuit, &element.name)?;
                add(row, effect);
            } else {
                inject(effect);
            }
        }
        (
            ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec),
            ElementParameterDirection::Source {
                dc,
                magnitude,
                phase,
            },
        ) => {
            let effect = if frequency.is_some() {
                let (amplitude, angle) = crate::engine::extract_ac_value(spec);
                let (sin, cos) = angle.sin_cos();
                ComplexDirection {
                    re: magnitude * cos - phase * amplitude * sin,
                    im: magnitude * sin + phase * amplitude * cos,
                }
            } else {
                ComplexDirection::from(dc)
            };
            if matches!(element.kind, ElementKind::VoltageSource(_)) {
                let row = branch_row(circuit, &element.name)?;
                add(row, effect);
            } else {
                inject(effect);
            }
        }
        _ => {
            return Err(SimulationError::Circuit(format!(
                "Incomplete parameter derivative for '{}'",
                element.name
            )));
        }
    }
    Ok(())
}

/// Assemble one captured parameter direction's forcing `db - dA*x` at
/// `solution`: every owning element's field derivative, then the RSHUNT
/// conductances, DC-only GSHUNT and, at a frequency, CSHUNT capacitors the builder
/// generated from a parameter-dependent option. `frequency` is `None` for the
/// operating-point equations.
pub(super) fn add_parameter_forcing(
    rhs: &mut [ComplexDirection],
    mut project: impl FnMut([usize; 2], ComplexDirection) -> bool,
    circuit: &CircuitData,
    meters: &MeteredRows,
    capture: &crate::netlist::ParameterDirectionCapture,
    point: DirectionPoint<'_, impl Fn([usize; 2]) -> Complex64 + Copy>,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    for (index, element) in capture.owners.iter().enumerate() {
        if index.is_multiple_of(64) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        add_element_direction(
            |row, term| rhs[row] = rhs[row] + term,
            &mut project,
            circuit,
            meters,
            element,
            capture.elements[&element.name],
            point,
        )?;
    }
    let DirectionPoint {
        solution,
        frequency,
        rshunt,
        ..
    } = point;
    let rshunt_direction = match (capture.rshunt, rshunt) {
        (Some(direction), Some(resistance)) => -direction / resistance / resistance,
        _ => 0.0.into(),
    };
    let mut conductance_direction = rshunt_direction;
    if frequency.is_none()
        && let Some(direction) = capture.gshunt
    {
        conductance_direction += direction;
    }
    if conductance_direction != 0.0 || rshunt_direction != 0.0 {
        for row in 0..circuit.num_nodes() {
            if row.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if circuit.accepts_global_shunt_at(row) {
                let direction = if circuit.intrinsic_rshunt_at(row).is_some() {
                    rshunt_direction
                } else {
                    conductance_direction
                };
                rhs[row] = rhs[row] - times_phasor(direction, solution[row]);
            }
        }
    }
    if let Some(frequency) = frequency
        && let Some(direction) = capture.cshunt
    {
        let susceptance_direction = direction * std::f64::consts::TAU * frequency;
        for (index, &row) in capture.cshunt_rows.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let value = solution[row];
            rhs[row] =
                rhs[row] - times_phasor(susceptance_direction, Complex64::new(-value.im, value.re));
        }
    }
    Ok(())
}

impl Engine {
    /// Why a parameter's captured direction cannot stand for its whole effect
    /// on this deck before any replay, or `None` when the deck qualifies: the
    /// deck must replay from source with nothing the replay does not capture,
    /// and every element must be a qualified linear one.
    pub(super) fn linear_parameter_refusal(
        netlist: &Netlist,
        parameter: &str,
        ac: bool,
    ) -> Option<&'static str> {
        if netlist.source_text.is_none() {
            Some("the deck retains no source to replay")
        } else if !netlist.params.has_any_parameter_binding(parameter) {
            Some("the parameter has no binding to replay")
        } else if !netlist.ast_overlay().device_parameters.is_empty()
            || !netlist.ast_overlay().flattened_dc_sources.is_empty()
            || !netlist.ast_overlay().flattened_source_parameters.is_empty()
            || !netlist.ast_overlay().device_waveforms.is_empty()
            || !netlist.ast_overlay().model_parameters.is_empty()
            || !netlist.ast_overlay().terminal_current_probes.is_empty()
            || netlist.ast_overlay().control_options.is_some()
            || !netlist.spectre_statistics.variations.is_empty()
        {
            Some("the deck carries overrides or variations the replay captures no direction for")
        } else if !netlist.elements.iter().all(|element| {
            linear_element(&element.kind, ac, true)
                || matches!(element.kind, ElementKind::Subcircuit { .. })
        }) {
            Some("the deck has elements other than qualified linear ones")
        } else {
            None
        }
    }

    /// Whether a built circuit's capture holds a direction for every flat
    /// owner, each of them a qualified linear element.
    pub(super) fn linear_capture_complete(
        capture: &crate::netlist::ParameterDirectionCapture,
        ac: bool,
    ) -> bool {
        !capture.has_uncaptured_dependencies
            && capture.owners.iter().all(|element| {
                match capture.elements.get(&element.name) {
                    // Both the local fields and X-line M have been applied.
                    Some(ElementParameterDirection::Passive { value, .. }) => {
                        value.is_finite() && *value > 0.0
                    }
                    Some(ElementParameterDirection::PendingResistance(_)) | None => false,
                    Some(_) => linear_element(&element.kind, ac, true),
                }
            })
    }

    /// None means that some owning fields or structural effects still require
    /// the existing replay/refinement path; absence is never proof of zero.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn linear_parameter_sensitivity(
        &self,
        netlist: &Netlist,
        output: &AcSensitivityOutput,
        parameter: &str,
        value: Value,
        frequencies: Option<&[Value]>,
        runs: &mut usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<LinearParameterResponse>, SimulationError> {
        if Self::linear_parameter_refusal(netlist, parameter, frequencies.is_some()).is_some() {
            return Ok(None);
        }
        let (directed, _) = self.replay_design_parameters(
            netlist,
            &[(parameter.to_ascii_uppercase(), value)],
            Some(parameter),
            self.config.resource_limits,
            abort,
        )?;
        let Some(capture) = directed.parameter_direction() else {
            return Ok(None);
        };
        if capture.has_uncaptured_dependencies {
            return Ok(None);
        }
        let engine = self.resolved_for_netlist(&directed);
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let mut circuit = engine.build_circuit_with_abort(&directed, abort)?;
        // An enforced IC owns a DC voltage constraint whose direction has not
        // been captured. A transient-only seed adds no such physical equation.
        if output.needs_lead_replay(&circuit)
            || circuit
                .capacitors
                .ic_branch_indices
                .iter()
                .any(Option::is_some)
        {
            return Ok(None);
        }
        let Some(capture) = circuit.parameter_direction.take() else {
            return Ok(None);
        };
        if !Self::linear_capture_complete(&capture, frequencies.is_some()) {
            return Ok(None);
        }
        let mut response = engine.linear_sensitivity_response(
            &directed,
            circuit,
            output,
            &[(0, Direction::Parameter(&capture, parameter))],
            frequencies,
            runs,
            abort,
        )?;
        Ok(Some((
            response.nominal,
            response.derivatives.remove(&0).expect("one parameter"),
        )))
    }

    /// Passive fields, controlled gains and AC drives on the same deck share
    /// their bias, forward solution and output adjoint.
    pub(super) fn linear_device_sensitivities<'a>(
        &self,
        netlist: &Netlist,
        output: &AcSensitivityOutput,
        targets: impl Iterator<Item = (usize, &'a AcSensitivityTarget)>,
        frequencies: Option<&[Value]>,
        runs: &mut usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<LinearBatch>, SimulationError> {
        if !Self::linear_device_deck(netlist, frequencies.is_some()) {
            return Ok(None);
        }
        let directions = targets
            .filter_map(|(row, target)| {
                let drive = match target.location {
                    // In a linear AC deck a bias-only edit changes neither
                    // the matrix nor the independent phasor. Keep the same
                    // differential readout as the nominal response.
                    AcSensitivityLocation::SourceDc { element_index } => {
                        Some((element_index, 0., 0.))
                    }
                    AcSensitivityLocation::SourceAcMagnitude { element_index } => {
                        Some((element_index, 1., 0.))
                    }
                    AcSensitivityLocation::SourceAcPhaseDegrees { element_index } => {
                        Some((element_index, 0., 1f64.to_radians()))
                    }
                    _ => None,
                };
                if let (Some(_), Some((element_index, magnitude, phase))) = (frequencies, drive) {
                    return Some((
                        row,
                        Direction::Device {
                            element: &netlist.elements[element_index],
                            name: &target.vector_name,
                            direction: ElementParameterDirection::Source {
                                dc: 0.0.into(),
                                magnitude: magnitude.into(),
                                phase: phase.into(),
                            },
                            copies: None,
                        },
                    ));
                }
                let index = Self::linear_device_index(target)?;
                let element = &netlist.elements[index];
                let mut copies = None;
                let direction = if let ElementKind::Vccs {
                    multiplicity,
                    transconductance,
                    ..
                } = &element.kind
                {
                    // Differentiate the product directly, including M = 0.
                    let gain = if target.parameter == "M" {
                        *transconductance
                    } else {
                        multiplicity.value
                    };
                    ElementParameterDirection::Gain(gain.into())
                } else if matches!(
                    element.kind,
                    ElementKind::Vcvs { .. } | ElementKind::Cccs { .. } | ElementKind::Ccvs { .. }
                ) {
                    ElementParameterDirection::Gain(1.0.into())
                } else if let Some(m) =
                    helper_owner(&netlist.elements, index).and_then(passive_multiplier)
                {
                    copied_direction(element, m, Some(&target.parameter))?
                } else {
                    if matches!(target.parameter.as_str(), "M" | "MULT") {
                        let before = &netlist.elements[..index];
                        let count = before
                            .iter()
                            .rev()
                            .take(MAX_HELPERS)
                            .take_while(|helper| generated_for(helper, &element.name))
                            .count();
                        if count != 0 {
                            copies = Some((&before[index - count..], passive_multiplier(element)?));
                        }
                    }
                    let (value, fields) = passive_fields(element)?;
                    fields.direction(
                        netlist,
                        value,
                        matches!(element.kind, ElementKind::Capacitor { .. }),
                        frequencies.is_some(),
                        &target.parameter,
                    )?
                };
                Some((
                    row,
                    Direction::Device {
                        element,
                        name: &target.vector_name,
                        direction,
                        copies,
                    },
                ))
            })
            .collect::<Vec<_>>();
        // A differential nominal may need the branch currents even if only
        // design parameters were requested. Replace the usual nominal sweep.
        let differential = matches!(
            (frequencies, output),
            (Some(_), AcSensitivityOutput::Voltage { positive, negative: Some(negative) })
                if *positive != 0 && *negative != 0 && positive != negative
        );
        if directions.is_empty() && !differential {
            return Ok(None);
        }
        let engine = self.resolved_for_netlist(netlist);
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        if output.needs_lead_replay(&circuit)
            || circuit
                .capacitors
                .ic_branch_indices
                .iter()
                .any(Option::is_some)
        {
            return Ok(None);
        }
        engine
            .linear_sensitivity_response(
                netlist,
                circuit,
                output,
                &directions,
                frequencies,
                runs,
                abort,
            )
            .map(Some)
    }

    pub(super) fn linear_device_index(target: &AcSensitivityTarget) -> Option<usize> {
        match target.location {
            AcSensitivityLocation::ElementField {
                element_index,
                field:
                    AcSensitivityElementField::ResistorValue
                    | AcSensitivityElementField::CapacitorValue
                    | AcSensitivityElementField::InductorValue
                    | AcSensitivityElementField::VcvsGain
                    | AcSensitivityElementField::CccsGain
                    | AcSensitivityElementField::VccsTransconductance
                    | AcSensitivityElementField::CcvsTransresistance,
            } => Some(element_index),
            AcSensitivityLocation::ElementField {
                element_index,
                field: AcSensitivityElementField::SourceMultiplicity,
            } if target.element_type == ElementType::Transconductance => Some(element_index),
            AcSensitivityLocation::ElementParameter { element_index, .. }
                if matches!(
                    (target.element_type, target.parameter.as_str()),
                    (ElementType::Resistor, "AC")
                        | (
                            ElementType::Resistor | ElementType::Capacitor | ElementType::Inductor,
                            "M" | "MULT" | "SCALE"
                        )
                ) =>
            {
                Some(element_index)
            }
            _ => None,
        }
    }

    pub(super) fn linear_device_deck(netlist: &Netlist, ac: bool) -> bool {
        // These construction stages change or remove the captured owner's
        // connections. Until they capture native field directions, use the
        // constructed-circuit refinement path, as design replay does.
        if !netlist.spectre_statistics.variations.is_empty()
            || netlist.options.topology_supernode.unwrap_or(false)
            || !netlist.ast_overlay().terminal_current_probes.is_empty()
        {
            return false;
        }
        netlist.elements.iter().enumerate().all(|(index, element)| {
            let ElementProvenance::GeneratedPassiveHelper { .. } = element.provenance else {
                return linear_element(&element.kind, ac, false);
            };
            let Some(parent) = helper_owner(&netlist.elements, index) else {
                return false;
            };
            let Some(m) = passive_multiplier(parent) else {
                return linear_element(&element.kind, ac, false);
            };
            // Every helper's final M comes from its owner, even when an
            // X line supplied another multiplier to the helper itself.
            linear_element(&element.kind, ac, false) && copied_direction(element, m, None).is_some()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn linear_sensitivity_response(
        &self,
        netlist: &Netlist,
        circuit: CircuitData,
        output: &AcSensitivityOutput,
        directions: &[(usize, Direction<'_>)],
        frequencies: Option<&[Value]>,
        runs: &mut usize,
        abort: &dyn AbortSignal,
    ) -> Result<LinearBatch, SimulationError> {
        if !directions.is_empty() {
            *runs = runs.saturating_add(1);
            self.ensure_batch_runs(*runs)?;
        }
        let mut prepared = if let Some(frequencies) = frequencies {
            self.prepare_ac_circuit(
                netlist,
                circuit,
                crate::engine::CapabilityAnalysis::Sens,
                frequencies,
                abort,
            )?
        } else {
            self.prepare_dc_sensitivity_circuit(netlist, circuit, abort)?
        };
        let dc_drops = frequencies.is_none().then(|| {
            let drops = prepared
                .circuit
                .dc_voltage_drops(&prepared.linearization.bias);
            prepared.circuit.linearize_the_operating_point();
            drops
        });
        let circuit = &prepared.circuit;
        let size = circuit.matrix_size();
        let points = frequencies.unwrap_or(&[0.0]);
        self.ensure_result_values(
            size.saturating_mul(12).saturating_add(
                points
                    .len()
                    .saturating_mul(2)
                    .saturating_mul(directions.len().saturating_add(1)),
            ),
        )?;
        let mut observation = vec![Complex64::new(0.0, 0.0); size];
        let selector = match output {
            AcSensitivityOutput::Voltage { positive, negative } => {
                for (node, sign) in [(*positive, 1.0), (negative.unwrap_or(0), -1.0)] {
                    Self::validate_sensitivity_node("output", node, circuit.num_nodes())?;
                    if node != 0 {
                        observation[node - 1].re += sign;
                    }
                }
                [*positive, negative.unwrap_or(0)]
            }
            AcSensitivityOutput::BranchCurrent(name) => {
                let row = branch_row(circuit, name)?;
                observation[row].re = 1.0;
                [row + 1, 0]
            }
        };
        // A branch-current observation drives its own transposed row.
        // Only use homogeneous rows to recover adjoint differences.
        let observed_row = selector[0]
            .checked_sub(1)
            .filter(|&row| row >= circuit.num_nodes());
        let mut matrix = Self::try_build_small_signal_ac_matrix(
            circuit,
            &prepared.matrix,
            &prepared.linearization.bias,
            0.0,
        )?;
        let mut nominal = Vec::with_capacity(points.len());
        let names = circuit.node_names_sorted();
        let output =
            Self::sensitivity_output_name(output, |node| names.get(node - 1).map(String::as_str))?;
        let mut derivatives = directions
            .iter()
            .map(|_| Vec::with_capacity(points.len()))
            .collect::<Vec<_>>();
        let mut adjoint = Vec::with_capacity(size);
        let mut rhs = Vec::new();
        let meters = MeteredRows::new(circuit);
        let mut direct = DirectTransfer::default();
        let mut charged = HashSet::new();
        let mut charged_retry = false;
        for (point, &frequency) in points.iter().enumerate() {
            direct.begin_point();
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let solution = if frequencies.is_some() {
                prepared.linearization.prepare_frequency(
                    &mut prepared.circuit,
                    &mut matrix,
                    frequency,
                    point + 1 == points.len(),
                    abort,
                )?;
                let solution =
                    prepared
                        .linearization
                        .solve(&mut matrix, &prepared.excitation, abort)?;
                if let Some(timings) = self.phase_timings() {
                    timings.record(|record| record.linear_sensitivity_forward_solves += 1);
                }
                solution
            } else {
                prepared
                    .linearization
                    .bias
                    .iter()
                    .map(|&value| Complex64::new(value, 0.0))
                    .collect()
            };
            nominal.push(if let Some(drops) = &dc_drops {
                Complex64::new(
                    drops.voltage(&prepared.linearization.bias, selector[0], selector[1]),
                    0.,
                )
            } else {
                direct.projection.read(
                    &matrix,
                    &prepared.circuit,
                    selector,
                    &solution,
                    prepared.excitation.rhs(),
                )
            });
            if directions.is_empty() {
                continue;
            }
            direct.projection.solve_adjoint(
                &mut matrix,
                &prepared.circuit,
                selector,
                &mut observation,
                &mut adjoint,
                || {
                    if abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    if !charged_retry {
                        charged_retry = true;
                        *runs = runs.saturating_add(1);
                        self.ensure_batch_runs(*runs)?;
                    }
                    if let Some(timings) = self.phase_timings() {
                        timings.record(|record| record.linear_sensitivity_transpose_solves += 1);
                    }
                    Ok(())
                },
            )?;
            if let Some(timings) = self.phase_timings() {
                timings.record(|record| record.linear_sensitivity_transpose_solves += 1);
            }
            let probe = TerminalProbe::default();
            for ((_, direction), trace) in directions.iter().zip(&mut derivatives) {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let mut derivative = ComplexDirection::zero();
                let mut injection = None;
                let point = DirectionPoint {
                    solution: &solution,
                    frequency: frequencies.map(|_| frequency),
                    rshunt: netlist.options.rshunt,
                    voltage: |nodes: [usize; 2]| {
                        if let Some(drops) = &dc_drops {
                            Complex64::new(
                                drops.voltage(&prepared.linearization.bias, nodes[0], nodes[1]),
                                0.,
                            )
                        } else {
                            probe.read(
                                &matrix,
                                &prepared.circuit,
                                nodes,
                                &solution,
                                prepared.excitation.rhs(),
                            )
                        }
                    },
                };
                // Contract each recoverable pair before other owners merge
                // into its rows. Keep its contribution separate from the
                // residual RHS, which can still need a direct unit solve.
                let mut projected = ComplexDirection::zero();
                let mut project = |[p, n]: [usize; 2], forcing| {
                    if cancellation(adjoint[p], adjoint[n])
                        && let Some(drop) = adjoint_branch_drop(
                            &matrix,
                            &prepared.circuit,
                            [p, n],
                            &adjoint,
                            observed_row.as_slice(),
                        )
                    {
                        projected = projected + weighted(forcing, drop);
                        return true;
                    }
                    false
                };
                let parameter = match direction {
                    Direction::Parameter(capture, name) => {
                        rhs.resize(size, ComplexDirection::zero());
                        rhs.fill(ComplexDirection::zero());
                        add_parameter_forcing(
                            &mut rhs,
                            &mut project,
                            &prepared.circuit,
                            &meters,
                            capture,
                            point,
                            abort,
                        )?;
                        for (&forcing, &weight) in rhs.iter().zip(&adjoint) {
                            derivative = derivative + weighted(forcing, weight);
                        }
                        // Only a residual with two opposite nodal terms is a current drive.
                        let mut active = rhs
                            .iter()
                            .enumerate()
                            .filter(|(_, x)| x.re != 0. || x.im != 0.);
                        if let (Some((p, &a)), Some((n, &b)), None) =
                            (active.next(), active.next(), active.next())
                            && n < prepared.circuit.num_nodes()
                            && a == -b
                        {
                            injection = Some(([p, n], a));
                        }
                        *name
                    }
                    Direction::Device {
                        element,
                        name,
                        direction,
                        copies,
                    } => {
                        // One primitive touches at most two rows. Contract
                        // those terms as they are emitted, without allocating
                        // or scanning a separate matrix-sized forcing vector.
                        let mut contribute = |element: &Element, direction| {
                            if let Some((row, r, forcing)) = meters.shunt_forcing(
                                &prepared.circuit,
                                element,
                                direction,
                                &solution,
                                frequencies.map(|_| frequency),
                            ) {
                                // A^T w = c gives w+ - w- = R wI + cI - sum(A[k,I] w[k]).
                                // Include both direct observations and F/H controls.
                                derivative = derivative
                                    - weighted(forcing * r, adjoint[row])
                                    - weighted(forcing, observation[row]);
                                let first = meters.controls.partition_point(|entry| entry.0 < row);
                                for &(control, equation, coefficient) in &meters.controls[first..] {
                                    if control != row {
                                        break;
                                    }
                                    derivative = derivative
                                        + weighted(forcing * coefficient, adjoint[equation]);
                                }
                                return Ok(());
                            }
                            add_element_direction(
                                |row, forcing| {
                                    derivative = derivative + weighted(forcing, adjoint[row])
                                },
                                |nodes, forcing| {
                                    let source =
                                        matches!(element.kind, ElementKind::CurrentSource(_));
                                    if !source && project(nodes, forcing) {
                                        return true;
                                    }
                                    if source
                                        || matches!(
                                            element.kind,
                                            ElementKind::Vccs { .. } | ElementKind::Cccs { .. }
                                        )
                                    {
                                        injection = Some((nodes, forcing));
                                    }
                                    false
                                },
                                &prepared.circuit,
                                &meters,
                                element,
                                direction,
                                point,
                            )?;
                            Ok::<_, SimulationError>(())
                        };
                        contribute(element, *direction)?;
                        if let Some((helpers, multiplier)) = copies {
                            for helper in *helpers {
                                let direction = copied_direction(helper, *multiplier, None)
                                    .ok_or_else(|| SimulationError::Circuit(format!(
                                        "Sensitivity to '{name}' cannot resolve the copy count of '{}'",
                                        helper.name
                                    )))?;
                                contribute(helper, direction)?;
                            }
                        }
                        *name
                    }
                };
                if let Some(([p, n], forcing)) = injection
                    && p != n
                    && forcing != ComplexDirection::zero()
                    && cancellation(adjoint[p], adjoint[n])
                {
                    // A unit response serves both magnitude and phase, and
                    // keeps the forcing exponent until the final product.
                    let transfer = direct.solve(
                        &mut matrix,
                        &prepared.circuit,
                        &adjoint,
                        ([p, n], 1.),
                        selector,
                        || {
                            if charged.insert([p, n]) {
                                *runs = runs.saturating_add(1);
                                self.ensure_batch_runs(*runs)?;
                            }
                            if let Some(timings) = self.phase_timings() {
                                timings
                                    .record(|record| record.linear_sensitivity_forward_solves += 1);
                            }
                            Ok(())
                        },
                    )?;
                    derivative = weighted(forcing, transfer);
                }
                let derivative = derivative + projected;
                let result = derivative.binary64();
                if !result.re.is_finite()
                    || !result.im.is_finite()
                    || (result.re == 0.0 && derivative.re != 0.0)
                    || (result.im == 0.0 && derivative.im != 0.0)
                {
                    return Err(SimulationError::Circuit(format!(
                        "Sensitivity to '{parameter}' exceeds finite representable precision"
                    )));
                }
                trace.push(Complex64::new(result.re, result.im));
            }
        }
        Ok(LinearBatch {
            nominal,
            output,
            derivatives: directions
                .iter()
                .map(|(row, _)| *row)
                .zip(derivatives)
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ExpressionDialect;

    fn parse(source: &str, dialect: ExpressionDialect) -> Netlist {
        Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: dialect,
                parameter_redefinition_policy: crate::netlist::ParameterRedefinitionPolicy::UseLast,
                parameter_redefinition_diagnostic_policy:
                    crate::netlist::ParameterRedefinitionDiagnosticPolicy::Silent,
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn linear_root_sensitivity_preserves_small_physical_directions() {
        let slope = 1e-8;
        let frequency = 1.0 / (2.0 * std::f64::consts::PI);
        let cases = [
            ("V1 in 0 DC 1 AC 1\nE1 out 0 in 0 {1+1e-8*p}", slope, slope),
            (
                "V1 in 0 DC 1 AC 1\nG1 out 0 in 0 {1+1e-8*p}\nR1 out 0 1",
                -slope,
                slope,
            ),
            (
                "V1 in 0 DC 1 AC 1\nR0 in 0 1\nF1 out 0 V1 {1+1e-8*p}\nR1 out 0 1",
                slope,
                slope,
            ),
            (
                "V1 in 0 DC 1 AC 1\nR0 in 0 1\nH1 out 0 V1 {1+1e-8*p}",
                -slope,
                slope,
            ),
            ("V1 out 0 DC {1+1e-8*p} AC {1+1e-8*p} 30", slope, slope),
            (
                "V1 out 0 DC {1+1e-8*p} SIN(0 1 1k) AC {1+1e-8*p} 30",
                slope,
                slope,
            ),
            ("V1 out 0 DC {1+1e-8*p} SIN(0 1 1k)", slope, 0.0),
            (
                "I1 0 out DC {1+1e-8*p} AC {1+1e-8*p} 30\nR1 out 0 1",
                slope,
                slope,
            ),
            (
                "I1 0 out DC {1+1e-8*p} SIN(0 1 1k) AC {1+1e-8*p} 30\nR1 out 0 1",
                slope,
                slope,
            ),
            ("I1 0 out DC {1+1e-8*p} SIN(0 1 1k)\nR1 out 0 1", slope, 0.0),
            (
                ".param r={1+1e-8*p}\nV1 in 0 DC 1 AC 1\nR1 in out r\nR2 out 0 1",
                -0.25 * slope,
                -0.25 * slope,
            ),
            (
                "V1 in 0 DC 1 AC 1\nR1 in out 1\nC1 out 0 {1+1e-8*p}",
                0.0,
                -slope / (2.0 * 2.0_f64.sqrt()),
            ),
            (
                "V1 in 0 DC 1 AC 1\nR1 in out 1\nL1 out 0 {1+1e-8*p}",
                0.0,
                slope / (2.0 * 2.0_f64.sqrt()),
            ),
            (
                "V1 a 0 AC 1 {1e-8*p}\nV2 out a AC 1 90",
                0.0,
                slope * std::f64::consts::PI / 180.0 / 2.0_f64.sqrt(),
            ),
            (
                ".param q={1e-8*p}\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {1+q}\n.param q={9e-8*p}",
                slope,
                slope,
            ),
            (
                ".param TEMP={27+1e-8*p}\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {1+VT}",
                slope * crate::constants::thermal_voltage(1.0),
                slope * crate::constants::thermal_voltage(1.0),
            ),
            (
                ".param q={-1-1e-8*p}\nI1 0 out DC 1 AC 1\nR0 out 0 1\nR1 out 0 -q",
                0.25 * slope,
                0.25 * slope,
            ),
            ("V1 out 0 DC 1 AC 1", 0.0, 0.0),
        ];
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let engine = Engine::default();
            for (body, expected_dc, expected_ac) in cases {
                let source = format!("Physical parameter directions\n.param p=13\n{body}\n.end\n");
                let netlist = parse(&source, dialect);
                let node = engine
                    .build_circuit(&netlist)
                    .unwrap()
                    .get_node_by_name("out")
                    .unwrap();
                let output = AcSensitivityOutput::Voltage {
                    positive: node,
                    negative: None,
                };
                let mut runs = 0;
                let dc = engine
                    .run_output_sensitivity_with_abort(
                        &netlist,
                        output.clone(),
                        "p",
                        0.0,
                        None,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap();
                assert_eq!(runs, 1, "must use one nominal solve: {body}");
                assert!(
                    (dc - expected_dc).abs() <= expected_dc.abs() * 2e-12,
                    "{dialect:?}: {body}: DC {dc:e} != {expected_dc:e}"
                );
                runs = 0;
                let ac = engine
                    .run_output_sensitivity_ac_with_abort(
                        &netlist,
                        output,
                        "p",
                        0.0,
                        &[frequency],
                        None,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap()[0]
                    .value()
                    .unwrap();
                assert_eq!(runs, 1, "must use one nominal sweep: {body}");
                assert!(
                    (ac - expected_ac).abs() <= expected_ac.abs() * 2e-12,
                    "{dialect:?}: {body}: AC {ac:e} != {expected_ac:e}"
                );
            }
        }
    }

    #[test]
    fn capacitor_ic_sensitivity_qualifies_the_actual_constraint() {
        for spice_dialect in [crate::SpiceDialect::Ngspice, crate::SpiceDialect::Xyce] {
            let engine =
                Engine::new(crate::SimulationConfig::default().with_spice_dialect(spice_dialect));
            for nested in [false, true] {
                let body = "C1 out 0 {1+1e-8*p} IC={p}";
                let body = if nested {
                    format!("X1 out cell p={{p}}\n.subckt cell out p=99\n{body}\n.ends")
                } else {
                    body.into()
                };
                let netlist = parse(
                    &format!(
                        "Physical IC qualification\n.param p=0\nI1 0 out AC 1\nR1 out 0 1\n{body}\n.end"
                    ),
                    ExpressionDialect::Ngspice,
                );
                let mut runs = 0;
                let result = engine
                    .linear_parameter_sensitivity(
                        &netlist,
                        &AcSensitivityOutput::Voltage {
                            positive: 1,
                            negative: None,
                        },
                        "p",
                        0.0,
                        Some(&[1.0 / std::f64::consts::TAU]),
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap();
                if spice_dialect == crate::SpiceDialect::Xyce {
                    assert!(result.is_none());
                    assert_eq!(runs, 0);
                } else {
                    let (_, derivative) = result.expect("a seed adds no DC constraint");
                    assert!((derivative[0].re / -5e-9 - 1.0).abs() < 2e-12);
                    assert!(derivative[0].im.abs() < 1e-20);
                    assert_eq!(runs, 1);
                }
            }
        }
    }

    #[test]
    fn signed_resistor_parameters_use_the_instantiated_scope() {
        let engine = Engine::default();
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (sign, actual) in [("+", "1+1e-8*p"), ("-", "-1-1e-8*p")] {
                for gap in ["", " "] {
                    let netlist = parse(
                        &format!(
                            "Signed scoped resistor\n.param p=0\nI1 0 out 1\nR0 out 0 1\nX1 out cell q={{{actual}}}\n.subckt cell out q=99\nR1 out 0 {sign}{gap}q\n.ends\n.end"
                        ),
                        dialect,
                    );
                    let circuit = engine.build_circuit(&netlist).unwrap();
                    assert_eq!(
                        circuit.resistors.reported_resistances[1], 1.0,
                        "{dialect:?}: {sign}{gap}q"
                    );
                    let output = AcSensitivityOutput::Voltage {
                        positive: circuit.get_node_by_name("out").unwrap(),
                        negative: None,
                    };
                    let mut runs = 0;
                    let derivative = engine
                        .run_output_sensitivity_with_abort(
                            &netlist, output, "p", 0.0, None, &mut runs, &NoAbort,
                        )
                        .unwrap();
                    assert_eq!(runs, 1);
                    assert!(
                        (derivative / 2.5e-9 - 1.0).abs() < 2e-12,
                        "{dialect:?}: {sign}{gap}q: {derivative:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn passive_sensitivity_tracks_the_accepted_primary_assignment() {
        let engine = Engine::default();
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            // QSPICE adds a signed value that follows the first one, so
            // `3 +{q}` is 4 and moves by q's 1e-8; Xyce lets it replace the 3.
            let signed_tail = if matches!(dialect, ExpressionDialect::Xyce) {
                1e-8
            } else {
                0.25e-8
            };
            for device in ["R", "C", "L"] {
                for nested in [false, true] {
                    for (fields, relative_direction) in [
                        (format!("{device}=q"), 1e-8),
                        ("VALUE=q".into(), 1e-8),
                        (format!("3 {device}=q"), 1e-8),
                        ("q VALUE=2".into(), 0.0),
                        ("{q} 2".into(), 0.0),
                        ("3 +{q}".into(), signed_tail),
                        ("3 {q}".into(), 1e-8),
                        ("{1+abs(p)} VALUE=2".into(), 0.0),
                        ("n VALUE=2".into(), 0.0),
                        ("3 VALUE={1+1e-8*p}".into(), 1e-8),
                        ("3 VALUE=1+1e-8*p".into(), 1e-8),
                        ("2 VALUE=n VALUE=2".into(), 0.0),
                        ("3 VALUE={aunif(2,0.25)*(1+1e-8*p)}".into(), 1e-8),
                    ] {
                        let body = format!(
                            ".param q={{1+1e-8*p}} n={{1+abs(p)}}\n{device}1 out 0 {fields}"
                        );
                        let body = if nested {
                            format!("X1 out cell p={{p}}\n.subckt cell out p=99\n{body}\n.ends")
                        } else {
                            body
                        };
                        let netlist = Netlist::parse_with_options(
                            &format!("Accepted passive value\n.param p=0\nI1 0 out DC 1 AC 1\nR0 out 0 1\n{body}\n.end"),
                            crate::netlist::NetlistParseOptions {
                                expression_dialect: dialect,
                                statistical_seed: Some(749),
                                ..Default::default()
                            },
                        ).unwrap();
                        let circuit = engine.build_circuit(&netlist).unwrap();
                        let value = match device {
                            "R" => circuit.resistors.reported_resistances[1],
                            "C" => circuit.capacitors.capacitances[0],
                            _ => circuit.inductors.inductances[0],
                        };
                        let next_draw = netlist.params.random().next_uniform();
                        let direction = value * relative_direction;
                        let expected_dc = if device == "R" {
                            direction / (1.0 + value).powi(2)
                        } else {
                            0.0
                        };
                        let expected_ac = match device {
                            "R" => expected_dc,
                            "C" => -value * direction / (1.0 + value * value).powf(1.5),
                            _ => direction / (1.0 + value * value).powf(1.5),
                        };
                        let output = AcSensitivityOutput::Voltage {
                            positive: circuit.get_node_by_name("out").unwrap(),
                            negative: None,
                        };
                        for (frequencies, expected) in [
                            (None, expected_dc),
                            (Some([1.0 / std::f64::consts::TAU]), expected_ac),
                        ] {
                            let mut runs = 0;
                            let result = if let Some(frequencies) = frequencies {
                                engine
                                    .run_output_sensitivity_ac_with_abort(
                                        &netlist,
                                        output.clone(),
                                        "p",
                                        0.0,
                                        &frequencies,
                                        None,
                                        &mut runs,
                                        &NoAbort,
                                    )
                                    .unwrap()[0]
                                    .value()
                                    .unwrap()
                            } else {
                                engine
                                    .run_output_sensitivity_with_abort(
                                        &netlist,
                                        output.clone(),
                                        "p",
                                        0.0,
                                        None,
                                        &mut runs,
                                        &NoAbort,
                                    )
                                    .unwrap()
                            };
                            assert_eq!(runs, 1, "{dialect:?} {device} nested={nested}: {fields}");
                            assert!(
                                (result - expected).abs() <= expected.abs() * 2e-12,
                                "{dialect:?} {device} nested={nested}: {fields}: {result:e} != {expected:e}"
                            );
                        }
                        let (directed, _) = Engine::replay_parameter_overrides(
                            &netlist,
                            &[("P".into(), 0.0)],
                            Some("p"),
                            engine.config.resource_limits,
                            &NoAbort,
                        )
                        .unwrap();
                        let directed_circuit = engine.build_circuit(&directed).unwrap();
                        let actual = match device {
                            "R" => directed_circuit.resistors.reported_resistances[1],
                            "C" => directed_circuit.capacitors.capacitances[0],
                            _ => directed_circuit.inductors.inductances[0],
                        };
                        assert_eq!(actual, value);
                        assert_eq!(directed.params.random().next_uniform(), next_draw);
                    }
                }
                let netlist = parse(
                    &format!(
                        "Used nonsmooth primary\n.param p=0\nI1 0 out 1\nR0 out 0 1\n{device}1 out 0 VALUE={{1+abs(p)}}\n.end"
                    ),
                    dialect,
                );
                assert!(
                    engine
                        .run_sensitivity(&netlist, 1, "p", 0.0, None)
                        .unwrap_err()
                        .to_string()
                        .contains("derivative")
                );
            }
        }
    }

    #[test]
    fn current_source_directions_scale_levels_but_not_phase() {
        let engine = Engine::default();
        let filters = ["PARAM:p".to_string()];
        for (fields, dc, re, im) in [
            ("DC {p} AC {p} M=3", 3., 3., 0.),
            ("DC 2 AC 3 M={p}", 2., 3., 0.),
            ("DC {p} AC {2*p} M={p}", 4., 8., 0.),
            ("DC {p} AC {p} M=0", 0., 0., 0.),
            ("DC 2 AC 3 M={p-2}", 2., 3., 0.),
            ("DC {p} AC 1 M={p} M=2", 2., 0., 0.),
            (
                "AC 1 {90*(p-2)} M=3",
                0.,
                0.,
                3. * std::f64::consts::FRAC_PI_2,
            ),
        ] {
            let source = format!("I1 0 out {fields}");
            for body in [
                source.clone(),
                format!("X1 out cell p={{p}}\n.subckt cell out p=1\n{source}\n.ends"),
            ] {
                let deck = format!("Source directions\n.param p=2\n{body}\nR1 out 0 1\n.end");
                let netlist = parse(&deck, ExpressionDialect::Ngspice);
                let output = AcSensitivityOutput::Voltage {
                    positive: 1,
                    negative: None,
                };
                let bias = engine
                    .run_sensitivity_dc_complete_with_abort(
                        &netlist,
                        output.clone(),
                        &filters,
                        &NoAbort,
                    )
                    .unwrap();
                let sweep = engine
                    .run_sensitivity_ac_complete(&netlist, output, &[1000.], &filters)
                    .unwrap();
                let actual_dc = bias.sensitivities[0].absolute;
                let actual_ac = sweep.sensitivities[0].absolute[0];
                assert!((actual_dc - dc).abs() < 1e-12, "{body}: DC {actual_dc}");
                assert!(
                    (actual_ac - Complex64::new(re, im)).norm() < 1e-12,
                    "{body}: AC {actual_ac}"
                );
            }
        }
    }

    #[test]
    fn vccs_sensitivity_includes_multiplicity_without_resampling() {
        let engine = Engine::default();
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for nested in [false, true] {
                for (gain, multiplicity, relative_direction) in [
                    ("2", "M={1+1e-8*p}", 1e-8),
                    ("{1+1e-8*p}", "M=3", 1e-8),
                    ("{2*(1+3e-8*p)}", "M={4*(1+5e-8*p)}", 8e-8),
                    ("2", "M=1+1e-8*p", 1e-8),
                    ("2", "M=m", 1e-8),
                    ("2", "M=+ m", 1e-8),
                    ("1", "M={1+1e-8*p} M=2", 0.0),
                    ("1", "M=2 M={1+1e-8*p}", 1e-8),
                    ("1", "M={1+abs(p)} M=1", 0.0),
                    ("1e-200", "M={1e200*(1+1e200*p)}", 1e200),
                    (
                        "{aunif(2,0.25)*(1+3e-8*p)}",
                        "M={aunif(4,0.5)*(1+5e-8*p)}",
                        8e-8,
                    ),
                ] {
                    let body =
                        format!(".param m={{1+1e-8*p}}\nG1 out 0 in 0 {gain} {multiplicity}");
                    let body = if nested {
                        format!("X1 in out cell p={{p}}\n.subckt cell in out p=99\n{body}\n.ends")
                    } else {
                        body
                    };
                    let netlist = Netlist::parse_with_options(
                        &format!("VCCS multiplicity sensitivity\n.param p=0\nV1 in 0 DC 1 AC 1\nR1 out 0 1\n{body}\n.end"),
                        crate::netlist::NetlistParseOptions {
                            expression_dialect: dialect,
                            statistical_seed: Some(632),
                            ..Default::default()
                        },
                    ).unwrap();
                    let circuit = engine.build_circuit(&netlist).unwrap();
                    let expected = circuit.vccs.transconductances[0] * relative_direction;
                    let next_draw = netlist.params.random().next_uniform();
                    let output = AcSensitivityOutput::Voltage {
                        positive: circuit.get_node_by_name("out").unwrap(),
                        negative: None,
                    };
                    let mut runs = 0;
                    let dc = engine
                        .run_output_sensitivity_with_abort(
                            &netlist,
                            output.clone(),
                            "p",
                            0.0,
                            None,
                            &mut runs,
                            &NoAbort,
                        )
                        .unwrap();
                    assert_eq!(
                        runs, 1,
                        "{dialect:?} nested={nested}: {gain} {multiplicity}"
                    );
                    assert!(
                        (dc + expected).abs() <= expected.abs() * 2e-12,
                        "DC {dc:e} != {:e}",
                        -expected
                    );
                    runs = 0;
                    let ac = engine
                        .run_output_sensitivity_ac_with_abort(
                            &netlist,
                            output,
                            "p",
                            0.0,
                            &[1.0],
                            None,
                            &mut runs,
                            &NoAbort,
                        )
                        .unwrap()[0]
                        .value()
                        .unwrap();
                    assert_eq!(runs, 1);
                    assert!(
                        (ac - expected).abs() <= expected.abs() * 2e-12,
                        "AC {ac:e} != {expected:e}"
                    );
                    let (directed, _) = Engine::replay_parameter_overrides(
                        &netlist,
                        &[("P".into(), 0.0)],
                        Some("p"),
                        engine.config.resource_limits,
                        &NoAbort,
                    )
                    .unwrap();
                    let directed_circuit = engine.build_circuit(&directed).unwrap();
                    assert_eq!(
                        directed_circuit.vccs.transconductances,
                        circuit.vccs.transconductances
                    );
                    assert_eq!(directed.params.random().next_uniform(), next_draw);
                }
            }
            let netlist = parse(
                "Nonsmooth multiplicity\n.param p=0\nV1 in 0 DC 1 AC 1\nG1 out 0 in 0 1 M={1+abs(p)}\nR1 out 0 1\n.end",
                dialect,
            );
            assert!(
                engine
                    .run_sensitivity(&netlist, 2, "p", 0.0, None)
                    .unwrap_err()
                    .to_string()
                    .contains("derivative")
            );
        }
        let zero_m = parse(
            "Zero multiplicity\n.param p=0\nV1 in 0 1\nG1 out 0 in 0 1 M={p}\nR1 out 0 1\n.end",
            ExpressionDialect::Ngspice,
        );
        assert_eq!(
            engine.run_sensitivity(&zero_m, 2, "p", 0.0, None).unwrap(),
            -1.0
        );
    }

    #[test]
    fn parameter_sensitivity_includes_only_shunts_that_the_deck_controls() {
        let deck = Netlist::parse(
            "Shunt policy\n.param p=1\n.options rshunt={p} cshunt={p} gshunt={p}\n\
             I1 0 out 1 AC 1\nR1 out 0 1\n.end",
        )
        .unwrap();
        let active = Engine::default().resolved_for_netlist(&deck);
        let fixed = Engine::new_with_resolved_config(active.config().clone());
        // Both solve Ydc=3 and Yac=2+j. Only the moving options differ.
        let ac = |engine: &Engine| {
            engine
                .run_sensitivity_ac(&deck, 1, "p", 1., &[1. / std::f64::consts::TAU], None)
                .unwrap()[0]
        };
        let dc = |engine: &Engine| engine.run_sensitivity(&deck, 1, "p", 1., None).unwrap();
        assert_eq!(dc(&active), 0.);
        assert!((dc(&fixed) + 1. / 9.).abs() < 1e-13);
        assert!((ac(&active) - 1. / (5. * 5.0_f64.sqrt())).abs() < 1e-13);
        assert_eq!(ac(&fixed), 0.);
    }

    #[test]
    fn parameter_sensitivity_includes_physical_shunt_options() {
        let engine = Engine::default();
        let slope = 1e-8;
        let frequency = 1.0 / std::f64::consts::TAU;
        let cases = [
            (".options rshunt={1+1e-8*p}", slope, 0.0, 0.0),
            (".options cshunt={1+1e-8*p}", 0.0, slope, 0.0),
            (
                ".options rshunt={1+1e-8*p} cshunt={1+1e-8*p}",
                slope,
                slope,
                0.0,
            ),
            (".options gshunt={1e-8*p}", 0.0, 0.0, slope),
            (
                ".options gshunt={1+2e-8*p} rshunt={1+1e-8*p}",
                slope,
                0.0,
                2.0 * slope,
            ),
            (".options gshunt={1+1e-8*p} gshunt=1", 0.0, 0.0, 0.0),
            (
                ".param q={1+1e-8*p}
.options rshunt=q
.param q={1+9e-8*p}",
                slope,
                0.0,
                0.0,
            ),
            (
                ".options rshunt={1+1e-8*p}
.options rshunt=1",
                0.0,
                0.0,
                0.0,
            ),
            (
                ".options rshunt={aunif(1,0.25)*(1+1e-8*p)} cshunt={aunif(1,0.25)*(1+1e-8*p)}",
                slope,
                slope,
                0.0,
            ),
        ];
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (options, relative_r_direction, relative_c_direction, gshunt_direction) in cases {
                // Each isolated unit load has Y = 1 + 1/Rshunt + j*Cshunt at omega=1.
                // One load is inside a subcircuit, so its shunted node is private.
                let netlist = Netlist::parse_with_options(
                    &format!(
                        "Shunt directions
.param p=0
{options}
I1 0 out DC 1 AC 1
R1 out 0 1
X1 cell
.subckt cell
I2 0 internal DC 1 AC 1
R2 internal 0 1
.ends
.end"
                    ),
                    crate::netlist::NetlistParseOptions {
                        expression_dialect: dialect,
                        statistical_seed: Some(351),
                        parameter_redefinition_diagnostic_policy:
                            crate::netlist::ParameterRedefinitionDiagnosticPolicy::Silent,
                        ..Default::default()
                    },
                )
                .unwrap();
                let g = netlist.options.rshunt.map_or(0.0, |r| r.recip());
                let c = netlist.options.cshunt.unwrap_or(0.0);
                let dg = -relative_r_direction * g;
                let dc = relative_c_direction * c;
                let gshunt = netlist.options.gshunt.unwrap_or(0.0);
                let expected_dc = -(dg + gshunt_direction) / (1.0 + g + gshunt).powi(2);
                let expected_ac = -((1.0 + g) * dg + c * dc) / (1.0 + g).hypot(c).powi(3);
                let circuit = engine.build_circuit(&netlist).unwrap();
                let next_draw = netlist.params.random().next_uniform();
                for name in ["out", "X1.internal"] {
                    let output = AcSensitivityOutput::Voltage {
                        positive: circuit.get_node_by_name(name).unwrap(),
                        negative: None,
                    };
                    let mut runs = 0;
                    let dc = engine
                        .run_output_sensitivity_with_abort(
                            &netlist,
                            output.clone(),
                            "p",
                            0.0,
                            None,
                            &mut runs,
                            &NoAbort,
                        )
                        .unwrap();
                    assert_eq!(runs, 1);
                    assert!(
                        (dc - expected_dc).abs() <= expected_dc.abs() * 2e-12,
                        "{dialect:?} {options} {name}: DC {dc:e} != {expected_dc:e}"
                    );
                    runs = 0;
                    let ac = engine
                        .run_output_sensitivity_ac_with_abort(
                            &netlist,
                            output,
                            "p",
                            0.0,
                            &[frequency],
                            None,
                            &mut runs,
                            &NoAbort,
                        )
                        .unwrap()[0]
                        .value()
                        .unwrap();
                    assert_eq!(runs, 1);
                    assert!(
                        (ac - expected_ac).abs() <= expected_ac.abs() * 2e-12,
                        "{dialect:?} {options} {name}: AC {ac:e} != {expected_ac:e}"
                    );
                }
                let (directed, _) = Engine::replay_parameter_overrides(
                    &netlist,
                    &[("P".into(), 0.0)],
                    Some("p"),
                    engine.config.resource_limits,
                    &NoAbort,
                )
                .unwrap();
                engine.build_circuit(&directed).unwrap();
                assert_eq!(directed.options.rshunt, netlist.options.rshunt);
                assert_eq!(directed.options.gshunt, netlist.options.gshunt);
                assert_eq!(directed.options.cshunt, netlist.options.cshunt);
                assert_eq!(directed.params.random().next_uniform(), next_draw);
            }
            let scoped_option = parse(
                "Scoped options
.param p=0
I1 0 out 1
X1 out cell
.subckt cell a
.options rshunt=1
R1 a 0 1
.ends
.end",
                dialect,
            );
            let mut runs = 0;
            assert!(
                engine
                    .linear_parameter_sensitivity(
                        &scoped_option,
                        &AcSensitivityOutput::Voltage {
                            positive: 1,
                            negative: None
                        },
                        "p",
                        0.0,
                        None,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap()
                    .is_none()
            );
            assert_eq!(runs, 0);
        }
    }

    #[test]
    fn analytic_parameter_sensitivity_does_not_require_finite_probes() {
        let engine = Engine::default();
        let output = AcSensitivityOutput::Voltage {
            positive: 2,
            negative: None,
        };
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let netlist = parse(
                "Analytic coordinate
.param p=1
V1 in 0 DC 1 AC 1
E1 out 0 in 0 {p/1e308}
.end",
                dialect,
            );
            for value in [1.0, f64::MAX, -f64::MAX] {
                let delta = Some(f64::MIN_POSITIVE);
                // These requested probe coordinates round to the same value.
                assert!(Engine::sensitivity_step(value, delta).is_err());
                let mut runs = 0;
                let dc = engine
                    .run_output_sensitivity_with_abort(
                        &netlist,
                        output.clone(),
                        "p",
                        value,
                        delta,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap();
                assert_eq!(runs, 1);
                assert!((dc / 1e-308 - 1.0).abs() < 2e-14, "{dialect:?}: {dc:e}");
                runs = 0;
                let ac = engine
                    .run_output_sensitivity_ac_with_abort(
                        &netlist,
                        output.clone(),
                        "p",
                        value,
                        &[1.0],
                        delta,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap();
                assert_eq!(runs, 1);
                assert!(
                    (ac[0].value().unwrap() / (value.signum() * 1e-308) - 1.0).abs() < 2e-14,
                    "{dialect:?}: {ac:?}"
                );
            }
            // Invalid input remains an error even when no probes would be used.
            for (value, delta, diagnostic) in [
                (f64::NAN, None, "param_value"),
                (f64::INFINITY, None, "param_value"),
                (f64::NEG_INFINITY, None, "param_value"),
                (1.0, Some(0.0), "delta"),
                (1.0, Some(-1.0), "delta"),
                (1.0, Some(f64::NAN), "delta"),
                (1.0, Some(f64::INFINITY), "delta"),
            ] {
                for ac in [false, true] {
                    let mut runs = 0;
                    let error = if ac {
                        engine
                            .run_output_sensitivity_ac_with_abort(
                                &netlist,
                                output.clone(),
                                "p",
                                value,
                                &[1.0],
                                delta,
                                &mut runs,
                                &NoAbort,
                            )
                            .unwrap_err()
                    } else {
                        engine
                            .run_output_sensitivity_with_abort(
                                &netlist,
                                output.clone(),
                                "p",
                                value,
                                delta,
                                &mut runs,
                                &NoAbort,
                            )
                            .unwrap_err()
                    };
                    assert_eq!(runs, 0);
                    assert!(error.to_string().contains(diagnostic), "{error}");
                }
            }
            // A nonlinear owner still requires distinct refinement coordinates.
            let nonlinear = parse(
                "Refinement coordinate
.param p=1
V1 in 0 DC 1 AC 1
B1 out 0 V={p*V(in)}
.end",
                dialect,
            );
            let mut runs = 0;
            let dc = engine
                .run_output_sensitivity_with_abort(
                    &nonlinear,
                    output.clone(),
                    "p",
                    1.0,
                    Some(f64::MIN_POSITIVE),
                    &mut runs,
                    &NoAbort,
                )
                .unwrap_err();
            let ac = engine
                .run_output_sensitivity_ac_with_abort(
                    &nonlinear,
                    output.clone(),
                    "p",
                    1.0,
                    &[1.0],
                    Some(f64::MIN_POSITIVE),
                    &mut runs,
                    &NoAbort,
                )
                .unwrap_err();
            assert_eq!(runs, 0);
            for error in [dc, ac] {
                assert!(error.to_string().contains("representable"), "{error}");
            }
        }
    }

    #[test]
    fn passive_scale_and_multiplier_include_the_final_assignment_once() {
        let engine = Engine::default();
        // At p = 1 and omega = 1 the source sees -Y. Wrapping the
        // primitive in 2p parallel copies contributes another -2Y.
        for (body, re, im, dr, di) in [
            ("R1 a 0 {p} SCALE={1/p}", -1., 0., 0., 0.),
            ("R1 a 0 {p*p} SCALE={p} M=2 MULT={p}", -1., 0., 2., 0.),
            ("C1 a 0 {1/p} M={p}", 0., -1., 0., 0.),
            ("C1 a 0 1 M={p} MULT=2 SCALE={p}", 0., -2., 0., -2.),
            ("L1 a 0 {p} M={10*p}", 0., 10., 0., 0.),
            ("L1 a 0 1 M={p} SCALE={p*p}", 0., 1., 0., -1.),
        ] {
            for nested in [false, true] {
                let device = if nested {
                    format!(".subckt cell a\n{body}\n.ends\nX1 a cell M={{2*p}}")
                } else {
                    body.to_owned()
                };
                let deck = Netlist::parse(&format!(
                    "Passive scales\n.param p=1\nV1 a 0 AC 1\n{device}\n.end"
                ))
                .unwrap();
                let mut runs = 0;
                let (values, derivatives) = engine
                    .linear_parameter_sensitivity(
                        &deck,
                        &AcSensitivityOutput::BranchCurrent("V1".into()),
                        "p",
                        1.,
                        Some(&[1. / std::f64::consts::TAU]),
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap()
                    .unwrap_or_else(|| panic!("{device}"));
                let i = Complex64::new(re, im);
                let d = Complex64::new(dr, di);
                let (i, d) = if nested {
                    (2. * i, 2. * (i + d))
                } else {
                    (i, d)
                };
                assert_eq!(runs, 1);
                assert!((values[0] - i).norm() < 1e-12, "{device}: {values:?}");
                assert!(
                    (derivatives[0] - d).norm() < 1e-12,
                    "{device}: {derivatives:?}"
                );
            }
        }
    }

    #[test]
    fn nested_copy_counts_differentiate_the_aggregate_branch_once() {
        // At p=1 there are 2p² copies. The inner X-line has unity gain
        // at this point, so its derivative is easy to lose.
        let engine = Engine::default();
        for (body, dc, re, im) in [
            ("R1 a n {p}", 2. / 9., 2. / 9., 0.),
            ("C1 a n {p}", 0., 0.96, -0.72),
            ("L1 a n {p}", 0., 0.32, 0.24),
            ("G1 0 n a 0 {p} M={2*p}", 16., 16., 0.),
            (
                "I1 0 n DC {p} AC {p} {90*(p-1)} M={p}",
                8.,
                8.,
                std::f64::consts::PI,
            ),
            ("Vs a x 0\nR1 x 0 1\nF1 0 n Vs {p}", 6., 6., 0.),
            ("Vs a x 0\nR1 x 0 1\nH1 n 0 Vs {p}", 1., 1., 0.),
            ("R1 a n {p*p}", 0., 0., 0.),
            ("L1 a n {p*p}", 0., 0., 0.),
        ] {
            let deck = Netlist::parse(&format!(
                "Instance derivatives\n.param p=1\nVref a 0 1 AC 1\nRload n 0 1\n\
                 Xtop a n top M={{2*p}}\n.subckt top a n\nX1 a n cell M={{p}}\n.ends\n\
                 .subckt cell a n\n{body}\n.ends\n.end"
            ))
            .unwrap();
            let output = AcSensitivityOutput::Voltage {
                positive: engine
                    .build_circuit(&deck)
                    .unwrap()
                    .get_node_by_name("n")
                    .unwrap(),
                negative: None,
            };
            let mut runs = 0;
            let actual = engine
                .run_output_sensitivity_with_abort(
                    &deck,
                    output.clone(),
                    "p",
                    1.,
                    None,
                    &mut runs,
                    &NoAbort,
                )
                .unwrap();
            assert_eq!(runs, 1, "{body}");
            assert!((actual - dc).abs() < 1e-12, "{body}: {actual}");
            let result = engine
                .run_sensitivity_ac_complete(
                    &deck,
                    output,
                    &[1. / std::f64::consts::TAU],
                    &["PARAM:p".to_owned()],
                )
                .unwrap();
            let ac = result.sensitivities[0].absolute[0];
            assert!((ac - Complex64::new(re, im)).norm() < 1e-12, "{body}: {ac}");
        }
    }

    #[test]
    fn hierarchical_root_sensitivity_uses_flattened_physical_owners() {
        let slope = 1e-8;
        let frequency = 1.0 / (2.0 * std::f64::consts::PI);
        let cases = [
            ("E1 out 0 in 0 {gain(q)}", slope, slope),
            ("G1 out 0 in 0 {gain(q)}\nR1 out 0 1", -slope, slope),
            (
                "Vsense in n 0\nR0 n 0 1\nF1 out 0 Vsense {gain(q)}\nR1 out 0 1",
                -slope,
                slope,
            ),
            (
                "Vsense in n 0\nR0 n 0 1\nH1 out 0 Vsense {gain(q)}",
                slope,
                slope,
            ),
            (
                "R1 in out {gain(q)}\nR2 out 0 1",
                -0.25 * slope,
                -0.25 * slope,
            ),
            (
                "R1 in out 1\nC1 out 0 {gain(q)}",
                0.0,
                -slope / (2.0 * 2.0_f64.sqrt()),
            ),
            (
                "R1 in out 1\nL1 out 0 {gain(q)}",
                0.0,
                slope / (2.0 * 2.0_f64.sqrt()),
            ),
            ("V1 out 0 DC {gain(q)} AC {gain(q)} 30", slope, slope),
            (
                "I1 0 out DC {gain(q)} AC {gain(q)} 30\nR1 out 0 1",
                slope,
                slope,
            ),
            (
                "V1 n 0 AC 1 {1e-8*q}\nV2 out n AC 1 90",
                0.0,
                slope * std::f64::consts::PI / 180.0 / 2.0_f64.sqrt(),
            ),
            (
                ".param z={1+q*1j}\nE1 out 0 in 0 {1+1e-8*img(z)}",
                slope,
                slope,
            ),
        ];
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (body, expected_dc, expected_ac) in cases {
                let netlist = parse(
                    &format!(
                        "Hierarchical parameter sensitivity\n.param p=13\nVdrive in 0 DC 1 AC 1\nXtop in out wrapper q={{p}}\n.subckt wrapper in out q=99\nXleaf in out cell q={{q}}\n.ends\n.subckt cell in out q=99\n.func gain(x) {{1+1e-8*x}}\n{body}\n.ends\n.end"
                    ),
                    dialect,
                );
                let engine = Engine::default();
                let output = AcSensitivityOutput::Voltage {
                    positive: engine
                        .build_circuit(&netlist)
                        .unwrap()
                        .get_node_by_name("out")
                        .unwrap(),
                    negative: None,
                };
                let mut runs = 0;
                let dc = engine
                    .run_output_sensitivity_with_abort(
                        &netlist,
                        output.clone(),
                        "p",
                        0.0,
                        None,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap();
                assert_eq!(runs, 1, "{dialect:?} DC {body}");
                assert!(
                    (dc - expected_dc).abs() <= expected_dc.abs() * 2e-12,
                    "{dialect:?} {body}: DC {dc:e} != {expected_dc:e}"
                );
                runs = 0;
                let ac = engine
                    .run_output_sensitivity_ac_with_abort(
                        &netlist,
                        output,
                        "p",
                        0.0,
                        &[frequency],
                        None,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap()[0]
                    .value()
                    .unwrap();
                assert_eq!(runs, 1, "{dialect:?} AC {body}");
                assert!(
                    (ac - expected_ac).abs() <= expected_ac.abs() * 2e-12,
                    "{dialect:?} {body}: AC {ac:e} != {expected_ac:e}"
                );
            }
        }
    }

    #[test]
    fn hierarchical_sensitivity_preserves_instance_directions_and_random_draws() {
        let engine = Engine::default();
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let netlist = Netlist::parse_with_options(
                "Scoped sample direction
.param p=0
Vdrive in 0 DC 1 AC 1
Xleft in mid cell q={2*p}
Xright mid out cell q={3*p}
Rload out 0 1
.subckt cell in out q=99
R1 in out {aunif(2,0.25)*(1+1e-8*q)}
.ends
.end",
                crate::netlist::NetlistParseOptions {
                    expression_dialect: dialect,
                    statistical_seed: Some(351),
                    ..Default::default()
                },
            )
            .unwrap();
            let circuit = engine.build_circuit(&netlist).unwrap();
            let next_draw = netlist.params.random().next_uniform();
            let resistance = |name: &str| {
                let index = circuit
                    .resistors
                    .names
                    .iter()
                    .position(|actual| actual.eq_ignore_ascii_case(name))
                    .unwrap();
                circuit.resistors.reported_resistances[index]
            };
            let (left, right) = (resistance("Xleft.R1"), resistance("Xright.R1"));
            let expected = -(2.0 * left + 3.0 * right) * 1e-8 / (1.0 + left + right).powi(2);
            for frequencies in [None, Some([1.0].as_slice())] {
                let mut runs = 0;
                let (nominal, derivative) = engine
                    .linear_parameter_sensitivity(
                        &netlist,
                        &AcSensitivityOutput::Voltage {
                            positive: circuit.get_node_by_name("out").unwrap(),
                            negative: None,
                        },
                        "p",
                        0.0,
                        frequencies,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(runs, 1);
                assert!((nominal[0].re * (1.0 + left + right) - 1.0).abs() < 1e-14);
                assert!((derivative[0].re / expected - 1.0).abs() < 2e-12);
            }
            // Capture performs exactly the normal two instance draws.
            let (directed, _) = Engine::replay_parameter_overrides(
                &netlist,
                &[("P".into(), 0.0)],
                Some("p"),
                engine.config.resource_limits,
                &NoAbort,
            )
            .unwrap();
            let directed_circuit = engine.build_circuit(&directed).unwrap();
            assert_eq!(
                directed_circuit.resistors.reported_resistances,
                circuit.resistors.reported_resistances
            );
            assert_eq!(directed.params.random().next_uniform(), next_draw);
            let current = AcSensitivityOutput::BranchCurrent("Vdrive".into());
            let dc = engine
                .run_output_sensitivity_with_abort(
                    &netlist, current, "p", 0.0, None, &mut 0, &NoAbort,
                )
                .unwrap();
            assert!((dc / -expected - 1.0).abs() < 2e-12);
        }
    }

    #[test]
    fn root_sensitivity_accepts_extreme_nonzero_parameter_divisors() {
        let engine = Engine::default();
        for expression in [
            "(1e-200+1e-208*p)/1e-200",
            "(1e200+1e192*p)/1e200",
            // sqrt(-1) is non-real; both components of the quotient matter.
            "abs((1e-200+sqrt(-1)*1e-200+1e-208*p)/(1e-200+sqrt(-1)*1e-200))",
        ] {
            let netlist = parse(
                &format!(
                    "Extreme quotient parameter\n.param p=0 gain={{{expression}}}\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 gain\n.end"
                ),
                ExpressionDialect::Ngspice,
            );
            let output = AcSensitivityOutput::Voltage {
                positive: engine
                    .build_circuit(&netlist)
                    .unwrap()
                    .get_node_by_name("out")
                    .unwrap(),
                negative: None,
            };
            let expected = if expression.starts_with("abs") {
                0.5e-8
            } else {
                1e-8
            };
            for frequencies in [None, Some([1.0].as_slice())] {
                let mut runs = 0;
                let (nominal, derivative) = engine
                    .linear_parameter_sensitivity(
                        &netlist,
                        &output,
                        "p",
                        0.0,
                        frequencies,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(runs, 1);
                assert_eq!(nominal[0], Complex64::new(1.0, 0.0));
                assert!(
                    (derivative[0].re / expected - 1.0).abs() < 2e-14,
                    "{expression}: {:?}",
                    derivative
                );
                assert_eq!(derivative[0].im, 0.0);
            }
        }
    }

    #[test]
    fn deferred_resistor_sensitivity_preserves_binding_values_and_directions() {
        let cases = [
            ("", "1+1e-8*p", "", 1.0, 1e-8),
            (".param q={1e-8*p}", "1+q", ".param q={2e-8*p}", 1.0, 2e-8),
            (".func rval(x) {1+1e-8*x}", "rval(p)", "", 1.0, 1e-8),
            (".param z={sqrt(-1)}", "1+abs(z)*(2+1e-8*p)", "", 3.0, 1e-8),
            (".param TEMP={27+1e-8*p}", "1+TEMP", "", 28.0, 1e-8),
            // An eager reader above a redefinition reads the last definition
            // and its direction, as every ngspice-46 reader does (R1 = 7).
            (".param r={1+1e-8*p}", "r", ".param r={7+9e-8*p}", 7.0, 9e-8),
        ];
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let engine = Engine::default();
            for (before, expression, after, resistance, direction) in cases {
                let netlist = parse(
                    &format!(
                        "Deferred scalar resistor\n.param p=0\n{before}\nV1 in 0 DC 1 AC 1\nR1 in out {{{expression}}}\nR2 out 0 1\n{after}\n.end"
                    ),
                    dialect,
                );
                let circuit = engine.build_circuit(&netlist).unwrap();
                let r1 = circuit
                    .resistors
                    .names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("r1"))
                    .unwrap();
                assert_eq!(
                    circuit.resistors.reported_resistances[r1], resistance,
                    "{dialect:?}: {expression}"
                );
                let output = AcSensitivityOutput::Voltage {
                    positive: circuit.get_node_by_name("out").unwrap(),
                    negative: None,
                };
                let expected = -direction / (1.0 + resistance).powi(2);
                let mut runs = 0;
                let dc = engine
                    .run_output_sensitivity_with_abort(
                        &netlist,
                        output.clone(),
                        "p",
                        0.0,
                        None,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap();
                assert_eq!(runs, 1, "DC {expression}");
                assert!(
                    (dc / expected - 1.0).abs() < 2e-12,
                    "{dialect:?}: {expression}: DC {dc:e} != {expected:e}"
                );
                runs = 0;
                let ac = engine
                    .run_output_sensitivity_ac_with_abort(
                        &netlist,
                        output,
                        "p",
                        0.0,
                        &[1.0],
                        None,
                        &mut runs,
                        &NoAbort,
                    )
                    .unwrap()[0]
                    .value()
                    .unwrap();
                assert_eq!(runs, 1, "AC {expression}");
                assert!(
                    (ac / expected - 1.0).abs() < 2e-12,
                    "{dialect:?}: {expression}: AC {ac:e} != {expected:e}"
                );
            }
        }
    }

    #[test]
    fn deferred_resistor_directions_consume_each_random_draw_once() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for mode in [
                crate::netlist::StatisticalParamMode::Sample,
                crate::netlist::StatisticalParamMode::Nominal,
            ] {
                let netlist = Netlist::parse_with_options(
                    "Random resistor directions\n.param p=0\nV1 in 0 DC 1 AC 1\nR1 in out {aunif(2,0.25)*(1+1e-8*p)}\nR2 out 0 {aunif(3,0.5)+2e-8*p}\n.end",
                    crate::netlist::NetlistParseOptions {
                        expression_dialect: dialect,
                        statistical_mode: mode,
                        statistical_seed: Some(581),
                        ..Default::default()
                    },
                ).unwrap();
                let engine = Engine::default();
                let circuit = engine.build_circuit(&netlist).unwrap();
                let next_draw = netlist.params.random().next_uniform();
                let (directed, _) = Engine::replay_parameter_overrides(
                    &netlist,
                    &[("P".into(), 0.0)],
                    Some("p"),
                    engine.config.resource_limits,
                    &NoAbort,
                )
                .unwrap();
                let directed_circuit = engine.build_circuit(&directed).unwrap();
                assert_eq!(
                    directed_circuit.resistors.reported_resistances,
                    circuit.resistors.reported_resistances
                );
                assert_eq!(
                    directed.params.random().next_uniform(),
                    next_draw,
                    "{dialect:?} {mode:?}"
                );
                let resistance = |name: &str| {
                    let index = circuit
                        .resistors
                        .names
                        .iter()
                        .position(|candidate| candidate.eq_ignore_ascii_case(name))
                        .unwrap();
                    circuit.resistors.reported_resistances[index]
                };
                let (r1, r2) = (resistance("r1"), resistance("r2"));
                let expected = (2e-8 * r1 - 1e-8 * r1 * r2) / (r1 + r2).powi(2);
                let output = AcSensitivityOutput::Voltage {
                    positive: circuit.get_node_by_name("out").unwrap(),
                    negative: None,
                };
                for frequencies in [None, Some([1.0].as_slice())] {
                    let mut runs = 0;
                    let (nominal, derivative) = engine
                        .linear_parameter_sensitivity(
                            &netlist,
                            &output,
                            "p",
                            0.0,
                            frequencies,
                            &mut runs,
                            &NoAbort,
                        )
                        .unwrap()
                        .unwrap();
                    assert_eq!(runs, 1);
                    assert!((nominal[0].re - r2 / (r1 + r2)).abs() < 2e-14);
                    assert!(
                        (derivative[0].re / expected - 1.0).abs() < 2e-12,
                        "{dialect:?} {mode:?}: {:?} != {expected:e}",
                        derivative
                    );
                }
            }
        }
    }

    #[test]
    fn linear_root_sensitivity_retains_extreme_scales_and_qualifies_coverage() {
        let engine = Engine::default();
        let netlist = parse(
            "Retained physical forcing\n.param p=0 q={1e200*p}\nV1 in 0 DC 1e-200 AC 1e-200\nE1 out 0 in 0 {1+1e200*q}\n.end",
            ExpressionDialect::Ngspice,
        );
        let output = AcSensitivityOutput::Voltage {
            positive: engine
                .build_circuit(&netlist)
                .unwrap()
                .get_node_by_name("out")
                .unwrap(),
            negative: None,
        };
        let result = engine
            .linear_parameter_sensitivity(
                &netlist,
                &output,
                "p",
                0.0,
                Some(&[1.0]),
                &mut 0,
                &NoAbort,
            )
            .unwrap()
            .unwrap();
        assert!(
            (result.1[0].re / 1e200 - 1.0).abs() < 2e-14,
            "{:?}",
            result.1
        );
        let dc = engine
            .linear_parameter_sensitivity(&netlist, &output, "p", 0.0, None, &mut 0, &NoAbort)
            .unwrap()
            .unwrap();
        assert!((dc.1[0].re / 1e200 - 1.0).abs() < 2e-14, "DC {:?}", dc.1);
        let netlist = parse(
            "Branch current direction\n.param p=0\nV1 out 0 DC {1+1e-8*p} AC {1+1e-8*p}\nR1 out 0 1\n.end",
            ExpressionDialect::Ngspice,
        );
        let output = AcSensitivityOutput::BranchCurrent("v1".into());
        let derivative = engine
            .run_output_sensitivity_with_abort(&netlist, output, "p", 0.0, None, &mut 0, &NoAbort)
            .unwrap();
        assert!((derivative / -1e-8 - 1.0).abs() < 2e-14);
        for expression in [
            "floor(p)",
            "ceil(p)",
            "round(p+0.5)",
            "int(p+1)",
            "uramp(p)",
            "limit(p,0,1)",
            "if(p>0,1,0)",
            "if(p,1,0)",
            "table(p,0,0,1,1)",
            "mod(p+1,1)",
        ] {
            let source = format!(
                "Nonsmooth field\n.param p=0\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {{1+{expression}}}\n.end"
            );
            let netlist = parse(&source, ExpressionDialect::Ngspice);
            let error = engine
                .run_sensitivity(&netlist, 2, "p", 0.0, None)
                .unwrap_err();
            assert!(
                error.to_string().contains("parameter derivative"),
                "{expression}: {error}"
            );
        }
        let netlist = parse(
            "Unused nonsmooth definition\n.param p=0 unused={abs(p)} alias=unused\nV1 out 0 DC 1 AC 1\n.end",
            ExpressionDialect::Ngspice,
        );
        assert_eq!(
            engine.run_sensitivity(&netlist, 1, "p", 0.0, None).unwrap(),
            0.0
        );
        assert_eq!(
            engine
                .run_sensitivity_ac(&netlist, 1, "p", 0.0, &[1.0], None)
                .unwrap(),
            vec![0.0]
        );
        let netlist = parse(
            "Used nonsmooth definition\n.param p=0 cusp={abs(p)} alias=cusp\nV1 out 0 DC {1+alias} AC 1\n.end",
            ExpressionDialect::Ngspice,
        );
        assert!(
            engine
                .run_sensitivity(&netlist, 1, "p", 0.0, None)
                .unwrap_err()
                .to_string()
                .contains("derivative")
        );
        // The voltage is pinned, but the supply current must still move
        // through the parallel 1-ohm resistors, even at one nominal copy.
        for (body, copies) in [
            ("V1 out 0 1\nR1 out 0 1 M={1+p}", 1.0),
            (
                ".subckt cell a\nR1 a 0 1\n.ends\nV1 out 0 1\nX1 out cell M={1+p}",
                1.0,
            ),
            (
                ".subckt cell a\nR1 a 0 1 M={1+p}\n.ends\nV1 out 0 1\nX1 out cell M={1+p}",
                2.0,
            ),
        ] {
            let netlist = parse(
                &format!("Qualification\n.param p=0\n{body}\n.end"),
                ExpressionDialect::Ngspice,
            );
            for (output, expected) in [
                (
                    AcSensitivityOutput::Voltage {
                        positive: 1,
                        negative: None,
                    },
                    0.0,
                ),
                (AcSensitivityOutput::BranchCurrent("V1".into()), -copies),
            ] {
                let mut runs = 0;
                let actual = engine
                    .run_output_sensitivity_with_abort(
                        &netlist, output, "p", 0.0, None, &mut runs, &NoAbort,
                    )
                    .unwrap();
                assert_eq!((actual, runs), (expected, 1));
            }
        }
        // Missing field coverage and structural selectors cannot produce an analytic zero.
        for body in [
            "V1 out 0 1\nR1 out 0 1 TC1={1+p}",
            "V1 out 0 1\n.if (p == 0)\nR1 out 0 1\n.endif",
            ".subckt cell a\nR1 a 0 1 TC1={1+p}\n.ends\nV1 out 0 1\nX1 out cell M={1+p}",
        ] {
            let netlist = parse(
                &format!("Qualification\n.param p=0\n{body}\n.end"),
                ExpressionDialect::Ngspice,
            );
            let mut runs = 0;
            assert!(
                engine
                    .linear_parameter_sensitivity(
                        &netlist,
                        &AcSensitivityOutput::Voltage {
                            positive: 1,
                            negative: None
                        },
                        "p",
                        0.0,
                        None,
                        &mut runs,
                        &NoAbort
                    )
                    .unwrap()
                    .is_none(),
                "{body}"
            );
            assert_eq!(runs, 0);
        }
    }
}
