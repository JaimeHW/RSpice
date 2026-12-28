//! AC Small-Signal Analysis
//!
//! Linearizes the circuit at the DC operating point, then performs
//! frequency-domain analysis at each specified frequency. Supports
//! parallel frequency sweeps when the `parallel` feature is enabled.

use super::data::{FrequencyDataOptions, FrequencyDataResult};
use super::{Engine, SimulationError};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::ac::AcResult;
use crate::device::mosfet::b3soi::common::SoiCompanionCurrents;
use crate::device::semiconductor::{
    BJT_DYNAMIC_CHARGE_COUNT, BJT_EXTERNAL_STATE_DIM, BJT_INTERNAL_STATE_DIM, BjtChargeSnapshot,
};
use crate::device::{MatrixStamper, NonlinearDevice};
use crate::numerics::delay_phasor;
use crate::solver::{ComplexMatrix, SolverError, StaticMatrix};
use crate::{CircuitData, Complex64, Netlist, NodeId, Value};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::Arc;

/// Each worker prepares the same held bias. Share its measured drives across
/// the sweep, but measure the final point separately for final_step("ac").
#[cfg(feature = "veriloga")]
type AcDrives = Vec<(String, rspice_veriloga::small_signal::AcStimulus)>;

#[cfg(feature = "veriloga")]
fn ac_drivers(
    circuit: &CircuitData,
) -> impl Iterator<Item = &rspice_veriloga::device::VerilogADevice> {
    circuit
        .veriloga_devices()
        .iter()
        .chain(
            circuit
                .mixed_signal_hosts
                .iter()
                .map(|host| host.analog_device()),
        )
        .filter(|device| device.has_ac_stimulus())
}

#[cfg(feature = "veriloga")]
#[derive(Clone, Copy)]
pub(super) enum AcDriveBias {
    Prepared,
    NoiseEquilibrium,
    NoiseTransient,
}

#[cfg(feature = "veriloga")]
fn measure_ac_drives(
    circuit: &CircuitData,
    bias: &[Value],
    source: AcDriveBias,
    final_step: bool,
) -> Result<AcDrives, String> {
    ac_drivers(circuit)
        .map(|device| {
            // The prepared analysis point holds the discrete inputs and step flags.
            // Probe a copy so the stimulus cannot publish tasks or change the bias.
            let mut measured = device.clone();
            let stimulus = (|| {
                match source {
                    AcDriveBias::Prepared => {}
                    // A transient snapshot already holds the accepted
                    // state and time. No new initial_step occurs.
                    AcDriveBias::NoiseTransient => measured.try_set_analysis_type(1)?,
                    AcDriveBias::NoiseEquilibrium => {
                        // Start fresh so variables assigned only in noise
                        // cannot affect AC. Never commit to the live model.
                        use rspice_veriloga_runtime::AnalogAnalysisPhase;
                        measured
                            .try_begin_analysis_in_phase(1, AnalogAnalysisPhase::Equilibrium)?;
                        measured.try_set_analysis_step(true, false)?;
                        measured.try_stamp(bias, |_, _, _| {}, |_, _| {})?;
                        if measured.keeps_accepted_state() {
                            measured.try_advance_state()?;
                        }
                        measured.try_set_analysis_phase(AnalogAnalysisPhase::Point)?;
                        measured.try_set_analysis_step(false, final_step)?;
                    }
                }
                measured.try_ac_stimulus(bias)
            })()
            .map_err(|error| {
                format!(
                    "Verilog-A device '{}' could not measure its ac_stim: {error}",
                    device.name
                )
            })?;
            Ok((device.name.to_string(), stimulus))
        })
        .collect()
}

#[cfg(feature = "veriloga")]
pub(super) struct AcDriveSweep {
    source: AcDriveBias,
    points: [std::sync::OnceLock<Result<AcDrives, String>>; 2],
    currents: Vec<(usize, Complex64)>,
}

#[cfg(feature = "veriloga")]
impl AcDriveSweep {
    pub(super) fn new(circuit: &CircuitData, source: AcDriveBias) -> Option<Self> {
        ac_drivers(circuit).next()?;
        Some(Self {
            source,
            points: Default::default(),
            currents: circuit.current_sources.ac_injections(),
        })
    }

    pub(super) fn fill(
        &self,
        circuit: &CircuitData,
        bias: &[Value],
        freq: Value,
        final_step: bool,
        rhs: &mut [Complex64],
    ) -> Result<(), SimulationError> {
        let drives = self.points[usize::from(final_step)]
            .get_or_init(|| measure_ac_drives(circuit, bias, self.source, final_step))
            .as_ref()
            .map_err(|error| SimulationError::Circuit(error.clone()))?;
        // Keep the independent voltage rows. Rebuild nodal currents
        // together, since either group can hide the final residual.
        rhs[..circuit.num_nodes()].fill(Complex64::default());
        rspice_veriloga::small_signal::AcStimulus::add_sources_with_currents_to_rhs(
            freq,
            rhs,
            drives.iter().map(|(name, drive)| (name.as_str(), drive)),
            &self.currents,
        )
        .map_err(|error| SimulationError::Circuit(error.to_string()))
    }
}

/// An AC sweep and the `device:param` values of its bias point.
type AcSweepWithBias = (Vec<AcResult>, Vec<(String, Value)>);

mod point;
pub(super) use point::{AcExcitation, PreparedAc};

const BJT_DELAY_XF1_BRANCH_INDEX: usize = BJT_DYNAMIC_CHARGE_COUNT - 2;
const BJT_DELAY_XF2_BRANCH_INDEX: usize = BJT_DYNAMIC_CHARGE_COUNT - 1;
const AC_CONSTRAINT_BACKWARD_ERROR_FACTOR: Value = 64.0;

#[derive(Default)]
pub(in crate::engine) struct BjtAcBlocks {
    pub ii: [[Value; BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
    pub ie: [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
    pub ei: [[Value; BJT_INTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
    pub ee: [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
    pub active: bool,
}

/// Keep the original frequency for delay phase. Rounding through omega
/// and back can change the fractional cycle over a long propagation time.
#[derive(Clone, Copy)]
pub(super) struct SmallSignalFrequency {
    pub(super) omega: Value,
    hertz: Value,
}

impl SmallSignalFrequency {
    pub(super) fn from_hz(hertz: Value) -> Self {
        Self {
            omega: 2.0 * PI * hertz,
            hertz,
        }
    }

    pub(super) fn from_omega(omega: Value) -> Self {
        Self {
            omega,
            hertz: omega / (2.0 * PI),
        }
    }
}

/// Physical Verilog-A identity of a frequency-domain small-signal operator.
///
/// AC and noise share the same complex matrix assembly, but they are distinct
/// analyses to a model. Keeping that identity explicit prevents the shared
/// numerical path from making `analysis("ac")` true during noise transfer
/// calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SmallSignalAnalysisKind {
    Ac,
    Noise,
}

impl SmallSignalAnalysisKind {
    #[cfg(feature = "veriloga")]
    #[inline]
    const fn runtime_code(self) -> u8 {
        match self {
            Self::Ac => 1,
            Self::Noise => 3,
        }
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[inline]
    const fn generated_kind(self) -> crate::device::veriloga_builtins::GeneratedAnalysisKind {
        match self {
            Self::Ac => crate::device::veriloga_builtins::GeneratedAnalysisKind::Ac,
            Self::Noise => crate::device::veriloga_builtins::GeneratedAnalysisKind::Noise,
        }
    }
}

fn try_stamp_behavioral_ac_coefficient(
    matrix: &mut ComplexMatrix,
    row: usize,
    column: usize,
    coefficient: impl Into<Complex64>,
    source_kind: &str,
    source_name: &str,
    frequency: Value,
) -> Result<(), SimulationError> {
    let coefficient = coefficient.into();
    let added = if coefficient.im == 0.0 {
        matrix.try_add_real(row, column, coefficient.re)
    } else {
        matrix.try_add(row, column, coefficient)
    };
    added.map_err(|error| {
        let coefficient = if coefficient.im == 0.0 {
            coefficient.re.to_string()
        } else {
            coefficient.to_string()
        };
        SimulationError::Circuit(format!(
            "behavioral {source_kind} source '{source_name}' stamp failed at time {time:.17e} s and frequency {frequency:.17e} Hz while adding matrix coefficient {coefficient}: {error}",
            time = 0.0,
        ))
    })
}

/// Adds `sign` times a measured response's gain at `frequency` to `row`, in
/// the column of the response's input node.
fn try_stamp_measured_response(
    matrix: &mut ComplexMatrix,
    row: usize,
    measured: &crate::circuit::FrequencyResponseSource,
    sign: Value,
    source_name: &str,
    frequency: Value,
) -> Result<(), SimulationError> {
    if measured.input == 0 {
        return Ok(());
    }
    let gain = measured.response.gain(frequency) * sign;
    matrix
        .try_add(row, measured.input - 1, gain)
        .map_err(|error| {
            SimulationError::Circuit(format!(
                "{} source '{source_name}' stamp failed at frequency {frequency:.17e} Hz while adding gain {gain}: {error}",
                measured.response.form().label()
            ))
        })
}

#[derive(Debug, Clone, Copy)]
struct AcVoltageConstraint {
    node_pos: NodeId,
    node_neg: NodeId,
    target: Complex64,
}

#[derive(Debug)]
struct AcVoltageConstraintComponent {
    grounded: bool,
    /// `(node, V(node) - V(root))` in deterministic forest traversal order.
    nodes: Vec<(NodeId, Complex64)>,
}

/// Immutable, allocation-free-at-evaluation projection for independent AC
/// voltage-source equations.
///
/// Sparse equilibration and unscaling can leave an otherwise certified MNA
/// solution a final ULP away from `V(n+) - V(n-) = Vac`. Those equations are
/// ideal constraints, so publish their exact affine manifold after verifying
/// that the raw residual is only solver-sized. A whole connected component is
/// projected together; pairwise snapping would break earlier constraints in a
/// stack of ideal sources.
///
/// Each component is anchored at one node that keeps its solved potential:
/// ground when the component reaches it, otherwise the node of smallest
/// magnitude. The other nodes move only by the raw residuals of the source
/// equations between them and the anchor, each a rounding of potentials no
/// smaller than the anchor's. The componentwise certificate of the whole
/// system needs exactly that: a node whose exact potential is zero (a source's
/// low side held by a controlled source, or by a resistor that carries no
/// current) cannot move at all without violating every equation through it
/// outright, which is what centering a floating component on its mean did.
#[derive(Debug)]
struct AcVoltageConstraintProjection {
    constraints: Vec<AcVoltageConstraint>,
    components: Vec<AcVoltageConstraintComponent>,
}

impl AcVoltageConstraintProjection {
    fn new(circuit: &CircuitData) -> Result<Self, SimulationError> {
        Self::with_excitation(circuit, |index| {
            circuit.voltage_sources.ac_excitation(index)
        })
    }

    fn with_excitation(
        circuit: &CircuitData,
        excitation: impl Fn(usize) -> Complex64,
    ) -> Result<Self, SimulationError> {
        let num_nodes = circuit.num_nodes();
        let sources = &circuit.voltage_sources;
        let mut parents = (0..=num_nodes).collect::<Vec<_>>();
        let mut ranks = vec![0_u8; num_nodes + 1];
        let mut constraints = Vec::with_capacity(sources.len());
        let mut adjacency = vec![Vec::<(NodeId, Complex64)>::new(); num_nodes + 1];

        fn root(parents: &mut [usize], mut node: usize) -> usize {
            let mut representative = node;
            while parents[representative] != representative {
                representative = parents[representative];
            }
            while parents[node] != node {
                let next = parents[node];
                parents[node] = representative;
                node = next;
            }
            representative
        }

        for index in 0..sources.len() {
            let node_pos = sources.node_pos[index];
            let node_neg = sources.node_neg[index];
            if node_pos > num_nodes || node_neg > num_nodes {
                return Err(SolverError::InvalidCircuit(format!(
                    "AC voltage source '{}' references node outside the solved system",
                    sources.names[index]
                ))
                .into());
            }
            let target = excitation(index);
            if !complex_is_finite(target) {
                return Err(SolverError::Overflow.into());
            }

            let root_pos = root(&mut parents, node_pos);
            let root_neg = root(&mut parents, node_neg);
            if root_pos == root_neg {
                return Err(SolverError::InvalidCircuit(format!(
                    "independent voltage source '{}' closes a singular ideal-source loop; its branch current is not uniquely determined",
                    sources.names[index]
                ))
                .into());
            }
            if ranks[root_pos] < ranks[root_neg] {
                parents[root_pos] = root_neg;
            } else {
                parents[root_neg] = root_pos;
                if ranks[root_pos] == ranks[root_neg] {
                    ranks[root_pos] = ranks[root_pos].saturating_add(1);
                }
            }

            constraints.push(AcVoltageConstraint {
                node_pos,
                node_neg,
                target,
            });
            // V(pos) = V(neg) + target, and conversely.
            adjacency[node_neg].push((node_pos, target));
            adjacency[node_pos].push((node_neg, -target));
        }

        let mut components = Vec::new();
        let mut visited = vec![false; num_nodes + 1];
        for root_node in 0..=num_nodes {
            if visited[root_node] || adjacency[root_node].is_empty() {
                continue;
            }
            let grounded = root_node == 0;
            visited[root_node] = true;
            let zero = Complex64::default();
            let mut queue = VecDeque::from([(root_node, zero, zero)]);
            let mut nodes = Vec::new();

            while let Some((node, high, low)) = queue.pop_front() {
                nodes.push((node, high + low));
                for &(neighbor, delta) in &adjacency[node] {
                    if visited[neighbor] {
                        continue;
                    }
                    // Keep a smaller series drive across large opposing rails.
                    let (mut sum, mut tail) = (high, low);
                    crate::numerics::compensated_add(&mut sum.re, &mut tail.re, delta.re);
                    crate::numerics::compensated_add(&mut sum.im, &mut tail.im, delta.im);
                    if !complex_is_finite(sum + tail) {
                        return Err(SolverError::Overflow.into());
                    }
                    visited[neighbor] = true;
                    queue.push_back((neighbor, sum, tail));
                }
            }
            components.push(AcVoltageConstraintComponent { grounded, nodes });
        }

        Ok(Self {
            constraints,
            components,
        })
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.constraints.is_empty()
    }

    fn project(&self, solution: &mut [Complex64]) -> Result<(), SimulationError> {
        self.validate_raw_constraints(solution)?;

        // Validate every prospective component before publishing any of them,
        // so an overflow or malformed solution cannot leave a partial
        // projection behind.
        for component in &self.components {
            let (anchor, anchor_relative) = component_anchor(solution, component);
            for &(node, relative) in &component.nodes {
                if node > 0 && !complex_is_finite(anchor + (relative - anchor_relative)) {
                    return Err(SolverError::Overflow.into());
                }
            }
        }
        for component in &self.components {
            // The validation pass above established that this identical,
            // deterministic calculation and every projected value are finite.
            // Components are disjoint, so earlier publication cannot change a
            // later component's anchor.
            let (anchor, anchor_relative) = component_anchor(solution, component);
            for &(node, relative) in &component.nodes {
                if node > 0 {
                    solution[node - 1] = anchor + (relative - anchor_relative);
                }
            }
        }

        // Arithmetic along a long source stack can round while accumulating
        // relative potentials. Recheck the published equations against the
        // same componentwise bound rather than assuming exact subtraction is
        // representable for every common-mode/target scale combination.
        self.validate_raw_constraints(solution)
    }

    fn validate_raw_constraints(&self, solution: &[Complex64]) -> Result<(), SimulationError> {
        for constraint in &self.constraints {
            let node_voltage = |node: NodeId| {
                if node == 0 {
                    Some(Complex64::new(0.0, 0.0))
                } else {
                    solution.get(node - 1).copied()
                }
            };
            let Some(node_pos) = node_voltage(constraint.node_pos) else {
                return Err(SolverError::InvalidCircuit(
                    "AC voltage-source projection received a truncated solution".to_string(),
                )
                .into());
            };
            let Some(node_neg) = node_voltage(constraint.node_neg) else {
                return Err(SolverError::InvalidCircuit(
                    "AC voltage-source projection received a truncated solution".to_string(),
                )
                .into());
            };
            if !complex_is_finite(node_pos) || !complex_is_finite(node_neg) {
                return Err(SolverError::Overflow.into());
            }

            let residual = complex_max_norm(node_pos - node_neg - constraint.target);
            // A homogeneous source row has a zero target and an exact zero
            // solution, so its purely relative denominator also collapses to
            // the unscaling residue we are trying to classify. Use a one-volt
            // coordinate floor: the resulting bound remains only a few tens
            // of femtovolts, far below SPICE voltage tolerances, while
            // admitting roundoff introduced by matrix equilibration.
            let mut scale = complex_max_norm(node_pos);
            scale = (scale + complex_max_norm(node_neg)).min(Value::MAX);
            scale = (scale + complex_max_norm(constraint.target)).min(Value::MAX);
            scale = scale.max(1.0);
            let row_terms = if constraint.node_pos == 0 || constraint.node_neg == 0 {
                2.0
            } else {
                3.0
            };
            let tolerance =
                AC_CONSTRAINT_BACKWARD_ERROR_FACTOR * Value::EPSILON * row_terms * scale;
            if residual > tolerance || !residual.is_finite() {
                let relative_error = if scale > 0.0 {
                    residual / scale
                } else {
                    residual
                };
                return Err(SolverError::InaccurateSolution(relative_error).into());
            }
        }
        Ok(())
    }
}

#[inline]
fn complex_is_finite(value: Complex64) -> bool {
    value.re.is_finite() && value.im.is_finite()
}

#[inline]
fn complex_max_norm(value: Complex64) -> Value {
    value.re.abs().max(value.im.abs())
}

/// The potential a source component keeps and its offset from the component
/// root: ground for a grounded component, otherwise the solved node of
/// smallest magnitude (the first in traversal order on a tie).
fn component_anchor(
    solution: &[Complex64],
    component: &AcVoltageConstraintComponent,
) -> (Complex64, Complex64) {
    if component.grounded {
        return (Complex64::new(0.0, 0.0), Complex64::new(0.0, 0.0));
    }
    let mut anchor: Option<(Complex64, Complex64)> = None;
    for &(node, relative) in &component.nodes {
        debug_assert!(node > 0);
        let potential = solution[node - 1];
        if anchor.is_none_or(|(kept, _)| complex_max_norm(potential) < complex_max_norm(kept)) {
            anchor = Some((potential, relative));
        }
    }
    anchor.unwrap_or_default()
}

struct AcImagStamper<'a> {
    matrix: &'a mut ComplexMatrix,
}

impl MatrixStamper for AcImagStamper<'_> {
    #[inline]
    fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
        if row > 0 && col > 0 {
            self.matrix.add_imag(row - 1, col - 1, value);
        }
    }

    #[inline]
    fn stamp_rhs(&mut self, _index: NodeId, _value: Value) {
        // Small-signal AC uses only dQ/dx matrix terms.
    }
}

/// One XSPICE output port as the AC vector stamp addresses it: which port,
/// which output row it writes, and the node pair it spans.
#[derive(Clone, Copy)]
struct XspiceAcOutputPort<'a> {
    output_port: &'a str,
    output_index: usize,
    pos: usize,
    neg: usize,
}

/// The same, for a port taken from the model's own port list, plus whether the
/// stamp is forced to the current-output form.
#[derive(Clone, Copy)]
struct XspiceAcOutputElement<'a> {
    port: &'a crate::xspice::PortSpec,
    port_idx: usize,
    output_index: usize,
    pos: usize,
    neg: usize,
    output_type: crate::xspice::PortType,
}

/// What an AC sweep keeps of each frequency's solution: the node voltages
/// and branch currents it lists, by their places in the whole solution.
struct AcKept {
    nodes: Vec<usize>,
    branches: Vec<usize>,
    node_names: Arc<[String]>,
    branch_names: Arc<[String]>,
    unlisted_labels: Arc<[bool]>,
}

pub(super) enum AcObservation<'a> {
    Sweep {
        operating_point: Option<&'a mut Vec<(String, Value)>>,
        keep_saves: bool,
    },
    Probe(Option<crate::circuit::DcSourceSweep<'a>>),
}

/// The public point and its underlying equations, still available before
/// the frequency workspace is reused. A probe can read a small voltage
/// drop that is lost on rounding the two public node voltages.
pub(super) struct SolvedAcPoint<'a> {
    pub(super) result: AcResult,
    circuit: &'a CircuitData,
    matrix: &'a ComplexMatrix,
    solution: &'a [Complex64],
    rhs: &'a [Complex64],
    kept: Option<&'a AcKept>,
}

impl SolvedAcPoint<'_> {
    /// Map validated public node numbers back to the corresponding
    /// equation rows, including when a device hides private unknowns.
    pub(super) fn voltage(&self, nodes: [usize; 2]) -> Complex64 {
        let nodes = nodes.map(|node| match (self.kept, node.checked_sub(1)) {
            (Some(kept), Some(row)) => kept.nodes[row] + 1,
            _ => node,
        });
        super::transfer::OutputProjection::default().read(
            self.matrix,
            self.circuit,
            nodes,
            self.solution,
            self.rhs,
        )
    }
}

/// The columns an AC sweep can list, before a save list chooses among them.
struct AcColumns {
    /// Each net's name and its row in the solution.
    nodes: Vec<(String, usize)>,
    /// Whether some row of the solution is not a net: a Verilog-A instance's
    /// own unknown, listed with the currents when it is a named branch's
    /// (`X1:br`) and not at all when the module never named it (`X1:__br1`),
    /// or a terminal meter's node (`X1:p#meter`), never listed.
    hides_rows: bool,
    branch_names: Vec<String>,
    unlisted_labels: Vec<bool>,
}

