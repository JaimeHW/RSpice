//! Circuit-wide mixed Verilog-AMS trials and acceptance.
//!
//! The circuit owns one linked HDL process/driver/event state. Each mixed
//! model retains its analog equations, electrical A/D and D/A adapters, and a
//! local view of resolved digital signals. A numerical trial samples every
//! analog probe before due HDL execution, then publishes all A/D decisions
//! before dependent processes run. Only after shared settlement do analog
//! equations consume the digital values and stamp their contributions.
//!
//! The four entry points below — a Newton probe, an operating point, the
//! inspection of a converged candidate and an accepted timepoint — are four
//! callers of one protocol. [`crate::circuit::scheduler::TrialKind`] is the
//! whole of what separates them; the trial itself owns the rollback, so a
//! speculative exit restores every model view, analog candidate, process
//! resumption, driver and queue together. Acceptance validates every model
//! before promoting any participant. A CircuitData clone contains both the
//! accepted shared runtime and its views; an individual model checkpoint cannot
//! represent the shared process state.
//!
//! The shared runtime's next event joins the transient breakpoint list. Analog
//! electrical boundaries remain physical loads. Enrolled XSPICE event drivers
//! participate in the same numerical probe and acceptance barrier. Static
//! history observes the settled candidate without replaying digital events.

#[cfg(test)]
#[path = "mixed_signal/coupled_tests.rs"]
mod coupled_tests;
mod published_nets;
pub(super) use published_nets::PublishedHdlNets;

use super::external_models::{XspiceCompanionPolicy, XspiceDigitalBindings};
use super::scheduler::{Candidate, MAX_BOUNDARY_SETTLE_PASSES, TrialKind, named, shared_error};
use crate::circuit::CircuitData;
use crate::{SimulationError, Value};

use crate::xspice::verilog::{BoundaryBitSource, BoundaryBus, MixedSignalHost};

/// Host index, fully qualified name and HDL variable for a saved signal.
type HdlSaveBinding = (usize, String, crate::xspice::verilog::HdlVariable);

/// A converter input found at a decision boundary of a held equilibrium.
///
/// The held discrete state is frozen for every analysis that linearizes
/// around it, so a decision that a perturbation the size of the solver's own
/// error could have flipped is worth naming: the small-signal answer is the
/// answer for *this* decision, and the other one was equally consistent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThresholdFinding {
    /// The converter instance whose decision is in question.
    pub(crate) converter: String,
    /// The analog net its input senses.
    pub(crate) net: String,
    /// The mixed module port the decision feeds, as `instance.port`, when a
    /// module reads it.
    pub(crate) host_port: Option<String>,
    pub(crate) kind: ThresholdFindingKind,
    /// The input the converter decided on.
    pub(crate) voltage: Value,
}

/// What a residual proof's probe trial found about its candidate, kept for
/// the candidate inspection that follows it.
///
/// The residual proof restamps a converged candidate at its own solution,
/// and its probe trial settles the mixed modules there; the inspection that
/// follows opened a second trial and settled them again, at the same time,
/// interval, companion and voltages, from the same accepted state — every
/// trial in between is rolled back — to read the A/D roots, the analog
/// event roots and the discontinuity off the settled trial. The two trials
/// differ only in a monotonicity check that no candidate past the accepted
/// point reaches, so the proof's trial reads the same answers off its own
/// settle, and the inspection takes them when every input it would settle
/// from is bit for bit the one the proof settled from. Anything else — an
/// analog task or a design `$finish` to deliver, a refusal while reading, a
/// different solution — records nothing, and the inspection settles as it
/// always did.
#[derive(Debug, Clone)]
pub(crate) struct MixedInspectionRecord {
    key: InspectionKey,
    voltages: Vec<Value>,
    inspection: MixedCandidateInspection,
}

/// Every scalar a candidate inspection settles from, as bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InspectionKey {
    time: u64,
    dt: u64,
    analysis_step: (bool, bool),
    companion: [u64; 4],
    companion_two_history: bool,
    xyce_one_step_order2: bool,
    minimum_timestep: u64,
    converter_stepped: bool,
}

impl InspectionKey {
    fn of(
        candidate: Candidate,
        companion: XspiceCompanionPolicy<'_>,
        minimum_timestep: Value,
        converter_stepped: bool,
    ) -> Option<Self> {
        let coefficients = companion.coefficients;
        Some(Self {
            time: candidate.time.to_bits(),
            dt: candidate.dt.to_bits(),
            analysis_step: candidate.analysis_step?,
            companion: [
                coefficients.coeff_g.to_bits(),
                coefficients.coeff_v_n.to_bits(),
                coefficients.coeff_v_n_minus_1.to_bits(),
                coefficients.coeff_i_n.to_bits(),
            ],
            companion_two_history: coefficients.needs_two_history,
            xyce_one_step_order2: companion.xyce_one_step_order2,
            minimum_timestep: minimum_timestep.to_bits(),
            converter_stepped,
        })
    }
}

impl MixedInspectionRecord {
    fn answers(&self, key: InspectionKey, voltages: &[Value]) -> bool {
        self.key == key
            && self.voltages.len() == voltages.len()
            && self
                .voltages
                .iter()
                .zip(voltages)
                .all(|(recorded, voltage)| recorded.to_bits() == voltage.to_bits())
    }
}

/// Running minimum over a trial. A transition corner must be landed on,
/// but does not run a crossing body or start a root chase. On a tie the
/// crossing still runs.
#[derive(Default)]
pub(super) struct AnalogRefinement {
    pub time: Option<Value>,
    pub crossing: bool,
}

impl AnalogRefinement {
    pub fn inspect(
        &mut self,
        device: &rspice_veriloga::device::VerilogADevice,
    ) -> Result<bool, rspice_veriloga::vm::VmError> {
        let root = device.try_transient_event_refinement_time()?;
        let corner = device.transition_corner_refinement_time();
        if let Some(time) = root
            && self.time.is_none_or(|previous| time <= previous)
        {
            self.time = Some(time);
            self.crossing = true;
        }
        if let Some(time) = corner
            && self.time.is_none_or(|previous| time < previous)
        {
            self.time = Some(time);
            self.crossing = false;
        }
        Ok(root.is_some() || corner.is_some())
    }
}

/// The candidate inspection's answer, read off a probe trial settled and
/// stamped at the candidate exactly as the inspection reads it off its own:
/// an A/D root inside the interval first; otherwise each instance's
/// discontinuity and analog event root. `None` where the inspection would
/// deliver something (a design `$finish`, an analog task) or refuse, which
/// it then does itself.
fn record_inspection(
    hosts: &[MixedSignalHost],
    participants: &[u32],
    refinement: Option<Value>,
    finishing: bool,
) -> Option<MixedCandidateInspection> {
    if refinement.is_some() {
        return Some(MixedCandidateInspection {
            refinement,
            analog_event_root: false,
            discontinuity: false,
        });
    }
    if finishing {
        return None;
    }
    let mut refinement = AnalogRefinement::default();
    let mut discontinuity = false;
    for &index in participants {
        let host = &hosts[index as usize];
        discontinuity |= host.candidate_discontinuity();
        let device = host.analog_device();
        if !refinement.inspect(device).ok()?
            && device
                .first_candidate_analog_task(rspice_veriloga_runtime::AnalogTaskKind::Finish)
                .ok()?
                .is_some()
        {
            return None;
        }
    }
    Some(MixedCandidateInspection {
        refinement: refinement.time,
        analog_event_root: refinement.crossing,
        discontinuity,
    })
}

/// What inspecting a converged candidate found in the mixed modules.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct MixedCandidateInspection {
    /// The earliest root strictly inside the candidate's interval that the
    /// solver is asked to land on.
    pub(crate) refinement: Option<Value>,
    /// Whether that root is an analog block's own `cross`/`above` event, whose
    /// body runs in the solve that lands on it, rather than an A/D converter's
    /// threshold crossing, which only the discrete half reads.
    pub(crate) analog_event_root: bool,
    /// Some host's electrical change at the candidate cannot be compared with
    /// smooth history (its `candidate_discontinuity`).
    pub(crate) discontinuity: bool,
}

/// Which boundary a [`ThresholdFinding`] sits on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ThresholdFindingKind {
    /// Within Newton's own tolerance of a switching threshold.
    OnThreshold { threshold: Value },
    /// Inside an unknown or hysteresis band with no earlier decision, so the
    /// converter published X.
    UndefinedBand { low: Value, high: Value },
}

impl std::fmt::Display for ThresholdFinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "converter '{}' input on net '{}'",
            self.converter, self.net
        )?;
        if let Some(port) = &self.host_port {
            write!(f, " (feeding '{port}')")?;
        }
        match self.kind {
            ThresholdFindingKind::OnThreshold { threshold } => write!(
                f,
                " sits on its threshold {threshold:e} V at the held equilibrium \
                 (v = {:e} V); the frozen decision is one of two consistent ones",
                self.voltage
            ),
            ThresholdFindingKind::UndefinedBand { low, high } => write!(
                f,
                " lies inside its undefined band ({low:e} V, {high:e} V) with no earlier \
                 decision (v = {:e} V); the held equilibrium carries X",
                self.voltage
            ),
        }
    }
}

/// The held equilibrium of one DC sweep point, carried into the circuit the
/// next point rebuilds.
///
/// A sibling of the transient checkpoint's mixed image rather than one, for
/// the reasons that image cannot serve: it never leaves the analysis, so it is
/// shared copy-on-write instead of serialized; and it is a time-zero
/// equilibrium no time was ever accepted at, where the transient image is an
/// accepted timepoint. Only the discrete state travels — the wheel's store
/// and each instance's accepted decision bank. Every analog half is rebuilt
/// with the circuit at the new point's parameter values.
#[derive(Clone, Debug)]
pub(crate) struct MixedEquilibriumImage {
    coordinator: crate::xspice::verilog::CoordinatorEquilibriumImage,
    hosts: Vec<crate::xspice::verilog::HostEquilibriumImage>,
}

/// The capability token of an analysis whose coupled t = 0 fixed point does
/// not exist: the discrete state of a mixed loop has no consistent value at
/// the operating point.
pub(crate) const MIXED_ASTABLE_CAPABILITY: &str = "analysis.mixed_signal.astable";

/// Refuse how an HDL instance's ports meet the deck's nets.
fn port_discipline_refusal(instance: &str, detail: impl Into<String>) -> SimulationError {
    crate::ElaborationError::new(crate::ElaborationErrorKind::PortDiscipline, detail)
        .instance(instance)
        .into()
}

/// The potential of one circuit node in a solution, ground at zero.
fn node_voltage(solution: &[Value], node: usize) -> Value {
    if node == 0 {
        0.0
    } else {
        solution.get(node - 1).copied().unwrap_or(0.0)
    }
}

/// How a finding names the analog net one converter input element senses.
fn analog_input_net(
    connection: &crate::xspice::PortConnection,
    element: usize,
    node_name: &dyn Fn(usize) -> String,
) -> String {
    use crate::xspice::{AnalogInputConnection, PortConnection};
    let pair = |pos: usize, neg: usize| {
        if neg == 0 {
            node_name(pos)
        } else {
            format!("{},{}", node_name(pos), node_name(neg))
        }
    };
    match connection {
        PortConnection::Analog(node) => node_name(*node),
        PortConnection::Differential(pos, neg) => pair(*pos, *neg),
        PortConnection::AnalogVector(nodes) => nodes
            .get(element)
            .map_or_else(|| format!("element {element}"), |node| node_name(*node)),
        PortConnection::TypedAnalogVector(elements) => match elements.get(element) {
            Some(AnalogInputConnection::Node(node)) => node_name(*node),
            Some(
                AnalogInputConnection::Differential(pos, neg)
                | AnalogInputConnection::VoltageOutput { pos, neg }
                | AnalogInputConnection::CurrentOutput { pos, neg }
                | AnalogInputConnection::Hybrid { pos, neg, .. },
            ) => pair(*pos, *neg),
            _ => format!("element {element}"),
        },
        _ => format!("element {element}"),
    }
}

impl CircuitData {
    /// Enrich a terminal solver failure without changing convergence recovery
    /// or accepting any speculative boundary state.
    ///
    /// `after_edge` says the failure followed an accepted boundary edge, which
    /// makes a single switch in the rejected probes evidence; otherwise a net
    /// is named only once it has switched repeatedly.
    pub(crate) fn annotate_mixed_convergence_failure(
        &self,
        error: SimulationError,
        time: Value,
        after_edge: bool,
    ) -> SimulationError {
        if !error.is_convergence_failure() {
            return error;
        }
        // Read from the parked ledgers rather than from the instances: the
        // trial that recorded these samples handed them back to the scheduler
        // when it closed, which is what keeps a rolled-back probe from erasing
        // them. An empty vector is a circuit no trial has yet opened.
        let mut context = self
            .mixed_signal_hosts
            .iter()
            .zip(&self.scheduler.ledgers)
            .filter_map(|(host, ledger)| {
                host.rejected_probe_activity(ledger, time, if after_edge { 1 } else { 3 })
            });
        let Some(first) = context.next() else {
            return error;
        };
        let mut detail = first;
        // Bound the rendered context even when a design has many instances.
        for item in context.by_ref().take(7) {
            detail.push_str("; ");
            detail.push_str(&item);
        }
        if context.next().is_some() {
            detail.push_str("; additional switching instances omitted");
        }
        error.with_convergence_context(&detail)
    }

    /// A failed operating point's convergence failure, refused instead when
    /// a mixed instance's rejected solves went round a cycle of discrete
    /// states through the boundary and the circuit, so that the coupled t = 0
    /// fixed point `kind` needs does not exist (see
    /// `MixedSignalHost::operating_point_cycle`). Any other error, and a
    /// failure the solves do not explain, is unchanged: a module whose inputs
    /// toggled only because the analog solve around them wandered, with no
    /// path back from what it drives, is no loop.
    ///
    /// `matrix` is the solve's matrix, whose frozen pattern says which nets
    /// the circuit couples. The refusal is typed, on the instance the loop
    /// runs through, and says what does work: a transient, which starts from a
    /// state rather than solving for one.
    pub(crate) fn refuse_coupled_loop_without_fixed_point(
        &self,
        error: SimulationError,
        kind: crate::identity::AnalysisKind,
        matrix: &crate::solver::StaticMatrix,
    ) -> SimulationError {
        if !error.is_convergence_failure() || self.mixed_signal_hosts.is_empty() {
            return error;
        }
        let drivers = |node| self.event_net_drivers(node);
        let components = self.outside_components(matrix);
        let joined = |a: usize, b: usize| {
            a != 0
                && b != 0
                && components
                    .get(a)
                    .zip(components.get(b))
                    .is_some_and(|(a, b)| a == b)
        };
        let Some((instance, detail)) = self
            .mixed_signal_hosts
            .iter()
            .zip(&self.scheduler.ledgers)
            .find_map(|(host, ledger)| {
                host.operating_point_cycle(ledger, &drivers, &joined)
                    .map(|detail| (host.instance_name(), detail))
            })
        else {
            return error;
        };
        let remedy = if kind == crate::identity::AnalysisKind::Tran {
            "Start this transient with UIC instead, or give its start with .IC"
        } else {
            "A transient needs no operating point: run one with UIC, or give its start with .IC"
        };
        crate::UnsupportedCapabilityError::new(
            MIXED_ASTABLE_CAPABILITY,
            format!("{detail}. {remedy}"),
        )
        .for_analysis_kind(kind)
        .for_instance(instance)
        .into()
    }

    /// Which nets reach one another through the circuit, as one component
    /// label per 1-based matrix index (nodes, then branches, then private
    /// state; ground, `0`, joins nothing). Two nets share a label when the
    /// frozen matrix pattern couples them, directly or through other unknowns,
    /// or when an XSPICE instance connects them, which is how a path crosses
    /// between analog nodes and event nets. A node an independent voltage
    /// source holds against ground joins nothing either: it is fixed, so it
    /// carries no change from one side to the other.
    ///
    /// A mixed module's processes are not in it, so a path between two of its
    /// ports is a path around the module. Its analog equations are, but the
    /// matrix reserves one conservative dense block over every terminal of a
    /// mixed module and the nodes its D/A bridges drive, whether its
    /// equations couple them or not; a pattern entry between two such nodes
    /// joins them only when the last assembled Jacobian holds a value there,
    /// so a digital module's unused terminals do not short its input to its
    /// output.
    fn outside_components(&self, matrix: &crate::solver::StaticMatrix) -> Vec<usize> {
        fn root(parent: &mut [usize], mut key: usize) -> usize {
            while parent[key] != key {
                parent[key] = parent[parent[key]];
                key = parent[key];
            }
            key
        }
        let size = self.matrix_size() + 1;
        let mut held = vec![false; size];
        held[0] = true;
        for (&pos, &neg) in self
            .voltage_sources
            .node_pos
            .iter()
            .zip(&self.voltage_sources.node_neg)
        {
            if let (node, 0) | (0, node) = (pos, neg)
                && let Some(slot) = held.get_mut(node)
            {
                *slot = true;
            }
        }
        let mut reserved = vec![false; size];
        for node in self.mixed_signal_coupled_nodes().flatten() {
            if let Some(slot) = reserved.get_mut(node) {
                *slot = true;
            }
        }
        let mut parent: Vec<usize> = (0..size).collect();
        let mut join = |a: usize, b: usize| {
            if a >= size || b >= size || held[a] || held[b] {
                return;
            }
            let (a, b) = (root(&mut parent, a), root(&mut parent, b));
            parent[a.max(b)] = a.min(b);
        };
        for (row, col, value) in matrix.stored_entries() {
            let (a, b) = (row + 1, col + 1);
            let in_reserved_block = reserved.get(a).copied().unwrap_or(false)
                && reserved.get(b).copied().unwrap_or(false);
            if !in_reserved_block || value != 0.0 {
                join(a, b);
            }
        }
        let mut keys = Vec::new();
        for instance in &self.xspice_instances {
            keys.clear();
            for connection in instance.connections() {
                self.connection_keys(connection, &mut keys);
            }
            for pair in keys.windows(2) {
                join(pair[0], pair[1]);
            }
        }
        (0..size).map(|key| root(&mut parent, key)).collect()
    }

    /// Every 1-based matrix index an XSPICE connection touches: its nodes,
    /// and the branch of a branch current it reads or imposes.
    fn connection_keys(&self, connection: &crate::xspice::PortConnection, keys: &mut Vec<usize>) {
        use crate::xspice::{AnalogInputConnection as Input, PortConnection as Port};
        let branch = |ordinal: usize| self.get_branch_matrix_index(ordinal);
        match connection {
            Port::Analog(node)
            | Port::Digital(node)
            | Port::DigitalInverted(node)
            | Port::Real(node) => keys.push(*node),
            Port::Differential(pos, neg)
            | Port::CurrentOutput { pos, neg }
            | Port::VoltageOutput { pos, neg } => keys.extend([*pos, *neg]),
            Port::CurrentProbe {
                pos,
                neg,
                branch_ordinal,
            }
            | Port::Hybrid {
                pos,
                neg,
                branch_ordinal,
            } => keys.extend([*pos, *neg, branch(*branch_ordinal)]),
            Port::AnalogVector(nodes) | Port::DigitalVector(nodes) | Port::RealVector(nodes) => {
                keys.extend(nodes);
            }
            Port::DigitalVectorMapped(nodes) => keys.extend(nodes.iter().map(|net| net.node)),
            Port::TypedAnalogVector(inputs) => {
                for input in inputs {
                    match input {
                        Input::Node(node) => keys.push(*node),
                        Input::Differential(pos, neg)
                        | Input::CurrentOutput { pos, neg }
                        | Input::VoltageOutput { pos, neg } => keys.extend([*pos, *neg]),
                        Input::CurrentProbe {
                            pos,
                            neg,
                            branch_ordinal,
                        }
                        | Input::Hybrid {
                            pos,
                            neg,
                            branch_ordinal,
                        } => keys.extend([*pos, *neg, branch(*branch_ordinal)]),
                        Input::BranchCurrent { branch_ordinal }
                        | Input::NamedBranchCurrent {
                            branch_ordinal: Some(branch_ordinal),
                            ..
                        } => keys.push(branch(*branch_ordinal)),
                        Input::NamedBranchCurrent {
                            branch_ordinal: None,
                            ..
                        }
                        | Input::NamedCurrentSource { .. } => {}
                    }
                }
            }
            Port::BranchCurrent { branch_ordinal }
            | Port::NamedBranchCurrent {
                branch_ordinal: Some(branch_ordinal),
                ..
            } => keys.push(branch(*branch_ordinal)),
            Port::NamedBranchCurrent {
                branch_ordinal: None,
                ..
            }
            | Port::NamedCurrentSource { .. }
            | Port::Null => {}
        }
    }