impl AcKept {
    /// What `netlist`'s save list keeps of a sweep over `columns`, or `None`
    /// when the sweep keeps every column of a solution that hides no row:
    /// no save list, one saving everything, or AC measurements, assertions
    /// or printed outputs that read the sweep after it is solved.
    fn of(netlist: &Netlist, columns: &AcColumns, keep_saves: bool) -> Option<Self> {
        let everything = !keep_saves
            || netlist.reads_every_signal_of(crate::netlist::OutputAnalysisKind::Ac, "ac");
        if everything && !columns.hides_rows {
            return None;
        }
        let saves = &netlist.saves;
        let nodes: Vec<usize> = (0..columns.nodes.len())
            .filter(|&node| everything || saves.retains_voltage_operand(&columns.nodes[node].0))
            .collect();
        let branches: Vec<usize> = (0..columns.branch_names.len())
            .filter(|&branch| {
                everything || saves.selects(&format!("I({})", columns.branch_names[branch]))
            })
            .collect();
        Some(Self {
            node_names: nodes
                .iter()
                .map(|&node| columns.nodes[node].0.clone())
                .collect(),
            branch_names: branches
                .iter()
                .map(|&branch| columns.branch_names[branch].clone())
                .collect(),
            unlisted_labels: if columns.unlisted_labels.is_empty() {
                Default::default()
            } else {
                branches
                    .iter()
                    .map(|&branch| columns.unlisted_labels[branch])
                    .collect()
            },
            nodes: nodes.iter().map(|&node| columns.nodes[node].1).collect(),
            branches,
        })
    }

    /// What a frequency keeps of its `solution` and its branch `currents`.
    fn point(&self, frequency: Value, solution: &[Complex64], currents: &[Complex64]) -> AcResult {
        AcResult {
            frequency,
            node_names: self.node_names.clone(),
            branch_names: self.branch_names.clone(),
            voltages: self.nodes.iter().map(|&node| solution[node]).collect(),
            currents: self
                .branches
                .iter()
                .map(|&branch| currents[branch])
                .collect(),
            unlisted_labels: self.unlisted_labels.clone(),
        }
    }
}

/// Whether the deck reads `label`, a label of a terminal meter's current,
/// as a current of its own in `analysis`: `.SAVE I(x1:ip)` beside other
/// saves, or `I(x1:ip)` (or a rendering of it) on an output card or in a
/// measurement of that analysis.
pub(super) fn deck_names_label_current(
    netlist: &Netlist,
    label: &str,
    analysis: crate::netlist::OutputAnalysisKind,
) -> bool {
    use crate::netlist::{
        OutputSymbolKind, canonical_symbol, hierarchy_pattern_matches,
        is_current_projection_accessor,
    };
    let saves = &netlist.saves;
    if !saves.keeps_everything() && saves.selects(&format!("I({label})")) {
        return true;
    }
    let label = canonical_symbol(label);
    netlist.output_requests.iter().any(|request| {
        request.analysis.is_none_or(|kind| kind == analysis)
            && request.dependencies.iter().any(|dependency| {
                dependency.kind == OutputSymbolKind::Device
                    && is_current_projection_accessor(&dependency.operator.to_ascii_uppercase())
                    && hierarchy_pattern_matches(&canonical_symbol(&dependency.symbol), &label)
            })
    })
}

impl Engine {
    /// Align every stateful nonlinear model and behavioral-source Jacobian
    /// with a supplied operating state before building a small-signal
    /// operator. Distortion analysis also uses this at nearby bias states for
    /// circuit-wide directional differentiation.
    pub(super) fn prepare_small_signal_state(
        circuit: &mut CircuitData,
        operating_state: &[Value],
    ) -> Result<(), SimulationError> {
        if circuit.has_nonlinear_devices() {
            for dev in &circuit.b3soi.devices {
                dev.begin_timestep_iteration();
            }
            for dev in &circuit.b3soi_fd.devices {
                dev.begin_timestep_iteration();
            }
            for dev in &circuit.b3soi_pd.devices {
                dev.begin_timestep_iteration();
            }
            circuit.update_nonlinear(operating_state);
        }
        for switch in &mut circuit.generic_switches {
            switch.prepare_small_signal_at(operating_state);
        }
        circuit
            .prepare_behavioral_small_signal(operating_state)
            .map_err(SimulationError::Circuit)
    }

    /// Align nonlinear devices and behavioral-source Jacobians with an
    /// arbitrary state at the actual small-signal frequency. This is used by
    /// Volterra perturbations, where both state and frequency may differ from
    /// the preceding operator evaluation.
    pub(super) fn prepare_small_signal_state_at_frequency(
        circuit: &mut CircuitData,
        operating_state: &[Value],
        frequency: Value,
    ) -> Result<(), SimulationError> {
        if circuit.has_nonlinear_devices() {
            for dev in &circuit.b3soi.devices {
                dev.begin_timestep_iteration();
            }
            for dev in &circuit.b3soi_fd.devices {
                dev.begin_timestep_iteration();
            }
            for dev in &circuit.b3soi_pd.devices {
                dev.begin_timestep_iteration();
            }
            circuit.update_nonlinear(operating_state);
        }
        for switch in &mut circuit.generic_switches {
            switch.prepare_small_signal_at(operating_state);
        }
        circuit
            .prepare_behavioral_small_signal_state_at_frequency(operating_state, frequency)
            .map_err(SimulationError::Circuit)
    }

    #[inline]
    fn ac_node_voltage(voltages: &[Value], node: NodeId) -> Value {
        if node == 0 {
            0.0
        } else {
            voltages.get(node - 1).copied().unwrap_or(0.0)
        }
    }

    #[inline]
    /// Exact LTRA small-signal branch load (ngspice ltraacld.c), the RLGC
    /// line of [`Self::stamp_rlgc_line_ac`] with G = 0 for the native kernel.
    fn stamp_ltra_branch_ac(
        matrix: &mut ComplexMatrix,
        tline: &crate::device::TransmissionLine,
        br1: NodeId,
        br2: NodeId,
        omega: Value,
    ) -> bool {
        let Some((ltot, ctot, rtot)) = tline.ltra_ac_total_rlc() else {
            return false;
        };
        Self::stamp_rlgc_line_ac(matrix, tline, br1, br2, omega, (rtot, ltot, 0.0, ctot))
    }

    /// Exact small-signal load of a uniform RLGC line from its totals `(R,
    /// L, G, C)`: `Y0(s)*V1 - I1 = e^{-lambda*l}*(Y0(s)*V2 + I2)` and
    /// symmetrically for port 2, with `Y0 = sqrt((G+sC)/(R+sL))` and
    /// `lambda*l = sqrt((G+sC)(R+sL))`. Stamped as the line's waves, it never
    /// overflows: a long or lossy line's `e^{-lambda*l}` only underflows,
    /// toward a matched termination at each end. At s = 0 a line without G
    /// has no waves (`Y0 = 0`); its DC two-port is stamped there instead.
    fn stamp_rlgc_line_ac(
        matrix: &mut ComplexMatrix,
        tline: &crate::device::TransmissionLine,
        br1: NodeId,
        br2: NodeId,
        omega: Value,
        (r, l, g, c): (Value, Value, Value, Value),
    ) -> bool {
        let shunt = Complex64::new(g, omega * c);
        let series = Complex64::new(r, omega * l);
        let y0 = (shunt / series).sqrt();
        let lambda_l = (shunt * series).sqrt();
        let explambda = (-lambda_l).exp();
        if !complex_is_finite(y0) || !complex_is_finite(explambda) {
            return false;
        }
        Self::stamp_line_waves(matrix, tline, br1, br2, y0, explambda);
        true
    }

    /// Y0*V1 - I1 = H*(Y0*V2 + I2) and its reverse. Unlike the nodal
    /// admittance form this never divides by 1 - H^2. At H = +/-1 these
    /// are the voltage and current constraints of an ideal through line
    /// with the corresponding polarity.
    fn stamp_line_waves(
        matrix: &mut ComplexMatrix,
        tline: &crate::device::TransmissionLine,
        br1: NodeId,
        br2: NodeId,
        y0: Complex64,
        explambda: Complex64,
    ) {
        let y0exp = y0 * explambda;
        let mut add = |row: NodeId, col: NodeId, value: Complex64| {
            if row > 0 && col > 0 {
                matrix.add_real(row - 1, col - 1, value.re);
                matrix.add_imag(row - 1, col - 1, value.im);
            }
        };
        let one = Complex64::new(1.0, 0.0);

        for &(br, (pos_self, neg_self), (pos_far, neg_far), far_br) in &[
            (
                br1,
                (tline.node1_pos, tline.node1_neg),
                (tline.node2_pos, tline.node2_neg),
                br2,
            ),
            (
                br2,
                (tline.node2_pos, tline.node2_neg),
                (tline.node1_pos, tline.node1_neg),
                br1,
            ),
        ] {
            add(br, pos_self, y0);
            add(br, neg_self, -y0);
            add(br, br, -one);
            add(br, pos_far, -y0exp);
            add(br, neg_far, y0exp);
            add(br, far_br, -explambda);
        }
        add(tline.node1_pos, br1, one);
        add(tline.node1_neg, br1, -one);
        add(tline.node2_pos, br2, one);
        add(tline.node2_neg, br2, -one);
    }

    /// Exact memoryless RG small-signal load.
    ///
    /// An RG line has no reactance, so its ABCD parameters are the same real
    /// constants at every frequency and this is the identical stamp the DC and
    /// transient loads use: `V1 - A*V2 + B*I2 = 0` and `I1 + A*I2 - C*V2 = 0`
    /// on the reserved branch rows (ngspice `ltraload.c`, `LTRA_MOD_RG`).
    fn stamp_rg_branch_ac(
        matrix: &mut ComplexMatrix,
        tline: &crate::device::TransmissionLine,
        br1: NodeId,
        br2: NodeId,
    ) {
        let Some(two_port) = tline.ltra_rg_two_port() else {
            return;
        };
        let mut add = |row: NodeId, col: NodeId, value: Value| {
            if row > 0 && col > 0 {
                matrix.add_real(row - 1, col - 1, value);
            }
        };

        add(tline.node1_pos, br1, 1.0);
        add(tline.node1_neg, br1, -1.0);
        add(tline.node2_pos, br2, 1.0);
        add(tline.node2_neg, br2, -1.0);

        add(br1, tline.node1_pos, 1.0);
        add(br1, tline.node1_neg, -1.0);
        add(br1, tline.node2_pos, -two_port.cosh_theta());
        add(br1, tline.node2_neg, two_port.cosh_theta());
        add(br1, br2, two_port.transfer_impedance());

        add(br2, tline.node2_pos, -two_port.transfer_admittance());
        add(br2, tline.node2_neg, two_port.transfer_admittance());
        add(br2, br1, 1.0);
        add(br2, br2, two_port.cosh_theta());
    }

    /// A line's DC two-port `(A, B, C)` in small signal, its rows divided by
    /// `A` as the operating point stamps them: `I1/A + I2 - (C/A)*V2 = 0` and
    /// `V1 - V2/A - (B/A)*I1 = 0` on its branch rows. A TXL card's load at 0
    /// Hz, and a zero-length line's at every frequency.
    fn stamp_txl_branch_ac(
        matrix: &mut ComplexMatrix,
        tline: &crate::device::TransmissionLine,
        br1: NodeId,
        br2: NodeId,
    ) {
        let dc = tline.dc_two_port();
        let mut add = |row: NodeId, col: NodeId, value: Value| {
            if row > 0 && col > 0 {
                matrix.add_real(row - 1, col - 1, value);
            }
        };

        add(tline.node1_pos, br1, 1.0);
        add(tline.node1_neg, br1, -1.0);
        add(tline.node2_pos, br2, 1.0);
        add(tline.node2_neg, br2, -1.0);

        add(br1, br1, dc.sech_theta());
        add(br1, br2, 1.0);
        let shunt = dc.scaled_transfer_admittance();
        if shunt != 0.0 {
            add(br1, tline.node2_pos, -shunt);
            add(br1, tline.node2_neg, shunt);
        }

        add(br2, tline.node1_pos, 1.0);
        add(br2, tline.node1_neg, -1.0);
        add(br2, tline.node2_pos, -dc.sech_theta());
        add(br2, tline.node2_neg, dc.sech_theta());
        add(br2, br1, -dc.scaled_transfer_impedance());
    }

    #[inline]
    fn stamp_imag_two_terminal(
        matrix: &mut ComplexMatrix,
        node_pos: NodeId,
        node_neg: NodeId,
        susceptance: Value,
    ) {
        if node_pos == node_neg {
            return;
        }
        if node_pos > 0 {
            matrix.add_imag(node_pos - 1, node_pos - 1, susceptance);
            if node_neg > 0 {
                matrix.add_imag(node_pos - 1, node_neg - 1, -susceptance);
            }
        }
        if node_neg > 0 {
            if node_pos > 0 {
                matrix.add_imag(node_neg - 1, node_pos - 1, -susceptance);
            }
            matrix.add_imag(node_neg - 1, node_neg - 1, susceptance);
        }
    }

    #[inline]
    fn stamp_xspice_ac_control_partial(
        matrix: &mut ComplexMatrix,
        row: usize,
        connection: &crate::xspice::PortConnection,
        partial: Complex64,
        sign: Value,
        num_nodes: usize,
    ) {
        let signed = partial * sign;
        match connection {
            crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                matrix.add(row, *node - 1, signed);
            }
            crate::xspice::PortConnection::Differential(pos, neg)
            | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                if *pos > 0 {
                    matrix.add(row, *pos - 1, signed);
                }
                if *neg > 0 {
                    matrix.add(row, *neg - 1, -signed);
                }
            }
            crate::xspice::PortConnection::CurrentProbe { branch_ordinal, .. }
            | crate::xspice::PortConnection::BranchCurrent { branch_ordinal }
            | crate::xspice::PortConnection::Hybrid { branch_ordinal, .. }
            | crate::xspice::PortConnection::NamedBranchCurrent {
                branch_ordinal: Some(branch_ordinal),
                ..
            } if *branch_ordinal > 0 => {
                matrix.add(row, num_nodes + *branch_ordinal - 1, signed);
            }
            _ => {}
        }
    }

    fn stamp_xspice_ac_vector_control_partial(
        matrix: &mut ComplexMatrix,
        row: usize,
        connection: &crate::xspice::PortConnection,
        index: usize,
        partial: Complex64,
        sign: Value,
        num_nodes: usize,
    ) {
        let signed = partial * sign;
        match connection {
            crate::xspice::PortConnection::AnalogVector(nodes) => {
                if let Some(node) = nodes.get(index)
                    && *node > 0
                {
                    matrix.add(row, *node - 1, signed);
                }
            }
            crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                let Some(element) = elements.get(index) else {
                    return;
                };
                match element {
                    crate::xspice::AnalogInputConnection::Node(node) if *node > 0 => {
                        matrix.add(row, *node - 1, signed);
                    }
                    crate::xspice::AnalogInputConnection::Differential(pos, neg)
                    | crate::xspice::AnalogInputConnection::VoltageOutput { pos, neg } => {
                        if *pos > 0 {
                            matrix.add(row, *pos - 1, signed);
                        }
                        if *neg > 0 {
                            matrix.add(row, *neg - 1, -signed);
                        }
                    }
                    crate::xspice::AnalogInputConnection::CurrentProbe {
                        branch_ordinal, ..
                    }
                    | crate::xspice::AnalogInputConnection::BranchCurrent { branch_ordinal }
                    | crate::xspice::AnalogInputConnection::Hybrid { branch_ordinal, .. }
                    | crate::xspice::AnalogInputConnection::NamedBranchCurrent {
                        branch_ordinal: Some(branch_ordinal),
                        ..
                    } if *branch_ordinal > 0 => {
                        matrix.add(row, num_nodes + *branch_ordinal - 1, signed);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn xspice_ac_coefficient_is_nonzero(
        instance: &crate::xspice::XspiceInstance,
        output_port: &str,
        output_index: Option<usize>,
        frequency_hz: Value,
        value: Complex64,
    ) -> Result<bool, SimulationError> {
        if !complex_is_finite(value) {
            let element = output_index.map_or_else(String::new, |index| format!("[{index}]"));
            return Err(SimulationError::Circuit(format!(
                "Code-model instance '{}' output '{output_port}{element}' has a non-finite small-signal coefficient ({value}) at {frequency_hz:.16e} Hz",
                instance.name
            )));
        }
        Ok(value != Complex64::new(0.0, 0.0))
    }

    fn stamp_xspice_ac_current_probe(
        circuit: &CircuitData,
        ac_matrix: &mut ComplexMatrix,
        pos: usize,
        neg: usize,
        branch_ordinal: usize,
    ) {
        if branch_ordinal == 0 {
            return;
        }
        let br = circuit.get_branch_matrix_index(branch_ordinal);
        let br_idx = br - 1;
        if pos > 0 {
            ac_matrix.add_real(br_idx, pos - 1, 1.0);
            ac_matrix.add_real(pos - 1, br_idx, 1.0);
        }
        if neg > 0 {
            ac_matrix.add_real(br_idx, neg - 1, -1.0);
            ac_matrix.add_real(neg - 1, br_idx, -1.0);
        }
    }

    #[inline]
    fn stamp_xspice_ac_voltage_branch_topology(
        circuit: &CircuitData,
        ac_matrix: &mut ComplexMatrix,
        branch_ordinal: usize,
        pos: usize,
        neg: usize,
    ) {
        Self::stamp_xspice_ac_current_probe(circuit, ac_matrix, pos, neg, branch_ordinal);
    }

    #[inline]
    fn xspice_ac_current_output_self_conductance(
        port: &crate::xspice::PortSpec,
        conductance: Value,
    ) -> Value {
        match port.default_type {
            crate::xspice::PortType::Current
            | crate::xspice::PortType::DifferentialCurrent
            | crate::xspice::PortType::Conductance
            | crate::xspice::PortType::DifferentialConductance => conductance,
            _ => 0.0,
        }
    }

    #[inline]
    fn stamp_xspice_ac_current_self_conductance(
        ac_matrix: &mut ComplexMatrix,
        pos: usize,
        neg: usize,
        conductance: Value,
    ) {
        if conductance == 0.0 {
            return;
        }
        if pos > 0 {
            ac_matrix.add_real(pos - 1, pos - 1, conductance);
            if neg > 0 {
                ac_matrix.add_real(pos - 1, neg - 1, -conductance);
            }
        }
        if neg > 0 {
            if pos > 0 {
                ac_matrix.add_real(neg - 1, pos - 1, -conductance);
            }
            ac_matrix.add_real(neg - 1, neg - 1, conductance);
        }
    }

    fn stamp_xspice_ac_vector_voltage_controls(
        ac_matrix: &mut ComplexMatrix,
        instance: &crate::xspice::XspiceInstance,
        output_port: &str,
        output_index: usize,
        branch_row: usize,
        frequency_hz: Value,
        num_nodes: usize,
    ) -> Result<(), SimulationError> {
        for (control_port, partial) in
            instance.output_vector_input_ac_partials(output_port, output_index, frequency_hz)
        {
            if !Self::xspice_ac_coefficient_is_nonzero(
                instance,
                output_port,
                Some(output_index),
                frequency_hz,
                partial,
            )? {
                continue;
            }
            if let Some(control_connection) = instance.connection(&control_port) {
                Self::stamp_xspice_ac_control_partial(
                    ac_matrix,
                    branch_row,
                    control_connection,
                    partial,
                    -1.0,
                    num_nodes,
                );
            }
        }
        for (control_port, index, partial) in
            instance.output_vector_input_vector_ac_partials(output_port, output_index, frequency_hz)
        {
            if !Self::xspice_ac_coefficient_is_nonzero(
                instance,
                output_port,
                Some(output_index),
                frequency_hz,
                partial,
            )? {
                continue;
            }
            if let Some(control_connection) = instance.connection(&control_port) {
                Self::stamp_xspice_ac_vector_control_partial(
                    ac_matrix,
                    branch_row,
                    control_connection,
                    index,
                    partial,
                    -1.0,
                    num_nodes,
                );
            }
        }
        Ok(())
    }

    fn stamp_xspice_ac_vector_current_controls(
        ac_matrix: &mut ComplexMatrix,
        instance: &crate::xspice::XspiceInstance,
        port: XspiceAcOutputPort<'_>,
        frequency_hz: Value,
        num_nodes: usize,
    ) -> Result<(), SimulationError> {
        let XspiceAcOutputPort {
            output_port,
            output_index,
            pos,
            neg,
        } = port;
        for (control_port, partial) in
            instance.output_vector_input_ac_partials(output_port, output_index, frequency_hz)
        {
            if !Self::xspice_ac_coefficient_is_nonzero(
                instance,
                output_port,
                Some(output_index),
                frequency_hz,
                partial,
            )? {
                continue;
            }
            let Some(control_connection) = instance.connection(&control_port) else {
                continue;
            };
            if pos > 0 {
                Self::stamp_xspice_ac_control_partial(
                    ac_matrix,
                    pos - 1,
                    control_connection,
                    partial,
                    1.0,
                    num_nodes,
                );
            }
            if neg > 0 {
                Self::stamp_xspice_ac_control_partial(
                    ac_matrix,
                    neg - 1,
                    control_connection,
                    partial,
                    -1.0,
                    num_nodes,
                );
            }
        }
        for (control_port, index, partial) in
            instance.output_vector_input_vector_ac_partials(output_port, output_index, frequency_hz)
        {
            if !Self::xspice_ac_coefficient_is_nonzero(
                instance,
                output_port,
                Some(output_index),
                frequency_hz,
                partial,
            )? {
                continue;
            }
            let Some(control_connection) = instance.connection(&control_port) else {
                continue;
            };
            if pos > 0 {
                Self::stamp_xspice_ac_vector_control_partial(
                    ac_matrix,
                    pos - 1,
                    control_connection,
                    index,
                    partial,
                    1.0,
                    num_nodes,
                );
            }
            if neg > 0 {
                Self::stamp_xspice_ac_vector_control_partial(
                    ac_matrix,
                    neg - 1,
                    control_connection,
                    index,
                    partial,
                    -1.0,
                    num_nodes,
                );
            }
        }
        Ok(())
    }

    fn stamp_xspice_ac_vector_output_element(
        circuit: &CircuitData,
        ac_matrix: &mut ComplexMatrix,
        instance: &crate::xspice::XspiceInstance,
        element: XspiceAcOutputElement<'_>,
        frequency_hz: Value,
        num_nodes: usize,
    ) -> Result<(), SimulationError> {
        let XspiceAcOutputElement {
            port,
            port_idx,
            output_index,
            pos,
            neg,
            output_type,
        } = element;
        let (conductance, _) =
            instance.analog_vector_small_signal_contribution_at(port_idx, output_index);
        let stamp_as_current_output = matches!(
            output_type,
            crate::xspice::PortType::Current
                | crate::xspice::PortType::DifferentialCurrent
                | crate::xspice::PortType::Conductance
                | crate::xspice::PortType::DifferentialConductance
        );
        if stamp_as_current_output {
            let self_conductance =
                Self::xspice_ac_current_output_self_conductance(port, conductance);
            Self::xspice_ac_coefficient_is_nonzero(
                instance,
                &port.name,
                Some(output_index),
                frequency_hz,
                Complex64::new(self_conductance, 0.0),
            )?;
            Self::stamp_xspice_ac_current_self_conductance(ac_matrix, pos, neg, self_conductance);
            Self::stamp_xspice_ac_vector_current_controls(
                ac_matrix,
                instance,
                XspiceAcOutputPort {
                    output_port: &port.name,
                    output_index,
                    pos,
                    neg,
                },
                frequency_hz,
                num_nodes,
            )?;
            return Ok(());
        }
        match output_type {
            crate::xspice::PortType::Voltage
            | crate::xspice::PortType::DifferentialVoltage
            | crate::xspice::PortType::Hybrid
            | crate::xspice::PortType::DifferentialHybrid => {
                let Some(branch_ordinal) =
                    instance.branch_vector_output_ordinal(port_idx, output_index)
                else {
                    return Ok(());
                };
                Self::stamp_xspice_ac_voltage_branch_topology(
                    circuit,
                    ac_matrix,
                    branch_ordinal,
                    pos,
                    neg,
                );
                let branch = circuit.get_branch_matrix_index(branch_ordinal);
                Self::stamp_xspice_ac_vector_voltage_controls(
                    ac_matrix,
                    instance,
                    &port.name,
                    output_index,
                    branch - 1,
                    frequency_hz,
                    num_nodes,
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    fn stamp_xspice_small_signal_ac(
        circuit: &CircuitData,
        ac_matrix: &mut ComplexMatrix,
        frequency_hz: Value,
    ) -> Result<(), SimulationError> {
        let num_nodes = circuit.num_nodes();
        for instance in &circuit.xspice_instances {
            let ports = instance.ports();
            for (pos, neg, branch_ordinal) in instance.current_probe_branches() {
                Self::stamp_xspice_ac_current_probe(circuit, ac_matrix, pos, neg, branch_ordinal);
            }
            for (port_idx, connection) in instance.connections().iter().enumerate() {
                let Some(port) = ports.get(port_idx) else {
                    continue;
                };
                if !matches!(
                    port.direction,
                    crate::xspice::PortDirection::Out | crate::xspice::PortDirection::InOut
                ) {
                    continue;
                }

                if instance.has_analog_vector_small_signal_contributions(port_idx) {
                    match connection {
                        crate::xspice::PortConnection::AnalogVector(nodes) => {
                            for (output_index, node) in nodes.iter().copied().enumerate() {
                                Self::stamp_xspice_ac_vector_output_element(
                                    circuit,
                                    ac_matrix,
                                    instance,
                                    XspiceAcOutputElement {
                                        port,
                                        port_idx,
                                        output_index,
                                        pos: node,
                                        neg: 0,
                                        output_type: port.default_type,
                                    },
                                    frequency_hz,
                                    num_nodes,
                                )?;
                            }
                        }
                        crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                            for (output_index, element) in elements.iter().enumerate() {
                                match element {
                                    crate::xspice::AnalogInputConnection::Node(node) => {
                                        Self::stamp_xspice_ac_vector_output_element(
                                            circuit,
                                            ac_matrix,
                                            instance,
                                            XspiceAcOutputElement {
                                                port,
                                                port_idx,
                                                output_index,
                                                pos: *node,
                                                neg: 0,
                                                output_type: element.output_type(port.default_type),
                                            },
                                            frequency_hz,
                                            num_nodes,
                                        )?;
                                    }
                                    crate::xspice::AnalogInputConnection::Differential(
                                        pos,
                                        neg,
                                    )
                                    | crate::xspice::AnalogInputConnection::VoltageOutput {
                                        pos,
                                        neg,
                                    }
                                    | crate::xspice::AnalogInputConnection::Hybrid {
                                        pos,
                                        neg,
                                        ..
                                    } => {
                                        Self::stamp_xspice_ac_vector_output_element(
                                            circuit,
                                            ac_matrix,
                                            instance,
                                            XspiceAcOutputElement {
                                                port,
                                                port_idx,
                                                output_index,
                                                pos: *pos,
                                                neg: *neg,
                                                output_type: element.output_type(port.default_type),
                                            },
                                            frequency_hz,
                                            num_nodes,
                                        )?;
                                    }
                                    crate::xspice::AnalogInputConnection::CurrentOutput {
                                        pos,
                                        neg,
                                    } => {
                                        Self::stamp_xspice_ac_vector_output_element(
                                            circuit,
                                            ac_matrix,
                                            instance,
                                            XspiceAcOutputElement {
                                                port,
                                                port_idx,
                                                output_index,
                                                pos: *pos,
                                                neg: *neg,
                                                output_type: element.output_type(port.default_type),
                                            },
                                            frequency_hz,
                                            num_nodes,
                                        )?;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                if let crate::xspice::PortConnection::CurrentOutput { pos, neg } = connection {
                    if let Some((conductance, _)) = instance.get_analog_contribution(port_idx) {
                        let self_conductance =
                            Self::xspice_ac_current_output_self_conductance(port, conductance);
                        Self::xspice_ac_coefficient_is_nonzero(
                            instance,
                            &port.name,
                            None,
                            frequency_hz,
                            Complex64::new(self_conductance, 0.0),
                        )?;
                        Self::stamp_xspice_ac_current_self_conductance(
                            ac_matrix,
                            *pos,
                            *neg,
                            self_conductance,
                        );
                    }
                    for (control_port, partial) in
                        instance.output_input_ac_partials(&port.name, frequency_hz)
                    {
                        if !Self::xspice_ac_coefficient_is_nonzero(
                            instance,
                            &port.name,
                            None,
                            frequency_hz,
                            partial,
                        )? {
                            continue;
                        }
                        let Some(control_connection) = instance.connection(&control_port) else {
                            continue;
                        };
                        if *pos > 0 {
                            Self::stamp_xspice_ac_control_partial(
                                ac_matrix,
                                *pos - 1,
                                control_connection,
                                partial,
                                1.0,
                                num_nodes,
                            );
                        }
                        if *neg > 0 {
                            Self::stamp_xspice_ac_control_partial(
                                ac_matrix,
                                *neg - 1,
                                control_connection,
                                partial,
                                -1.0,
                                num_nodes,
                            );
                        }
                    }
                    for (control_port, index, partial) in
                        instance.output_input_vector_ac_partials(&port.name, frequency_hz)
                    {
                        if !Self::xspice_ac_coefficient_is_nonzero(
                            instance,
                            &port.name,
                            None,
                            frequency_hz,
                            partial,
                        )? {
                            continue;
                        }
                        let Some(control_connection) = instance.connection(&control_port) else {
                            continue;
                        };
                        if *pos > 0 {
                            Self::stamp_xspice_ac_vector_control_partial(
                                ac_matrix,
                                *pos - 1,
                                control_connection,
                                index,
                                partial,
                                1.0,
                                num_nodes,
                            );
                        }
                        if *neg > 0 {
                            Self::stamp_xspice_ac_vector_control_partial(
                                ac_matrix,
                                *neg - 1,
                                control_connection,
                                index,
                                partial,
                                -1.0,
                                num_nodes,
                            );
                        }
                    }
                    continue;
                }

                match connection.output_type(port.default_type) {
                    crate::xspice::PortType::Voltage
                    | crate::xspice::PortType::DifferentialVoltage
                    | crate::xspice::PortType::Hybrid
                    | crate::xspice::PortType::DifferentialHybrid => {
                        let Some(branch_ordinal) = instance.branch_ordinal_at(port_idx) else {
                            continue;
                        };
                        let br = circuit.get_branch_matrix_index(branch_ordinal);
                        let br_idx = br - 1;
                        if instance.voltage_output_released(&port.name) {
                            ac_matrix.add_real(br_idx, br_idx, 1.0);
                            continue;
                        }

                        match connection {
                            crate::xspice::PortConnection::Analog(node) => {
                                if *node > 0 {
                                    ac_matrix.add_real(br_idx, *node - 1, 1.0);
                                    ac_matrix.add_real(*node - 1, br_idx, 1.0);
                                }
                            }
                            crate::xspice::PortConnection::Differential(pos, neg)
                            | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                                if *pos > 0 {
                                    ac_matrix.add_real(br_idx, *pos - 1, 1.0);
                                    ac_matrix.add_real(*pos - 1, br_idx, 1.0);
                                }
                                if *neg > 0 {
                                    ac_matrix.add_real(br_idx, *neg - 1, -1.0);
                                    ac_matrix.add_real(*neg - 1, br_idx, -1.0);
                                }
                            }
                            crate::xspice::PortConnection::Hybrid { pos, neg, .. } => {
                                Self::stamp_xspice_ac_voltage_branch_topology(
                                    circuit,
                                    ac_matrix,
                                    branch_ordinal,
                                    *pos,
                                    *neg,
                                );
                            }
                            _ => continue,
                        }

                        for (control_port, partial) in
                            instance.output_input_ac_partials(&port.name, frequency_hz)
                        {
                            if !Self::xspice_ac_coefficient_is_nonzero(
                                instance,
                                &port.name,
                                None,
                                frequency_hz,
                                partial,
                            )? {
                                continue;
                            }
                            if let Some(control_connection) = instance.connection(&control_port) {
                                Self::stamp_xspice_ac_control_partial(
                                    ac_matrix,
                                    br_idx,
                                    control_connection,
                                    partial,
                                    -1.0,
                                    num_nodes,
                                );
                            }
                        }
                        for (control_port, index, partial) in
                            instance.output_input_vector_ac_partials(&port.name, frequency_hz)
                        {
                            if !Self::xspice_ac_coefficient_is_nonzero(
                                instance,
                                &port.name,
                                None,
                                frequency_hz,
                                partial,
                            )? {
                                continue;
                            }
                            if let Some(control_connection) = instance.connection(&control_port) {
                                Self::stamp_xspice_ac_vector_control_partial(
                                    ac_matrix,
                                    br_idx,
                                    control_connection,
                                    index,
                                    partial,
                                    -1.0,
                                    num_nodes,
                                );
                            }
                        }
                    }
                    crate::xspice::PortType::Current
                    | crate::xspice::PortType::DifferentialCurrent
                    | crate::xspice::PortType::Conductance
                    | crate::xspice::PortType::DifferentialConductance => {
                        if let Some((conductance, _)) = instance.get_analog_contribution(port_idx) {
                            let self_conductance =
                                Self::xspice_ac_current_output_self_conductance(port, conductance);
                            Self::xspice_ac_coefficient_is_nonzero(
                                instance,
                                &port.name,
                                None,
                                frequency_hz,
                                Complex64::new(self_conductance, 0.0),
                            )?;
                            match connection {
                                crate::xspice::PortConnection::Analog(node) => {
                                    Self::stamp_xspice_ac_current_self_conductance(
                                        ac_matrix,
                                        *node,
                                        0,
                                        self_conductance,
                                    );
                                }
                                crate::xspice::PortConnection::Differential(pos, neg)
                                | crate::xspice::PortConnection::VoltageOutput { pos, neg }
                                | crate::xspice::PortConnection::CurrentOutput { pos, neg } => {
                                    Self::stamp_xspice_ac_current_self_conductance(
                                        ac_matrix,
                                        *pos,
                                        *neg,
                                        self_conductance,
                                    );
                                }
                                _ => {}
                            }
                        }
                        for (control_port, partial) in
                            instance.output_input_ac_partials(&port.name, frequency_hz)
                        {
                            if !Self::xspice_ac_coefficient_is_nonzero(
                                instance,
                                &port.name,
                                None,
                                frequency_hz,
                                partial,
                            )? {
                                continue;
                            }
                            let Some(control_connection) = instance.connection(&control_port)
                            else {
                                continue;
                            };
                            match connection {
                                crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                                    Self::stamp_xspice_ac_control_partial(
                                        ac_matrix,
                                        *node - 1,
                                        control_connection,
                                        partial,
                                        1.0,
                                        num_nodes,
                                    );
                                }
                                crate::xspice::PortConnection::Differential(pos, neg)
                                | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                                    if *pos > 0 {
                                        Self::stamp_xspice_ac_control_partial(
                                            ac_matrix,
                                            *pos - 1,
                                            control_connection,
                                            partial,
                                            1.0,
                                            num_nodes,
                                        );
                                    }
                                    if *neg > 0 {
                                        Self::stamp_xspice_ac_control_partial(
                                            ac_matrix,
                                            *neg - 1,
                                            control_connection,
                                            partial,
                                            -1.0,
                                            num_nodes,
                                        );
                                    }
                                }
                                crate::xspice::PortConnection::CurrentOutput { pos, neg } => {
                                    if *pos > 0 {
                                        Self::stamp_xspice_ac_control_partial(
                                            ac_matrix,
                                            *pos - 1,
                                            control_connection,
                                            partial,
                                            1.0,
                                            num_nodes,
                                        );
                                    }
                                    if *neg > 0 {
                                        Self::stamp_xspice_ac_control_partial(
                                            ac_matrix,
                                            *neg - 1,
                                            control_connection,
                                            partial,
                                            -1.0,
                                            num_nodes,
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                        for (control_port, index, partial) in
                            instance.output_input_vector_ac_partials(&port.name, frequency_hz)
                        {
                            if !Self::xspice_ac_coefficient_is_nonzero(
                                instance,
                                &port.name,
                                None,
                                frequency_hz,
                                partial,
                            )? {
                                continue;
                            }
                            let Some(control_connection) = instance.connection(&control_port)
                            else {
                                continue;
                            };
                            match connection {
                                crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                                    Self::stamp_xspice_ac_vector_control_partial(
                                        ac_matrix,
                                        *node - 1,
                                        control_connection,
                                        index,
                                        partial,
                                        1.0,
                                        num_nodes,
                                    );
                                }
                                crate::xspice::PortConnection::Differential(pos, neg)
                                | crate::xspice::PortConnection::VoltageOutput { pos, neg }
                                | crate::xspice::PortConnection::CurrentOutput { pos, neg } => {
                                    if *pos > 0 {
                                        Self::stamp_xspice_ac_vector_control_partial(
                                            ac_matrix,
                                            *pos - 1,
                                            control_connection,
                                            index,
                                            partial,
                                            1.0,
                                            num_nodes,
                                        );
                                    }
                                    if *neg > 0 {
                                        Self::stamp_xspice_ac_vector_control_partial(
                                            ac_matrix,
                                            *neg - 1,
                                            control_connection,
                                            index,
                                            partial,
                                            -1.0,
                                            num_nodes,
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    pub(in crate::engine) fn bjt_ac_charge_blocks(
        snapshot: &BjtChargeSnapshot,
        include_delay_branches: bool,
    ) -> BjtAcBlocks {
        let mut blocks = BjtAcBlocks {
            ii: [[0.0; BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
            ie: [[0.0; BJT_EXTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
            ei: [[0.0; BJT_INTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
            ee: [[0.0; BJT_EXTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
            active: false,
        };
        for (index, branch) in snapshot.branches.iter().enumerate() {
            if !branch.is_active()
                || (!include_delay_branches
                    && (index == BJT_DELAY_XF1_BRANCH_INDEX || index == BJT_DELAY_XF2_BRANCH_INDEX))
            {
                continue;
            }
            branch.accumulate_derivatives(
                &mut blocks.ii,
                &mut blocks.ie,
                &mut blocks.ei,
                &mut blocks.ee,
            );
            blocks.active = true;
        }
        blocks
    }

    pub(in crate::engine) fn bjt_ac_excess_phase_blocks(
        bjt: &crate::device::Bjt,
        internal_voltages: &[Value; BJT_INTERNAL_STATE_DIM],
        omega: Value,
    ) -> Result<(Complex64, BjtAcBlocks), SimulationError> {
        let mut blocks = BjtAcBlocks::default();
        let Some((delay, branch)) = bjt.legacy_excess_phase_branch(internal_voltages) else {
            return Ok((Complex64::default(), blocks));
        };
        let angle = omega * delay;
        if !angle.is_finite()
            || branch
                .d_internal
                .iter()
                .chain(&branch.d_external)
                .any(|value| !value.is_finite())
        {
            return Err(SimulationError::Circuit(format!(
                "BJT '{}' PTF excess-phase response is nonfinite at {:.16e} Hz",
                bjt.name,
                omega / (2.0 * PI)
            )));
        }
        branch.accumulate_derivatives(
            &mut blocks.ii,
            &mut blocks.ie,
            &mut blocks.ei,
            &mut blocks.ee,
        );
        blocks.active = true;
        // exp(-j*angle)-1, without cancellation of the real correction
        // at small phase. These blocks use outgoing branch incidence.
        let half_sine = (0.5 * angle).sin();
        Ok((
            Complex64::new(-2.0 * half_sine * half_sine, -angle.sin()),
            blocks,
        ))
    }

    fn stamp_bjt_dynamic_ac(
        matrix: &mut ComplexMatrix,
        bjt: &crate::device::Bjt,
        op_voltages: &[Value],
        omega: Value,
        include_delay_branches: bool,
    ) -> Result<(), SimulationError> {
        // XCJC is attached to the authored base, before externalized RBM.
        // Its collector terminal is a real node, so stamp this branch directly.
        if let Some(charge) = bjt.legacy_external_bc_charge(op_voltages) {
            let admittance = Complex64::new(0.0, omega * charge.capacitance);
            if !admittance.im.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{}' has nonfinite external BC capacitance",
                    bjt.name
                )));
            }
            for (row, sign) in [(charge.nodes[0], 1.0), (charge.nodes[1], -1.0)] {
                for (col, polarity) in [(charge.nodes[0], 1.0), (charge.nodes[1], -1.0)] {
                    if row > 0 && col > 0 {
                        matrix.add(row - 1, col - 1, sign * polarity * admittance);
                    }
                }
            }
        }
        if bjt.mna_promoted() {
            // Promoted BJT: the internal states are matrix unknowns, so each
            // charge branch stamps jw*C directly on its own nodes alongside
            // the promoted static real part - no dense Schur reduction.
            let (branches, internal_voltages, _) = bjt.mna_charge_state_at_solution(op_voltages);
            let external_nodes = [
                bjt.node_collector,
                bjt.node_base,
                bjt.node_emitter,
                bjt.node_substrate,
            ];
            for (branch_idx, branch) in branches.iter().enumerate() {
                if !branch.is_active() {
                    continue;
                }
                if !include_delay_branches
                    && (branch_idx == BJT_DELAY_XF1_BRANCH_INDEX
                        || branch_idx == BJT_DELAY_XF2_BRANCH_INDEX)
                {
                    // Without the xf charges the algebraic xf rows pin vxf2
                    // to Itzf and the delayed-transport correction vanishes
                    // (the pre-xf reduced behavior). ngspice-46 keeps these
                    // charges in AC (vbicacld.c XQxf stamps), so every
                    // production caller passes true; the reduced mode
                    // remains for descriptor-based callers that add charge
                    // terms themselves.
                    continue;
                }

                if !branch.charge.is_finite()
                    || branch
                        .d_internal
                        .iter()
                        .chain(&branch.d_external)
                        .any(|value| !(omega * value).is_finite())
                {
                    return Err(SimulationError::Circuit(format!(
                        "BJT '{}' AC charge {branch_idx} is nonfinite at {} Hz",
                        bjt.name,
                        omega / (2.0 * PI),
                    )));
                }
                let polarity = bjt.charge_branch_polarity(branch_idx);
                let mut stamp_row = |row: NodeId, sign: Value| {
                    let sign = sign * polarity;
                    if row == 0 {
                        return;
                    }
                    for col in 0..BJT_INTERNAL_STATE_DIM {
                        let c = branch.d_internal[col];
                        let col_node = bjt.mna_internal_node(col);
                        if c != 0.0 && col_node > 0 {
                            matrix.add_imag(row - 1, col_node - 1, sign * omega * c);
                        }
                    }
                    for (&c, col_node) in branch
                        .d_external
                        .iter()
                        .zip(external_nodes)
                        .take(BJT_EXTERNAL_STATE_DIM)
                    {
                        if c != 0.0 && col_node > 0 {
                            matrix.add_imag(row - 1, col_node - 1, sign * omega * c);
                        }
                    }
                };

                let pos = branch
                    .pos_internal
                    .map(|idx| bjt.mna_internal_node(idx))
                    .or_else(|| branch.pos_external.map(|idx| external_nodes[idx]));
                let neg = branch
                    .neg_internal
                    .map(|idx| bjt.mna_internal_node(idx))
                    .or_else(|| branch.neg_external.map(|idx| external_nodes[idx]));
                if let Some(row) = pos {
                    stamp_row(row, 1.0);
                }
                if let Some(row) = neg {
                    stamp_row(row, -1.0);
                }
            }
            let (factor, phase) = Self::bjt_ac_excess_phase_blocks(bjt, &internal_voltages, omega)?;
            if phase.active {
                // All promoted rows use global outgoing KCL. Alias mappings
                // retain the same physical branch when a series node collapses.
                let internal_nodes = std::array::from_fn::<_, BJT_INTERNAL_STATE_DIM, _>(|index| {
                    bjt.mna_internal_node(index)
                });
                let mut stamp = |rows: &[NodeId], cols: &[NodeId], block: &[&[Value]]| {
                    for (&row, entries) in rows.iter().zip(block) {
                        for (&col, &value) in cols.iter().zip(*entries) {
                            if row > 0 && col > 0 && value != 0.0 {
                                matrix.add(row - 1, col - 1, factor * value);
                            }
                        }
                    }
                };
                stamp(
                    &internal_nodes,
                    &internal_nodes,
                    &phase.ii.each_ref().map(|row| &row[..]),
                );
                stamp(
                    &internal_nodes,
                    &external_nodes,
                    &phase.ie.each_ref().map(|row| &row[..]),
                );
                stamp(
                    &external_nodes,
                    &internal_nodes,
                    &phase.ei.each_ref().map(|row| &row[..]),
                );
                stamp(
                    &external_nodes,
                    &external_nodes,
                    &phase.ee.each_ref().map(|row| &row[..]),
                );
            }
            return Ok(());
        }

        let [vc, vb, ve, vs] = [
            Self::ac_node_voltage(op_voltages, bjt.node_collector),
            Self::ac_node_voltage(op_voltages, bjt.node_base),
            Self::ac_node_voltage(op_voltages, bjt.node_emitter),
            Self::ac_node_voltage(op_voltages, bjt.node_substrate),
        ];
        let snapshot: BjtChargeSnapshot = bjt.charge_snapshot(vc, vb, ve, vs);
        let BjtAcBlocks {
            ii: c_ii,
            ie: c_ie,
            ei: c_ei,
            ee: c_ee,
            active,
        } = Self::bjt_ac_charge_blocks(&snapshot, include_delay_branches);
        let (phase_factor, phase) =
            Self::bjt_ac_excess_phase_blocks(bjt, &snapshot.reduction.internal_voltages, omega)?;
        if !active && !phase.active {
            return Ok(());
        }

        let s = Complex64::new(0.0, omega);
        // Legacy hidden rows use incoming branch balance, opposite to
        // terminal KCL. Match stamp_legacy_bjt_companion's charge orientation
        // before eliminating the private base-resistance state.
        let internal_s = if bjt.uses_legacy_gummel_poon() { -s } else { s };
        let mut internal =
            [[Complex64::new(0.0, 0.0); BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM];
        for row in 0..BJT_INTERNAL_STATE_DIM {
            for col in 0..BJT_INTERNAL_STATE_DIM {
                internal[row][col] = Complex64::new(snapshot.reduction.g_ii[row][col], 0.0)
                    + internal_s * c_ii[row][col]
                    - phase_factor * phase.ii[row][col];
            }
        }

        let mut y_total =
            [[Complex64::new(0.0, 0.0); BJT_EXTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM];
        for col in 0..BJT_EXTERNAL_STATE_DIM {
            let mut rhs = [Complex64::new(0.0, 0.0); BJT_INTERNAL_STATE_DIM];
            for row in 0..BJT_INTERNAL_STATE_DIM {
                rhs[row] = -(Complex64::new(snapshot.reduction.g_ie[row][col], 0.0)
                    + internal_s * c_ie[row][col]
                    - phase_factor * phase.ie[row][col]);
            }

            let solution = crate::numerics::solve_small_dense(&internal, &rhs, BJT_INTERNAL_STATE_DIM)
                .ok_or_else(|| SimulationError::Circuit(format!(
                    "BJT '{}' AC private-state reduction failed at {:.16e} Hz: singular, nonfinite or unresolved internal system",
                    bjt.name, omega / (2.0 * PI)
                )))?;

            for row in 0..BJT_EXTERNAL_STATE_DIM {
                let mut value = Complex64::new(snapshot.reduction.g_ee[row][col], 0.0)
                    + s * c_ee[row][col]
                    + phase_factor * phase.ee[row][col];
                for idx in 0..BJT_INTERNAL_STATE_DIM {
                    value += (Complex64::new(snapshot.reduction.g_ei[row][idx], 0.0)
                        + s * c_ei[row][idx]
                        + phase_factor * phase.ei[row][idx])
                        * solution[idx];
                }
                if !value.re.is_finite() || !value.im.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "BJT '{}' AC private-state reduction produced a nonfinite admittance at {:.16e} Hz",
                        bjt.name,
                        omega / (2.0 * PI)
                    )));
                }
                y_total[row][col] = value;
            }
        }

        let mut base_static = snapshot.reduction.g_reduced;
        bjt.project_legacy_tied_terminal_system(
            &mut y_total,
            &mut [Complex64::default(); BJT_EXTERNAL_STATE_DIM],
        );
        bjt.project_legacy_tied_terminal_system(
            &mut base_static,
            &mut [0.0; BJT_EXTERNAL_STATE_DIM],
        );
        let nodes = [
            bjt.node_collector,
            bjt.node_base,
            bjt.node_emitter,
            bjt.node_substrate,
        ];
        for row in 0..BJT_EXTERNAL_STATE_DIM {
            for col in 0..BJT_EXTERNAL_STATE_DIM {
                let delta = y_total[row][col] - Complex64::new(base_static[row][col], 0.0);
                if !delta.re.is_finite() || !delta.im.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "BJT '{}' AC private-state reduction produced a nonfinite correction at {:.16e} Hz",
                        bjt.name,
                        omega / (2.0 * PI)
                    )));
                }
                if delta.norm() > 0.0 && nodes[row] > 0 && nodes[col] > 0 {
                    matrix.add(nodes[row] - 1, nodes[col] - 1, delta);
                }
            }
        }
        Ok(())
    }

    #[inline]
    fn stamp_nonlinear_small_signal_real(
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        op_voltages: &[Value],
        frequency_hz: Value,
        physical_analysis: SmallSignalAnalysisKind,
        include_reduced_dynamic_stamps: bool,
    ) -> Result<(), SimulationError> {
        // The analysis identity remains part of this shared stamping contract
        // even when neither Verilog-A backend is compiled into the build.
        let _ = physical_analysis;

        struct AcRealStamper<'a> {
            matrix: &'a mut ComplexMatrix,
        }

        impl MatrixStamper for AcRealStamper<'_> {
            #[inline]
            fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
                if row > 0 && col > 0 {
                    self.matrix.add_real(row - 1, col - 1, value);
                }
            }

            #[inline]
            fn stamp_rhs(&mut self, _index: NodeId, _value: Value) {
                // AC uses only Jacobian matrix terms from nonlinear devices.
            }
        }

        let mut stamper = AcRealStamper { matrix };
        let mut rhs_dummy: [Value; 0] = [];
        circuit
            .diodes
            .stamp_all(&mut stamper, &mut rhs_dummy, op_voltages);
        for bjt in &circuit.bjts.devices {
            bjt.stamp_small_signal_ac(op_voltages, &mut stamper);
        }
        circuit
            .mosfets
            .stamp_all(&mut stamper, &mut rhs_dummy, op_voltages);
        circuit
            .b3soi
            .stamp_all(&mut stamper, &mut rhs_dummy, op_voltages);
        circuit
            .b3soi_fd
            .stamp_all(&mut stamper, &mut rhs_dummy, op_voltages);
        circuit
            .b3soi_pd
            .stamp_all(&mut stamper, &mut rhs_dummy, op_voltages);
        // BSIM3: the DC linearization at the operating point is the real
        // part of the small-signal admittance (b3acld.c stamps the same
        // gm/gds/gmbs/gbd/gbs/substrate-current groups as the DC load).
        for dev in &circuit.bsim3v3.devices {
            if dev.uses_ac_nqs() && !include_reduced_dynamic_stamps {
                // PZ allocates and stamps the complete finite-state response.
                continue;
            }
            dev.stamp_nonlinear(op_voltages, &mut stamper, &mut rhs_dummy);
            if dev.uses_trnqs() && !dev.uses_ac_nqs() {
                // b3acld.c retains the transient charge-deficit relaxation
                // when ACNQSMOD does not override it. ag0=0 extracts its
                // static Jacobian; storage is stamped on the imaginary axis.
                let (charge, mode) = dev.charge_at_with_probe(op_voltages, true);
                dev.stamp_trnqs_charge_companion_with_probe(
                    &charge,
                    mode,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    op_voltages,
                    &mut stamper,
                    true,
                );
            }
        }
        // BSIM4: identical discipline (b4acld.c repeats the DC
        // conductance groups, GIDL/GISL included, on the real axis).
        for dev in &circuit.bsim4v8.devices {
            if !dev.uses_ac_nqs() || include_reduced_dynamic_stamps {
                dev.stamp_nonlinear(op_voltages, &mut stamper, &mut rhs_dummy);
            }
        }
        // A VDMOS keeps its GMIN conductances in small signal only where its
        // dialect's simulator does: ngspice's body-diode GMIN, none of QSPICE's.
        for vdmos in &circuit.vdmoses.devices {
            vdmos.stamp_small_signal_ac(op_voltages, &mut stamper);
        }
        for jfet in &circuit.jfets {
            jfet.stamp_small_signal_ac(op_voltages, frequency_hz, &mut stamper)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "JFET '{}' AC feedback failed at {frequency_hz:.16e} Hz: {error}",
                        jfet.name
                    ))
                })?;
        }
        for sw in &circuit.vswitches {
            sw.stamp_nonlinear(op_voltages, &mut stamper, &mut rhs_dummy);
        }
        for sw in &circuit.iswitches {
            sw.stamp_nonlinear(op_voltages, &mut stamper, &mut rhs_dummy);
        }
        for sw in &circuit.generic_switches {
            sw.stamp_small_signal_ac(&mut stamper);
        }
        #[cfg(feature = "veriloga")]
        {
            // Pole-zero (the fill without reduced dynamic stamps) takes every
            // runtime device and host analog half through its exact
            // descriptor instead, so none of them is stamped here.
            let complex_stamps = include_reduced_dynamic_stamps;
            let analysis = physical_analysis.runtime_code();
            let mut add = |row, col, real, imag| matrix.add(row, col, Complex64::new(real, imag));
            // Each runtime device's admittance is measured once per operating
            // point from its compiled model; every frequency point after the
            // first only scales and adds. Nested ddt/idt, Laplace, Zi and
            // absdelay operators keep their cross-component terms.
            let devices = circuit.veriloga_devices();
            if complex_stamps && !devices.is_empty() {
                let models = devices
                    .small_signal_models(analysis, op_voltages)
                    .map_err(SimulationError::Circuit)?;
                for (device, model) in devices.iter().zip(models.iter()) {
                    model.stamp(frequency_hz, &mut add).map_err(|err| {
                        SimulationError::Circuit(format!(
                            "Verilog-A device '{}' small-signal stamping failed: {err}",
                            device.name
                        ))
                    })?;
                }
            }
            // A mixed module's analog half linearizes the same way (S2,
            // S5(a)).
            if complex_stamps {
                for host in &circuit.mixed_signal_hosts {
                    let models = host
                        .small_signal_model(analysis, circuit.veriloga_point_time, op_voltages)
                        .map_err(SimulationError::Circuit)?;
                    for model in models.iter() {
                        model.stamp(frequency_hz, &mut add).map_err(|err| {
                            SimulationError::Circuit(format!(
                                "mixed Verilog-AMS instance '{}' small-signal stamping failed: {err}",
                                host.instance_name()
                            ))
                        })?;
                    }
                }
            }
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if circuit.has_generated_veriloga_devices() {
            circuit
                .generated_veriloga_devices()
                .stamp_small_signal_all(
                    matrix,
                    op_voltages,
                    circuit.num_nodes(),
                    crate::device::veriloga_builtins::GeneratedFrequency::from_hz(frequency_hz),
                    circuit.veriloga_point_time,
                    physical_analysis.generated_kind(),
                    circuit.generated_simulation_parameters,
                )
                .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        }
        Ok(())
    }

    #[inline]
    fn stamp_nonlinear_capacitances(
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        op_voltages: &[Value],
        omega: Value,
    ) {
        // Diode junction capacitance Cj(Vd) + diffusion capacitance.
        for diode in &circuit.diodes.devices {
            let va = Self::ac_node_voltage(op_voltages, diode.node_anode);
            let vc = Self::ac_node_voltage(op_voltages, diode.node_cathode);
            let c = diode.junction_capacitance(diode.voltage_at(va, vc));
            if c.is_finite() && c > 0.0 {
                Self::stamp_imag_two_terminal(
                    matrix,
                    diode.node_anode,
                    diode.node_cathode,
                    omega * c,
                );
            }
        }

        // JFET gate-source and gate-drain depletion capacitances.
        for jfet in &circuit.jfets {
            let vd = Self::ac_node_voltage(op_voltages, jfet.drain);
            let vg = Self::ac_node_voltage(op_voltages, jfet.gate);
            let vs = Self::ac_node_voltage(op_voltages, jfet.source);
            let (cgs, cgd, cds) =
                jfet.ac_capacitances(vg - vs, vg - vd, jfet.analysis_temperature());
            let [cs, cd] = jfet.gate_charge_nodes();

            if cgs.is_finite() && cgs > 0.0 {
                Self::stamp_imag_two_terminal(matrix, jfet.gate, cs, omega * cgs);
            }
            if cgd.is_finite() && cgd > 0.0 {
                Self::stamp_imag_two_terminal(matrix, jfet.gate, cd, omega * cgd);
            }
            if cds.is_finite() && cds > 0.0 {
                Self::stamp_imag_two_terminal(matrix, jfet.drain, jfet.source, omega * cds);
            }
        }

        // VDMOS gate, drain-source, and body-junction capacitances at the operating point.
        for vdmos in &circuit.vdmoses.devices {
            if vdmos.xyce_level18 {
                continue;
            }
            let drain = vdmos.drain_int.unwrap_or(vdmos.drain);
            let source = vdmos.source_int.unwrap_or(vdmos.source);
            // `Vdmos::capacitances` consumes the polarity-normalized charge
            // biases used by the transient path.  Feeding physical terminal
            // voltages directly happens to be correct for N-channel parts,
            // but reverses the nonlinear Cgd law for P-channel parts and
            // selects CGDMAX under reverse drain bias.  Reuse the canonical
            // charge-coordinate conversion so AC and transient linearize the
            // same physical device.
            let (vgs, _vgd, _vgb, vds) = vdmos.transient_charge_branch_voltages_at(op_voltages);
            let (cgs, cgd, cds) = vdmos.capacitances(vgs, vds);
            let cgb = vdmos.gate_bulk_capacitance();
            let (vbs, vbd) = vdmos.body_charge_branch_voltages_at(op_voltages);
            let (_, cbs) = vdmos.body_source_charge_and_capacitance_at(vbs);
            let (_, cbd) = vdmos.body_drain_charge_and_capacitance_at(vbd);
            let d1_vds = vdmos.d1_charge_branch_voltage_at(op_voltages);
            let (_, cd1) = vdmos.d1_charge_and_capacitance_at(d1_vds);

            // The gate capacitances hang from the internal gate behind RG.
            let gate = vdmos.gate_prime();
            if cgs.is_finite() && cgs > 0.0 {
                Self::stamp_imag_two_terminal(matrix, gate, source, omega * cgs);
            }
            if cgd.is_finite() && cgd > 0.0 {
                Self::stamp_imag_two_terminal(matrix, gate, drain, omega * cgd);
            }
            if cgb.is_finite() && cgb > 0.0 {
                Self::stamp_imag_two_terminal(matrix, gate, vdmos.bulk, omega * cgb);
            }
            if cds.is_finite() && cds > 0.0 {
                Self::stamp_imag_two_terminal(matrix, drain, source, omega * cds);
            }
            if cbs.is_finite() && cbs > 0.0 {
                let (pos, neg) = vdmos.body_source_charge_nodes();
                Self::stamp_imag_two_terminal(matrix, pos, neg, omega * cbs);
            }
            if cbd.is_finite() && cbd > 0.0 {
                let (pos, neg) = vdmos.body_drain_charge_nodes();
                Self::stamp_imag_two_terminal(matrix, pos, neg, omega * cbd);
            }
            if cd1.is_finite() && cd1 > 0.0 {
                let (pos, neg) = vdmos.d1_charge_nodes();
                Self::stamp_imag_two_terminal(matrix, pos, neg, omega * cd1);
            }
        }
    }

    #[inline]
    fn stamp_bsim3_ac_nqs_corrections(
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        op_voltages: &[Value],
        omega: Value,
    ) {
        if circuit.bsim3v3.is_empty() {
            return;
        }
        for dev in &circuit.bsim3v3.devices {
            if !dev.uses_ac_nqs() {
                continue;
            }
            // b3acld.c anchors the transient deficit coordinate when the
            // AC-only model overrides NQSMOD. Leaving it empty is singular.
            if dev.node_charge_deficit != 0 {
                matrix.add_real(
                    dev.node_charge_deficit - 1,
                    dev.node_charge_deficit - 1,
                    dev.multiplier,
                );
            }
            let (charge, mode) = dev.charge_at(op_voltages);
            dev.stamp_ac_nqs_correction(&charge, mode, omega, |row, col, value| {
                if row > 0 && col > 0 {
                    matrix.add(row - 1, col - 1, value);
                }
            });
        }
    }

    #[inline]
    fn stamp_bsim4_ac_nqs_corrections(
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        op_voltages: &[Value],
        omega: Value,
    ) {
        if omega == 0.0 || circuit.bsim4v8.is_empty() {
            return;
        }
        for dev in &circuit.bsim4v8.devices {
            if !dev.uses_ac_nqs() {
                continue;
            }
            let (charge, mode) = dev.charge_at(op_voltages);
            dev.stamp_ac_nqs_correction(&charge, mode, omega, |row, col, value| {
                if row > 0 && col > 0 {
                    matrix.add(row - 1, col - 1, value);
                }
            });
        }
    }

    #[inline]
    fn stamp_bsim4_trnqs_ac_charge_node_anchors(
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        include_reduced_dynamic_stamps: bool,
    ) {
        if circuit.bsim4v8.is_empty() {
            return;
        }
        for dev in &circuit.bsim4v8.devices {
            if dev.uses_ac_nqs() && !include_reduced_dynamic_stamps {
                continue;
            }
            dev.stamp_trnqs_ac_charge_node_anchor_delta(|row, col, value| {
                if row > 0 && col > 0 {
                    matrix.add(row - 1, col - 1, value);
                }
            });
        }
    }

    #[inline]
    fn stamp_imag_matrix_entry(matrix: &mut ComplexMatrix, row: NodeId, col: NodeId, value: Value) {
        if row > 0 && col > 0 {
            matrix.add_imag(row - 1, col - 1, value);
        }
    }

    #[inline]
    fn stamp_jfet_ac_imag_feedback(
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        op_voltages: &[Value],
        frequency_hz: Value,
    ) -> Result<(), SimulationError> {
        for jfet in &circuit.jfets {
            let Some((xgm, xgds)) = jfet
                .ac_imag_feedback_terms_at_frequency(op_voltages, frequency_hz)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "JFET '{}' AC feedback failed at {frequency_hz:.16e} Hz: {error}",
                        jfet.name
                    ))
                })?
            else {
                continue;
            };

            let nodes = [jfet.drain, jfet.gate, jfet.source];
            let jacobian =
                crate::device::Jfet::terminal_jacobian(nodes, xgm, xgds, 0.0, 0.0, 0.0, 0.0);
            for (row, &node) in nodes.iter().enumerate() {
                for (column, &other) in nodes.iter().enumerate() {
                    Self::stamp_imag_matrix_entry(matrix, node, other, jacobian[row][column]);
                }
            }
        }
        Ok(())
    }

    /// Refill a complex AC workspace in place for one frequency. The
    /// workspace keeps its sparsity pattern and shared symbolic
    /// factorization across calls, so a sweep pays the structure cost once
    /// instead of once per point.
    /// PZ disables reduced dynamic stamps and supplies the explicit VBIC and
    /// AC-only BSIM3/BSIM4 descriptor states after assembling this base operator.
    pub(super) fn try_fill_small_signal_matrix_with_vbic_delay_mode(
        circuit: &CircuitData,
        ac_matrix: &mut ComplexMatrix,
        op_voltages: &[Value],
        frequency: SmallSignalFrequency,
        physical_analysis: SmallSignalAnalysisKind,
        include_reduced_dynamic_stamps: bool,
        include_vbic_delay_branches: bool,
    ) -> Result<(), SimulationError> {
        circuit.resistors.validate_ac_overrides()?;
        let has_nonlinear = circuit.has_nonlinear_devices();
        let SmallSignalFrequency {
            omega,
            hertz: frequency_hz,
        } = frequency;
        ac_matrix.clear_values();

        // Stamp resistors (real conductance)
        for (r_idx, stamp) in circuit.resistors.stamps.iter().enumerate() {
            if stamp.pp.row == stamp.nn.row {
                continue;
            }
            let g = circuit.resistors.small_signal_conductance(r_idx);

            if stamp.pp.row > 0 && stamp.pp.col > 0 {
                ac_matrix.add_real(stamp.pp.row - 1, stamp.pp.col - 1, g);
            }
            if stamp.pn.row > 0 && stamp.pn.col > 0 {
                ac_matrix.add_real(stamp.pn.row - 1, stamp.pn.col - 1, -g);
            }
            if stamp.np.row > 0 && stamp.np.col > 0 {
                ac_matrix.add_real(stamp.np.row - 1, stamp.np.col - 1, -g);
            }
            if stamp.nn.row > 0 && stamp.nn.col > 0 {
                ac_matrix.add_real(stamp.nn.row - 1, stamp.nn.col - 1, g);
            }
        }
        let small_signal_shunt =
            circuit.global_shunt_conductance - circuit.large_signal_shunt_conductance;
        if small_signal_shunt != 0.0 {
            for index in 0..circuit.num_nodes() {
                if circuit.has_global_shunt_at(index) {
                    ac_matrix.add_real(index, index, small_signal_shunt);
                }
            }
        }

        // Native LTRA/TXL lines own their port branches. Scalar delays
        // use the private pair reserved when the AC topology was built.
        for tline in &circuit.tlines {
            if let Some((br1, br2)) = tline.zero_length_branch_matrix_indices() {
                // Xyce's zero-length RC/RG special cases are exact ideal
                // through connections in small signal as well as transient.
                Self::stamp_txl_branch_ac(ac_matrix, tline, br1, br2);
                continue;
            }
            if let Some((br1, br2)) = tline.rg_branch_matrix_indices() {
                Self::stamp_rg_branch_ac(ac_matrix, tline, br1, br2);
                continue;
            }
            if let Some((br1, br2)) = tline.ltra_branch_matrix_indices() {
                if omega == 0.0 {
                    Self::stamp_txl_branch_ac(ac_matrix, tline, br1, br2);
                } else if !Self::stamp_ltra_branch_ac(ac_matrix, tline, br1, br2, omega) {
                    return Err(SimulationError::Circuit(format!(
                        "LTRA '{}' has invalid distributed parameters at {frequency_hz} Hz",
                        tline.name
                    )));
                }
                continue;
            }
            // A TXL card is its exact RLGC line in small signal, whichever
            // runtime its transient uses. ngspice's own TXL AC is its DC load
            // at every frequency (TXLload under MODEDC).
            let txl_rows = tline.txl_branch_matrix_indices();
            let txl_line = tline.txl_line_totals();
            if txl_rows.is_some() || txl_line.is_some() {
                let (br1, br2) = txl_rows
                    .or_else(|| tline.branch_matrix_indices())
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Transmission line '{}' has no reserved AC port rows",
                            tline.name
                        ))
                    })?;
                match txl_line {
                    Some(totals) if omega != 0.0 => {
                        if !Self::stamp_rlgc_line_ac(ac_matrix, tline, br1, br2, omega, totals) {
                            return Err(SimulationError::Circuit(format!(
                                "TXL '{}' has invalid distributed parameters at {frequency_hz} Hz",
                                tline.name
                            )));
                        }
                    }
                    _ => Self::stamp_txl_branch_ac(ac_matrix, tline, br1, br2),
                }
                continue;
            }
            let (br1, br2) = tline.branch_matrix_indices().ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Transmission line '{}' has no reserved AC port rows",
                    tline.name
                ))
            })?;
            let y0 = Complex64::new(tline.z0.recip(), 0.0);
            let propagation = delay_phasor(frequency_hz, tline.td) * tline.attenuation();
            Self::stamp_line_waves(ac_matrix, tline, br1, br2, y0, propagation);
        }

        // N-ports. A block built with its rational model's realisation, as
        // a time-domain analysis builds it, runs that realisation: its
        // constant entries here, its states' capacitors with the
        // capacitors. Pole-zero and the analyses around a PSS orbit split
        // this matrix into G and C, which a file's data at one frequency
        // cannot be. Every other block reads its file's scattering matrix at
        // this frequency.
        for port in &circuit.nports {
            if let Some(time_domain) = &port.time_domain {
                circuit.nport_realisation_entries(port, time_domain, |row, col, value| {
                    ac_matrix.add_real(row, col, value);
                });
                continue;
            }
            let scattering = port.scattering(frequency_hz);
            let (dv, di) = port.branch_rows(&scattering);
            circuit.nport_entries(port, &dv, &di, |row, col, value| {
                ac_matrix.add(row, col, value);
            });
        }

        // Nonlinear device Jacobian (real part) evaluated at DC operating point.
        if has_nonlinear {
            Self::stamp_nonlinear_small_signal_real(
                ac_matrix,
                circuit,
                op_voltages,
                frequency_hz,
                physical_analysis,
                include_reduced_dynamic_stamps,
            )?;
            for bjt in &circuit.bjts.devices {
                if include_reduced_dynamic_stamps || bjt.uses_legacy_gummel_poon() {
                    Self::stamp_bjt_dynamic_ac(
                        ac_matrix,
                        bjt,
                        op_voltages,
                        omega,
                        include_vbic_delay_branches,
                    )?;
                }
            }
        }

        // Stamp capacitors: jω*dQ/dx. Ordinary capacitors reduce to jωC;
        // expression-valued devices also carry their bias-dependent external
        // charge derivatives.
        for (i, stamp) in circuit.capacitors.stamps.iter().enumerate() {
            if circuit.capacitors.is_held_at(i, omega) {
                continue;
            }
            if circuit.capacitors.value_expression(i).is_some() {
                for &(column, dqdx) in &circuit.capacitors.small_signal_charge_partials[i] {
                    let omega_dqdx = omega * dqdx;
                    if stamp.pp.row > 0 && stamp.pp.row != stamp.nn.row {
                        ac_matrix.add_imag(stamp.pp.row - 1, column, omega_dqdx);
                    }
                    if stamp.nn.row > 0 && stamp.pp.row != stamp.nn.row {
                        ac_matrix.add_imag(stamp.nn.row - 1, column, -omega_dqdx);
                    }
                    if let Some(branch_ordinal) = circuit.capacitors.ic_branch_indices[i] {
                        let branch = circuit.get_branch_matrix_index(branch_ordinal) - 1;
                        ac_matrix.add_imag(branch, column, -omega_dqdx);
                    }
                }
                continue;
            }
            let c = circuit
                .capacitors
                .effective_capacitances
                .get(i)
                .copied()
                .unwrap_or(0.0);
            let jwc = omega * c;

            if let Some((row, scale)) = circuit.capacitors.ac_current_row(i) {
                // I - jωC(Vp - Vn) = 0. A separate current keeps small
                // susceptances out of the rounded jωC diagonal at p and n.
                // Scale the equation to the weak load before the solver
                // balances voltage columns, or those columns can still
                // lose their independent pivots. I itself stays in amperes.
                let scale = if omega == 0. { 1. } else { scale };
                let scaled = omega * (scale * c);
                ac_matrix.add_real(stamp.pp.row - 1, row, 1.);
                ac_matrix.add_real(stamp.nn.row - 1, row, -1.);
                ac_matrix.add_imag(row, stamp.pp.row - 1, -scaled);
                ac_matrix.add_imag(row, stamp.nn.row - 1, scaled);
                ac_matrix.add_real(row, row, scale);
                continue;
            }
            Self::stamp_imag_two_terminal(ac_matrix, stamp.pp.row, stamp.nn.row, jwc);
            if stamp.pp.row != stamp.nn.row
                && let Some(branch_ordinal) = circuit.capacitors.ic_branch_indices[i]
            {
                let branch = circuit.get_branch_matrix_index(branch_ordinal) - 1;
                if stamp.pp.row > 0 {
                    ac_matrix.add_imag(branch, stamp.pp.row - 1, -jwc);
                }
                if stamp.nn.row > 0 {
                    ac_matrix.add_imag(branch, stamp.nn.row - 1, jwc);
                }
            }
        }
        // The extra branch allocated for a Xyce capacitor IC becomes the
        // small-signal lead-current observation equation. Its unit diagonal
        // combines with the -jωC/+jωC branch-row terms stamped above.
        for (i, &branch) in circuit.capacitors.ic_branch_indices.iter().enumerate() {
            let Some(ordinal) = branch else {
                continue;
            };
            let row = circuit.get_branch_matrix_index(ordinal) - 1;
            if circuit.capacitors.is_held_at(i, omega) {
                // V(p) - V(n) stays, and the branch carries what that takes.
                let stamp = &circuit.capacitors.stamps[i];
                for (terminal, sign) in [(stamp.pp.row, 1.0), (stamp.nn.row, -1.0)] {
                    if terminal > 0 {
                        ac_matrix.add_real(row, terminal - 1, sign);
                        ac_matrix.add_real(terminal - 1, row, sign);
                    }
                }
            } else if circuit.capacitors.ac_current_row(i).is_none() {
                ac_matrix.add_real(row, row, 1.0);
            }
        }

        // Nonlinear semiconductor junction capacitances at the operating point.
        if has_nonlinear {
            Self::stamp_nonlinear_capacitances(ac_matrix, circuit, op_voltages, omega);
            Self::stamp_jfet_ac_imag_feedback(ac_matrix, circuit, op_voltages, frequency_hz)?;
        }

        // Stamp the legacy BSIM charge Jacobian or classic Meyer capacitances.
        for mos in &circuit.mosfets.devices {
            let ng = mos.node_gate;
            let nd = mos.node_drain;
            let ns = mos.node_source;
            let nb = mos.node_bulk;

            let (vgs_eval, vds_eval, vbs_eval) = mos.eval_branch_voltages_at(op_voltages);
            if let Some(charge) = mos.legacy_gate_charge_at(vgs_eval, vds_eval, vbs_eval) {
                mos.stamp_legacy_gate_charge(
                    &charge,
                    omega,
                    [0.0; 3],
                    [0.0; 3],
                    &mut AcImagStamper { matrix: ac_matrix },
                );
            } else {
                let (cgs, cgd, cgb) = mos.ac_capacitances_at(vgs_eval, vds_eval, vbs_eval);
                Self::stamp_imag_two_terminal(ac_matrix, ng, ns, omega * cgs);
                Self::stamp_imag_two_terminal(ac_matrix, ng, nd, omega * cgd);
                Self::stamp_imag_two_terminal(ac_matrix, ng, nb, omega * cgb);
            }
            let (_, cbs) = mos.body_source_junction_charge_and_capacitance_at(vbs_eval);
            if cbs.is_finite() && cbs > 0.0 {
                let (pos, neg) = mos.body_source_charge_nodes();
                Self::stamp_imag_two_terminal(ac_matrix, pos, neg, omega * cbs);
            }

            let (_, cbd) = mos.body_drain_junction_charge_and_capacitance_at(vds_eval, vbs_eval);
            if cbd.is_finite() && cbd > 0.0 {
                let (pos, neg) = mos.body_drain_charge_nodes();
                Self::stamp_imag_two_terminal(ac_matrix, pos, neg, omega * cbd);
            }
        }

        // B3SOI/BSIM3/BSIM4 coupled capacitance matrices: the mode-assembled
        // gc** blocks evaluated at the operating point, times jw — exactly the
        // xc*** entries of each model's AC load path (nqsMod = 0 for BSIM4).
        if omega != 0.0
            && (!circuit.b3soi.is_empty()
                || !circuit.b3soi_fd.is_empty()
                || !circuit.b3soi_pd.is_empty()
                || !circuit.bsim3v3.is_empty()
                || !circuit.bsim4v8.is_empty())
        {
            let mut stamper = AcImagStamper { matrix: ac_matrix };
            for dev in &circuit.b3soi.devices {
                if dev.charges_suppressed() {
                    continue;
                }
                let charge = dev.charge_at(op_voltages);
                dev.stamp_charge_companion(
                    &charge,
                    omega,
                    SoiCompanionCurrents {
                        cqg: 0.0,
                        cqb: 0.0,
                        cqd: 0.0,
                        cqe: 0.0,
                        cqth: 0.0,
                    },
                    op_voltages,
                    &mut stamper,
                );
            }
            for dev in &circuit.b3soi_fd.devices {
                if dev.charges_suppressed() {
                    continue;
                }
                let charge = dev.charge_at(op_voltages);
                dev.stamp_charge_companion(
                    &charge,
                    omega,
                    SoiCompanionCurrents {
                        cqg: 0.0,
                        cqb: 0.0,
                        cqd: 0.0,
                        cqe: 0.0,
                        cqth: 0.0,
                    },
                    op_voltages,
                    &mut stamper,
                );
            }
            for dev in &circuit.b3soi_pd.devices {
                if dev.charges_suppressed() {
                    continue;
                }
                let charge = dev.charge_at(op_voltages);
                dev.stamp_charge_companion(
                    &charge,
                    omega,
                    SoiCompanionCurrents {
                        cqg: 0.0,
                        cqb: 0.0,
                        cqd: 0.0,
                        cqe: 0.0,
                        cqth: 0.0,
                    },
                    op_voltages,
                    &mut stamper,
                );
            }
            for dev in &circuit.bsim3v3.devices {
                if dev.uses_ac_nqs() && !include_reduced_dynamic_stamps {
                    continue;
                }
                let (charge, mode) = dev.charge_at_with_probe(op_voltages, true);
                if dev.uses_trnqs() && !dev.uses_ac_nqs() {
                    dev.stamp_trnqs_charge_matrix(&charge, mode, omega, &mut stamper);
                } else {
                    let gc = crate::device::Bsim3v3Device::charge_matrix(&charge, mode);
                    dev.stamp_charge_matrix(&gc, omega, &mut stamper);
                }
            }
            for dev in &circuit.bsim4v8.devices {
                if dev.uses_ac_nqs() && !include_reduced_dynamic_stamps {
                    continue;
                }
                let (charge, mode) = dev.charge_at(op_voltages);
                dev.stamp_ac_charge_matrix(&charge, mode, omega, &mut stamper);
            }
        }
        if include_reduced_dynamic_stamps {
            Self::stamp_bsim3_ac_nqs_corrections(ac_matrix, circuit, op_voltages, omega);
            Self::stamp_bsim4_ac_nqs_corrections(ac_matrix, circuit, op_voltages, omega);
        }
        Self::stamp_bsim4_trnqs_ac_charge_node_anchors(
            ac_matrix,
            circuit,
            include_reduced_dynamic_stamps,
        );

        // Voltage sources for AC (MNA branch equations)
        for i in 0..circuit.voltage_sources.len() {
            let np = circuit.voltage_sources.node_pos[i];
            let nn = circuit.voltage_sources.node_neg[i];
            let br_ordinal = circuit.voltage_sources.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);

            if np > 0 {
                ac_matrix.add_real(br - 1, np - 1, 1.0);
                ac_matrix.add_real(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                ac_matrix.add_real(br - 1, nn - 1, -1.0);
                ac_matrix.add_real(nn - 1, br - 1, -1.0);
            }
        }

        // Branch-form resistors for AC:
        // V(np)-V(nn)-R_ac*I = 0.
        for i in 0..circuit.resistor_branches.len() {
            let np = circuit.resistor_branches.node_pos[i];
            let nn = circuit.resistor_branches.node_neg[i];
            let br_ordinal = circuit.resistor_branches.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);
            let resistance = circuit.resistor_branches.small_signal_resistances[i];

            if np > 0 && np != nn {
                ac_matrix.add_real(br - 1, np - 1, 1.0);
                ac_matrix.add_real(np - 1, br - 1, 1.0);
            }
            if nn > 0 && np != nn {
                ac_matrix.add_real(br - 1, nn - 1, -1.0);
                ac_matrix.add_real(nn - 1, br - 1, -1.0);
            }
            ac_matrix.add_real(br - 1, br - 1, -resistance);
        }

        // Inductors for AC:
        // V(np)-V(nn)-jωL*I = 0
        for i in 0..circuit.inductors.len() {
            let np = circuit.inductors.node_pos[i];
            let nn = circuit.inductors.node_neg[i];
            let br_ordinal = circuit.inductors.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);
            let l = circuit.inductors.inductances[i];

            if np > 0 {
                ac_matrix.add_real(br - 1, np - 1, 1.0);
                ac_matrix.add_real(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                ac_matrix.add_real(br - 1, nn - 1, -1.0);
                ac_matrix.add_real(nn - 1, br - 1, -1.0);
            }
            if !circuit.xyce_core_owns_inductor(i) && !circuit.inductors.transient_only.contains(&i)
            {
                ac_matrix.add_imag(br - 1, br - 1, -omega * l);
            }
        }

        // Mutual coupling (K elements) for AC: the standalone inductors above
        // carry the self terms; each pair adds the -jwM cross terms.
        for binding in &circuit.coupled_inductor_pairs {
            if circuit.xyce_core_owns_mutual_pair(binding.branch1_ordinal, binding.branch2_ordinal)
            {
                continue;
            }
            let br1 = circuit.get_branch_matrix_index(binding.branch1_ordinal);
            let br2 = circuit.get_branch_matrix_index(binding.branch2_ordinal);
            let m = binding.device.m;
            ac_matrix.add_imag(br1 - 1, br2 - 1, -omega * m);
            ac_matrix.add_imag(br2 - 1, br1 - 1, -omega * m);
        }
        circuit.stamp_xyce_core_small_signal(ac_matrix, op_voltages, omega)?;

        // Controlled sources: VCVS
        for i in 0..circuit.vcvs.len() {
            let np = circuit.vcvs.node_pos[i];
            let nn = circuit.vcvs.node_neg[i];
            let cp = circuit.vcvs.ctrl_pos[i];
            let cn = circuit.vcvs.ctrl_neg[i];
            let br_ordinal = circuit.vcvs.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);
            let gain = circuit.vcvs.gains[i];

            if np > 0 {
                ac_matrix.add_real(br - 1, np - 1, 1.0);
                ac_matrix.add_real(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                ac_matrix.add_real(br - 1, nn - 1, -1.0);
                ac_matrix.add_real(nn - 1, br - 1, -1.0);
            }
            if cp > 0 {
                ac_matrix.add_real(br - 1, cp - 1, -gain);
            }
            if cn > 0 {
                ac_matrix.add_real(br - 1, cn - 1, gain);
            }
        }

        // Controlled sources: VCCS
        for index in 0..circuit.vccs.len() {
            for (row, column, value) in circuit.vccs.conductance_entries(index) {
                if row != 0 && column != 0 {
                    ac_matrix.add_real(row - 1, column - 1, value);
                }
            }
        }

        // Controlled sources: CCCS
        for i in 0..circuit.cccs.len() {
            let np = circuit.cccs.node_pos[i];
            let nn = circuit.cccs.node_neg[i];
            let ctrl_branch_ordinal = circuit.cccs.ctrl_branch[i];
            let gain = circuit.cccs.gains[i];
            if ctrl_branch_ordinal == 0 {
                continue;
            }
            let cb = circuit.get_branch_matrix_index(ctrl_branch_ordinal);

            if np > 0 {
                ac_matrix.add_real(np - 1, cb - 1, gain);
            }
            if nn > 0 {
                ac_matrix.add_real(nn - 1, cb - 1, -gain);
            }
        }

        // Controlled sources: CCVS
        for i in 0..circuit.ccvs.len() {
            let np = circuit.ccvs.node_pos[i];
            let nn = circuit.ccvs.node_neg[i];
            let br_ordinal = circuit.ccvs.branch_indices[i];
            let ctrl_branch_ordinal = circuit.ccvs.ctrl_branch[i];
            let rm = circuit.ccvs.transresistances[i];
            if br_ordinal == 0 || ctrl_branch_ordinal == 0 {
                continue;
            }
            let br = circuit.get_branch_matrix_index(br_ordinal);
            let cb = circuit.get_branch_matrix_index(ctrl_branch_ordinal);

            if np > 0 {
                ac_matrix.add_real(br - 1, np - 1, 1.0);
                ac_matrix.add_real(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                ac_matrix.add_real(br - 1, nn - 1, -1.0);
                ac_matrix.add_real(nn - 1, br - 1, -1.0);
            }
            ac_matrix.add_real(br - 1, cb - 1, -rm);
        }

        // Behavioral sources: small-signal linearization at the DC
        // operating point and active frequency. The per-point caller
        // refreshes these partials so Xyce FREQ/HERTZ expressions remain
        // live; sign conventions mirror the DC stamps exactly. A source with a
        // measured frequency response stamps that response instead.
        let measured_response = |output| {
            circuit
                .frequency_responses
                .iter()
                .find(|measured| measured.output == output)
        };
        for (index, source) in circuit
            .behavioral_sources
            .voltage_sources
            .iter()
            .enumerate()
        {
            let np = source.node_pos;
            let nn = source.node_neg;
            let br = circuit.get_branch_matrix_index(source.branch_ordinal);

            if np > 0 {
                try_stamp_behavioral_ac_coefficient(
                    ac_matrix,
                    br - 1,
                    np - 1,
                    1.0,
                    "voltage",
                    &source.name,
                    frequency_hz,
                )?;
                try_stamp_behavioral_ac_coefficient(
                    ac_matrix,
                    np - 1,
                    br - 1,
                    1.0,
                    "voltage",
                    &source.name,
                    frequency_hz,
                )?;
            }
            if nn > 0 {
                try_stamp_behavioral_ac_coefficient(
                    ac_matrix,
                    br - 1,
                    nn - 1,
                    -1.0,
                    "voltage",
                    &source.name,
                    frequency_hz,
                )?;
                try_stamp_behavioral_ac_coefficient(
                    ac_matrix,
                    nn - 1,
                    br - 1,
                    -1.0,
                    "voltage",
                    &source.name,
                    frequency_hz,
                )?;
            }
            // Branch row: V(np) - V(nn) - Σ (df/dx)·x = 0
            if let Some(measured) =
                measured_response(crate::circuit::BehavioralOutput::Voltage(index))
            {
                try_stamp_measured_response(
                    ac_matrix,
                    br - 1,
                    measured,
                    -1.0,
                    &source.name,
                    frequency_hz,
                )?;
                continue;
            }
            source.visit_small_signal_partials(omega, |global_idx, df| {
                if df == Complex64::ZERO {
                    return Ok(());
                }
                try_stamp_behavioral_ac_coefficient(
                    ac_matrix,
                    br - 1,
                    global_idx,
                    -df,
                    "voltage",
                    &source.name,
                    frequency_hz,
                )
            })?;
        }
        for (index, source) in circuit
            .behavioral_sources
            .current_sources
            .iter()
            .enumerate()
        {
            let np = source.node_pos;
            let nn = source.node_neg;
            if let Some(measured) =
                measured_response(crate::circuit::BehavioralOutput::Current(index))
            {
                for (node, sign) in [(np, 1.0), (nn, -1.0)] {
                    if node > 0 {
                        try_stamp_measured_response(
                            ac_matrix,
                            node - 1,
                            measured,
                            sign,
                            &source.name,
                            frequency_hz,
                        )?;
                    }
                }
                continue;
            }
            // KCL rows: I flows np -> nn, linearized I ≈ Σ (df/dx)·x.
            let mut stamp = |global_idx: usize, df: Complex64| -> Result<(), SimulationError> {
                if df == Complex64::ZERO {
                    return Ok(());
                }
                if np > 0 {
                    try_stamp_behavioral_ac_coefficient(
                        ac_matrix,
                        np - 1,
                        global_idx,
                        df,
                        "current",
                        &source.name,
                        frequency_hz,
                    )?;
                }
                if nn > 0 {
                    try_stamp_behavioral_ac_coefficient(
                        ac_matrix,
                        nn - 1,
                        global_idx,
                        -df,
                        "current",
                        &source.name,
                        frequency_hz,
                    )?;
                }
                Ok(())
            };
            if let Some(resistor) = circuit.behavioral_resistors.get(&index)
                && let Some(ac) = resistor.ac_resistance
            {
                // I = V G(x). AC= replaces only the direct G dV term.
                // Keep Vbias dG, even if a control shares a terminal.
                if np > 0 {
                    stamp(np - 1, ac.recip().into())?;
                }
                if nn > 0 {
                    stamp(nn - 1, (-ac.recip()).into())?;
                }
                let bias =
                    Self::ac_node_voltage(op_voltages, np) - Self::ac_node_voltage(op_voltages, nn);
                resistor
                    .law()
                    .visit_small_signal_partials(omega, |column, dg| stamp(column, dg * bias))?;
            } else {
                source.visit_small_signal_partials(omega, stamp)?;
            }
        }

        Self::stamp_xspice_small_signal_ac(circuit, ac_matrix, frequency_hz)?;
        // Every small-signal analysis is assembled here -- AC, noise, SP, TF,
        // STB and pole-zero all reach this one fill -- so pinning the event
        // placeholder rows last gives them the same rank the DC and transient
        // assemblies already have. A bridge that publishes no small-signal
        // stamp leaves its event row empty; closing it with `v = 0` holds the
        // event-driven net at its operating point instead of failing the solve.
        Self::pin_unconstrained_xspice_event_rows_small_signal(circuit, ac_matrix);
        Ok(())
    }

    pub(super) fn try_build_small_signal_ac_matrix(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        op_voltages: &[Value],
        omega: Value,
    ) -> Result<ComplexMatrix, SimulationError> {
        // ngspice-46 includes the VBIC excess-phase network in small-signal
        // analysis: vbicacld.c stamps the full Ixf static coupling and the
        // cqxf1/cqxf2 charges (times omega) onto the xf rows. The delayed
        // transport therefore shapes AC and noise transfers above ~1/TD,
        // and the official binary fails the pre-xf 2005 AC tables by over
        // 1 dB at 10 GHz on the CEamp deck.
        let mut ac_matrix = ComplexMatrix::from_real_structure(matrix);
        Self::try_fill_small_signal_matrix_with_vbic_delay_mode(
            circuit,
            &mut ac_matrix,
            op_voltages,
            SmallSignalFrequency::from_omega(omega),
            SmallSignalAnalysisKind::Ac,
            true,
            true,
        )?;
        Ok(ac_matrix)
    }

    /// Build the small-signal operator after reevaluating a private circuit
    /// clone at an arbitrary nearby state. The caller's converged circuit and
    /// all of its device caches remain untouched.
    pub(super) fn try_build_small_signal_ac_matrix_at_state(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        operating_state: &[Value],
        omega: Value,
    ) -> Result<ComplexMatrix, SimulationError> {
        let mut state_circuit = circuit.clone();
        Self::prepare_small_signal_state_at_frequency(
            &mut state_circuit,
            operating_state,
            omega / (2.0 * PI),
        )?;
        Self::try_build_small_signal_ac_matrix(&state_circuit, matrix, operating_state, omega)
    }

    pub(super) fn try_build_small_signal_pz_matrix(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        op_voltages: &[Value],
        omega: Value,
    ) -> Result<ComplexMatrix, SimulationError> {
        // PZ adds explicit VBIC and AC-only BSIM3/BSIM4 states in pole_zero.rs.
        // Their frequency-dependent reductions must not enter the base G/C.
        let mut ac_matrix = ComplexMatrix::from_real_structure(matrix);
        Self::try_fill_small_signal_matrix_with_vbic_delay_mode(
            circuit,
            &mut ac_matrix,
            op_voltages,
            SmallSignalFrequency::from_omega(omega),
            SmallSignalAnalysisKind::Ac,
            false,
            true,
        )?;
        Ok(ac_matrix)
    }

    pub(super) fn build_ac_excitation_rhs(circuit: &CircuitData) -> Vec<Complex64> {
        let size = circuit.small_signal_matrix_size();
        let mut rhs = vec![Complex64::new(0.0, 0.0); size];

        // Independent voltage sources with AC specification.
        for i in 0..circuit.voltage_sources.len() {
            let excitation = circuit.voltage_sources.ac_excitation(i);
            if excitation == Complex64::new(0.0, 0.0) {
                continue;
            }

            let br_ordinal = circuit.voltage_sources.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);
            rhs[br - 1] = excitation;
        }

        circuit.current_sources.stamp_ac_rhs(&mut rhs);
        rhs
    }

    /// Run AC small-signal analysis
    ///
    /// Linearizes circuit at DC operating point, then solves at each frequency.
    /// When the `parallel` feature is enabled and there are many frequency points,
    /// the frequency sweep is parallelized for better performance.
    pub fn run_ac(
        &self,
        netlist: &Netlist,
        frequencies: &[Value],
    ) -> Result<Vec<AcResult>, SimulationError> {
        self.run_ac_with_abort(netlist, frequencies, &NoAbort)
    }

    /// Run an AC sweep with cooperative cancellation during the operating
    /// point and between independent frequency solves.
    pub fn run_ac_with_abort(
        &self,
        netlist: &Netlist,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<AcResult>, SimulationError> {
        self.run_ac_sweep(netlist, frequencies, None, false, abort)
    }

    /// Run an AC sweep as [`Self::run_ac_with_abort`] does, keeping at each
    /// frequency only the node voltages and branch currents the deck's save
    /// list keeps, as a transient keeps its rows: a deck saving two signals of
    /// a large circuit holds two signals' sweep. A deck with no save list, one
    /// saving everything, or one whose AC measurements, assertions or printed
    /// outputs read the sweep after it is solved keeps every signal.
    pub fn run_ac_keeping_saves_with_abort(
        &self,
        netlist: &Netlist,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<AcResult>, SimulationError> {
        self.run_ac_sweep(netlist, frequencies, None, true, abort)
    }

    /// Run an AC sweep as [`Self::run_ac_with_abort`] does, with the
    /// `device:param` values a `.PRINT DC` card reads (`R1:R`, `C1:C`,
    /// `M1:GM`) at the sweep's own bias point. A Xyce `.PRINT AC` card prints
    /// them on every row; no second operating point is solved for them.
    pub fn run_ac_reporting_operating_point_with_abort(
        &self,
        netlist: &Netlist,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<AcSweepWithBias, SimulationError> {
        let mut operating_point = Vec::new();
        let results = self.run_ac_sweep(
            netlist,
            frequencies,
            Some(&mut operating_point),
            false,
            abort,
        )?;
        Ok((results, operating_point))
    }

    fn run_ac_sweep(
        &self,
        netlist: &Netlist,
        frequencies: &[Value],
        operating_point: Option<&mut Vec<(String, Value)>>,
        keep_saves: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<AcResult>, SimulationError> {
        self.run_ac_observing(
            netlist,
            frequencies,
            AcObservation::Sweep {
                operating_point,
                keep_saves,
            },
            abort,
            |point| Ok(point.result),
        )
    }

    pub(super) fn run_ac_observing<T: Send>(
        &self,
        netlist: &Netlist,
        frequencies: &[Value],
        observation: AcObservation<'_>,
        abort: &dyn AbortSignal,
        observe: impl Fn(SolvedAcPoint<'_>) -> Result<T, SimulationError> + Sync,
    ) -> Result<Vec<T>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        validate_ac_frequencies(frequencies)?;
        let engine = self.resolved_for_netlist(netlist);
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let (operating_point, keep_saves, sweep) = match observation {
            AcObservation::Sweep {
                operating_point,
                keep_saves,
            } => (operating_point, keep_saves, None),
            AcObservation::Probe(sweep) => (None, false, sweep),
        };
        let PreparedAc {
            mut circuit,
            mut matrix,
            linearization,
            excitation,
        } = engine.prepare_ac_analysis(
            netlist,
            super::CapabilityAnalysis::Ac,
            frequencies,
            sweep,
            abort,
        )?;
        let dc_solution = &linearization.bias;
        if let Some(report) = operating_point {
            *report = Self::operating_point_device_parameters(netlist, &mut circuit, dc_solution)?;
        }

        let num_nodes = circuit.num_nodes();
        let size = circuit.matrix_size();
        let node_names = circuit.node_names_sorted();
        let mut branch_names = circuit.ac_branch_names();
        engine.ensure_result_shape(
            frequencies.len(),
            circuit.ac_output_size().saturating_mul(2).saturating_add(1),
        )?;
        // `I(x1)` of a metered Verilog-A instance is its first terminal's
        // meter current, published as a branch of the instance's own name
        // beside the meter's (`x1:p`); every other label of a metered
        // terminal, `x1:ip` or a card's `d1:id`, is published the same way,
        // and listed only where the deck names it as a column.
        let mut unlisted_labels = vec![false; branch_names.len()];
        let instance_currents = circuit
            .veriloga_terminal_meters()
            .iter()
            .flat_map(|meter| {
                let index = (num_nodes + meter.branch).saturating_sub(1);
                meter
                    .instance_current
                    .then(|| (meter.instance.clone(), false))
                    .into_iter()
                    .chain(meter.label_branches().map(|label| (label, true)))
                    .map(move |(name, label)| (name, label, index))
            })
            .map(|(name, label, index)| {
                unlisted_labels.push(
                    label
                        && !deck_names_label_current(
                            netlist,
                            &name,
                            crate::netlist::OutputAnalysisKind::Ac,
                        ),
                );
                branch_names.push(name);
                index
            })
            .collect::<Vec<_>>();
        // A Verilog-A instance's own unknowns are not nets, as the transient
        // lists them: a named branch's current is listed with the currents,
        // and one the module never named, or a meter's node, is not listed.
        let unknowns = circuit.instance_unknown_kinds();
        let mut nodes = Vec::with_capacity(node_names.len());
        let mut branch_rows = Vec::new();
        let mut hides_rows = false;
        for (row, name) in node_names.into_iter().enumerate() {
            match unknowns.get(row + 1).copied().flatten() {
                None => nodes.push((name, row)),
                Some(crate::solver::InstanceUnknown::BranchCurrent) => {
                    hides_rows = true;
                    unlisted_labels.push(false);
                    branch_names.push(name);
                    branch_rows.push(row);
                }
                Some(crate::solver::InstanceUnknown::Private) => hides_rows = true,
            }
        }
        if !unlisted_labels.contains(&true) {
            unlisted_labels.clear();
        }
        let columns = AcColumns {
            nodes,
            hides_rows,
            branch_names,
            unlisted_labels,
        };
        let kept = AcKept::of(netlist, &columns, keep_saves);
        let AcColumns {
            nodes,
            branch_names,
            unlisted_labels,
            ..
        } = columns;
        let node_names: Arc<[String]> = nodes.into_iter().map(|(name, _)| name).collect();
        let branch_names: Arc<[String]> = branch_names.into();
        let unlisted_labels: Arc<[bool]> = unlisted_labels.into();
        // Whether a Verilog-A `ac_stim` drives this sweep beside the sources.
        #[cfg(feature = "veriloga")]
        let drives = AcDriveSweep::new(&circuit, AcDriveBias::Prepared);
        // Closure to solve at a single frequency. Takes the circuit as a
        // parameter so the parallel path below can hand each worker its own
        // clone (device-evaluation caches are Cell-based and not Sync).
        let solve_at_freq = |circuit: &mut CircuitData,
                             ac_matrix: &mut ComplexMatrix,
                             freq: Value,
                             final_step: bool|
         -> Result<T, SimulationError> {
            linearization.prepare_frequency(circuit, ac_matrix, freq, final_step, abort)?;
            let omega = 2.0 * PI * freq;
            #[cfg(feature = "veriloga")]
            let stimulus = if let Some(drives) = &drives {
                let mut rhs = excitation.rhs.clone();
                drives.fill(circuit, &linearization.bias, freq, final_step, &mut rhs)?;
                Some(rhs)
            } else {
                None
            };
            #[cfg(not(feature = "veriloga"))]
            let stimulus: Option<Vec<Complex64>> = None;
            let solution = if size == 0 {
                Vec::new()
            } else {
                linearization.solve_stimulated(
                    ac_matrix,
                    &excitation,
                    stimulus.as_deref(),
                    abort,
                )?
            };

            let point_rhs = stimulus.as_deref().unwrap_or(excitation.rhs());
            let mut currents = super::transfer::ac_branch_currents(
                circuit, ac_matrix, &solution, point_rhs, omega,
            );
            for &index in &instance_currents {
                currents.push(solution.get(index).copied().ok_or_else(|| {
                    SimulationError::Circuit(
                        "a Verilog-A terminal meter is outside the AC solution".into(),
                    )
                })?);
            }
            currents.extend(branch_rows.iter().map(|&row| solution[row]));

            let result = match &kept {
                None => AcResult {
                    frequency: freq,
                    node_names: node_names.clone(),
                    branch_names: branch_names.clone(),
                    voltages: solution[..num_nodes].to_vec(),
                    currents,
                    unlisted_labels: unlisted_labels.clone(),
                },
                Some(kept) => kept.point(freq, &solution, &currents),
            };
            observe(SolvedAcPoint {
                result,
                circuit,
                matrix: ac_matrix,
                solution: &solution,
                rhs: point_rhs,
                kept: kept.as_ref(),
            })
        };

        if circuit.has_point_analog_tasks() || (size == 0 && circuit.has_any_veriloga_devices()) {
            let mut results = Vec::with_capacity(frequencies.len());
            let mut workspace = ComplexMatrix::from_real_structure(&matrix);
            for (index, &frequency) in frequencies.iter().enumerate() {
                let mut point_circuit = circuit.clone();
                results.push(Self::solve_accepted_frequency_point(
                    &mut point_circuit,
                    &mut matrix,
                    dc_solution,
                    super::analog_tasks::FrequencyModelPoint {
                        analysis: 1,
                        frequency,
                        final_step: index + 1 == frequencies.len(),
                    },
                    abort,
                    |point, final_step| solve_at_freq(point, &mut workspace, frequency, final_step),
                )?);
                if abort
                    .model_control()
                    .is_some_and(|control| control.is_finished())
                {
                    break;
                }
            }
            return Ok(results);
        }

        // Parallel sweep: every frequency point shares the same operating
        // point and matrix structure, so points are fully independent.
        // CircuitData is not Sync (Cell-based device-eval caches), so each
        // worker owns an independent clone paired with one contiguous chunk
        // of the sweep — no shared state, no locks, and chunk order
        // preserves output ordering. The caches are pure memoization, so
        // per-point results are identical to the sequential path. Lifecycle
        // state is evaluated only on the private point clone: the final
        // frequency is an observation boundary, not state consumed by a
        // later analysis point, so it is intentionally not accepted.
        #[cfg(feature = "parallel")]
        if frequencies.len() >= 10 {
            let workers = self.frequency_worker_count(circuit.device_count(), frequencies.len());
            if workers > 1 {
                let chunk_len = frequencies.len().div_ceil(workers);
                let chunks: Vec<(usize, &[Value])> = frequencies
                    .chunks(chunk_len)
                    .enumerate()
                    .map(|(chunk_index, chunk)| (chunk_index * chunk_len, chunk))
                    .collect();
                // A chunk's lines belong to the run, on whichever pool thread.
                let log_scope = crate::log_scope::capture();
                let solve_chunk = |worker_circuit: &mut CircuitData,
                                   chunk_start: usize,
                                   chunk: &[Value]|
                 -> Result<Vec<T>, SimulationError> {
                    let _log_scope = crate::log_scope::enter(log_scope.clone());
                    // The run's Stop reaches a Verilog-A loop on this thread too.
                    super::with_loop_abort(abort, || {
                        let mut workspace = ComplexMatrix::from_real_structure(&matrix);
                        chunk
                            .iter()
                            .enumerate()
                            .map(|(chunk_offset, &freq)| {
                                let final_step =
                                    chunk_start + chunk_offset + 1 == frequencies.len();
                                solve_at_freq(worker_circuit, &mut workspace, freq, final_step)
                            })
                            .collect()
                    })
                };
                let chunk_results = self.install_parallel(|| {
                    split_frequency_chunks(&mut circuit, &chunks, &solve_chunk)
                })?;
                return chunk_results.map(|chunks| chunks.into_iter().flatten().collect());
            }
        }

        let mut workspace = ComplexMatrix::from_real_structure(&matrix);
        frequencies
            .iter()
            .enumerate()
            .map(|(index, &freq)| {
                solve_at_freq(
                    &mut circuit,
                    &mut workspace,
                    freq,
                    index + 1 == frequencies.len(),
                )
            })
            .collect()
    }

    /// Execute a Xyce-style table-driven AC analysis.
    ///
    /// Each validated row from `table_name` is applied to a fresh netlist and
    /// solved at its literal `FREQ`/`HERTZ` value. Returning the materialized
    /// row netlists alongside their results preserves the parameter state used
    /// for each point for callers that evaluate `.PRINT` expressions after
    /// solving.
    pub fn run_ac_data(
        &self,
        netlist: &Netlist,
        table_name: &str,
    ) -> Result<(Vec<Netlist>, Vec<AcResult>), SimulationError> {
        self.run_ac_data_with_abort(netlist, table_name, &NoAbort)
    }

    /// Cancellable variant of [`Engine::run_ac_data`].
    pub fn run_ac_data_with_abort(
        &self,
        netlist: &Netlist,
        table_name: &str,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Netlist>, Vec<AcResult>), SimulationError> {
        let (rows, result) = self.run_ac_data_impl(netlist, table_name, true, abort)?;
        Ok((rows, result.points))
    }

    /// Execute table-driven AC while retaining compact, typed row coordinates.
    /// Repeated and decreasing frequencies retain their original row identity.
    pub fn run_ac_table_with_abort(
        &self,
        netlist: &Netlist,
        table_name: &str,
        abort: &dyn AbortSignal,
    ) -> Result<FrequencyDataResult<AcResult>, SimulationError> {
        self.run_ac_data_impl(netlist, table_name, false, abort)
            .map(|(_, result)| result)
    }

    fn run_ac_data_impl(
        &self,
        netlist: &Netlist,
        table_name: &str,
        retain_netlists: bool,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Netlist>, FrequencyDataResult<AcResult>), SimulationError> {
        self.run_frequency_data(
            netlist,
            table_name,
            FrequencyDataOptions {
                analysis: ".AC",
                positive_frequency: false,
                retain_netlists,
                default_temperature: None,
            },
            abort,
            |engine, row, frequency, abort| engine.run_ac_with_abort(row, &[frequency], abort),
            AcResult::retained_value_count,
        )
    }
}

pub(super) fn validate_ac_frequencies(frequencies: &[Value]) -> Result<(), SimulationError> {
    if frequencies.is_empty() {
        return Err(SimulationError::Circuit(
            "AC analysis requires at least one frequency point".to_string(),
        ));
    }

    if let Some((index, frequency)) = frequencies
        .iter()
        .enumerate()
        .find(|(_, frequency)| !frequency.is_finite() || **frequency < 0.0)
    {
        return Err(SimulationError::Circuit(format!(
            "AC frequency at index {index} must be finite and non-negative, got {frequency}"
        )));
    }

    Ok(())
}

/// Solve consecutive frequency chunks, each on its own copy of the circuit.
///
/// The copies are made down a binary split rather than all on the calling
/// thread: the half that is handed to another worker is copied there and
/// then, and each half copies again for its own other half. With 28 workers
/// the calling thread used to make 27 copies one after another before any
/// frequency was solved, which for a circuit of a few hundred Verilog-A
/// instances was a third of the analysis; now the longest chain of copies is
/// five. Every copy is still taken from a circuit that has solved nothing,
/// and each chunk keeps its frequencies and its order.
///
/// Borrow both private circuits across the scoped join. Passing them by
/// value put a full CircuitData inside each closure, exhausting the Windows
/// worker stack in nested debug joins when a waiting thread stole work.
#[cfg(feature = "parallel")]
fn split_frequency_chunks<T: Send, F>(
    circuit: &mut CircuitData,
    chunks: &[(usize, &[Value])],
    solve_chunk: &F,
) -> Result<Vec<Vec<T>>, SimulationError>
where
    F: Fn(&mut CircuitData, usize, &[Value]) -> Result<Vec<T>, SimulationError> + Sync,
{
    match chunks {
        [] => Ok(Vec::new()),
        [(chunk_start, chunk)] => Ok(vec![solve_chunk(circuit, *chunk_start, chunk)?]),
        _ => {
            let (left, right) = chunks.split_at(chunks.len() / 2);
            let mut right_circuit = circuit.clone();
            let (left, right) = rayon::join(
                || split_frequency_chunks(circuit, left, solve_chunk),
                || split_frequency_chunks(&mut right_circuit, right, solve_chunk),
            );
            let mut results = left?;
            results.extend(right?);
            Ok(results)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ac_metadata_is_shared_per_sweep_for_full_and_saved_columns() {
        let netlist = Netlist::parse(
            "AC metadata\nV1 in 0 0 AC 1\nR1 in out 1k\nC1 out 0 1n\n.save V(out) I(V1)\n.end\n",
        )
        .unwrap();
        let engine = Engine::default();
        for count in [3, 257] {
            let frequencies: Vec<_> = (1..=count).map(|i| i as f64 * 1e3).collect();
            let full = engine.run_ac(&netlist, &frequencies).unwrap();
            let saved = engine
                .run_ac_keeping_saves_with_abort(&netlist, &frequencies, &NoAbort)
                .unwrap();
            assert_eq!(full[0].node_names.len(), 2);
            assert_eq!(saved[0].node_names.len(), 1);
            assert_eq!(saved[0].branch_names.len(), 1);
            assert!(!Arc::ptr_eq(&full[0].branch_names, &saved[0].branch_names));
            for sweep in [&full, &saved] {
                assert_eq!(sweep.len(), frequencies.len());
                let first = &sweep[0];
                let out = first
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case("out"))
                    .unwrap();
                for (point, &frequency) in sweep.iter().zip(&frequencies) {
                    assert_eq!(point.frequency, frequency);
                    assert!(Arc::ptr_eq(&first.node_names, &point.node_names));
                    assert!(Arc::ptr_eq(&first.branch_names, &point.branch_names));
                    assert!(Arc::ptr_eq(&first.unlisted_labels, &point.unlisted_labels));
                    let expected =
                        Complex64::new(1.0, 0.0) / Complex64::new(1.0, 2.0 * PI * frequency * 1e-6);
                    assert!((point.voltages[out] - expected).norm() < 1e-7);
                }
            }
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn frequency_splits_keep_circuit_state_private_and_worker_frames_small() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Run both sides on the same worker so the root and leaf stack addresses
        // are comparable. Leave ample headroom even when this test regresses.
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .stack_size(8 * 1024 * 1024)
            .build()
            .unwrap();
        pool.install(|| {
            let chunks = (0..64).map(|i| (i, &[1.0][..])).collect::<Vec<_>>();
            let root = std::ptr::from_ref(&chunks).addr();
            let deepest = AtomicUsize::new(0);
            let solved =
                split_frequency_chunks(&mut CircuitData::new(), &chunks, &|worker, i, _| {
                    let leaf = std::ptr::from_ref(&i).addr();
                    deepest.fetch_max(root.abs_diff(leaf), Ordering::Relaxed);
                    assert!(worker.analog_touched_nodes.is_none());
                    worker.analog_touched_nodes = Some(vec![true]);
                    Ok(Vec::<AcResult>::new())
                })
                .unwrap();
            assert_eq!(solved.len(), chunks.len());
            let depth = deepest.into_inner();
            assert!(depth < 512 * 1024, "six levels used {depth} stack bytes");
            let cancelled = split_frequency_chunks(&mut CircuitData::new(), &chunks, &|_, i, _| {
                if i == 31 {
                    Err(SimulationError::Aborted)
                } else {
                    Ok(Vec::<AcResult>::new())
                }
            });
            assert!(matches!(cancelled, Err(SimulationError::Aborted)));
        });
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn frequency_splits_preserve_order_and_single_worker_results() {
        let netlist = Netlist::parse(
            "Parallel AC determinism\nV1 in 0 DC 0 AC 1\nR1 in out 1k\nC1 out 0 1n\n.end\n",
        )
        .unwrap();
        let frequencies = (0..65)
            .map(|i| 10f64.powf(f64::from(i) / 8.0))
            .collect::<Vec<_>>();
        let mut single = Engine::default();
        single.config.resource_limits.max_parallel_workers = 1;
        let expected = single.run_ac(&netlist, &frequencies).unwrap();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        pool.install(|| {
            let mut parallel = Engine::default();
            parallel.config.resource_limits.max_parallel_workers = 4;
            let actual = parallel.run_ac(&netlist, &frequencies).unwrap();
            assert_eq!(actual.len(), expected.len());
            for (a, b) in actual.iter().zip(&expected) {
                assert_eq!(a.frequency, b.frequency);
                assert_eq!(a.node_names, b.node_names);
                assert_eq!(a.branch_names, b.branch_names);
                let bits = |v: &Complex64| (v.re.to_bits(), v.im.to_bits());
                assert!(a.voltages.iter().map(bits).eq(b.voltages.iter().map(bits)));
                assert!(a.currents.iter().map(bits).eq(b.currents.iter().map(bits)));
            }
        });
    }

    #[test]
    fn xspice_ac_checks_scalar_vector_and_selected_output_coefficients() {
        use crate::xspice::{
            AnalogInputConnection, CmContext, CmResult, CodeModel, ParamSpec, PortConnection,
            PortSpec, PortType, XspiceInstance,
        };
        use std::sync::Arc;

        struct AcCoefficients {
            ports: Vec<PortSpec>,
            coefficient: Complex64,
            // Scalar control, vector control, or direct self-conductance.
            source: usize,
        }
        impl CodeModel for AcCoefficients {
            fn name(&self) -> &str {
                "ac_coefficients"
            }
            fn ports(&self) -> &[PortSpec] {
                &self.ports
            }
            fn parameters(&self) -> &[ParamSpec] {
                &[]
            }
            fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
                let conductance = if self.source == 2 {
                    self.coefficient.re
                } else {
                    0.0
                };
                if self.ports[2].is_vector {
                    ctx.set_output_vector_with_partials(
                        "out",
                        vec![0.0; 2],
                        vec![0.0, conductance],
                    )?;
                } else {
                    ctx.set_output_with_partial("out", 0.0, conductance);
                }
                Ok(())
            }
            fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
                Ok(())
            }
            fn output_input_ac_partials(
                &self,
                _ctx: &CmContext,
                _port: &str,
                _frequency: Value,
            ) -> Vec<(String, Complex64)> {
                if self.source == 0 {
                    vec![("in".into(), self.coefficient)]
                } else {
                    Vec::new()
                }
            }
            fn output_input_vector_ac_partials(
                &self,
                _ctx: &CmContext,
                _port: &str,
                _frequency: Value,
            ) -> Vec<(String, usize, Complex64)> {
                if self.source == 1 {
                    vec![("iv".into(), 0, self.coefficient)]
                } else {
                    Vec::new()
                }
            }
            fn output_vector_input_ac_partials(
                &self,
                ctx: &CmContext,
                port: &str,
                index: usize,
                frequency: Value,
            ) -> Vec<(String, Complex64)> {
                if index == 1 {
                    self.output_input_ac_partials(ctx, port, frequency)
                } else {
                    Vec::new()
                }
            }
            fn output_vector_input_vector_ac_partials(
                &self,
                ctx: &CmContext,
                port: &str,
                index: usize,
                frequency: Value,
            ) -> Vec<(String, usize, Complex64)> {
                if index == 1 {
                    self.output_input_vector_ac_partials(ctx, port, frequency)
                } else {
                    Vec::new()
                }
            }
        }

        for vector in [false, true] {
            for default in [PortType::Voltage, PortType::Current] {
                for explicit in [false, true] {
                    let voltage_output = (default == PortType::Voltage) != explicit;
                    for source in 0..3 {
                        for coefficient in [
                            Complex64::new(0.0, 0.0),
                            Complex64::new(2.0, -3.0),
                            Complex64::new(f64::INFINITY, 0.0),
                            Complex64::new(f64::NEG_INFINITY, 0.0),
                            Complex64::new(0.0, f64::NAN),
                            Complex64::new(f64::NAN, 0.0),
                        ] {
                            let mut circuit = CircuitData::new();
                            let input = circuit.get_or_create_node("in");
                            let first = circuit.get_or_create_node("first");
                            let last = circuit.get_or_create_node("last");
                            let output_connection = if vector {
                                if explicit {
                                    PortConnection::TypedAnalogVector(
                                        [first, last]
                                            .map(|pos| {
                                                if voltage_output {
                                                    AnalogInputConnection::VoltageOutput {
                                                        pos,
                                                        neg: 0,
                                                    }
                                                } else {
                                                    AnalogInputConnection::CurrentOutput {
                                                        pos,
                                                        neg: 0,
                                                    }
                                                }
                                            })
                                            .to_vec(),
                                    )
                                } else {
                                    PortConnection::AnalogVector(vec![first, last])
                                }
                            } else if explicit {
                                if voltage_output {
                                    PortConnection::VoltageOutput { pos: last, neg: 0 }
                                } else {
                                    PortConnection::CurrentOutput { pos: last, neg: 0 }
                                }
                            } else {
                                PortConnection::Analog(last)
                            };
                            let mut output = if vector {
                                PortSpec::vector_output("out", default)
                            } else {
                                PortSpec::output("out", default)
                            };
                            output.allowed_types = vec![PortType::Voltage, PortType::Current];
                            let model = Arc::new(AcCoefficients {
                                ports: vec![
                                    PortSpec::input("in", PortType::Voltage),
                                    PortSpec::vector_input("iv", PortType::Voltage),
                                    output,
                                ],
                                coefficient,
                                source,
                            });
                            let mut instance = XspiceInstance::new(
                                "A_CHECK",
                                model,
                                vec![
                                    PortConnection::Analog(input),
                                    PortConnection::AnalogVector(vec![input]),
                                    output_connection,
                                ],
                                &[],
                                &[],
                                &[],
                                &[],
                            )
                            .unwrap();
                            let row = if voltage_output {
                                if vector {
                                    instance
                                        .set_output_vector_branch(2, 0, circuit.allocate_branch())
                                        .unwrap();
                                    let branch = circuit.allocate_branch();
                                    instance.set_output_vector_branch(2, 1, branch).unwrap();
                                    circuit.get_branch_matrix_index(branch) - 1
                                } else {
                                    let branch = circuit.allocate_branch();
                                    instance.set_output_branch(2, branch).unwrap();
                                    circuit.get_branch_matrix_index(branch) - 1
                                }
                            } else {
                                last - 1
                            };
                            instance.init().unwrap();
                            circuit.add_xspice_instance(instance);
                            let structure = Engine::default().build_matrix(&circuit).unwrap();
                            let mut matrix = ComplexMatrix::from_real_structure(&structure);
                            let result =
                                Engine::stamp_xspice_small_signal_ac(&circuit, &mut matrix, 17.0);
                            let uses_conductance = !voltage_output && default == PortType::Current;
                            let invalid = if source == 2 {
                                uses_conductance && !coefficient.re.is_finite()
                            } else {
                                !complex_is_finite(coefficient)
                            };
                            if invalid {
                                let message = result
                                    .expect_err("invalid coefficient must refuse assembly")
                                    .to_string();
                                for expected in [
                                    "Code-model instance",
                                    "A_CHECK",
                                    if vector { "out[1]" } else { "out" },
                                    "non-finite",
                                    "1.7000000000000000e1 Hz",
                                ] {
                                    assert!(message.contains(expected), "{message}");
                                }
                            } else {
                                result.unwrap();
                                if source == 2 {
                                    let expected = if uses_conductance {
                                        coefficient.re
                                    } else {
                                        0.0
                                    };
                                    assert_eq!(
                                        matrix.to_dense_real()[last - 1][last - 1],
                                        expected
                                    );
                                } else {
                                    let expected =
                                        coefficient * if voltage_output { -1.0 } else { 1.0 };
                                    assert_eq!(matrix.to_dense_real()[row][input - 1], expected.re);
                                    assert_eq!(matrix.to_dense_imag()[row][input - 1], expected.im);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn voltage_at(point: &AcResult, node_name: &str) -> Complex64 {
        let index = point
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node_name))
            .unwrap_or_else(|| panic!("missing node '{node_name}' in {:?}", point.node_names));
        point.voltages[index]
    }

    fn ac_deck() -> Netlist {
        Netlist::parse(
            "AC deck\n\
             V1 in 0 DC 0 AC 1\n\
             R1 in out 1k\n\
             C1 out 0 1u\n\
             .end\n",
        )
        .expect("deck parses")
    }

    #[test]
    fn ac_delay_line_is_continuous_through_every_half_wavelength() {
        let engine = Engine::default();
        for (rs, rl) in [(1e5, 1e5), (1e6, 1e6), (33.0, 75.0)] {
            let net = Netlist::parse(&format!(
                "Half waves\nV1 in 0 AC 1\nR1 in a {rs}\nT1 a 0 b 0 Z0=50 TD=1n\nR2 b 0 {rl}\n.end\n"
            )).unwrap();
            let frequencies = [0.0, 1e-3, 499.999e6, 500e6, 500.001e6, 1e9, 1.5e9, 2e9];
            let results = engine.run_ac(&net, &frequencies).unwrap();
            for point in results {
                assert_eq!(point.currents.len(), 1, "wave rows must stay private");
                // ABCD voltage transfer with source and load terminations.
                let (sin, cos) = (2.0 * PI * point.frequency * 1e-9).sin_cos();
                let expected = Complex64::new(1.0, 0.0)
                    / Complex64::new((1.0 + rs / rl) * cos, (rs / 50.0 + 50.0 / rl) * sin);
                let actual = voltage_at(&point, "b");
                assert!(
                    (actual - expected).norm() < 1e-9,
                    "Rs={rs} Rl={rl} f={}: {actual} vs {expected}",
                    point.frequency
                );
            }
            let tf = engine
                .run_transfer_function_with_abort(&net, "b", None, false, "V1", &NoAbort)
                .unwrap();
            assert!((tf.gain - rl / (rs + rl)).abs() < 1e-9);
            assert!((tf.output_impedance / (rs * rl / (rs + rl)) - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    fn ac_delay_line_preserves_authored_one_way_loss() {
        let engine = Engine::default();
        let net = Netlist::parse(
            "Matched line\nV1 in 0 AC 1\nR1 in a 50\nT1 a 0 b 0 Z0=50 TD=1n\nR2 b 0 50\n.end\n",
        )
        .unwrap();
        for attenuation in [0.0, 1e-9, 0.75, 1.0] {
            let mut circuit = engine.build_circuit(&net).unwrap();
            circuit.tlines[0].set_attenuation(attenuation);
            let PreparedAc {
                mut circuit,
                matrix,
                linearization,
                excitation,
            } = engine
                .prepare_ac_circuit(
                    &net,
                    circuit,
                    crate::engine::CapabilityAnalysis::Ac,
                    &[0.0, 250e6, 500e6],
                    &NoAbort,
                )
                .unwrap();
            let mut ac = ComplexMatrix::from_real_structure(&matrix);
            let b = circuit.get_node_by_name("b").unwrap() - 1;
            for frequency in [0.0, 250e6, 500e6] {
                linearization
                    .prepare_frequency(&mut circuit, &mut ac, frequency, false, &NoAbort)
                    .unwrap();
                let solution = linearization.solve(&mut ac, &excitation, &NoAbort).unwrap();
                let expected =
                    Complex64::from_polar(0.5 * attenuation, -2.0 * PI * frequency * 1e-9);
                assert!(
                    (solution[b] - expected).norm() < 1e-13,
                    "a={attenuation} f={frequency}"
                );
            }
        }
    }

    #[test]
    fn generic_switch_ac_matches_complex_dc_tangent() {
        let engine = Engine::default();
        let midpoint = -1.5 * 1e6_f64.ln() / 4.0;
        for (terminals, control, bias, expected_slope) in [
            ("out 0", "V(in)", 0.5, midpoint),
            ("0 out", "V(in)", 0.5, midpoint),
            ("out 0", "1-V(in)", 0.5, -midpoint),
            ("out 0", "V(in)", -0.1, 0.0),
            ("out 0", "V(in)", 1.1, 0.0),
            ("out 0", "0.5", 0.5, 0.0),
            // V(aux) = V(in)/2, I(VC) = -V(in)/1k. Every bound
            // control column matters, even the branch-current column.
            ("out 0", "0.5*V(in)+0.5*V(aux)-250*I(VC)", 0.5, midpoint),
        ] {
            let deck = |v: f64| {
                Netlist::parse(&format!(
                    "Generic switch tangent\nVC in 0 DC {v} AC 1 37\nRC in 0 1k\nE1 aux 0 in 0 0.5\n\
                     V2 sup 0 1\nR1 sup out 1k\nS1 {terminals} sm CONTROL={{{control}}}\n\
                     .model sm SWITCH(ON=1 OFF=0 RON=1 ROFF=1Meg)\n.end\n"
                ))
                .unwrap()
            };
            let output = |v| {
                engine
                    .run_dc_op(&deck(v))
                    .unwrap()
                    .try_voltage_named("out")
                    .unwrap()
            };
            let h = 1e-5;
            let slope = (output(bias + h) - output(bias - h)) / (2.0 * h);
            assert!(
                (slope - expected_slope).abs() < 1e-6,
                "{control} at {bias}: {slope}"
            );
            let expected = Complex64::from_polar(1.0, 37.0_f64.to_radians()) * slope;
            for point in engine.run_ac(&deck(bias), &[1.0, 1e6]).unwrap() {
                let actual = voltage_at(&point, "out");
                assert!(
                    (actual - expected).norm() < 1e-6,
                    "{terminals} {control} at {bias}: {actual} vs {expected}"
                );
            }
        }
    }

    #[test]
    fn small_signal_matrix_contains_only_authored_physical_terms() {
        let netlist = Netlist::parse(
            "Physical AC operator\n\
             V1 in 0 AC 1\n\
             R1 in 0 1k\n\
             .END\n",
        )
        .expect("deck parses");
        let engine = Engine::default();
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);

        let ac_matrix = Engine::try_build_small_signal_ac_matrix(
            &circuit,
            &matrix,
            &vec![0.0; circuit.matrix_size()],
            2.0 * PI * 1.0e3,
        )
        .expect("small-signal matrix builds");
        let conductance = circuit.resistors.small_signal_conductance(0);

        assert_eq!(
            ac_matrix.to_dense_real(),
            vec![vec![conductance, 1.0], vec![1.0, 0.0]],
            "AC assembly must not add hidden node or branch diagonal terms"
        );
        assert_eq!(
            ac_matrix.to_dense_imag(),
            vec![vec![0.0, 0.0], vec![0.0, 0.0]]
        );
    }

    #[test]
    fn ac_rejects_empty_or_invalid_frequency_grid() {
        let netlist = ac_deck();
        let engine = Engine::default();

        let err = engine
            .run_ac(&netlist, &[])
            .expect_err("empty AC sweep must not report success");
        assert!(
            err.to_string().contains("frequency"),
            "unexpected error: {err}"
        );

        for freq in [f64::NAN, f64::INFINITY, -1.0] {
            let err = engine
                .run_ac(&netlist, &[freq])
                .expect_err("invalid AC frequency must not enter the solver");
            assert!(
                err.to_string().contains("finite") || err.to_string().contains("non-negative"),
                "unexpected error for freq={freq:?}: {err}"
            );
        }
    }

    #[test]
    fn ac_preserves_exact_grounded_source_phasors_in_short_and_parallel_sweeps() {
        let netlist = Netlist::parse(
            "Exact AC voltage constraint\n\
             V1 a 0 DC 0 AC 1\n\
             C1 a b 1m\n\
             R1 b 0 2\n\
             .END\n",
        )
        .expect("deck parses");
        let engine = Engine::default();
        let expected = Complex64::from_polar(1.0, 0.0);

        for frequencies in [
            vec![1.0, 10.0],
            vec![
                1.0,
                1.5848931924611136,
                2.51188643150958,
                3.9810717055349722,
                6.309573444801933,
                10.0,
                15.848931924611133,
                25.118864315095795,
                39.810717055349734,
                63.09573444801933,
                100.0,
                158.48931924611142,
                251.18864315095797,
                398.1071705534973,
                630.957344480193,
                1000.0,
            ],
        ] {
            let results = engine
                .run_ac(&netlist, &frequencies)
                .expect("AC solve succeeds");
            for point in &results {
                assert_eq!(
                    voltage_at(point, "a"),
                    expected,
                    "ideal source drifted at {} Hz",
                    point.frequency
                );
            }
        }
    }

    #[test]
    fn ac_projects_source_trees_without_breaking_shared_node_constraints() {
        let netlist = Netlist::parse(
            "Stacked AC voltage constraints\n\
             V1 a 0 AC 1\n\
             V2 b a AC 2\n\
             R1 b 0 1k\n\
             .END\n",
        )
        .expect("deck parses");
        let point = Engine::default()
            .run_ac(&netlist, &[1.0e3])
            .expect("AC solve succeeds")
            .remove(0);

        assert_eq!(voltage_at(&point, "a"), Complex64::new(1.0, 0.0));
        assert_eq!(voltage_at(&point, "b"), Complex64::new(3.0, 0.0));
    }

    #[test]
    fn ac_floating_source_projection_preserves_common_mode() {
        let netlist = Netlist::parse(
            "Floating AC voltage constraint\n\
             V1 p n AC 2\n\
             RP p 0 1k\n\
             RN n 0 1k\n\
             .END\n",
        )
        .expect("deck parses");
        let point = Engine::default()
            .run_ac(&netlist, &[1.0e3])
            .expect("AC solve succeeds")
            .remove(0);
        let vp = voltage_at(&point, "p");
        let vn = voltage_at(&point, "n");

        assert_eq!(vp - vn, Complex64::new(2.0, 0.0));
        assert!(
            (vp + vn).norm() <= 16.0 * Value::EPSILON,
            "floating common mode changed: Vp={vp}, Vn={vn}"
        );
    }

    /// A floating source whose low side the rest of the circuit holds at
    /// exactly zero: a controlled source with no small-signal drive (as the
    /// real-to-voltage converter is), the same source buffering a DC-only bias,
    /// or a resistor that carries no current. Equilibrating the gain's column
    /// leaves `V(fin)` an ULP off one for about a third of these gains; moving
    /// both nodes by half of it put the low side off zero, which every
    /// equation through it rejects with a backward error of one. Buffering the
    /// bias, the whole stack solves an ULP high instead: the projection zeroes
    /// `V(ctrl)` and the buffer's equation must zero `V(stim)` with it.
    #[test]
    fn ac_floating_source_keeps_a_low_side_the_circuit_holds_at_zero() {
        for hold in [
            "E1 stim 0 0 0 1\n",
            "VB ctrl 0 DC 1\nE1 stim 0 ctrl 0 1\n",
            "VB ctrl 0 DC 1\nE1 stim 0 ctrl 0 2\n",
            "R1 stim 0 1k\n",
        ] {
            for step in 101..=400 {
                let gain = Value::from(step) / 100.0;
                let netlist = Netlist::parse(&format!(
                    "Floating AC source on a held node\n{hold}VAC fin stim AC 1\nE2 out 0 fin 0 {gain}\nRO out 0 1k\n.END\n"
                ))
                .expect("deck parses");
                let point = Engine::default()
                    .run_ac(&netlist, &[1.0e3])
                    .unwrap_or_else(|error| panic!("{hold:?} with gain {gain}: {error}"))
                    .remove(0);

                assert_eq!(voltage_at(&point, "stim"), Complex64::new(0.0, 0.0));
                assert_eq!(voltage_at(&point, "fin"), Complex64::new(1.0, 0.0));
                assert!(
                    (voltage_at(&point, "out") - gain).norm() <= 4.0 * Value::EPSILON * gain,
                    "{hold:?} with gain {gain}: {}",
                    voltage_at(&point, "out")
                );
            }
        }
    }

    #[test]
    fn ac_zero_volt_probe_remains_exact_while_carrying_current() {
        let netlist = Netlist::parse(
            "Loaded zero-volt AC probe\n\
             I1 0 sense AC 1\n\
             VPROBE sense 0 0\n\
             .END\n",
        )
        .expect("deck parses");
        let point = Engine::default()
            .run_ac(&netlist, &[1.0e3])
            .expect("loaded zero-volt probe solves")
            .remove(0);

        assert_eq!(voltage_at(&point, "sense"), Complex64::new(0.0, 0.0));
        let probe_index = point
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("VPROBE"))
            .expect("probe branch is observable");
        assert!(
            (point.currents[probe_index].norm() - 1.0).abs() <= 16.0 * Value::EPSILON,
            "zero-volt probe did not carry the excitation current: {:?}",
            point.currents[probe_index]
        );
    }

    #[test]
    fn ac_voltage_sources_preserve_small_nonzero_excitations() {
        for magnitude in [1e-14, 1e-15, 1e-16, 1e-30, 1e-200, 1e-300] {
            for phase in [0.0_f64, 37.0, -90.0] {
                let netlist = Netlist::parse(&format!(
                    "Small voltage excitation\nV1 out 0 DC 0 AC {magnitude:e} {phase}\nR1 out 0 1\n.end"
                )).unwrap();
                let point = Engine::default()
                    .run_ac(&netlist, &[1.0])
                    .unwrap()
                    .remove(0);
                let expected = Complex64::from_polar(1.0, phase.to_radians());
                let actual = voltage_at(&point, "out") / magnitude;
                assert!(
                    (actual - expected).norm() < 2e-14,
                    "{magnitude:e}, {phase}: {actual}"
                );
                let branch = point
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("V1"))
                    .unwrap();
                assert!((point.currents[branch] / magnitude + expected).norm() < 2e-14);
            }
        }
    }

    #[test]
    fn ac_complex_source_stack_preserves_every_constraint() {
        let netlist = Netlist::parse(
            "Complex stacked AC constraints\n\
             V1 a 0 AC 0.75 20\n\
             V2 b a AC 1.25 -35\n\
             R1 b 0 1k\n\
             .END\n",
        )
        .expect("deck parses");
        let point = Engine::default()
            .run_ac(&netlist, &[1.0e3])
            .expect("complex source stack solves")
            .remove(0);
        let first = Complex64::from_polar(0.75, 20.0_f64.to_radians());
        let second = Complex64::from_polar(1.25, (-35.0_f64).to_radians());
        let va = voltage_at(&point, "a");
        let vb = voltage_at(&point, "b");

        assert_eq!(va, first);
        assert!(
            (vb - va - second).norm() <= 16.0 * Value::EPSILON * second.norm().max(1.0),
            "second stacked constraint drifted: Va={va}, Vb={vb}, target={second}"
        );
    }

    #[test]
    fn ac_projection_rejects_a_gross_raw_constraint_error() {
        let projection = AcVoltageConstraintProjection {
            constraints: vec![AcVoltageConstraint {
                node_pos: 1,
                node_neg: 0,
                target: Complex64::new(1.0, 0.0),
            }],
            components: vec![AcVoltageConstraintComponent {
                grounded: true,
                nodes: vec![(0, Complex64::new(0.0, 0.0)), (1, Complex64::new(1.0, 0.0))],
            }],
        };
        let mut solution = [Complex64::new(1.0 + 1.0e-8, 0.0)];

        assert!(matches!(
            projection.project(&mut solution),
            Err(SimulationError::Solver(SolverError::InaccurateSolution(_)))
        ));
        assert_eq!(solution, [Complex64::new(1.0 + 1.0e-8, 0.0)]);
    }

    fn floating_pair(target: Complex64, root_is_low_side: bool) -> AcVoltageConstraintProjection {
        // V(2) - V(1) = target, traversed from either end.
        let nodes = if root_is_low_side {
            vec![(1, Complex64::new(0.0, 0.0)), (2, target)]
        } else {
            vec![(2, Complex64::new(0.0, 0.0)), (1, -target)]
        };
        AcVoltageConstraintProjection {
            constraints: vec![AcVoltageConstraint {
                node_pos: 2,
                node_neg: 1,
                target,
            }],
            components: vec![AcVoltageConstraintComponent {
                grounded: false,
                nodes,
            }],
        }
    }

    #[test]
    fn floating_projection_keeps_its_smallest_node_and_moves_the_other() {
        let one = Complex64::new(1.0, 0.0);
        let below_one = Complex64::new(1.0 - Value::EPSILON / 2.0, 0.0);
        for root_is_low_side in [true, false] {
            let projection = floating_pair(one, root_is_low_side);

            // The solve of the C8 converter deck at 1590 Hz: the low side is
            // held at exactly zero and the high side lands an ULP below one.
            let mut solution = [Complex64::new(0.0, 0.0), below_one];
            projection
                .project(&mut solution)
                .expect("solver-sized residual");
            assert_eq!(solution, [Complex64::new(0.0, 0.0), one]);

            let mut solution = [
                Complex64::new(-0.25, 0.0),
                Complex64::new(0.75 + Value::EPSILON, 0.0),
            ];
            projection
                .project(&mut solution)
                .expect("solver-sized residual");
            assert_eq!(
                solution,
                [Complex64::new(-0.25, 0.0), Complex64::new(0.75, 0.0)]
            );
        }
    }

    #[test]
    fn floating_projection_stays_finite_near_numeric_limits() {
        let magnitude = Value::MAX / 4.0;
        let raw = [
            Complex64::new(magnitude, magnitude),
            Complex64::new(magnitude, magnitude),
        ];
        let mut solution = raw;

        floating_pair(Complex64::new(0.0, 0.0), true)
            .project(&mut solution)
            .expect("finite projection");
        assert_eq!(solution, raw);
    }

    #[test]
    fn ac_grounded_phase_source_uses_the_exact_rhs_phasor() {
        let netlist = Netlist::parse(
            "Phased AC voltage constraint\n\
             V1 a 0 AC 2 30\n\
             R1 a 0 1k\n\
             .END\n",
        )
        .expect("deck parses");
        let point = Engine::default()
            .run_ac(&netlist, &[1.0e3])
            .expect("AC solve succeeds")
            .remove(0);

        assert_eq!(
            voltage_at(&point, "a"),
            Complex64::from_polar(2.0, 30.0_f64.to_radians())
        );
    }

    #[test]
    fn ac_rejects_ideal_voltage_source_loops_before_projection() {
        let netlist = Netlist::parse(
            "Parallel ideal AC voltage sources\n\
             V1 a 0 AC 1\n\
             V2 a 0 AC 1\n\
             R1 a 0 1k\n\
             .END\n",
        )
        .expect("deck parses");
        let error = Engine::default()
            .run_ac(&netlist, &[1.0e3])
            .expect_err("an ideal-source loop has no unique branch currents");

        assert!(
            error.to_string().contains("ideal-source loop"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn xyce_capacitor_ic_branch_reports_physical_ac_lead_current() {
        let netlist = Netlist::parse(
            "Xyce capacitor IC AC current\n\
             V1 in 0 DC 0 AC 1\n\
             R1 in out 1k\n\
             C1 out 0 1u IC=0\n\
             .AC LIN 1 1k 1k\n\
             .END\n",
        )
        .expect("deck parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let result = engine
            .run_ac(&netlist, &[1.0e3])
            .expect("AC solve succeeds");
        let point = &result[0];
        assert_eq!(point.branch_names.as_ref(), ["V1", "C1"]);
        let current = point.currents[1];
        let omega_c = 2.0 * PI * 1.0e3 * 1.0e-6;
        let expected = Complex64::new(0.0, omega_c) / Complex64::new(1.0, omega_c * 1.0e3);
        assert!(
            (current - expected).norm() <= 1.0e-12,
            "expected I(C1)={expected}, got {current}"
        );
        assert_eq!(
            point
                .branch_names
                .iter()
                .filter(|name| name.eq_ignore_ascii_case("C1"))
                .count(),
            1,
            "capacitor IC current must not be duplicated"
        );
    }

    #[test]
    fn solution_dependent_ic_capacitor_uses_operating_point_capacitance_in_ac() {
        let netlist = Netlist::parse_with_options(
            "Xyce solution-dependent capacitor IC AC current\n\
             V1 in 0 DC 0 AC 1\n\
             VCTRL ctrl 0 DC 3 AC 0.5\n\
             R1 in out 1k\n\
             C1 out 0 C={1u*(1+V(ctrl))} IC=0.2\n\
             .AC LIN 1 1k 1k\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("solution-dependent capacitor AC deck parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let point = engine
            .run_ac(&netlist, &[1.0e3])
            .expect("solution-dependent capacitor AC solve succeeds")
            .remove(0);
        let current_index = point
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("C1"))
            .expect("IC capacitor current branch exists");
        let current = point.currents[current_index];
        let omega = 2.0 * PI * 1.0e3;
        let capacitance = 4.0e-6;
        let controlled_charge = 0.2 * 1.0e-6 * 0.5;
        let vout = (Complex64::new(1.0e-3, 0.0) - Complex64::new(0.0, omega * controlled_charge))
            / Complex64::new(1.0e-3, omega * capacitance);
        let expected = Complex64::new(0.0, omega)
            * (capacitance * vout + Complex64::new(controlled_charge, 0.0));
        assert!(
            (current - expected).norm() <= 1.0e-12,
            "expected I(C1)={expected}, got {current}"
        );
    }

    #[test]
    fn xyce_frequency_dependent_ordinary_param_relinearizes_each_ac_point() {
        let netlist = Netlist::parse_with_options(
            "Xyce live AC parameter\n\
             .PARAM RUNTIME_R={FREQ}\n\
             I1 out 0 AC 1\n\
             R1 out 0 {RUNTIME_R}\n\
             .AC LIN 2 10 100\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("frequency-dependent ordinary parameter parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let frequencies = [10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 100.0];
        let results = engine
            .run_ac(&netlist, &frequencies)
            .expect("frequency-dependent behavioralized resistor solves");
        assert_eq!(results.len(), frequencies.len());
        for (result, expected_resistance) in results.iter().zip(frequencies) {
            assert_eq!(result.frequency, expected_resistance);
            assert!(
                (result.voltages[0].norm() - expected_resistance).abs()
                    <= 1.0e-10 * expected_resistance,
                "FREQ-dependent resistor did not relinearize at {} Hz: {:?}",
                result.frequency,
                result.voltages[0]
            );
        }
    }

    #[test]
    fn ac_data_resolves_rows_and_rejects_unknown_tables() {
        let netlist = Netlist::parse(
            "AC DATA deck\n\
             .PARAM RVAL=1k\n\
             I1 out 0 AC 1\n\
             R1 out 0 {RVAL}\n\
             .DATA points\n\
             + FREQ RVAL\n\
             + 10 1k\n\
             + 100 2k\n\
             .ENDDATA\n\
             .AC DATA=points\n\
             .END\n",
        )
        .expect("AC DATA deck parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let (row_netlists, results) = engine
            .run_ac_data(&netlist, "POINTS")
            .expect("AC DATA rows solve");
        assert_eq!(row_netlists.len(), 2);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].frequency, 10.0);
        assert_eq!(results[1].frequency, 100.0);

        let error = engine
            .run_ac_data(&netlist, "missing")
            .expect_err("unknown AC DATA table must fail before solving");
        assert_eq!(
            error.to_string(),
            "Circuit error: .AC DATA references unknown .DATA table 'missing'"
        );
    }

    #[test]
    fn ac_data_resolves_globals_and_bare_passive_primary_values_atomically() {
        let netlist = Netlist::parse_with_options(
            "AC DATA parameter and device deck\n\
             .GLOBAL_PARAM mag=1 phase=0.1\n\
             Isrc 1 0 AC {mag} {phase}\n\
             R1 1 0 1k\n\
             C1 1 0 2u\n\
             .DATA table\n\
             + mag phase FREQ r1 c1\n\
             + 1 0.1 1 1k 2u\n\
             + 2 0.2 10 2k 3u\n\
             + 3 0.3 100 3k 4u\n\
             + 4 0.4 1k 4k 5u\n\
             + 5 0.5 10k 5k 6u\n\
             + 6 0.6 100k 6k 7u\n\
             .ENDDATA\n\
             .AC DATA=table\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("BUG_1043-shaped AC DATA deck parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let (rows, results) = engine
            .run_ac_data(&netlist, "table")
            .expect("all typed DATA targets resolve and solve");
        assert_eq!(rows.len(), 6);
        assert_eq!(results.len(), 6);

        for (index, (row, result)) in rows.iter().zip(&results).enumerate() {
            let scale = (index + 1) as Value;
            assert_eq!(result.frequency, 10.0f64.powi(index as i32));
            assert_eq!(row.params.get("mag"), Some(scale));
            assert!(
                (row.params.get("phase").expect("phase row parameter") - 0.1 * scale).abs()
                    <= Value::EPSILON * scale
            );

            let source = row
                .elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case("Isrc"))
                .expect("row retains current source");
            let crate::netlist::ElementKind::CurrentSource(crate::netlist::SourceSpec::Ac {
                magnitude,
                phase,
            }) = &source.kind
            else {
                panic!("row current source lost its AC specification");
            };
            assert_eq!(*magnitude, scale);
            let expected_phase_radians = (0.1 * scale).to_radians();
            assert!(
                (*phase - expected_phase_radians).abs() <= 4.0 * Value::EPSILON * scale,
                "row {} source phase expected {}, got {}",
                index + 1,
                expected_phase_radians,
                phase
            );
            let resistance = row
                .elements
                .iter()
                .find_map(|element| match &element.kind {
                    crate::netlist::ElementKind::Resistor { value, .. }
                        if element.name.eq_ignore_ascii_case("R1") =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .expect("row retains resistor");
            let capacitance = row
                .elements
                .iter()
                .find_map(|element| match &element.kind {
                    crate::netlist::ElementKind::Capacitor { value, .. }
                        if element.name.eq_ignore_ascii_case("C1") =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .expect("row retains capacitor");
            assert_eq!(resistance, scale * 1.0e3);
            // `5u` is the double nearest 5e-6, not 5 times the double nearest
            // 1e-6.
            assert_eq!(capacitance, [2e-6, 3e-6, 4e-6, 5e-6, 6e-6, 7e-6][index]);

            let omega = 2.0 * PI * result.frequency;
            let impedance_magnitude =
                1.0 / (resistance.recip().powi(2) + (omega * capacitance).powi(2)).sqrt();
            let expected_voltage_magnitude = scale * impedance_magnitude;
            assert!(
                (result.voltages[0].norm() - expected_voltage_magnitude).abs()
                    <= expected_voltage_magnitude * 1.0e-11,
                "row {} voltage magnitude is not the analytic parallel-RC result",
                index + 1
            );
        }
    }

    #[test]
    fn ac_data_target_resolution_honors_parameter_precedence_and_rejects_ambiguity() {
        let parameter_wins = Netlist::parse(
            "DATA precedence\n\
             .PARAM R1=10\n\
             I1 out 0 AC 1\n\
             R1 out 0 1k\n\
             .DATA points\n\
             + FREQ R1\n\
             + 1 20\n\
             .ENDDATA\n\
             .AC DATA=points\n\
             .END\n",
        )
        .expect("parameter/device collision deck parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let (rows, _) = engine
            .run_ac_data(&parameter_wins, "points")
            .expect("declared parameter wins over same-named device");
        assert_eq!(rows[0].params.get("R1"), Some(20.0));
        assert!(matches!(
            &rows[0].elements[1].kind,
            crate::netlist::ElementKind::Resistor { value, .. }
                if value.to_bits() == 1.0e3f64.to_bits()
        ));

        let alias_collision = Netlist::parse(
            "DATA canonical collision\n\
             I1 out 0 AC 1\n\
             R1 out 0 1k\n\
             .DATA points\n\
             + FREQ R1 R1:R\n\
             + 1 2k 3k\n\
             .ENDDATA\n\
             .AC DATA=points\n\
             .END\n",
        )
        .expect("duplicate target deck parses lexically");
        let error = engine
            .run_ac_data(&alias_collision, "points")
            .expect_err("bare and explicit primary aliases must be rejected");
        assert!(
            error
                .to_string()
                .contains("duplicates canonical target 'DEVICE:R1:R'")
        );

        let unknown = Netlist::parse(
            "DATA unknown target\n\
             I1 out 0 AC 1\n\
             R1 out 0 1k\n\
             .DATA points\n\
             + FREQ missing\n\
             + 1 2\n\
             .ENDDATA\n\
             .AC DATA=points\n\
             .END\n",
        )
        .expect("unknown target deck parses lexically");
        let error = engine
            .run_ac_data(&unknown, "points")
            .expect_err("unknown DATA target must fail closed");
        assert!(error.to_string().contains("does not resolve"));
    }

    #[test]
    fn sealed_include_data_device_overlay_survives_later_parameter_replay() {
        use std::path::PathBuf;

        use crate::abort_signal::NoAbort;
        use crate::netlist::{SealedSourceBundle, SealedSourceEdge};

        let root = PathBuf::from(r"C:\rspice-sealed-tests\data-root.cir");
        let include = PathBuf::from(r"C:\rspice-sealed-tests\passive.inc");
        let source = "sealed DATA replay\n\
                      .GLOBAL_PARAM mag=1\n\
                      .include passive.inc\n\
                      I1 out 0 AC {mag}\n\
                      .DATA points\n\
                      + FREQ mag R1\n\
                      + 10 2 2k\n\
                      .ENDDATA\n\
                      .AC DATA=points\n\
                      .END\n";
        let bundle = SealedSourceBundle::try_new_with_edges(
            [
                (root.clone(), source.to_owned()),
                (include.clone(), "R1 out 0 1k\n".to_owned()),
            ],
            [SealedSourceEdge {
                owner: root.clone(),
                requested_path: "passive.inc".to_owned(),
                target: include,
            }],
        )
        .expect("sealed source graph is valid");
        let netlist = Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
            source,
            &root,
            bundle,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
            &NoAbort,
        )
        .expect("sealed include deck parses without filesystem access");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let (rows, _) = engine
            .run_ac_data(&netlist, "points")
            .expect("sealed DATA row materializes");
        let row = &rows[0];
        assert_eq!(row.params.get("mag"), Some(2.0));
        assert!(matches!(
            row.elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case("R1"))
                .map(|element| &element.kind),
            Some(crate::netlist::ElementKind::Resistor { value, .. })
                if value.to_bits() == 2.0e3f64.to_bits()
        ));
        assert!(row.source_text.is_some());
        assert_eq!(row.source_path.as_deref(), Some(root.as_path()));

        let (replayed, _) = Engine::create_perturbed_netlist_multi(row, &[("mag".to_owned(), 3.0)])
            .expect("later parameter change replays the sealed graph and retained device overlay");
        assert_eq!(replayed.params.get("mag"), Some(3.0));
        assert!(matches!(
            replayed
                .elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case("R1"))
                .map(|element| &element.kind),
            Some(crate::netlist::ElementKind::Resistor { value, .. })
                if value.to_bits() == 2.0e3f64.to_bits()
        ));
        assert!(replayed.source_text.is_some());
        assert_eq!(replayed.source_path.as_deref(), Some(root.as_path()));
    }
}