    /// Who drives event net `node` from outside a mixed module, as a boundary
    /// diagnostic names them: each code model with an output on it, as
    /// `instance (model)`, the model being the converter module the build's
    /// insertion record gives an inserted one.
    fn event_net_drivers(&self, node: usize) -> Vec<String> {
        use crate::xspice::{PortConnection, PortDirection};
        self.xspice_instances
            .iter()
            .filter(|instance| {
                instance
                    .ports()
                    .iter()
                    .zip(instance.connections())
                    .any(|(port, connection)| {
                        port.direction != PortDirection::In
                            && match connection {
                                PortConnection::Digital(net)
                                | PortConnection::DigitalInverted(net) => *net == node,
                                PortConnection::DigitalVector(nets) => nets.contains(&node),
                                PortConnection::DigitalVectorMapped(nets) => {
                                    nets.iter().any(|net| net.node == node)
                                }
                                _ => false,
                            }
                    })
            })
            .map(|instance| {
                let model = self
                    .converter_record(&instance.name)
                    .map_or_else(|| instance.model_name(), |record| &record.module);
                format!("{} ({model})", instance.name)
            })
            .collect()
    }

    /// Name what every mixed instance's boundary crosses, for the boundary
    /// diagnostics: each node's deck name, and the deck converter on each
    /// converted port as `instance (module)`, with the module the build's
    /// insertion record gives it, or its code model where the build inserted
    /// none.
    fn name_boundary_crossings(&mut self) {
        let mut endpoints = std::collections::BTreeSet::new();
        for host in &self.mixed_signal_hosts {
            host.converter_event_endpoints(|_, endpoint| {
                endpoints.insert(endpoint);
            });
        }
        let mut labels = std::collections::BTreeMap::new();
        let converters = if endpoints.is_empty() {
            &[][..]
        } else {
            &self.xspice_instances[..]
        };
        for converter in converters {
            let mut name = |node: usize| {
                if endpoints.contains(&node) {
                    labels.entry(node).or_insert_with(|| {
                        let module = self
                            .converter_record(&converter.name)
                            .map_or_else(|| converter.model_name(), |record| &record.module);
                        format!("{} ({module})", converter.name)
                    });
                }
            };
            for connection in converter.connections() {
                match connection {
                    crate::xspice::PortConnection::Digital(node)
                    | crate::xspice::PortConnection::DigitalInverted(node) => name(*node),
                    crate::xspice::PortConnection::DigitalVector(nodes) => {
                        nodes.iter().for_each(|node| name(*node));
                    }
                    _ => {}
                }
            }
        }
        // One pass over the node map, as `node_name_by_id` spells a node:
        // its least name.
        let mut nodes = std::collections::BTreeSet::new();
        for host in &self.mixed_signal_hosts {
            host.boundary_trace_bindings(|node, _, _, _| {
                nodes.insert(node);
            });
        }
        let mut names: std::collections::BTreeMap<usize, &str> = std::collections::BTreeMap::new();
        for (name, id) in &self.node_map {
            if nodes.contains(id) {
                names
                    .entry(*id)
                    .and_modify(|least| *least = (*least).min(name.as_str()))
                    .or_insert(name.as_str());
            }
        }
        for host in &mut self.mixed_signal_hosts {
            host.name_boundary_crossings(
                |endpoint| labels.get(&endpoint).cloned(),
                |node| names.get(&node).map(|name| (*name).to_owned()),
            );
        }
    }

    /// The cross-domain loop the instances' accepted boundary histories show,
    /// named by instance, when a boundary net has moved at `minimum_run`
    /// consecutive accepted points with nothing scheduled to explain any of
    /// them. `None` when no instance's history shows one.
    ///
    /// For a guard that is refusing the run for a reason of its own — the
    /// stepper pinned at its floor — and should say why when the reason is a
    /// zero-delay loop: see `MixedSignalHost::accepted_boundary_loop`.
    pub(crate) fn mixed_boundary_loop(&self, minimum_run: u32) -> Option<SimulationError> {
        self.mixed_signal_hosts.iter().find_map(|host| {
            host.accepted_boundary_loop(minimum_run)
                .and_then(|error| named::<()>(host, Err(error)).err())
        })
    }

    /// Whether any mixed Verilog-AMS module is instantiated.
    #[inline]
    pub(crate) fn has_mixed_signal_hosts(&self) -> bool {
        !self.mixed_signal_hosts.is_empty()
    }

    pub(crate) fn mixed_periodic_state(
        &self,
        time: f64,
    ) -> Result<Option<crate::xspice::verilog::host::checkpoint::PeriodicHostState>, String> {
        if !self.has_mixed_signal_hosts() {
            return Ok(None);
        }
        self.scheduler
            .mixed_digital_coordinator
            .as_ref()
            .ok_or("the digital scheduler has no accepted image")?
            .periodic_state(time)
            .map(Some)
    }

    /// Whether the accepted point stepped a digital-to-analog drive of any
    /// instance: the solution accepted there is the drive's left limit, and
    /// the interval leaving it opens on a right limit no accepted sample
    /// holds. See `MixedSignalHost::accepted_point_stepped_a_drive`.
    pub(crate) fn accepted_point_stepped_a_mixed_drive(&self) -> bool {
        self.mixed_signal_hosts
            .iter()
            .any(MixedSignalHost::accepted_point_stepped_a_drive)
    }

    /// The edge completion each instance asks for: the end of a step a
    /// discrete value its analog block reads took at the accepted point. See
    /// `MixedSignalHost::read_step_completion`.
    pub(crate) fn mixed_read_step_completions(&self) -> impl Iterator<Item = Value> + '_ {
        self.mixed_signal_hosts
            .iter()
            .filter_map(MixedSignalHost::read_step_completion)
    }

    /// Whether an event at the accepted point reached a converter on a net
    /// a module shares with code models: an inout port's converter, or one
    /// a code model drives beside a module port. A connect D/A changes from
    /// the first instant after its edge, so the solution accepted there is
    /// the left limit, as for a module's own D/A drive
    /// (`MixedSignalHost::accepted_point_stepped_a_drive`), which reads only
    /// its output ports' bits.
    fn boundary_converter_stepped_at_accepted_point(&mut self) -> bool {
        let Some(accepted) = self
            .mixed_signal_hosts
            .first()
            .and_then(MixedSignalHost::accepted_seconds)
            .filter(|accepted| *accepted > 0.0)
        else {
            return false;
        };
        let Some(bindings) = self.scheduler.mixed_xspice_bindings.clone() else {
            return false;
        };
        self.xspice_analog_input_event_since(accepted, |node| bindings.contains_node(node))
    }

    /// Register one elaborated mixed module.
    pub(crate) fn add_mixed_signal_host(
        &mut self,
        mut host: MixedSignalHost,
    ) -> Result<(), SimulationError> {
        if self.scheduler.mixed_digital_coordinator.is_some() {
            return Err(crate::ElaborationError::new(
                crate::ElaborationErrorKind::Internal,
                "mixed instances cannot be added after circuit digital elaboration",
            )
            .instance(host.instance_name())
            .into());
        }
        host.set_simulation_parameters(self.generated_simulation_parameters);
        self.mixed_signal_hosts.push(host);
        Ok(())
    }

    pub(crate) fn finalize_mixed_digital(
        &mut self,
        event_nodes: &std::collections::BTreeSet<usize>,
        control: &dyn rspice_veriloga::PipelineControl,
    ) -> Result<(), SimulationError> {
        if !self.mixed_signal_hosts.is_empty() && self.scheduler.mixed_digital_coordinator.is_none()
        {
            self.refuse_overdriven_real_nets(event_nodes)?;
            // Elaboration can refuse a connection after creating the linked
            // runtime. Preserve the previous owners until every attachment has
            // validated; a partial link must not leave standalone models as views.
            let rollback = self.mixed_signal_hosts.clone();
            let connect_modules = self
                .converter_insertions
                .iter()
                .filter(|insertion| insertion.kind == super::ConverterKind::Authored)
                .map(|insertion| insertion.instance.clone())
                .collect();
            let linked = (|| {
                let mut coordinator =
                    crate::xspice::verilog::MixedDigitalCoordinator::enroll_with_connect_modules(
                        &mut self.mixed_signal_hosts,
                        event_nodes,
                        control,
                        &connect_modules,
                    )
                    .map_err(shared_error)?;
                let bindings = XspiceDigitalBindings::enroll_circuit(self, &mut coordinator)
                    .map_err(|error| shared_error(error.into()))?;
                Ok::<_, SimulationError>((coordinator, bindings))
            })();
            let (coordinator, bindings) = match linked {
                Ok(linked) => linked,
                Err(error) => {
                    self.mixed_signal_hosts = rollback;
                    return Err(error);
                }
            };
            let sampled = self.analog_sampled_real_nodes();
            let solution_samples = self.solution_sampled_real_nodes();
            for host in &mut self.mixed_signal_hosts {
                host.declare_analog_sampled_reals(&sampled, &solution_samples);
            }
            self.name_boundary_crossings();
            for (node, real) in coordinator.event_domains() {
                self.net_kinds.register(
                    node,
                    if real {
                        super::NetKind::Real
                    } else {
                        super::NetKind::Digital
                    },
                );
            }
            self.scheduler.mixed_digital_coordinator = Some(coordinator);
            self.scheduler.mixed_xspice_bindings = bindings.map(std::sync::Arc::new);
            self.scheduler.publish_event_lattice();
        }
        Ok(())
    }

    /// Refuse an event net that two instances drive through plain `wreal`
    /// ports, or that their ports join under different resolutions.
    ///
    /// Verilog-AMS LRM 2.4 section 6.5.3 permits a maximum of one driver of a
    /// real-valued net. The front end refuses a second inside one module; two
    /// instances meet only on a deck net the linker joins them on, which is
    /// one of `event_nodes`, where the linked design would otherwise fail its
    /// own validation in words about driver indices. The real ports that drive
    /// one electrical node join one net the same way, and the bridge planner
    /// asks the same question of them (`refuse_unresolvable_real_nets`).
    fn refuse_overdriven_real_nets(
        &self,
        event_nodes: &std::collections::BTreeSet<usize>,
    ) -> Result<(), SimulationError> {
        self.refuse_unresolvable_real_nets(self.mixed_signal_hosts.iter().flat_map(|host| {
            host.real_output_ports()
                .into_iter()
                .filter(|(node, ..)| event_nodes.contains(node))
                .map(|(node, port, resolution, drives)| {
                    (node, host.instance_name(), port, resolution, drives)
                })
        }))
    }

    /// Refuse a real-valued net its ports cannot resolve: a second driver of
    /// a plain `wreal`, which Verilog-AMS LRM 2.4 section 6.5.3 does not
    /// permit, or ports whose net types name different resolutions, since a
    /// net combines its drivers one way.
    ///
    /// Each item is one port joining the net on `node`: the node, the
    /// instance, the port, the resolution its net type names and whether the
    /// instance drives it. The refusal names the second port's instance, and
    /// the first port and instance it meets.
    pub(crate) fn refuse_unresolvable_real_nets<'a>(
        &self,
        ports: impl IntoIterator<
            Item = (
                usize,
                &'a str,
                &'a str,
                rspice_veriloga::canonical_ir::digital::DigitalRealResolution,
                bool,
            ),
        >,
    ) -> Result<(), SimulationError> {
        use rspice_veriloga::canonical_ir::digital::DigitalRealResolution;
        let mut first_port = std::collections::BTreeMap::new();
        let mut first_driver: std::collections::BTreeMap<usize, (&str, &str)> =
            std::collections::BTreeMap::new();
        let node_name = |node: usize| {
            self.node_names_sorted()
                .get(node.wrapping_sub(1))
                .cloned()
                .unwrap_or_else(|| "<unnamed>".to_owned())
        };
        for (node, instance, port, resolution, drives) in ports {
            let &mut (first_instance, first, first_resolution) = first_port
                .entry(node)
                .or_insert((instance, port, resolution));
            if first_resolution != resolution {
                let node_name = node_name(node);
                return Err(port_discipline_refusal(
                    instance,
                    format!(
                        "its `{}` port '{port}' joins the real-valued net '{node_name}', which \
                         the `{}` port '{first}' of instance '{first_instance}' joins as well; \
                         a net combines its drivers one way, so declare both ports with the \
                         same net type",
                        resolution.keyword(),
                        first_resolution.keyword(),
                    ),
                ));
            }
            if !drives || resolution != DigitalRealResolution::Single {
                continue;
            }
            let Some(&(first_instance, first)) = first_driver.get(&node) else {
                first_driver.insert(node, (instance, port));
                continue;
            };
            let node_name = node_name(node);
            return Err(port_discipline_refusal(
                instance,
                format!(
                    "its port '{port}' drives the wreal net '{node_name}', which port \
                     '{first}' of instance '{first_instance}' drives as well; Verilog-AMS LRM \
                     2.4 section 6.5.3 permits one driver of a real-valued net, so give \
                     '{node_name}' one driver, or give both ports the resolution that \
                     combines them: `wrealsum`, `wrealavg`, `wrealmin` or `wrealmax`, or \
                     every plain `wreal` one with `.options wreal_resolution=sum|avg|min|max`"
                ),
            ));
        }
        Ok(())
    }

    /// Every real event net a code model drives from the analog solution: an
    /// instance that reads a node voltage and publishes a real, which is what a
    /// V-to-real converter is whether elaboration inserted it or the deck
    /// authored it.
    fn analog_sampled_real_nodes(&self) -> std::collections::BTreeSet<usize> {
        let mut nodes = std::collections::BTreeSet::new();
        for instance in &self.xspice_instances {
            let mut reads_analog = false;
            instance.for_each_analog_input_net(|_| reads_analog = true);
            if reads_analog {
                instance.for_each_real_output_driver(|target| {
                    nodes.insert(target.node_id);
                });
            }
        }
        nodes
    }

    /// The real event nets only a sample of the analog solution moves: every
    /// code model driving one reads a node voltage and no event input, so it
    /// publishes only when it is evaluated at an accepted point, and no mixed
    /// module drives it. A sampler with a clock or an enable input is left
    /// out, because what moves its output is then that input's event.
    fn solution_sampled_real_nodes(&self) -> std::collections::BTreeSet<usize> {
        let mut sampled = std::collections::BTreeSet::new();
        let mut otherwise = std::collections::BTreeSet::new();
        for instance in &self.xspice_instances {
            let mut reads_analog = false;
            instance.for_each_analog_input_net(|_| reads_analog = true);
            let mut reads_events = false;
            instance.for_each_event_input_net(|_, _| reads_events = true);
            let drivers = if reads_analog && !reads_events {
                &mut sampled
            } else {
                &mut otherwise
            };
            instance.for_each_real_output_driver(|target| {
                drivers.insert(target.node_id);
            });
        }
        for host in &self.mixed_signal_hosts {
            for (port, _) in host.direct_event_ports() {
                if port.direction
                    != rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Input
                {
                    otherwise.insert(port.node);
                }
            }
        }
        sampled.retain(|node| !otherwise.contains(node));
        sampled
    }

    /// Check the existing electrical-boundary adapter against the complete
    /// event topology, including instances created after a mixed module.
    /// Direct event bindings require the circuit scheduling coordinator; the
    /// current host must not accidentally reach them through an analog bridge.
    pub(crate) fn validate_mixed_event_connections(
        &self,
        event_nodes: &std::collections::BTreeSet<usize>,
    ) -> Result<(), SimulationError> {
        for host in &self.mixed_signal_hosts {
            host.validate_direct_event_ports(event_nodes)
                .map_err(|error| {
                    port_discipline_refusal(host.instance_name(), error.to_string())
                })?;
            for node in host.direct_real_nodes() {
                if matches!(
                    self.net_kinds.kind(node),
                    super::NetKind::Digital | super::NetKind::DigitalAndReal
                ) {
                    return Err(port_discipline_refusal(
                        host.instance_name(),
                        "a real-valued HDL port and a four-state XSPICE event port require explicit domain conversion",
                    ));
                }
            }
            for (signal, node) in host.boundary_connections() {
                let kind = self.net_kinds.kind(node);
                if !kind.is_discrete()
                    || (event_nodes.contains(&node)
                        && (kind == super::NetKind::Digital
                            || (kind == super::NetKind::Real
                                && host.direct_real_nodes().any(|real| real == node))))
                {
                    continue;
                }
                let node_names = self.node_names_sorted();
                let node_name = node_names
                    .get(node - 1)
                    .map(String::as_str)
                    .unwrap_or("<unnamed>");
                return Err(port_discipline_refusal(
                    host.instance_name(),
                    format!(
                        "connects its discrete port '{signal}' to node '{node_name}', \
                         which carries {} event-driven XSPICE values. This connection requires \
                         an explicit shared conversion contract for continuous loading or unlike \
                         event domains; direct shared resolution currently requires a digital-only net",
                        kind.description(),
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Begin digital execution only after the engine has delivered every
    /// model's analog initialization effects and ruled out a requested exit.
    pub(crate) fn start_mixed_digital_execution(&mut self) -> Result<(), SimulationError> {
        if self.scheduler.has_equilibrium_commit() {
            return Err(crate::ElaborationError::new(
                crate::ElaborationErrorKind::Internal,
                "digital execution cannot start on a circuit that already holds a committed \
                 equilibrium; that circuit belongs to an operating point or a small-signal bias",
            )
            .into());
        }
        self.finalize_mixed_digital(
            &std::collections::BTreeSet::new(),
            &rspice_veriloga::NoPipelineControl,
        )?;
        for host in &mut self.mixed_signal_hosts {
            let started = host.start_digital_execution();
            named(host, started)?;
        }
        if let Some(digital) = &mut self.scheduler.mixed_digital_coordinator {
            digital.start().map_err(shared_error)?;
        }
        Ok(())
    }

    /// Every circuit node the mixed modules' contributions can reach.
    pub(crate) fn mixed_signal_coupled_nodes(&self) -> impl Iterator<Item = Vec<usize>> + '_ {
        self.mixed_signal_hosts
            .iter()
            .map(MixedSignalHost::coupled_nodes)
    }

    /// The buses the mixed modules' vector boundary ports declare over deck
    /// nodes, in instantiation order, one per conductor.
    ///
    /// Wiring data the builder recorded: this says which deck nodes are one
    /// word, and naming them is the caller's job because only the analysis
    /// holds the run's node-name table. A bus is a net, not a port: two
    /// instances whose vector ports meet on the same bits are one word on one
    /// set of conductors, and a conductor in two declarations has no single
    /// bit order, so a result carrying both is refused whole. The first port
    /// in instantiation order declares it; a later port over a bit already
    /// declared adds no second bus, and its bits stay recorded node by node.
    pub(crate) fn mixed_signal_boundary_buses(&self) -> impl Iterator<Item = &BoundaryBus> + '_ {
        let mut declared = std::collections::BTreeSet::new();
        self.mixed_signal_hosts
            .iter()
            .flat_map(MixedSignalHost::boundary_buses)
            .filter(move |bus| {
                let fresh = bus.members.iter().all(|member| !declared.contains(member));
                if fresh {
                    declared.extend(bus.members.iter().copied());
                }
                fresh
            })
    }

    /// Stamp every mixed module for one Newton evaluation, committing nothing.
    ///
    /// The trial is a probe from end to end: it is opened, settled, stamped and
    /// rolled back inside this call, so the module's accepted state on return
    /// is exactly its accepted state on entry. See this module's documentation
    /// for why that is the whole of the rollback contract at deck level.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stamp_mixed_transient_trial(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        time: Value,
        dt: Value,
        voltages: &[Value],
        companion: XspiceCompanionPolicy<'_>,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), SimulationError> {
        self.stamp_mixed_trial(
            abort,
            matrix,
            rhs,
            Candidate {
                time,
                dt,
                analysis_step: Some((initial_step, final_step)),
            },
            TrialKind::Probe,
            voltages,
            companion,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stamp_mixed_trial(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        candidate: Candidate,
        kind: TrialKind,
        voltages: &[Value],
        companion: XspiceCompanionPolicy<'_>,
    ) -> Result<(), SimulationError> {
        if self.mixed_signal_hosts.is_empty() {
            return Ok(());
        }
        // Only HDL equations and their physical D/A bridges receive this
        // weight. Enrolled XSPICE stamps apply their own policy.
        let weight = if companion.xyce_one_step_order2 {
            0.5
        } else {
            1.0
        };
        let request = (kind == TrialKind::Probe)
            .then(|| self.scheduler.inspection_request.take())
            .flatten()
            .and_then(|minimum_timestep| {
                let converter_stepped = self.boundary_converter_stepped_at_accepted_point();
                InspectionKey::of(candidate, companion, minimum_timestep, converter_stepped)
            });
        let mut trial = self.open_trial(candidate, kind, companion, None)?;
        let mut record = None;
        let stamped = (|| {
            trial.settle(abort, voltages)?;
            // The roots the inspection reads right after its settle, read
            // here before anything is stamped.
            let roots = request.map(|key| {
                let refinement = trial
                    .interior_root(
                        Value::from_bits(key.minimum_timestep),
                        key.converter_stepped,
                    )
                    .ok()?;
                let finishing = trial
                    .coordinator()
                    .and_then(crate::xspice::verilog::MixedDigitalCoordinator::hdl_finish)
                    .is_some();
                Some((key, refinement, finishing))
            });
            if trial.has_code_models() {
                // The same settled code-model candidate supplies its stamps.
                trial
                    .circuit_mut()
                    .stamp_xspice(matrix, rhs)
                    .map_err(SimulationError::from)?;
            }
            trial.stamp(matrix, rhs, voltages, weight)?;
            if let Some(Some((key, refinement, finishing))) = roots {
                let participants = trial.participants();
                record = record_inspection(trial.hosts_mut(), &participants, refinement, finishing)
                    .map(|inspection| MixedInspectionRecord {
                        key,
                        voltages: voltages.to_vec(),
                        inspection,
                    });
            }
            Ok(())
        })();
        let finished = trial.finish(stamped);
        if finished.is_ok() && record.is_some() {
            self.scheduler.inspection_record = record;
        }
        finished
    }

    /// Ask the next probe trial to record what the candidate inspection at
    /// its point would find; see [`MixedInspectionRecord`].
    pub(crate) fn request_mixed_inspection_record(&mut self, minimum_timestep: Value) {
        self.scheduler.inspection_request = Some(minimum_timestep);
        self.scheduler.inspection_record = None;
    }

    /// What the probe trial asked to record found, if it recorded anything,
    /// and the end of the request.
    pub(crate) fn take_mixed_inspection_record(&mut self) -> Option<MixedInspectionRecord> {
        self.scheduler.inspection_request = None;
        self.scheduler.inspection_record.take()
    }

    /// Stamp every mixed module into an operating-point assembly.
    ///
    /// The interleave has no separate DC form and does not need one: a mixed
    /// module's continuous half is a set of equations that a zero timestep
    /// makes memoryless, and its D/A levels come from whatever the discrete
    /// half's `initial` blocks and continuous drivers settled to at time zero —
    /// which is IEEE 1364-2005's own answer to what a design holds before the
    /// first event. The trial is a probe like every other, so an operating
    /// point that is solved several times over does not advance the module once.
    /// Stamp every mixed module into an operating-point system at `time`.
    ///
    /// The one assembly two callers share: the transient's t = 0 startup, and
    /// `.op` on a mixed deck, which is that startup with no advance after it.
    /// Both reach it through `Engine::try_stamp_operating_point_devices`.
    ///
    /// The trial it opens is a probe with a zero interval, so nothing here
    /// commits: the shared queue is drained only to this time's tick, and an
    /// activation scheduled past it stays pending on the queue. At t = 0 that
    /// is the whole of "no time advance" — a `#delay` or an `@(posedge)` a
    /// module's initial block scheduled for a later tick is still pending when
    /// the operating point is published, and is discarded with the circuit.
    pub(crate) fn stamp_mixed_operating_point(
        &mut self,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
    ) -> Result<(), SimulationError> {
        self.stamp_mixed_trial(
            &crate::abort_signal::NoAbort,
            matrix,
            rhs,
            Candidate {
                time,
                dt: 0.0,
                analysis_step: None,
            },
            TrialKind::OperatingPoint,
            solution,
            XspiceCompanionPolicy {
                coefficients: &crate::numerics::integration::CompanionCoefficients::backward_euler(
                ),
                xyce_one_step_order2: false,
            },
        )
    }

    /// Commit the converged operating point as the held equilibrium.
    ///
    /// The coupled time-zero fixed point the operating-point Newton solve
    /// converged to is settled once more at `solution` and kept, rather than
    /// rolled back the way every operating-point probe is: the wheel keeps its
    /// settled store, every host its settled view, A/D decisions and probe
    /// samples, every enrolled code model its settled context, and each
    /// host's analog half takes its validated acceptance. Linearization reads
    /// only this committed state, and a DC sweep's next point starts from it.
    ///
    /// A boundary that will not quiet is refused with the settle's own
    /// oscillation error. A circuit with no mixed module has nothing to
    /// commit: XSPICE code models already keep their operating-point state.
    pub(crate) fn accept_mixed_equilibrium(
        &mut self,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        if self.mixed_signal_hosts.is_empty() {
            return Ok(());
        }
        let mut trial = self.open_trial(
            Candidate {
                time: 0.0,
                dt: 0.0,
                analysis_step: None,
            },
            TrialKind::Equilibrium,
            XspiceCompanionPolicy {
                coefficients: &crate::numerics::integration::CompanionCoefficients::backward_euler(
                ),
                xyce_one_step_order2: false,
            },
            None,
        )?;
        trial.settle(&crate::abort_signal::NoAbort, solution)?;
        trial.evaluate(solution)?;
        trial.commit_equilibrium()
    }

    /// The held equilibrium this circuit carries, when it carries one: a
    /// circuit with mixed modules whose time-zero settle was committed.
    pub(crate) fn mixed_equilibrium_image(&self) -> Result<Option<MixedEquilibriumImage>, String> {
        let Some(coordinator) = &self.scheduler.mixed_digital_coordinator else {
            return Ok(None);
        };
        if self.mixed_signal_hosts.is_empty() || !self.scheduler.has_equilibrium_commit() {
            return Ok(None);
        }
        Ok(Some(MixedEquilibriumImage {
            coordinator: coordinator.equilibrium_image()?,
            hosts: self
                .mixed_signal_hosts
                .iter()
                .map(MixedSignalHost::equilibrium_image)
                .collect::<Result<_, _>>()?,
        }))
    }

    /// Adopt the held equilibrium a previous DC sweep point's circuit kept,
    /// after this circuit has started digital execution.
    ///
    /// Installed whole or not at all: iff the wheel's digital structure and
    /// every instance's boundary structure are the image's. Returns the first
    /// instance whose structure differs, with this circuit left at its fresh
    /// initialization, so the caller can say which elaboration changed.
    pub(crate) fn adopt_mixed_equilibrium_image(
        &mut self,
        image: &MixedEquilibriumImage,
    ) -> Result<Option<String>, String> {
        let first_host = || {
            self.mixed_signal_hosts
                .first()
                .map_or_else(String::new, |host| host.instance_name().to_owned())
        };
        let Some(coordinator) = &self.scheduler.mixed_digital_coordinator else {
            return Ok(Some(first_host()));
        };
        if self.mixed_signal_hosts.len() != image.hosts.len() {
            return Ok(Some(first_host()));
        }
        // Validate every participant on copies before the first install.
        let mut staged_coordinator = coordinator.clone();
        if !staged_coordinator.adopt_equilibrium_image(&image.coordinator)? {
            return Ok(Some(first_host()));
        }
        let mut staged_hosts = self.mixed_signal_hosts.clone();
        for (host, host_image) in staged_hosts.iter_mut().zip(&image.hosts) {
            if !host.adopt_equilibrium_image(host_image)? {
                return Ok(Some(host.instance_name().to_owned()));
            }
        }
        self.scheduler.mixed_digital_coordinator = Some(staged_coordinator);
        self.mixed_signal_hosts = staged_hosts;
        self.scheduler.ledgers.clear();
        self.scheduler.note_equilibrium_commit();
        Ok(None)
    }

    /// Discard the analog initialization calls a freshly built module queued
    /// when a DC sweep continues on a rebuilt circuit: they were delivered at
    /// the sweep's first point, and the continuation does not run them again.
    pub(crate) fn discard_mixed_initial_analog_tasks(&mut self) -> Result<(), String> {
        for host in &mut self.mixed_signal_hosts {
            host.visit_accepted_analog_tasks(&mut |_| {})
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Converter inputs that sit at a decision boundary of the held
    /// equilibrium at `solution` (S5(c)).
    ///
    /// Two findings are reported, each naming the converter, its input net and
    /// the mixed module port it feeds:
    ///
    /// * an input within Newton's own "same value" tolerance of a threshold,
    ///   `|v − θ| ≤ reltol·max(|v|, |θ|) + vntol`, where a perturbation the
    ///   size of the solver's own error could have flipped the decision;
    /// * an input inside an unknown or hysteresis band whose converter
    ///   published X because no earlier decision exists.
    ///
    /// The code models are read through their committed input samples; a
    /// module's own A/D bridges through `solution`.
    pub(crate) fn mixed_threshold_findings(
        &self,
        solution: &[Value],
        reltol: Value,
        vntol: Value,
    ) -> Vec<ThresholdFinding> {
        let node_names = self.node_names_sorted();
        let node_name = |node: usize| -> String {
            if node == 0 {
                "0".to_owned()
            } else {
                node_names
                    .get(node - 1)
                    .cloned()
                    .unwrap_or_else(|| format!("node {node}"))
            }
        };
        let on_threshold = |voltage: Value, threshold: Value| {
            (voltage - threshold).abs() <= reltol * voltage.abs().max(threshold.abs()) + vntol
        };
        let mut findings = Vec::new();
        for instance in &self.xspice_instances {
            let Ok(thresholds) = instance.analog_input_thresholds() else {
                continue;
            };
            let mut declared = std::collections::BTreeMap::<(String, usize), usize>::new();
            // Each input element's input and its declared edges in volts, in
            // declaration order: `(port, element, input, edges)`.
            let mut elements = Vec::<(String, usize, Value, Vec<Value>)>::new();
            for threshold in thresholds {
                let ordinal = declared
                    .entry((threshold.port.clone(), threshold.element))
                    .or_default();
                let sample =
                    instance.analog_threshold_sample(&threshold.port, threshold.element, *ordinal);
                *ordinal += 1;
                let (Some(crossing), Some(voltage)) = (
                    sample,
                    instance.analog_threshold_input(&threshold.port, threshold.element),
                ) else {
                    continue;
                };
                // A converter that tracks a supply declares its threshold as
                // the zero of a crossing function, `v − r·V(sup)`, and every
                // crossing function is the input less the level it compares
                // against. The census speaks in volts: the threshold is the
                // declared one moved by that level, here `r·V(sup)` at the
                // solved point, and the input is the input.
                let level = voltage - crossing;
                let edges = [threshold.low + level, threshold.high + level];
                match elements.iter_mut().find(|(port, element, ..)| {
                    *port == threshold.port && *element == threshold.element
                }) {
                    Some((.., declared_edges)) => declared_edges.extend(edges),
                    None => {
                        elements.push((threshold.port, threshold.element, voltage, edges.to_vec()))
                    }
                }
            }
            // An element's undefined band runs from its lowest edge to its
            // highest. A static converter declares its band once; one that
            // tracks a supply declares each edge as the zero of its own
            // crossing function, so each declaration is a single level and
            // only their hull is the band.
            for (port, element, voltage, edges) in elements {
                let low = edges.iter().copied().fold(Value::INFINITY, Value::min);
                let high = edges.iter().copied().fold(Value::NEG_INFINITY, Value::max);
                let net = instance
                    .connection(&port)
                    .map(|connection| analog_input_net(connection, element, &node_name))
                    .unwrap_or(port);
                let output = self.converter_output_node(instance, element);
                let host_port = output.and_then(|node| self.mixed_host_port_on(node));
                let kind = if let Some(theta) = edges
                    .iter()
                    .copied()
                    .find(|theta| on_threshold(voltage, *theta))
                {
                    Some(ThresholdFindingKind::OnThreshold { threshold: theta })
                } else if low < voltage
                    && voltage < high
                    && output.is_some_and(|node| {
                        self.scheduler
                            .xspice_event_values
                            .digital_values
                            .get(&node)
                            .is_some_and(|value| {
                                value.state == crate::xspice::DigitalState::Unknown
                            })
                    })
                {
                    Some(ThresholdFindingKind::UndefinedBand { low, high })
                } else {
                    None
                };
                if let Some(kind) = kind {
                    findings.push(ThresholdFinding {
                        converter: instance.name.clone(),
                        net,
                        host_port,
                        kind,
                        voltage,
                    });
                }
            }
        }
        for host in &self.mixed_signal_hosts {
            for bridge in host.boundary_thresholds() {
                let voltage = node_voltage(solution, bridge.positive)
                    - node_voltage(solution, bridge.negative);
                let kind = if let Some(theta) = [bridge.low, bridge.high]
                    .into_iter()
                    .find(|theta| on_threshold(voltage, *theta))
                {
                    Some(ThresholdFindingKind::OnThreshold { threshold: theta })
                } else if bridge.low < voltage && voltage < bridge.high && bridge.undefined {
                    Some(ThresholdFindingKind::UndefinedBand {
                        low: bridge.low,
                        high: bridge.high,
                    })
                } else {
                    None
                };
                if let Some(kind) = kind {
                    findings.push(ThresholdFinding {
                        converter: host.instance_name().to_owned(),
                        net: if bridge.negative == 0 {
                            node_name(bridge.positive)
                        } else {
                            format!(
                                "{},{}",
                                node_name(bridge.positive),
                                node_name(bridge.negative)
                            )
                        },
                        host_port: Some(format!("{}.{}", host.instance_name(), bridge.signal)),
                        kind,
                        voltage,
                    });
                }
            }
        }
        findings
    }

    /// The digital net a converter publishes the decision of one input
    /// element on.
    fn converter_output_node(
        &self,
        instance: &crate::xspice::XspiceInstance,
        element: usize,
    ) -> Option<usize> {
        use crate::xspice::{PortConnection, PortDirection};
        let index = instance
            .ports()
            .iter()
            .position(|port| port.direction == PortDirection::Out)?;
        match instance.connection_at(index)? {
            PortConnection::Digital(node) | PortConnection::DigitalInverted(node) => {
                (element == 0).then_some(*node)
            }
            PortConnection::DigitalVector(nodes) => nodes.get(element).copied(),
            PortConnection::DigitalVectorMapped(nodes) => {
                nodes.get(element).map(|connection| connection.node)
            }
            _ => None,
        }
    }

    /// The mixed module port bound to one event net, as `instance.port`.
    fn mixed_host_port_on(&self, node: usize) -> Option<String> {
        self.mixed_signal_hosts.iter().find_map(|host| {
            host.direct_event_ports()
                .find(|(port, _)| port.node == node)
                .map(|(_, name)| format!("{}.{name}", host.instance_name()))
        })
    }

    /// Settle and validate every mixed host before native acceptance work.
    /// The caller owns the XSPICE/resource and projected-solution rollback.
    /// Its finish callback must complete all remaining fallible preparation
    /// before promotion; after it succeeds, these HDL commits are infallible.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn accept_mixed_transient_with<T>(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        time: Value,
        dt: Value,
        solution: &mut [Value],
        companion: XspiceCompanionPolicy<'_>,
        initial_step: bool,
        final_step: bool,
        resources: Option<&crate::xspice::ResourceTransaction>,
        capture_static_history: bool,
        projected: &mut Vec<(usize, Value)>,
        finish: impl FnOnce(
            &mut CircuitData,
            &mut [Value],
            &[(usize, Value)],
            Option<&[Value]>,
        ) -> Result<T, SimulationError>,
    ) -> Result<(super::ModelDiscontinuity, T), SimulationError> {
        if self.scheduler.mixed_xspice_bindings.is_some() && resources.is_none() {
            return Err(SimulationError::Circuit(
                "shared acceptance requires its resource transaction".into(),
            ));
        }
        let mut trial = self.open_trial(
            Candidate {
                time,
                dt,
                analysis_step: Some((initial_step, final_step)),
            },
            TrialKind::Acceptance,
            companion,
            resources,
        )?;
        if trial.has_code_models() {
            let mut projected_quiet = false;
            let mut wave = None;
            let mut moved: Vec<usize> = Vec::new();
            for pass in 0..MAX_BOUNDARY_SETTLE_PASSES {
                wave = trial.settle_projection_pass(abort, solution, pass, &moved, wave.take())?;
                let num_nodes = trial.circuit_mut().num_nodes();
                let (updates, refusal) = trial.circuit_mut().project_xspice_voltage_outputs(
                    solution,
                    num_nodes,
                    Some(time),
                );
                let updates = match refusal {
                    Ok(()) => updates,
                    Err(error) => {
                        projected.extend(updates);
                        return Err(SimulationError::from(error));
                    }
                };
                if updates.is_empty() {
                    projected_quiet = true;
                    break;
                }
                moved.clear();
                moved.extend(updates.iter().map(|(index, _)| index + 1));
                projected.extend(updates);
            }
            if !projected_quiet {
                return Err(SimulationError::Circuit(format!(
                    "mixed candidate voltage projection did not settle at t={time:.16e}s"
                )));
            }
        } else {
            trial.settle(abort, solution)?;
        }
        let discontinuity = trial.evaluate(solution)?;
        for host in trial.hosts_mut() {
            host.settle_solved_charges();
        }
        // Reserve every HDL candidate before native state can be promoted.
        // Dropping these reservations on a callback error unwinds all hosts.
        let static_history = capture_static_history
            .then(|| trial.static_residual(solution))
            .transpose()?;
        let mut prepared = trial.prepare()?;
        let result = finish(
            prepared.circuit_mut(),
            solution,
            projected,
            static_history.as_deref(),
        )?;
        prepared.commit();
        Ok((discontinuity, result))
    }

    /// Validate every mixed and analog model, then promote all their states.
    /// A later participant cannot leave an earlier participant committed.
    ///
    /// The analog half is evaluated once more against the solution the engine
    /// kept — the same thing `evaluate_veriloga_timepoint` does for an analog
    /// instance, and for the same reason: the integrator commits the state of
    /// the last evaluation, so that evaluation has to be the accepted one. The
    /// boundary is then settled to quiet and both domains commit together.
    /// Returns whether an analog half newly raised `$discontinuity`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn accept_mixed_and_analog_transient_timestep(
        &mut self,
        time: Value,
        dt: Value,
        voltages: &[Value],
        coefficients: &crate::numerics::integration::CompanionCoefficients,
        initial_step: bool,
        final_step: bool,
    ) -> Result<bool, SimulationError> {
        self.veriloga_devices
            .mark_pending_source_corner()
            .map_err(SimulationError::Circuit)?;
        self.validate_nonmixed_model_acceptance()
            .map_err(SimulationError::Circuit)?;
        let mut discontinuity = self.veriloga_discontinuity_rising();
        if !self.mixed_signal_hosts.is_empty() {
            let mut trial = self.open_trial(
                Candidate {
                    time,
                    dt,
                    analysis_step: Some((initial_step, final_step)),
                },
                TrialKind::Acceptance,
                XspiceCompanionPolicy {
                    coefficients,
                    xyce_one_step_order2: false,
                },
                None,
            )?;
            trial.settle(&crate::abort_signal::NoAbort, voltages)?;
            discontinuity |= trial.evaluate(voltages)?.restarts_integration();
            trial.prepare()?.commit();
        }
        self.veriloga_devices.apply_validated_timestep_acceptance();
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .apply_validated_state_acceptance();
        Ok(discontinuity)
    }

    /// Inspect control calls at the actual candidate solution. Numerical
    /// probes may have used other voltages, and their journals are speculative.
    /// After all roots are resolved, `validate_acceptance` checks every host
    /// on a copy before final-step equations replace a finishing candidate.
    /// Ordinary numerical candidates require no copies here.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn visit_mixed_transient_candidate_task(
        &mut self,
        abort: &dyn crate::abort_signal::AbortSignal,
        time: Value,
        dt: Value,
        voltages: &[Value],
        companion: XspiceCompanionPolicy<'_>,
        minimum_timestep: Value,
        initial_step: bool,
        final_step: bool,
        kind: rspice_veriloga_runtime::AnalogTaskKind,
        validate_acceptance: bool,
        consume: &mut dyn FnMut(rspice_veriloga_runtime::AnalogTaskEvent<'_>),
        recorded: Option<MixedInspectionRecord>,
    ) -> Result<MixedCandidateInspection, SimulationError> {
        if self.mixed_signal_hosts.is_empty() {
            return Ok(MixedCandidateInspection::default());
        }
        let converter_stepped = self.boundary_converter_stepped_at_accepted_point();
        let candidate = Candidate {
            time,
            dt,
            analysis_step: Some((initial_step, final_step)),
        };
        // The residual proof just settled this candidate; see
        // `MixedInspectionRecord`.
        if kind == rspice_veriloga_runtime::AnalogTaskKind::Finish
            && !validate_acceptance
            && let Some(record) = recorded
            && let Some(key) =
                InspectionKey::of(candidate, companion, minimum_timestep, converter_stepped)
            && record.answers(key, voltages)
        {
            #[cfg(debug_assertions)]
            {
                let mut delivered = false;
                let settled = self.visit_mixed_transient_candidate_task(
                    abort,
                    time,
                    dt,
                    voltages,
                    companion,
                    minimum_timestep,
                    initial_step,
                    final_step,
                    kind,
                    validate_acceptance,
                    &mut |_| delivered = true,
                    None,
                )?;
                debug_assert!(
                    !delivered && settled == record.inspection,
                    "the residual proof's record {:?} differs from the settled inspection {settled:?}",
                    record.inspection
                );
            }
            return Ok(record.inspection);
        }
        let mut trial = self.open_trial(candidate, TrialKind::Inspection, companion, None)?;
        let inspected = (|| {
            let mut discontinuity = false;
            trial.settle(abort, voltages)?;
            // An A/D crossing this settled trial placed strictly inside its
            // own interval is a root the solver is asked to land on.
            let refinement = trial.interior_root(minimum_timestep, converter_stepped)?;
            if refinement.is_some() {
                return Ok(MixedCandidateInspection {
                    refinement,
                    analog_event_root: false,
                    discontinuity: false,
                });
            }
            // A design's `$finish`, `$stop` or `$fatal` (IEEE 1364-2005
            // section 17.4.1) at this candidate ends the run on it, through the
            // same request an analog `$finish` makes, under its own task name
            // and with the `$fatal` message after the level. The engine
            // already breakpoints the HDL tick, so the accepted point is the
            // tick's.
            if kind == rspice_veriloga_runtime::AnalogTaskKind::Finish
                && !validate_acceptance
                && let Some(finish) = trial
                    .coordinator()
                    .and_then(crate::xspice::verilog::MixedDigitalCoordinator::hdl_finish)
            {
                consume(finish.analog_task_event(time));
            }
            let mut refinement = AnalogRefinement::default();
            trial.cover(voltages)?;
            let pass = &mut crate::xspice::verilog::SolutionPass::default();
            let participants = trial.participants();
            for &index in participants.iter() {
                let host = &mut trial.hosts_mut()[index as usize];
                let inspected = (|| {
                    host.stamp_in(voltages, pass, |_, _, _| {}, |_, _| {})?;
                    discontinuity |= host.candidate_discontinuity();
                    let requested = refinement.inspect(host.analog_device()).map_err(|error| {
                        crate::xspice::verilog::MixedSignalError::Analog {
                            detail: error.to_string(),
                        }
                    })?;
                    if requested {
                        return Ok(());
                    }
                    if validate_acceptance {
                        let mut accepted = host.clone();
                        accepted.accept_trial()?;
                    } else if let Some(event) = host
                        .analog_device()
                        .first_candidate_analog_task(kind)
                        .map_err(|error| crate::xspice::verilog::MixedSignalError::Analog {
                            detail: error.to_string(),
                        })?
                    {
                        consume(event);
                    }
                    Ok(())
                })();
                named(host, inspected)?;
            }
            Ok(MixedCandidateInspection {
                refinement: refinement.time,
                analog_event_root: refinement.crossing,
                discontinuity,
            })
        })();
        trial.finish(inspected)
    }

    /// Append every mixed module's committed boundary values to a digital
    /// snapshot, one value per deck node.
    ///
    /// Written into the same vector `fill_xspice_digital_snapshot` fills, and
    /// sorted with it, so `TransientResult::record_digital_snapshot` stays the
    /// single writer of the digital trace channel. One node carries one bit,
    /// because a bridge carries one bit: a vector boundary port is bridged as
    /// one net per conductor, so the deck node a bit landed on is what the
    /// snapshot records, and the declaration that says which of them were one
    /// word rides beside the traces rather than inside them.
    ///
    /// # Which bit, when a node carries more than one
    ///
    /// A deck node joining one module's discrete output to another's discrete
    /// input has two bridges on it — x1's D/A and x2's A/D — and each publishes
    /// its own bit. They are not the same claim. The D/A bit is what was put on
    /// the net; the A/D bit is what one reader made of the voltage that
    /// resulted, and it lags by however long the node takes to cross that
    /// reader's threshold, which an analog load can stretch over many accepted
    /// timepoints. Publishing both put two opposite values on one node at one
    /// instant and the trace recorded a zero-width glitch for every accepted
    /// point in the lag.
    ///
    /// So the driver wins: a net's value is what its driver drove. A reader's
    /// sample is that instance's own input and has no channel of its own here —
    /// [`crate::analysis::transient::DigitalTrace`] is keyed by deck node, not
    /// by instance port — so it is not published rather than published as the
    /// net. A node with no driver keeps its reader's bit, which is the only
    /// claim anyone has made about it and the value an A/D-only boundary has
    /// always traced.
    ///
    /// Ties inside one rank — two drivers on a net, or two readers of an analog
    /// node with different thresholds — resolve to the first in enumeration
    /// order, which is host registration order and then bridge declaration
    /// order. Deterministic rather than arbitrary; a net with two disagreeing
    /// drivers has no digital value to report and its analog voltage is the
    /// answer.
    pub(crate) fn append_mixed_digital_snapshot(
        &self,
        snapshot: &mut Vec<(crate::circuit::NodeId, crate::xspice::DigitalValue)>,
    ) {
        use crate::xspice::{DigitalState, DigitalStrength, DigitalValue};
        use rspice_veriloga::four_state::FourStateBit;

        /// Precedence of a claim about a node, lowest first.
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum Claim {
            /// The shared runtime already resolved every contribution to this
            /// event net, so there is nothing left to choose between.
            Resolved,
            /// A D/A bridge drives the node.
            Driven,
            /// An A/D bridge reads it.
            Sampled,
        }

        let mut claims: Vec<(crate::circuit::NodeId, Claim, DigitalValue)> = Vec::new();
        if let Some(digital) = &self.scheduler.mixed_digital_coordinator {
            claims.extend(
                digital
                    .event_values()
                    .map(|(node, value)| (node, Claim::Resolved, value)),
            );
            // A port's deck net that a code model drives beside the port
            // carries the net's resolved value, not the port's own: a `reg`
            // output keeps its value against a code model's contention while
            // the net reads `x`.
            if let Some(bindings) = &self.scheduler.mixed_xspice_bindings {
                for host in &self.mixed_signal_hosts {
                    host.traced_port_endpoints(|deck, endpoint| {
                        if bindings.code_model_drives(endpoint)
                            && let Some(value) = digital.event_value(endpoint)
                        {
                            claims.push((deck, Claim::Resolved, value));
                        }
                    });
                }
            }
        }
        for host in &self.mixed_signal_hosts {
            host.boundary_digital_values(|node, bit, source| {
                if node == 0 {
                    return;
                }
                let state = match bit {
                    FourStateBit::Zero => DigitalState::Zero,
                    FourStateBit::One => DigitalState::One,
                    FourStateBit::Unknown => DigitalState::Unknown,
                    FourStateBit::HighImpedance => DigitalState::HighZ,
                };
                let claim = match source {
                    BoundaryBitSource::Driven => Claim::Driven,
                    BoundaryBitSource::Sampled => Claim::Sampled,
                };
                claims.push((
                    node,
                    claim,
                    DigitalValue {
                        state,
                        strength: DigitalStrength::Strong,
                    },
                ));
            });
        }
        // Stable, so equal-rank claims keep enumeration order and the winner is
        // a function of the circuit rather than of the sort's pivot choices.
        claims.sort_by_key(|&(node, claim, _)| (node, claim));
        claims.dedup_by_key(|&mut (node, ..)| node);
        snapshot.extend(claims.into_iter().map(|(node, _, value)| (node, value)));
    }

    /// Resolve the longest SPICE instance prefix ignoring case, then
    /// resolve the remaining HDL signal or scope in that instance's design.
    pub(crate) fn resolve_hdl_save(
        &self,
        name: &str,
        depth: Option<u32>,
    ) -> Result<Option<Vec<HdlSaveBinding>>, String> {
        let Some((index, host, identifier)) = self
            .mixed_signal_hosts
            .iter()
            .enumerate()
            .filter_map(|(index, host)| {
                let instance = host.instance_name();
                let (head, rest) = name.split_at_checked(instance.len())?;
                if crate::xspice::is_auto_bridge_name(instance)
                    || !head.eq_ignore_ascii_case(instance)
                {
                    return None;
                }
                let identifier = if rest.is_empty() {
                    ""
                } else {
                    rest.strip_prefix('.')?
                };
                Some((index, host, identifier))
            })
            .max_by_key(|(_, host, _)| host.instance_name().len())
        else {
            return Ok(None);
        };
        let signals = if identifier.is_empty() {
            host.hdl_signals("", depth)
        } else if let Some(variable) = host.try_hdl_variable(identifier)? {
            vec![variable]
        } else if let Some(scope) = host.try_hdl_scope(identifier)? {
            host.hdl_signals(scope, depth)
        } else {
            return Ok(None);
        };
        let instance = host.instance_name();
        Ok(Some(
            signals
                .into_iter()
                .map(|variable| {
                    (
                        index,
                        format!("{instance}.{}", variable.identifier),
                        variable,
                    )
                })
                .collect(),
        ))
    }

    /// Every signal of every HDL instance's design, down to `depth` levels,
    /// with the instance's place among the mixed hosts and the name it is
    /// traced under (`xtb.cnt`); with `testbenches_only`, of the instances
    /// the deck connects to none of its nets alone.
    pub(crate) fn every_hdl_signal(
        &self,
        depth: Option<u32>,
        testbenches_only: bool,
    ) -> Vec<(usize, String, crate::xspice::verilog::HdlVariable)> {
        self.mixed_signal_hosts
            .iter()
            .enumerate()
            .filter(|(_, host)| !crate::xspice::is_auto_bridge_name(host.instance_name()))
            .filter(|(_, host)| !testbenches_only || !host.connects_to_deck())
            .flat_map(|(index, host)| {
                let instance = host.instance_name();
                host.hdl_signals("", depth)
                    .into_iter()
                    .map(move |variable| {
                        (
                            index,
                            format!("{instance}.{}", variable.identifier),
                            variable,
                        )
                    })
            })
            .collect()
    }

    /// Every HDL signal whose traced name `pattern` matches, `*` standing
    /// for any run of characters and `?` for one, without regard to case;
    /// down to `depth` levels of its instance's design.
    pub(crate) fn hdl_signals_matching(
        &self,
        pattern: &str,
        depth: Option<u32>,
    ) -> Vec<(usize, String, crate::xspice::verilog::HdlVariable)> {
        let pattern = pattern.to_ascii_uppercase();
        let mut signals = self.every_hdl_signal(depth, false);
        signals.retain(|(_, traced, _)| {
            crate::netlist::hierarchy_pattern_matches(&pattern, &traced.to_ascii_uppercase())
        });
        signals
    }

    /// Where each HDL signal the run traced was declared and which processes
    /// drive it, with the name it was traced under: a port under its circuit
    /// node's name, for each instance whose port it is, and a variable
    /// `.ESAVE` named under the name it was published as. `traced` says
    /// whether the result kept a trace or bus of a name; a converter's
    /// instance is not the deck's HDL and has no entry.
    pub(crate) fn hdl_trace_sources(
        &self,
        node_names: &[String],
        variables: &[(usize, String, crate::xspice::verilog::HdlVariable)],
        traced: impl Fn(&str) -> bool,
    ) -> Vec<(String, crate::xspice::verilog::HdlSignalSource)> {
        let writers: Vec<_> = self
            .mixed_signal_hosts
            .iter()
            .map(|host| crate::xspice::verilog::SignalWriters::of(host.digital_plan()))
            .collect();
        let mut sources = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for (index, host) in self.mixed_signal_hosts.iter().enumerate() {
            if crate::xspice::is_auto_bridge_name(host.instance_name()) {
                continue;
            }
            host.traced_port_signals(|node, signal| {
                let Some(name) = node.checked_sub(1).and_then(|node| node_names.get(node)) else {
                    return;
                };
                if !traced(name) || !seen.insert((name.clone(), index, signal)) {
                    return;
                }
                if let Some(source) = host.signal_source(signal, &writers[index]) {
                    sources.push((name.clone(), source));
                }
            });
        }
        for (index, name, variable) in variables {
            if let (Some(host), Some(writers)) =
                (self.mixed_signal_hosts.get(*index), writers.get(*index))
                && traced(name)
                && let Some(source) = host.signal_source(variable.signal, writers)
            {
                sources.push((name.clone(), source));
            }
        }
        sources
    }

    /// The design time precision every digital trace an HDL observes is
    /// dumped at: the finest any instance runs at, and never below a
    /// femtosecond, VCD's finest tick. `None` without an HDL instance.
    pub(crate) fn hdl_trace_precision(&self) -> Option<Value> {
        self.mixed_signal_hosts
            .iter()
            .map(|host| host.time_resolution())
            .reduce(|finest, other| finest.finest(other))
            .map(|resolution| resolution.seconds_per_tick().max(1e-15))
    }

    /// Publish HDL variables as traces: each by its host's place among the
    /// mixed hosts, with the slot its first value goes to.
    pub(crate) fn trace_hdl_variables(
        &mut self,
        variables: &[(usize, &crate::xspice::verilog::HdlVariable, usize)],
    ) {
        if let Some(coordinator) = &mut self.scheduler.mixed_digital_coordinator {
            let variables: Vec<_> = variables
                .iter()
                .map(|(host, variable, slot)| (*host, variable.signal, variable.real, *slot))
                .collect();
            coordinator.trace_variables(&variables);
        }
    }

    /// The transient's last accepted point, at `time`, ends its HDL time
    /// step: a `$strobe` or `$monitor` held there prints before the final
    /// checkpoint captures the design, so a run resumed from it does not
    /// print the line again.
    pub(crate) fn end_mixed_digital_step(&mut self, time: Value) -> Result<(), SimulationError> {
        if let Some(digital) = &mut self.scheduler.mixed_digital_coordinator {
            digital.end_hdl_step(time).map_err(shared_error)?;
        }
        Ok(())
    }

    /// The traced HDL variables' publications since the last accepted
    /// point, then each one's value at `time`; a publication's `node` is its
    /// slot.
    /// The transient ended at `time` without the design's `$finish`: the HDL
    /// dump closes there.
    pub(crate) fn end_mixed_digital_run(&mut self, time: Value) -> Result<(), SimulationError> {
        if let Some(digital) = &mut self.scheduler.mixed_digital_coordinator {
            digital.end_hdl_run(time).map_err(shared_error)?;
        }
        Ok(())
    }

    pub(crate) fn drain_hdl_variable_traces(
        &mut self,
        time: Value,
        points: &mut Vec<crate::xspice::event_trace::EventTracePoint>,
    ) {
        if let Some(coordinator) = &mut self.scheduler.mixed_digital_coordinator {
            coordinator.drain_variable_traces(time, points);
        }
    }

    /// Mark every digital trace an HDL process reads or drives with the
    /// design's time precision.
    ///
    /// The nets are the ones [`Self::append_mixed_digital_snapshot`] publishes:
    /// the linked design's event nets and every instance's boundary nets, which
    /// are the A/D outputs feeding an HDL input and the HDL outputs feeding a
    /// D/A. The precision is the finest any instance runs at; a linked design
    /// already runs every instance at its own finest. A trace no HDL observes
    /// is left unmarked.
    pub(crate) fn mark_hdl_observed_traces(
        &self,
        traces: &mut [crate::analysis::transient::DigitalTrace],
        node_names: &[String],
    ) {
        let Some(precision) = self.hdl_trace_precision() else {
            return;
        };
        let mut nodes = std::collections::BTreeSet::new();
        if let Some(digital) = &self.scheduler.mixed_digital_coordinator {
            nodes.extend(digital.event_values().map(|(node, _)| node));
        }
        for host in &self.mixed_signal_hosts {
            host.boundary_trace_bindings(|node, _, _, _| {
                nodes.insert(node);
            });
        }
        let observed: std::collections::BTreeSet<&str> = nodes
            .into_iter()
            .filter_map(|node| node.checked_sub(1))
            .filter_map(|index| node_names.get(index).map(String::as_str))
            .collect();
        for trace in traces {
            if observed.contains(trace.node_name.as_str()) {
                trace.hdl_time_precision = Some(precision);
            }
        }
    }
}
